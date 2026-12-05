//! Native touch recording UI; project edits are made only from delivered receipts.
use super::*;
use gpui::{Div, Entity, Subscription, div, prelude::*, px};
use hex_audio::gain_recording::{Receipt, Target};
use hex_session::gain_recording::{AppliedGain, GainTakeEnd};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::sync::atomic::Ordering::Acquire;
mod pending;
mod retirement;
use pending::SealedTake;

#[derive(Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Idle,
    Arming,
    Ready,
    Touching,
    Finishing,
    Retained,
    Committing,
}
struct Binding {
    entity: Entity<NumericControl>,
    _subscription: Subscription,
}
const MAX_DEFERRED_MIXER_TAKES: usize = 64;

struct DeferredTake {
    track: TrackId,
    take: SealedTake,
    events: Vec<AppliedGain>,
}

#[derive(Default)]
pub(super) struct Recorder {
    mode: Mode,
    track: Option<TrackId>,
    generation: u64,
    revision: u64,
    audio_revision: Option<u64>,
    serial: u64,
    target: Option<Target>,
    events: Vec<AppliedGain>,
    pending_gain: Option<f32>,
    cancelled: bool,
    binding: Option<Binding>,
    sealed: Option<SealedTake>,
    deferred_takes: std::collections::VecDeque<DeferredTake>,
    retired: Option<retirement::RetiredCapture>,
    gesture_target: Option<hex_session::device_gesture::GestureTarget>,
}
impl Recorder {
    pub(super) fn discard(&mut self) {
        self.mode = Mode::Idle;
        self.track = None;
        self.target = None;
        self.audio_revision = None;
        self.pending_gain = None;
        self.events.clear();
        self.sealed = None;
        self.retired = None;
        self.binding = None;
        self.gesture_target = None;
        self.cancelled = true;
    }
    pub(super) fn has_deferred_takes(&self) -> bool {
        !self.deferred_takes.is_empty()
    }
    pub(super) fn busy(&self) -> bool {
        matches!(self.mode, Mode::Arming | Mode::Touching | Mode::Finishing)
    }
    pub(super) fn owns_active_gesture(
        &self,
        target: hex_session::device_gesture::GestureTarget,
    ) -> bool {
        self.mode == Mode::Touching && self.gesture_target == Some(target)
    }
    pub(super) fn blocks_edits(&self) -> bool {
        self.busy() || self.mode == Mode::Ready || self.has_retained_take()
    }
    pub(super) fn numeric_editing(&self, cx: &gpui::App) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|binding| binding.entity.read(cx).is_editing())
    }
    pub(super) fn arm_failed(&mut self) {
        if self.mode == Mode::Arming {
            self.discard();
        }
    }
    pub(super) fn published(&mut self, track: Option<TrackId>, revision: u64) {
        if self.mode == Mode::Arming && track == self.track {
            self.audio_revision = Some(revision);
        }
    }
}
impl EditorView {
    fn toggle_gain_recording(&mut self, track: TrackId, cx: &mut Context<Self>) {
        if self.recording.gain.mode != Mode::Idle {
            self.cancel_gain_recording();
            cx.notify();
            return;
        }
        if self.tracks.gain_lane.draft.is_some()
            || self.tracks.gain_lane.numeric_draft_active()
            || self.device_panel.sampler_parameter.numeric_draft_active()
            || self.tracks.automation_view.devices.point_draft_active()
        {
            self.error = Some("finish local drafts before arming gain recording".into());
            return;
        }
        if self.edit_pending()
            || self.device_panel.gesture.snapshot().is_some()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
        {
            self.error = Some("finish pending edits before arming gain recording".into());
            return;
        }
        let Some(state) = self.state.clone() else {
            return;
        };
        if self.audio.is_none() {
            self.error = Some("gain recording requires native audio".into());
            return;
        }
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error = Some("gain recording is unavailable for verified streaming audio".into());
            return;
        }
        if !self.enqueue(Request::ArmGainRecording {
            project_generation: self.project_generation,
            revision: state.revision,
            track,
        }) {
            return;
        }
        self.recording.gain.mode = Mode::Arming;
        self.recording.gain.track = Some(track);
        self.recording.gain.generation = self.project_generation;
        self.recording.gain.revision = state.revision;
        self.recording.gain.audio_revision = None;
        self.recording.gain.cancelled = false;
        self.recording.gain.pending_gain = None;
        self.recording.gain.binding = None;
        self.status = "preparing gain recording · playback starts before touch".into();
        if let Some(audio) = self.audio.as_mut()
            && audio
                .control
                .command(hex_engine::PlaybackCommand::Play)
                .is_err()
        {
            self.error = Some("play is queued; retry after pending transport controls".into());
        }
        cx.notify();
    }
    fn begin_gain_touch(&mut self, gain: f32) {
        if self.recording.gain.mode != Mode::Ready {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(track) = self
            .recording
            .gain
            .track
            .and_then(|id| state.project.track(id))
        else {
            return;
        };
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        let Some(audio_revision) = self.recording.gain.audio_revision else {
            return;
        };
        let Some(status) = audio.control.status() else {
            self.error = Some("audio output is closed".into());
            return;
        };
        if !status.gain_recording_ready.load(Acquire) {
            self.error = Some("gain recording waits for aligned playback".into());
            return;
        }
        let transport_epoch = status.transport_epoch.load(Acquire);
        let Some(epoch) = track.gain_lane().recording_epoch().checked_add(1) else {
            self.error = Some("gain recording epoch exhausted".into());
            return;
        };
        let Some(serial) = self.recording.gain.serial.checked_add(1) else {
            self.error = Some("gain recording gesture identity exhausted".into());
            return;
        };
        self.recording.gain.events.clear();
        self.recording.gain.pending_gain = None;
        if self
            .recording
            .gain
            .events
            .try_reserve_exact(hex_audio::gain_recording::MAX_TAKE_EVENTS as usize)
            .is_err()
        {
            self.error = Some("could not reserve gain take events".into());
            return;
        }
        let target = Target {
            track_id: track.id().value(),
            control: hex_engine::MixerRecordingControl::Gain,
            project_generation: self.project_generation,
            canonical_revision: state.revision,
            audio_revision,
            recording_epoch: epoch,
            transport_epoch,
            gesture_serial: serial,
            sample_rate: state.project.sample_rate(),
        };
        match audio.control.gain_begin(target, gain) {
            Ok(()) => {
                self.recording.gain.serial = serial;
                self.recording.gain.target = Some(target);
                self.recording.gain.mode = Mode::Touching;
                self.recording.gain.cancelled = false;
                self.status = "recording gain touch · release to return to read".into();
            }
            Err(reason) => self.error = Some(reason.into()),
        }
    }

    pub(super) fn begin_unarmed_mixer_automation_touch(
        &mut self,
        gesture: hex_session::device_gesture::GestureTarget,
        value: hex_lattice_contract::ParameterValue,
    ) -> Result<Option<hex_session::device_gesture::GestureKey>, &'static str> {
        use hex_engine::MixerRecordingControl;
        use hex_session::device_gesture::{GestureKey, GestureTarget};
        let (track_id, control) = match gesture {
            GestureTarget::TrackGain { track } => (track, MixerRecordingControl::Gain),
            GestureTarget::TrackBalance { track } => (track, MixerRecordingControl::Balance),
            GestureTarget::ReturnSend {
                track,
                return_track,
            } => (track, MixerRecordingControl::Send(return_track.value())),
            _ => return Ok(None),
        };
        if !self.automation_record_enabled() || !self.is_track_armed(track_id) {
            return Ok(None);
        }
        if self.persistence.automation_close_preflight.frozen() {
            return Err("close is pending · automation recording is unavailable");
        }
        if self.recording.gain.mode != Mode::Idle
            || self.recording.gain.has_retained_take()
            || self.recording.native_automation.busy()
        {
            return Err("finish the current automation touch first");
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            return Ok(None);
        }
        let hex_lattice_contract::ParameterValue::Float(initial) = value else {
            return Err("mixer automation requires a numeric value");
        };
        let Some(state) = self.state.as_ref() else {
            return Ok(None);
        };
        let Some(track) = state.project.track(track_id) else {
            return Ok(None);
        };
        let Some(audio) = self.audio.as_mut() else {
            return Ok(None);
        };
        let Some(status) = audio.control.status() else {
            return Ok(None);
        };
        if !status.playing.load(Acquire)
            || status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || status.gain_recording_fault.load(Acquire)
        {
            return Ok(None);
        }
        let Some(source) = status.recording_source().filter(|source| {
            source.context.project_generation == self.project_generation
                && source.context.editor_revision == state.revision
        }) else {
            return Ok(None);
        };
        let transport_epoch = status.transport_epoch.load(Acquire);
        if transport_epoch == 0 {
            return Ok(None);
        }
        let recording_epoch = match control {
            MixerRecordingControl::Gain => track
                .gain_lane()
                .recording_epoch()
                .checked_add(1)
                .ok_or("gain recording epoch exhausted")?,
            MixerRecordingControl::Balance | MixerRecordingControl::Send(_) => 1,
        };
        let serial = self
            .recording
            .gain
            .serial
            .checked_add(1)
            .ok_or("gain recording gesture identity exhausted")?;
        self.recording.gain.events.clear();
        self.recording.gain.pending_gain = None;
        if self
            .recording
            .gain
            .events
            .try_reserve_exact(hex_audio::gain_recording::MAX_TAKE_EVENTS as usize)
            .is_err()
        {
            return Err("could not reserve mixer automation take events");
        }
        let target = Target {
            track_id: track.id().value(),
            control,
            project_generation: self.project_generation,
            canonical_revision: state.revision,
            audio_revision: source.audio_revision,
            recording_epoch,
            transport_epoch,
            gesture_serial: serial,
            sample_rate: state.project.sample_rate(),
        };
        audio.control.gain_begin(target, initial)?;
        self.recording.gain.serial = serial;
        self.recording.gain.track = Some(track_id);
        self.recording.gain.generation = self.project_generation;
        self.recording.gain.revision = state.revision;
        self.recording.gain.audio_revision = Some(source.audio_revision);
        self.recording.gain.target = Some(target);
        self.recording.gain.gesture_target = Some(gesture);
        self.recording.gain.mode = Mode::Touching;
        self.recording.gain.cancelled = false;
        self.status = "recording mixer automation · release to commit".into();
        Ok(Some(GestureKey {
            generation: self.project_generation,
            token: serial,
        }))
    }

    pub(super) fn owns_unarmed_mixer_automation(
        &self,
        gesture: hex_session::device_gesture::GestureTarget,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.recording.gain.mode == Mode::Touching
            && self.recording.gain.gesture_target == Some(gesture)
            && self.recording.gain.target.is_some_and(|target| {
                target.project_generation == key.generation && target.gesture_serial == key.token
            })
    }

    pub(super) fn can_record_unarmed_mixer_control(
        &self,
        track: TrackId,
        target: hex_session::device_gesture::GestureTarget,
    ) -> bool {
        if self.recording.gain.owns_active_gesture(target) {
            return true;
        }
        self.automation_record_enabled()
            && self.is_track_armed(track)
            && self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && !self.recording.gain.blocks_edits()
            && !self.recording.native_automation.busy()
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire))
    }

    pub(super) fn update_unarmed_mixer_automation_touch(
        &mut self,
        phase: NumericEventPhase,
        value: hex_lattice_contract::ParameterValue,
    ) -> Result<(), &'static str> {
        match phase {
            NumericEventPhase::Cancel => {
                self.cancel_gain_recording();
                Ok(())
            }
            NumericEventPhase::Change | NumericEventPhase::Commit => {
                let hex_lattice_contract::ParameterValue::Float(val) = value else {
                    return Err("mixer automation requires a numeric value");
                };
                self.change_gain_touch(val);
                if phase == NumericEventPhase::Commit {
                    self.end_gain_touch();
                }
                Ok(())
            }
            NumericEventPhase::Begin => Ok(()),
        }
    }
    fn change_gain_touch(&mut self, gain: f32) {
        if self.recording.gain.mode == Mode::Touching {
            self.recording.gain.pending_gain = Some(gain);
            self.flush_gain_touch();
        }
    }
    fn flush_gain_touch(&mut self) {
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        if let Some(gain) = self.recording.gain.pending_gain {
            match audio.control.gain_change(gain) {
                Ok(()) => self.recording.gain.pending_gain = None,
                Err(reason) => {
                    self.error = Some(reason.into());
                    if reason == "gain take is full; release to save it" {
                        self.recording.gain.pending_gain = None;
                        self.recording.gain.mode = Mode::Finishing;
                    } else {
                        return;
                    }
                }
            }
        }
        if self.recording.gain.mode == Mode::Finishing
            && !self.recording.gain.cancelled
            && let Err(reason) = audio.control.gain_release()
        {
            self.error = Some(reason.into());
        }
    }
    fn end_gain_touch(&mut self) {
        if self.recording.gain.mode == Mode::Touching {
            self.recording.gain.mode = Mode::Finishing;
            self.flush_gain_touch();
            self.status = "gain touch release pending · original lane retained until commit".into();
        }
    }
    pub(super) fn cancel_gain_recording(&mut self) {
        if self.recording.gain.has_retained_take() {
            self.error = Some(
                "gain take retained · wait for acknowledgment or retry/discard explicitly".into(),
            );
            return;
        }
        self.recording.gain.pending_gain = None;
        self.recording.gain.cancelled = true;
        if self.recording.gain.target.is_some() {
            if let Some(audio) = self.audio.as_mut()
                && let Err(reason) = audio.control.gain_cancel()
            {
                self.error = Some(reason.into());
            }
            self.recording.gain.mode = Mode::Finishing;
        } else {
            self.recording.gain.mode = Mode::Idle;
            self.recording.gain.binding = None;
        }
        self.status = "gain take cancelled · original lane retained".into();
    }
    pub(super) fn tick_gain_recording(&mut self) -> bool {
        let retired_changed = self.poll_retired_gain_receipts();
        self.recording
            .gain
            .deferred_takes
            .retain(|entry| entry.take.project_generation() == self.project_generation);
        if self.recording.gain.mode == Mode::Idle {
            if !self.recording.gain.has_retained_take()
                && !self.recording.gain.deferred_takes.is_empty()
                && !self.midi_editor.recorder.blocks_edits()
                && !self.recording.audio.blocks_edits()
                && !self.recording.native_automation.has_deferred_or_busy()
                && self.worker_requests_pending == 0
                && self.pending_requests.is_empty()
                && self.audio_pub.stopped_playback_restore.is_none()
                && self.audio_pub.recovery.generation().is_none()
                && !self.persistence.opening_project
                && !self.persistence.close_prompt_open
                && self.device_panel.gesture.snapshot().is_none()
                && let Some(state) = self.state.as_ref()
                && let Some(mut next) = self.recording.gain.deferred_takes.pop_front()
            {
                let track_gain_epoch = state
                    .project
                    .track(next.track)
                    .map(|track| track.gain_lane().recording_epoch());
                next.take.resume_after_normal_record(
                    self.project_generation,
                    state.revision,
                    track_gain_epoch,
                );
                self.recording.gain.track = Some(next.track);
                self.recording.gain.events = next.events;
                self.recording.gain.sealed = Some(next.take);
                self.recording.gain.mode = Mode::Retained;
                self.retry_gain_take();
                return true;
            }
            return retired_changed;
        }
        if self.recording.gain.has_retained_take() {
            let ready_deferred = self
                .recording
                .gain
                .sealed
                .as_ref()
                .is_some_and(|take| take.is_deferred_for_normal_record())
                && !self.midi_editor.recorder.blocks_edits()
                && !self.recording.audio.blocks_edits()
                && !self.recording.native_automation.has_deferred_or_busy();
            if ready_deferred {
                if let Some(state) = self.state.as_ref()
                    && let Some(take) = self.recording.gain.sealed.as_mut()
                {
                    let track_gain_epoch = self
                        .recording
                        .gain
                        .track
                        .and_then(|id| state.project.track(id))
                        .map(|track| track.gain_lane().recording_epoch());
                    take.resume_after_normal_record(
                        self.project_generation,
                        state.revision,
                        track_gain_epoch,
                    );
                }
                self.retry_gain_take();
                return true;
            }
            return retired_changed;
        }
        let Some(state) = self.state.as_ref() else {
            return retired_changed;
        };
        let source_changed = self.project_generation != self.recording.gain.generation
            || state.revision != self.recording.gain.revision;
        let Some(audio) = self.audio.as_mut() else {
            self.recording.gain.audio_lost();
            self.error = Some(
                "audio unavailable · incomplete gain take retained for explicit discard".into(),
            );
            return true;
        };
        if source_changed {
            // Invalidate unfinished capture without treating an already queued
            // Finished receipt as an explicit user discard.
            let _ = audio.control.gain_cancel();
            self.recording.gain.pending_gain = None;
            if self.recording.gain.target.is_some() {
                self.recording.gain.mode = Mode::Finishing;
            } else {
                self.recording.gain.audio_lost();
                return true;
            }
        }
        let mut receipts = Vec::new();
        for _ in 0..66 {
            let Some(receipt) = audio.control.gain_receipt() else {
                break;
            };
            receipts.push(receipt);
        }
        let mut changed = retired_changed || !receipts.is_empty();
        let status_values = audio.control.status().map(|status| {
            (
                status.applied_revision.load(Acquire),
                status.gain_recording_ready.load(Acquire),
                status.device_fault.load(Acquire),
                status.render_fault.load(Acquire),
                status.gain_recording_fault.load(Acquire),
            )
        });
        if self.recording.gain.mode == Mode::Arming
            && status_values.is_some_and(
                |(revision, ready, device_fault, render_fault, recording_fault)| {
                    self.recording.gain.audio_revision == Some(revision)
                        && ready
                        && !device_fault
                        && !render_fault
                        && !recording_fault
                },
            )
        {
            self.recording.gain.mode = Mode::Ready;
            self.status = "gain recording ready · drag touch gain; release returns to read".into();
            changed = true;
        }
        let output_failed = status_values
            .is_none_or(|(_, _, device_fault, render_fault, _)| device_fault || render_fault);
        let audio_failed = output_failed
            || status_values.is_some_and(|(_, _, _, _, recording_fault)| recording_fault);
        if audio_failed {
            let _ = audio.control.gain_cancel();
            // The output's fault fence already stops playback. A priority Stop
            // here would falsely turn automatic recovery into the user's rewind.
            if !output_failed {
                audio.control.stop();
            }
            // Process already-delivered Finished below before retiring capture.
            // Device loss cannot erase a completed take awaiting control polling.
        }
        if self.recording.gain.mode == Mode::Arming
            && let Some((revision, reason)) = audio
                .control
                .status()
                .and_then(|status| status.rejected_revision())
            && self.recording.gain.audio_revision == Some(revision)
        {
            self.recording.gain.mode = Mode::Idle;
            self.recording.gain.pending_gain = None;
            self.recording.gain.binding = None;
            self.error = Some(format!("gain recording arm refused · {}", reason.message()).into());
            return true;
        }
        for receipt in receipts {
            self.gain_receipt(receipt);
        }
        self.flush_gain_touch();
        if audio_failed {
            // Keep the target until the output's quiescent retirement transfer.
            // A late sink Finished may still be delivered after this status read.
            self.recording.gain.pending_gain = None;
            self.recording.gain.binding = None;
            if self.recording.gain.target.is_none() && !self.recording.gain.has_retained_take() {
                self.recording.gain.audio_lost();
                self.error =
                    Some("audio failed · gain recording stopped · restart audio to retry".into());
            } else {
                self.error = Some(
                    "audio failed · gain take retained · recover audio to finish receipt handoff"
                        .into(),
                );
            }
            return true;
        }
        changed
    }
    fn gain_receipt(&mut self, receipt: Receipt) {
        if Some(receipt.target()) != self.recording.gain.target {
            return;
        }
        match receipt {
            Receipt::Applied {
                sequence,
                performance_frame,
                content_frame,
                loop_pass,
                gain,
                ..
            } => {
                if self.recording.gain.events.len()
                    < hex_audio::gain_recording::MAX_TAKE_EVENTS as usize
                {
                    self.recording.gain.events.push(AppliedGain {
                        sequence,
                        performance_frame,
                        content_frame,
                        loop_pass,
                        gain,
                    });
                } else {
                    self.error =
                        Some("gain take exceeded its event limit · original lane retained".into());
                    self.cancel_gain_recording();
                }
            }
            Receipt::Superseded { .. } => {}
            Receipt::Finished {
                target,
                performance_frame,
                content_frame,
                loop_pass,
            } => {
                if self.recording.gain.cancelled {
                    self.recording.gain.discard();
                } else {
                    self.seal_gain_take(
                        target,
                        GainTakeEnd {
                            performance_frame,
                            content_frame,
                            loop_pass,
                        },
                    );
                }
            }
            Receipt::Aborted { reason, .. } => {
                let expected_cancel = self.recording.gain.cancelled
                    && reason == hex_audio::gain_recording::AbortReason::Cancelled;
                if self.recording.gain.cancelled {
                    self.recording.gain.discard();
                } else {
                    self.recording.gain.audio_lost();
                }
                if !expected_cancel {
                    self.error = Some(
                        format!(
                            "gain take aborted · {} · original lane retained",
                            super::user_errors::gain_abort(reason)
                        )
                        .into(),
                    );
                }
            }
        }
    }
}

