//! A delivered take stays owned until its exact submitted edit terminal and
//! canonical installation arrive together. Refusal never consumes its events.
use super::*;
use crate::editor::pending_edit::{Disposition, Receipt as EditReceipt};
use hex_project::AutomationCommand;
use hex_session::service::{Event, GainLaneEdit, ViewState};
use std::sync::Arc;

pub(super) struct SealedTake {
    target: Target,
    switches: Option<AutomationPassCommit>,
    end: Option<GainTakeEnd>,
    proposal: Option<Proposal>,
    pending: Option<EditReceipt>,
    accepted_state: Option<Arc<ViewState>>,
    outcome_unknown: bool,
    deferred_for_normal_record: bool,
}
enum Proposal {
    Gain {
        spans: Vec<hex_project::GainTouchSpan>,
        lane: hex_project::GainLane,
    },
    Mixer {
        target: hex_project::MixerLaneTarget,
        points: Vec<hex_project::MixerAutomationPoint>,
    },
}
// A queued batch belongs to this take only if its switch payload also
// matches. A different pass at the same revision cannot claim its receipt.
fn same_switch(a: &hex_project::Command, b: &hex_project::Command) -> bool {
    use AutomationCommand::{SetTrackMixerAutomation, SpliceDeviceAutomationTouch};
    match (a.as_automation(), b.as_automation()) {
        (
            Some(SetTrackMixerAutomation {
                track,
                target,
                points,
            }),
            Some(SetTrackMixerAutomation {
                track: t,
                target: lane,
                points: values,
            }),
        ) => (track, target, points) == (t, lane, values),
        (
            Some(SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans,
            }),
            Some(SpliceDeviceAutomationTouch {
                device: id,
                target: lane,
                vst3_class: None,
                spans: values,
            }),
        ) => (device, target, spans) == (id, lane, values),
        _ => false,
    }
}

impl SealedTake {
    fn matches(&self, request: &Request) -> bool {
        let Some(proposal) = &self.proposal else {
            return false;
        };
        if !self.pending.as_ref().is_some_and(EditReceipt::is_queued) {
            return false;
        }
        let source_matches = |generation: u64, revision: u64| {
            generation == self.target.project_generation
                && revision == self.target.canonical_revision
        };
        let gain_matches =
            |track: hex_project::TrackId, epoch: u64, candidate: &[hex_project::GainTouchSpan]| {
                track.value() == self.target.track_id
                    && Some(epoch) == self.target.recording_epoch.checked_sub(1)
                    && matches!(proposal, Proposal::Gain { spans, .. } if spans == candidate)
            };
        let command = match (&self.switches, request) {
            (
                None,
                Request::GainLane {
                    project_generation,
                    revision,
                    track,
                    edit:
                        GainLaneEdit::SpliceTake {
                            expected_epoch,
                            spans,
                        },
                },
            ) => {
                return source_matches(*project_generation, *revision)
                    && gain_matches(*track, *expected_epoch, spans);
            }
            (None, Request::Edit(command)) => command,
            (
                Some(switches),
                Request::CommitAutomationPass {
                    project_generation,
                    revision,
                    pass,
                },
            ) => {
                let Some((command, prefix)) = pass.automation_commands.split_last() else {
                    return false;
                };
                if !source_matches(*project_generation, *revision)
                    || pass.mode_downgrade.is_some()
                    || prefix.len() != switches.automation_commands.len()
                    || !prefix
                        .iter()
                        .zip(&switches.automation_commands)
                        .all(|(a, b)| same_switch(a, b))
                {
                    return false;
                }
                command
            }
            _ => return false,
        };
        match command.as_automation() {
            Some(AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch,
                spans,
            }) => self.switches.is_some() && gain_matches(*track, *expected_epoch, spans),
            Some(AutomationCommand::SetTrackMixerAutomation {
                track,
                target,
                points,
            }) => {
                track.value() == self.target.track_id
                    && matches!(proposal, Proposal::Mixer {target: lane, points: values} if lane == target && values == points)
            }
            _ => false,
        }
    }
    pub(super) fn complete(&self) -> bool {
        self.end.is_some()
    }
    pub(super) fn awaiting_commit(&self) -> bool {
        self.pending.is_some() || self.accepted_state.is_some()
    }
    pub(super) fn project_generation(&self) -> u64 {
        self.target.project_generation
    }
    pub(super) fn gain_preview_end(
        &self,
        generation: u64,
        revision: u64,
        track: TrackId,
    ) -> Option<GainTakeEnd> {
        (self.target.control == hex_engine::MixerRecordingControl::Gain
            && self.target.track_id == track.value()
            && self.target.project_generation == generation
            && (self.target.canonical_revision == revision || self.deferred_for_normal_record)
            && (self.awaiting_commit() || self.deferred_for_normal_record))
            .then_some(self.end)
            .flatten()
    }
    pub(super) fn is_deferred_for_normal_record(&self) -> bool {
        self.deferred_for_normal_record
    }
    pub(super) fn resume_after_normal_record(
        &mut self,
        generation: u64,
        revision: u64,
        track_gain_epoch: Option<u64>,
    ) {
        self.deferred_for_normal_record = false;
        if self.target.project_generation == generation
            && revision >= self.target.canonical_revision
        {
            self.target.canonical_revision = revision;
        }
        if self.target.control == hex_engine::MixerRecordingControl::Gain
            && let Some(epoch) = track_gain_epoch.and_then(|value| value.checked_add(1))
        {
            self.target.recording_epoch = epoch;
        }
    }
}
impl Recorder {
    pub(in crate::editor) fn has_retained_take(&self) -> bool {
        self.sealed.is_some() || self.retired.is_some()
    }
    /// Lifecycle loss can retire capture/bindings, never a sealed delivered take.
    pub(in crate::editor) fn audio_lost(&mut self) {
        self.pending_gain = None;
        self.binding = None;
        if self.retired.is_some() {
            self.mode = Mode::Retained;
        } else if self.sealed.is_some() {
            self.target = None;
        } else if let Some(target) = self.target.take() {
            if self.cancelled {
                self.discard();
                return;
            }
            // Delivered events without an actual Finished have no truthful end
            // clock. Keep the draft, but never offer a canonical commit for it.
            self.mode = Mode::Retained;
            self.sealed = Some(SealedTake {
                target,
                switches: self.switches.take(),
                end: None,
                proposal: None,
                pending: None,
                accepted_state: None,
                outcome_unknown: false,
                deferred_for_normal_record: false,
            });
        } else {
            self.discard();
        }
    }
}
impl EditorView {
    pub(super) fn seal_gain_take(&mut self, target: Target, end: GainTakeEnd) {
        if self.recording.gain.events.is_empty() {
            // A touch wholly superseded before rendering has no delivered work.
            let switches = self.recording.gain.switches.take();
            self.recording.gain.discard();
            if let Some(pass) = switches {
                self.enqueue(Request::CommitAutomationPass {
                    project_generation: target.project_generation,
                    revision: target.canonical_revision,
                    pass,
                });
            } else {
                self.status = "empty gain touch · project unchanged".into();
            }
            return;
        }
        self.recording.gain.target = None;
        self.recording.gain.pending_gain = None;
        self.recording.gain.binding = None;
        self.recording.gain.gesture_target = None;
        let defer = self.midi_editor.recorder.capture_active_on_audio()
            || self.recording.audio.capture_active_on_audio();
        let sealed = SealedTake {
            target,
            switches: self.recording.gain.switches.take(),
            end: Some(end),
            proposal: None,
            pending: None,
            accepted_state: None,
            outcome_unknown: false,
            deferred_for_normal_record: defer,
        };
        if defer
            && let Some(track) = self.recording.gain.track
            && self.recording.gain.deferred_takes.len() < MAX_DEFERRED_MIXER_TAKES
        {
            let events = std::mem::take(&mut self.recording.gain.events);
            self.recording.gain.deferred_takes.push_back(DeferredTake {
                track,
                take: sealed,
                events,
            });
            self.recording.gain.track = None;
            self.recording.gain.mode = Mode::Idle;
            self.status = "mixer automation captured · commits when recording ends".into();
            return;
        }
        let wait_for_loop = !defer
            && (self.pending_recording_loop_toggle()
                || self.recording.gain.revision > target.canonical_revision);
        self.recording.gain.mode = if wait_for_loop {
            Mode::AwaitingLoop
        } else {
            Mode::Retained
        };
        self.recording.gain.sealed = Some(sealed);
        if wait_for_loop {
            self.finish_gain_loop_switch();
        } else if defer {
            self.status = "mixer automation captured · commits when recording ends".into();
        } else {
            self.retry_gain_take();
        }
    }
    // The release may arrive before the worker's loop edit, or before the
    // output installs it. Preserve all delivered events across both windows.
    pub(super) fn finish_gain_loop_switch(&mut self) -> bool {
        if self.pending_recording_loop_toggle() {
            return false;
        }
        let status = self.audio_status().filter(|status| {
            !status.output_closing()
                && !status.render_fault.load(Acquire)
                && !status.device_fault.load(Acquire)
        });
        if status.is_some_and(|status| status.publication_in_flight()) {
            return false;
        }
        let source = status.and_then(|status| status.recording_source());
        let Some(take) = self.recording.gain.sealed.as_mut() else {
            return false;
        };
        let revision = self.recording.gain.revision;
        if revision != take.target.canonical_revision
            && self.project_generation == take.target.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == revision)
        {
            let Some(source) = source.filter(|source| {
                Some(source.output_identity) == self.recording.gain.output_identity
                    && source.context.project_generation == take.target.project_generation
                    && source.context.editor_revision == revision
                    && source.audio_revision > take.target.audio_revision
            }) else {
                self.recording.gain.mode = Mode::Retained;
                self.error = Some("gain take retained · loop switch could not be confirmed on the recording output".into());
                return true;
            };
            take.target.canonical_revision = revision;
            take.target.audio_revision = source.audio_revision;
        }
        self.recording.gain.mode = Mode::Retained;
        self.retry_gain_take();
        true
    }

    pub(super) fn gain_take_retry_available(&self) -> bool {
        if self.recording.gain.mode == Mode::AwaitingLoop {
            return false;
        }
        self.recording.gain.sealed.as_ref().is_some_and(|take| {
            take.complete()
                && !take.awaiting_commit()
                && !take.outcome_unknown
                && self.project_generation == take.target.project_generation
                && self.state.as_ref().is_some_and(|state| {
                    state.revision == take.target.canonical_revision
                        && state
                            .project
                            .tracks()
                            .iter()
                            .find(|track| track.id().value() == take.target.track_id)
                            .is_some_and(|track| match take.target.control {
                                hex_engine::MixerRecordingControl::Gain => {
                                    Some(track.gain_lane().recording_epoch())
                                        == take.target.recording_epoch.checked_sub(1)
                                }
                                hex_engine::MixerRecordingControl::Balance
                                | hex_engine::MixerRecordingControl::Mute
                                | hex_engine::MixerRecordingControl::Send(_) => true,
                            })
                })
        })
    }
    pub(super) fn retry_gain_take(&mut self) {
        if self.recording.gain.mode == Mode::AwaitingLoop {
            return;
        }
        let Some(take) = self.recording.gain.sealed.as_ref() else {
            return;
        };
        let Some(end) = take.end else {
            self.error = Some(
                "incomplete gain take retained · no delivered end clock · discard explicitly"
                    .into(),
            );
            return;
        };
        if take.outcome_unknown {
            self.error =
                Some("gain commit outcome unknown · take retained · discard explicitly".into());
            return;
        }
        if take.awaiting_commit() {
            self.error = Some("gain take is applying · wait for its acknowledgment".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if self.project_generation != take.target.project_generation
            || state.revision != take.target.canonical_revision
        {
            self.error =
                Some("gain take retained · recorded project changed · discard explicitly".into());
            return;
        }
        let Some(track) = self
            .recording
            .gain
            .track
            .filter(|track| track.value() == take.target.track_id)
        else {
            return;
        };
        let batch = |mut pass: AutomationPassCommit, command| {
            pass.automation_commands.push(command);
            Request::CommitAutomationPass {
                project_generation: take.target.project_generation,
                revision: take.target.canonical_revision,
                pass,
            }
        };
        let (proposal, request) = match take.target.control {
            hex_engine::MixerRecordingControl::Gain => {
                let Some(expected_epoch) = take.target.recording_epoch.checked_sub(1) else {
                    self.error = Some("gain take retained · invalid recording epoch".into());
                    return;
                };
                let context = hex_project::GainTouchContext {
                    recording_epoch: take.target.recording_epoch,
                    project_generation: take.target.project_generation,
                    canonical_revision: take.target.canonical_revision,
                    audio_revision: take.target.audio_revision,
                    transport_epoch: take.target.transport_epoch,
                    gesture_epoch: take.target.transport_epoch,
                    gesture_serial: take.target.gesture_serial,
                    sample_rate: take.target.sample_rate,
                    loop_pass: self
                        .recording
                        .gain
                        .events
                        .first()
                        .map_or(end.loop_pass, |event| event.loop_pass),
                };
                let spans = match hex_session::gain_recording::finish_take(
                    &state.project,
                    track,
                    expected_epoch,
                    context,
                    &self.recording.gain.events,
                    end,
                ) {
                    Ok(spans) if !spans.is_empty() => spans,
                    Ok(_) => {
                        self.error = Some("empty gain take retained · discard explicitly".into());
                        return;
                    }
                    Err(reason) => {
                        self.error = Some(format!("gain take retained · {reason}").into());
                        return;
                    }
                };
                // Build the exact expected lane from the immutable source. Equality is
                // only an installation check AFTER our typed request's exact terminal.
                let lane =
                    match state
                        .project
                        .gain_lane_after_take(track, expected_epoch, spans.clone())
                    {
                        Ok(lane) => lane,
                        Err(reason) => {
                            self.error = Some(format!("gain take retained · {reason}").into());
                            return;
                        }
                    };
                let request = if let Some(pass) = take.switches.clone() {
                    batch(
                        pass,
                        AutomationCommand::SpliceGainTouchBatch {
                            track,
                            expected_epoch,
                            spans: spans.clone(),
                        }
                        .into(),
                    )
                } else {
                    Request::GainLane {
                        project_generation: take.target.project_generation,
                        revision: take.target.canonical_revision,
                        track,
                        edit: GainLaneEdit::SpliceTake {
                            expected_epoch,
                            spans: spans.clone(),
                        },
                    }
                };
                (Proposal::Gain { spans, lane }, request)
            }
            hex_engine::MixerRecordingControl::Balance
            | hex_engine::MixerRecordingControl::Mute
            | hex_engine::MixerRecordingControl::Send(_) => {
                let mixer_target = match take.target.control {
                    hex_engine::MixerRecordingControl::Balance => {
                        hex_project::MixerLaneTarget::Balance
                    }
                    hex_engine::MixerRecordingControl::Mute => hex_project::MixerLaneTarget::Mute,
                    hex_engine::MixerRecordingControl::Send(raw) => {
                        let Some(return_id) = state
                            .project
                            .return_tracks()
                            .iter()
                            .map(hex_project::ReturnTrack::id)
                            .find(|id| id.value() == raw)
                        else {
                            self.error = Some(
                                "mixer take retained · recorded return bus no longer exists".into(),
                            );
                            return;
                        };
                        hex_project::MixerLaneTarget::Send(return_id)
                    }
                    hex_engine::MixerRecordingControl::Gain => return,
                };
                let points = match hex_session::gain_recording::finish_mixer_take(
                    &state.project,
                    track,
                    mixer_target,
                    take.target.sample_rate,
                    &self.recording.gain.events,
                    end,
                ) {
                    Ok(points) => points,
                    Err(reason) => {
                        self.error = Some(format!("mixer take retained · {reason}").into());
                        return;
                    }
                };
                let command = AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: mixer_target,
                    points: points.clone(),
                }
                .into();
                let request = match take.switches.clone() {
                    Some(pass) => batch(pass, command),
                    None => Request::Edit(command),
                };
                (
                    Proposal::Mixer {
                        target: mixer_target,
                        points,
                    },
                    request,
                )
            }
        };
        let generation = take.target.project_generation;
        let Some(take) = self.recording.gain.sealed.as_mut() else {
            return;
        };
        take.proposal = Some(proposal);
        take.pending = Some(EditReceipt::new(generation));
        self.recording.gain.mode = Mode::Committing;
        if !self.enqueue(request) {
            if let Some(take) = self.recording.gain.sealed.as_mut() {
                take.pending = None;
            }
            self.recording.gain.mode = Mode::Retained;
            self.status = "gain take retained · retry or discard".into();
        }
    }
    pub(in crate::editor) fn pending_gain_take_matches(&self, request: &Request) -> bool {
        self.recording
            .gain
            .sealed
            .as_ref()
            .is_some_and(|take| take.matches(request))
    }
    pub(in crate::editor) fn gain_take_submitted(&mut self) {
        if let Some(receipt) = self
            .recording
            .gain
            .sealed
            .as_mut()
            .and_then(|take| take.pending.as_mut())
        {
            receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(in crate::editor) fn gain_take_not_submitted(&mut self, request: &Request) {
        if self.pending_gain_take_matches(request) {
            if let Some(take) = self.recording.gain.sealed.as_mut() {
                take.pending = None;
            }
            self.recording.gain.mode = Mode::Retained;
            self.status = "gain take retained · retry or discard".into();
        }
    }
    pub(in crate::editor) fn gain_take_service_disconnected(&mut self) {
        if let Some(take) = self.recording.gain.sealed.as_mut() {
            if let Some(receipt) = take.pending.take() {
                take.outcome_unknown = !receipt.is_queued();
            }
            take.accepted_state = None;
            self.recording.gain.mode = Mode::Retained;
            self.status = "project worker stopped · gain take retained".into();
        }
    }
    pub(in crate::editor) fn gain_take_request_complete(&mut self, event: &Event) {
        let Some(take) = self.recording.gain.sealed.as_mut() else {
            return;
        };
        let Some(receipt) = take.pending.as_mut() else {
            return;
        };
        // Data custody survives a source change. Do not use display-preview
        // invalidation to forget an admitted edit or restamp its retry.
        if receipt.observe(
            take.target.project_generation,
            false,
            event.request_complete,
        ) != Disposition::Terminal
        {
            return;
        }
        take.pending = None;
        if event.error.is_none()
            && !event.project_replaced
            && self.project_generation == take.target.project_generation
            && Some(event.state.revision) == take.target.canonical_revision.checked_add(1)
            && event
                .state
                .project
                .tracks()
                .iter()
                .find(|track| track.id().value() == take.target.track_id)
                .zip(take.proposal.as_ref())
                .is_some_and(|(track, proposal)| match proposal {
                    Proposal::Gain { lane, .. } => track.gain_lane() == lane,
                    Proposal::Mixer { target, points } => match *target {
                        hex_project::MixerLaneTarget::Balance => {
                            track.balance_lane().points() == points.as_slice()
                        }
                        hex_project::MixerLaneTarget::Send(return_id) => {
                            track
                                .send_lane(return_id)
                                .map_or(&[][..], hex_project::MixerAutomationLane::points)
                                == points.as_slice()
                        }
                        hex_project::MixerLaneTarget::Mute => false,
                    },
                })
        {
            take.accepted_state = Some(Arc::clone(&event.state));
        } else {
            self.recording.gain.mode = Mode::Retained;
            self.status = "gain take retained · retry or discard".into();
        }
    }
    pub(in crate::editor) fn gain_take_state_installed(&mut self) {
        let committed = self.recording.gain.sealed.as_ref().is_some_and(|take| {
            self.project_generation == take.target.project_generation
                && take
                    .accepted_state
                    .as_ref()
                    .zip(self.state.as_ref())
                    .is_some_and(|(accepted, installed)| Arc::ptr_eq(accepted, installed))
        });
        if committed {
            self.recording.gain.discard();
            self.status = "gain take committed".into();
        }
    }
    pub(super) fn discard_gain_take(&mut self) {
        if self
            .recording
            .gain
            .sealed
            .as_ref()
            .is_some_and(SealedTake::awaiting_commit)
        {
            self.error =
                Some("gain take is applying · discarding cannot cancel an admitted edit".into());
            return;
        }
        if self.recording.gain.has_retained_take() {
            self.recording.gain.discard();
            self.status = "retained gain take discarded".into();
        }
    }
}