/// Recovery stays visible even when the recorded track/source was replaced.
pub(super) fn retained_controls(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> gpui::AnyElement {
    if !view.recording.gain.has_retained_take() {
        return div().into_any_element();
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let retry_available = view.gain_take_retry_available();
    let waiting = view
        .recording
        .gain
        .sealed
        .as_ref()
        .is_some_and(SealedTake::awaiting_commit);
    div()
        .id("retained-gain-take")
        .flex()
        .items_center()
        .child(theme::text(if waiting {
            "saving gain take"
        } else if view.recording.gain.retired.is_some() {
            "recovering gain take"
        } else if view
            .recording
            .gain
            .sealed
            .as_ref()
            .is_some_and(|take| !take.complete())
        {
            "incomplete gain take"
        } else {
            "gain take retained"
        }))
        .child(
            super::waveform::button(
                active_theme,
                "↻",
                if retry_available {
                    "retry retained gain take against its original source"
                } else {
                    "retry unavailable · keep or explicitly discard the retained gain take"
                },
                ("gain-take-retry", 0),
            )
            .opacity(if retry_available { 1.0 } else { 0.4 })
            .on_click(cx.listener(|view, _, _, cx| {
                view.retry_gain_take();
                cx.notify();
            })),
        )
        .child(
            super::waveform::button(
                active_theme,
                "×",
                "explicitly discard retained gain take · unavailable while applying",
                ("gain-take-discard", 0),
            )
            .opacity(if waiting { 0.4 } else { 1.0 })
            .on_click(cx.listener(|view, _, _, cx| {
                view.discard_gain_take();
                cx.notify();
            })),
        )
        .into_any_element()
}

pub(super) fn controls(view: &mut EditorView, track: TrackId, cx: &mut Context<EditorView>) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let armed = view.recording.gain.mode != Mode::Idle;
    let mut controls = div().flex().items_center().gap_1().child(
        super::waveform::button(
            active_theme,
            if armed { "■" } else { "●" },
            if view.recording.gain.has_retained_take() {
                "gain take retained · use the transport retry/discard controls"
            } else {
                "arm gain touch recording · stop cancels the uncommitted take"
            },
            ("gain-record-arm", track.value()),
        )
        .on_click(cx.listener(move |view, _, _, cx| view.toggle_gain_recording(track, cx))),
    );
    if !armed || view.recording.gain.track != Some(track) || view.recording.gain.has_retained_take()
    {
        return controls;
    }
    if view.recording.gain.binding.is_none() {
        let gain = view
            .state
            .as_ref()
            .and_then(|state| {
                state
                    .gain_preview
                    .as_ref()
                    .ok()
                    .and_then(|preview| preview.value_at(track, view.cursor_position()))
                    .or_else(|| state.project.track(track).map(|owner| owner.gain()))
            })
            .unwrap_or(1.0);
        let config = NumericSpec::new(
            0.0,
            200.0,
            f64::from(gain) * 100.0,
            NumericScale::Linear,
            2,
            Some("%"),
        )
        .and_then(|spec| {
            NumericControlConfig::new(
                "gain-record-value",
                theme::text("touch gain"),
                NumericControlKind::HorizontalSlider,
                spec,
                f64::from(gain) * 100.0,
                crate::theme::control_style(active_theme),
            )
        });
        let config = match config {
            Ok(value) => value.with_presentation(NumericControlPresentation::InlineValue),
            Err(reason) => {
                view.error = Some(reason.to_string().into());
                return controls;
            }
        };
        let entity = cx.new(|cx| NumericControl::from_config(cx, config));
        let subscription = cx.subscribe(&entity, |view, _, event: &NumericControlEvent, cx| {
            let gain = (event.value / 100.0) as f32;
            match event.phase {
                NumericEventPhase::Begin => view.begin_gain_touch(gain),
                NumericEventPhase::Change => view.change_gain_touch(gain),
                NumericEventPhase::Commit => {
                    view.change_gain_touch(gain);
                    view.end_gain_touch();
                }
                NumericEventPhase::Cancel => {
                    // Disabling a full take cancels the local widget gesture,
                    // but its reserved release is already saving delivered data.
                    if matches!(view.recording.gain.mode, Mode::Ready | Mode::Touching) {
                        view.cancel_gain_recording();
                    }
                }
            }
            cx.notify();
        });
        view.recording.gain.binding = Some(Binding {
            entity,
            _subscription: subscription,
        });
    }
    if let Some(binding) = view.recording.gain.binding.as_ref() {
        if view.recording.gain.mode == Mode::Ready {
            let read_gain = view
                .state
                .as_ref()
                .and_then(|state| state.gain_preview.as_ref().ok())
                .and_then(|preview| preview.value_at(track, view.cursor_position()));
            if let Some(gain) = read_gain {
                binding.entity.update(cx, |numeric, cx| {
                    if let Err(reason) = numeric.set_external_value(f64::from(gain) * 100.0, cx) {
                        view.error = Some(reason.to_string().into());
                    }
                });
            }
        }
        let enabled = matches!(view.recording.gain.mode, Mode::Ready | Mode::Touching);
        binding
            .entity
            .update(cx, |numeric, cx| numeric.set_enabled(enabled, cx));
        controls = controls.child(div().w(px(84.0)).h(px(20.0)).child(binding.entity.clone()));
    }
    controls
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use hex_project::{Command, Created, Editor, Project};
    use std::sync::Arc;

    #[gpui::test]
    fn header_volume_begin_obeys_recording_fence_even_before_next_render(cx: &mut TestAppContext) {
        let mut model = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "record guard".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let browser = crate::test_temp::TestTempDir::new("hex-header-volume-record");
        std::fs::create_dir(browser.join("samples")).unwrap();
        let handle = *cx.add_window(|_, _| gpui::Empty);
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new_for_test_with_browser_directory(
                        window,
                        cx,
                        service,
                        browser.path(),
                    )
                });
                editor.update(cx, |view, cx| {
                    assert_eq!(view.browser.directory, browser.join("samples"));
                    assert_eq!(view.browser.places, vec![browser.join("samples")]);
                    view.state = Some(Arc::new(hex_session::service::ViewState {
                        canonical_audio_source: None,
                        comparison_audio: None,
                        project: Arc::new(model.project().clone()),
                        waveforms: Default::default(),
                        source_overviews: Default::default(),
                        audio_clip_waveforms: Default::default(),
                        midi_preview: Arc::default(),
                        gain_preview: Ok(Arc::default()),
                        timeline_frames: 384_000,
                        can_undo: false,
                        can_redo: false,
                        revision: 1,
                        unsaved: false,
                        document_path: None,
                    }));
                    cx.notify();
                });
                editor
            })
            .unwrap();
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let rail = visual
            .debug_bounds(Box::leak(
                format!("track-volume-{}-slider", track.value()).into_boxed_str(),
            ))
            .unwrap();
        // The widget was enabled at the last render. Arming can happen before
        // its next render; admission must still reject the direct gesture.
        editor.update(cx, |view, _| {
            view.recording.gain.mode = Mode::Ready;
        });
        visual.simulate_mouse_down(
            rail.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        visual.simulate_mouse_move(
            gpui::point(rail.right(), rail.center().y),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        visual.simulate_mouse_up(
            rail.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        editor.read_with(cx, |view, _| {
            assert!(view.device_panel.gesture.snapshot().is_none());
            assert_eq!(view.worker_requests_pending, 0);
            assert!(view.pending_requests.is_empty());
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .gain(),
                1.0
            );
        });
    }

    #[gpui::test]
    fn unavailable_output_retains_captured_take_until_explicit_discard(cx: &mut TestAppContext) {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "touch".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let project = editor.project().clone();
        let (_, entity) =
            super::super::clip_drag_ui_test::editor_window(cx, project.clone(), Arc::default());
        entity.update(cx, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            view.recording.gain.mode = Mode::Touching;
            view.recording.gain.track = Some(track);
            view.recording.gain.generation = view.project_generation;
            view.recording.gain.revision = revision;
            view.recording.gain.serial = 7;
            view.recording.gain.target = Some(Target {
                track_id: track.value(),
                control: hex_engine::MixerRecordingControl::Gain,
                project_generation: view.project_generation,
                canonical_revision: revision,
                audio_revision: 1,
                recording_epoch: 1,
                transport_epoch: 1,
                gesture_serial: 7,
                sample_rate: 48_000,
            });
            view.recording.gain.pending_gain = Some(1.5);
            view.recording.gain.events.push(AppliedGain {
                sequence: 1,
                performance_frame: 1,
                content_frame: 1,
                loop_pass: 0,
                gain: 0.5,
            });
            assert!(view.recording.gain.blocks_edits());
            assert!(view.tick_gain_recording());
            assert!(view.recording.gain.blocks_edits());
            assert!(view.recording.gain.pending_gain.is_none());
            assert_eq!(view.recording.gain.events.len(), 1);
            assert!(!view.recording.gain.sealed.as_ref().unwrap().complete());
            assert!(!view.gain_take_retry_available());
            assert_eq!(
                view.recording.gain.serial, 7,
                "discard never reuses gesture identity"
            );
            assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &project);
            assert!(view.pending_requests.is_empty());
            assert!(
                view.error
                    .as_deref()
                    .unwrap()
                    .contains("incomplete gain take retained")
            );
            view.discard_gain_take();
            assert!(!view.recording.gain.blocks_edits());
            assert!(view.recording.gain.events.is_empty());
            assert_eq!(view.recording.gain.serial, 7);
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "gain_recording/tests.rs"]
mod custody_tests;
