//! The single native receipt reader also publishes disposable last-touch facts.
//! Automatic recording has a separate bounded control queue. It timestamps
//! SDK-confirmed movements at the transport observation when drained. Explicit
//! recording retains its exact Main receipts and independent draft writer.
use super::*;
use hex_audio::plugin_worker::{
    ParameterEdit, ParameterEditKind, RecoveryEdits, StoppedEditProgress,
};
use hex_audio::prepared::{AppliedAudioSource, NativeControlError, PublicationControl};
use hex_session::device_gesture::PluginParameterValue;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) struct LatencyNotice {
    pub(super) source: AppliedAudioSource,
    at: Instant,
    repeats: u32,
}

impl LatencyNotice {
    const BASE_RETRY: Duration = Duration::from_millis(150);
    const MAX_RETRY: Duration = Duration::from_secs(5);

    pub(super) fn next_for(
        previous: Option<Self>,
        active: AppliedAudioSource,
        now: Instant,
    ) -> Option<Self> {
        match previous {
            Some(last) if last.source == active => {
                let shift = last.repeats.min(6);
                let wait = Self::BASE_RETRY
                    .checked_mul(1u32 << shift)
                    .map_or(Self::MAX_RETRY, |delay| delay.min(Self::MAX_RETRY));
                (now.saturating_duration_since(last.at) >= wait).then_some(Self {
                    source: active,
                    at: now,
                    repeats: last.repeats.saturating_add(1),
                })
            }
            _ => Some(Self {
                source: active,
                at: now,
                repeats: 0,
            }),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingRead {
    pub(super) recovery: bool,
    pub(super) source: AppliedAudioSource,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Touch {
    source: AppliedAudioSource,
    parameter: u32,
    sequence: u64,
    value: Option<PluginParameterValue>,
}

fn latest_touch(source: AppliedAudioSource, edits: &[ParameterEdit]) -> Option<Touch> {
    edits.iter().rev().find_map(|edit| {
        matches!(
            edit.kind,
            ParameterEditKind::Begin | ParameterEditKind::Perform
        )
        .then_some(Touch {
            source,
            parameter: edit.id,
            sequence: edit.sequence,
            value: (edit.kind == ParameterEditKind::Perform)
                .then(|| PluginParameterValue::new(edit.normalized).ok())
                .flatten(),
        })
    })
}

fn touch_for_read(
    current: AppliedAudioSource,
    admitted_at: AppliedAudioSource,
    edits: &[ParameterEdit],
) -> Option<Touch> {
    let mut touch = latest_touch(current, edits)?;
    if admitted_at != current {
        // Events can have arrived on either side of the source transition.
        touch.value = None;
    }
    Some(touch)
}

fn continue_stopped_read(
    live: Result<Option<RecoveryEdits>, NativeControlError>,
    pending: Option<PendingRead>,
    stopped: impl FnOnce(bool) -> Result<StoppedEditProgress, NativeControlError>,
) -> Result<Option<RecoveryEdits>, NativeControlError> {
    match (live, pending) {
        (Err(NativeControlError::EditSourceNotLive), Some(pending)) => {
            match stopped(pending.recovery)? {
                StoppedEditProgress::Pending => Ok(None),
                StoppedEditProgress::Completed(batch) => Ok(Some(*batch)),
            }
        }
        (result, _) => result,
    }
}

enum ReceiptProgress {
    Waiting,
    QueueDrained,
    ReadyBacklog,
    Recover(AppliedAudioSource),
}

#[derive(Clone, Copy)]
enum EditorRead {
    Observe { recover_latency: bool },
    IdleSave { epoch: u64 },
}

fn poll_source_turn(
    allow_followup: bool,
    mut poll: impl FnMut() -> ReceiptProgress,
) -> Option<AppliedAudioSource> {
    match poll() {
        ReceiptProgress::Recover(source) => Some(source),
        ReceiptProgress::ReadyBacklog if allow_followup => match poll() {
            ReceiptProgress::Recover(source) => Some(source),
            ReceiptProgress::Waiting
            | ReceiptProgress::QueueDrained
            | ReceiptProgress::ReadyBacklog => None,
        },
        ReceiptProgress::Waiting
        | ReceiptProgress::QueueDrained
        | ReceiptProgress::ReadyBacklog => None,
    }
}

#[derive(Default)]
pub(super) struct PollSchedule {
    ordinary: usize,
    expedited: usize,
    next_ordinary: Option<Instant>,
    pub(super) editor_inputs: std::collections::VecDeque<EditorAudioEvent>,
}

// One value per control poll and parameter. SDK edits in the same poll
// share a timestamp. Preserve the final value and any following End, even
// when that End arrives in a separate batch.
fn movements(edits: &[ParameterEdit]) -> impl Iterator<Item = (ParameterEdit, bool)> + '_ {
    edits.iter().enumerate().filter_map(|(index, edit)| {
        use ParameterEditKind::{End, Perform};
        if !matches!(edit.kind, Perform | End)
            || edits[index + 1..]
                .iter()
                .any(|next| next.id == edit.id && matches!(next.kind, Perform | End))
        {
            return None;
        }
        let last = edits[..=index]
            .iter()
            .rev()
            .find(|prior| prior.id == edit.id && prior.kind == Perform);
        Some((last.copied().unwrap_or(*edit), edit.kind == End))
    })
}

impl PollSchedule {
    pub(super) fn request_ordinary_poll(&mut self) {
        self.next_ordinary = None;
    }

    fn select(
        &mut self,
        sources: &[Source],
        generation: u64,
        recording: Option<Binding>,
        now: Instant,
    ) -> [Option<usize>; 2] {
        let eligible = |source: &Source| {
            source.accepted && !source.retiring && source.project_generation == generation
        };
        let mut ordinary = None;
        if self.next_ordinary.is_none_or(|next| now >= next) {
            self.next_ordinary = now.checked_add(Duration::from_millis(10));
            if let Some(recording) = recording {
                ordinary = sources
                    .iter()
                    .position(|source| source.binding == recording && eligible(source));
            } else {
                for _ in 0..sources.len() {
                    let index = self.ordinary % sources.len();
                    self.ordinary = (index + 1) % sources.len();
                    if eligible(&sources[index]) {
                        ordinary = Some(index);
                        break;
                    }
                }
            }
        }
        let mut expedited = None;
        for _ in 0..sources.len() {
            let index = self.expedited % sources.len();
            self.expedited = (index + 1) % sources.len();
            let source = &sources[index];
            if Some(index) != ordinary
                && Some(source.binding) != recording
                && eligible(source)
                && (source.editor_open || source.edit_recovery.is_some() || source.edit_backlog)
            {
                expedited = Some(index);
                break;
            }
        }
        [ordinary, expedited]
    }
}

impl Plugins {
    /// Select at most two distinct original workers per control turn, without
    /// waiting. Ordinary polling retains its 10ms cadence and recording-first
    /// selection, otherwise rotating over all accepted current sources. One extra
    /// round-robin poll progresses an open editor, admitted read or receipt backlog,
    /// excluding the recording source. Idle inventory cannot delay that rotation.
    /// A recovery notice stops the turn before another source is polled.
    /// During playback, each non-recording source may also submit one more
    /// read after delivering a live batch that reports ready edits.
    ///
    /// Ordinary resident graphs retain stopped-edit flushing and latency recovery.
    /// Other retained sources observe without opting into that recovery contract.
    /// Drain a previously requested mode before switching, so one reader owns the
    /// mailbox. Expedited polling changes neither receipt order nor capacity.
    pub fn poll_parameter_edits(
        &mut self,
        output: &mut WorkerPreparedOutput,
        context: AudioSourceContext,
        recovery_allowed: bool,
    ) -> Option<AppliedAudioSource> {
        let now = std::time::Instant::now();
        if self.restore.is_some()
            || self.edit.is_some()
            || self.pending.is_some()
            || self.reopen.is_some()
            || self.sources.is_empty()
        {
            return None;
        }
        let control = output.publication.control()?;
        let active = control
            .status
            .applied_audio_source()
            .or_else(|| control.status.native_effect_source())
            .filter(|source| source.context == context)?;
        let recovery = recovery_allowed && control.status.applied_audio_source().is_none();
        let recording = self.recording_binding().filter(|binding| {
            self.sources
                .iter()
                .any(|source| source.binding == *binding && source.accepted && !source.retiring)
        });
        let selected =
            self.parameter_poll
                .select(&self.sources, context.project_generation, recording, now);
        for index in selected.into_iter().flatten() {
            let allow_followup = recording != Some(self.sources[index].binding)
                && control.status.playing.load(Acquire);
            if let Some(notice) = poll_source_turn(allow_followup, || {
                self.poll_parameter_source(
                    control,
                    active,
                    EditorRead::Observe {
                        recover_latency: recovery && recording.is_none(),
                    },
                    index,
                    now,
                )
            }) {
                return Some(notice);
            }
        }
        None
    }

    fn poll_parameter_source(
        &mut self,
        control: &mut PublicationControl,
        active: AppliedAudioSource,
        read: EditorRead,
        index: usize,
        now: Instant,
    ) -> ReceiptProgress {
        let source = &mut self.sources[index];
        let pending_read = source.edit_recovery;
        let recover_latency = match read {
            EditorRead::Observe { recover_latency } => recover_latency,
            EditorRead::IdleSave { .. } => true,
        };
        #[cfg(all(test, feature = "allocation-probe"))]
        let recover_latency = if let Some(progress) = &self.progress
            && let Ok(mut progress) = progress.try_lock()
            && progress.hold_pending_read == Some(source.binding)
        {
            if pending_read.is_some() {
                progress.held_pending_read = Some(source.binding);
                return ReceiptProgress::Waiting;
            }
            // Ordinary reads complete synchronously on the dedicated controller.
            // Admit a real asynchronous idle flush for the retirement probe.
            recover_latency || !control.status.playing.load(Acquire)
        } else {
            recover_latency
        };
        let requested_recovery = pending_read
            .map(|read| read.recovery)
            .unwrap_or(recover_latency);
        let receipt_source = pending_read.map_or(active, |read| read.source);
        source.observes_latency |= requested_recovery;
        let result = if requested_recovery {
            control.poll_native_source_recovery_edits_on_control(source.binding)
        } else {
            control
                .poll_native_source_parameter_edits_on_control(source.binding)
                .map(|batch| {
                    batch.map(|edits| RecoveryEdits {
                        edits,
                        pending_latency_restart: None,
                    })
                })
        };
        let live = result.is_ok();
        let result = continue_stopped_read(result, pending_read, |mode| {
            control.poll_native_source_stopped_edits_on_control(source.binding, mode)
        });
        let result = match (result, pending_read, read) {
            (Err(NativeControlError::EditSourceNotLive), None, EditorRead::IdleSave { epoch }) => {
                control
                    .poll_native_source_joined_idle_edits_on_control(
                        source.binding,
                        (active, epoch),
                    )
                    .map(Some)
            }
            (result, _, _) => result,
        };
        let batch = match result {
            Ok(batch) => {
                source.edit_recovery = batch.is_none().then_some(PendingRead {
                    recovery: requested_recovery,
                    source: receipt_source,
                });
                batch
            }
            Err(reason) if reason.is_stopped_edit_failure() => {
                source.edit_recovery = None;
                if let Some(log) = &self.diagnostics {
                    let _ = log.record_typed(hex_diagnostics::Level::Warn, hex_diagnostics::Category::Audio,
                            &format!("vst3_editor v=1 stage=stopped_read_failed device={} binding={:?} reason={reason}", source.device, source.binding));
                }
                return ReceiptProgress::Waiting;
            }
            Err(_) => return ReceiptProgress::Waiting, // Busy preserves the admitted request and prior touch.
        };
        if let Some(batch) = batch {
            let playing = control.status.playing.load(Acquire);
            source.edit_backlog = batch.edits.pending != 0;
            for edit in batch.edits.as_slice() {
                match edit.kind {
                    ParameterEditKind::GroupBegin => source.open_editor_group = Some(edit.gesture),
                    ParameterEditKind::GroupEnd | ParameterEditKind::GroupAborted
                        if source.open_editor_group == Some(edit.gesture) =>
                    {
                        source.open_editor_group = None;
                    }
                    _ => {}
                }
            }
            if let Some(touch) = touch_for_read(active, receipt_source, batch.edits.as_slice()) {
                source.pending_touch = Some(touch);
            }
            if let Some(log) = &self.diagnostics
                && let [first, ..] = batch.edits.as_slice()
                && let Some(last) = batch.edits.as_slice().last()
            {
                let _ = log.record_typed(hex_diagnostics::Level::Debug, hex_diagnostics::Category::Audio,
                        &format!("vst3_editor v=1 stage=drain device={} binding={:?} transport_playing={} first_sequence={} last_sequence={} first_frame={} last_frame={} receipts={} pending={} ready={}",
                        source.device, source.binding, playing, first.sequence,
                        last.sequence, first.first_frame, last.first_frame, batch.edits.as_slice().len(), batch.edits.pending, batch.edits.ready));
            }
            #[cfg(all(test, feature = "allocation-probe"))]
            {
                source.observed_latency_receipt = true;
                if let Some(progress) = &self.progress
                    && let Ok(mut progress) = progress.lock()
                {
                    // Request admission and first PCM do not acknowledge the
                    // helper's latency opt-in. Only its returned recovery batch
                    // can qualify this exact accepted source for the fixture.
                    if requested_recovery
                        && live
                        && source.accepted
                        && !source.retiring
                        && source.binding.root == active.output_identity
                    {
                        progress.recovery_read_binding = Some(source.binding);
                    }
                    for edit in batch.edits.as_slice() {
                        let index = progress.editor_receipt_count;
                        if let Some(slot) = progress.editor_receipts.get_mut(index) {
                            *slot = Some(*edit);
                            progress.editor_receipt_count += 1;
                        }
                    }
                }
            }
            let binding = source.binding;
            if live
                && source.accepted
                && !source.retiring
                && receipt_source == active
                && !batch.edits.as_slice().is_empty()
                && let Some(clock) = control
                    .status
                    .transport_observation()
                    .filter(|clock| clock.playing && clock.audio_revision == active.audio_revision)
                && let Some(inventory) = self.observed_parameters.iter().find(|inventory| {
                    inventory.binding == binding
                        && inventory.query.context.project_generation
                            == active.context.project_generation
                })
            {
                let queue = &mut self.parameter_poll.editor_inputs;
                for (edit, released) in movements(batch.edits.as_slice()) {
                    let Some(row) = inventory.rows.iter().find(|row| {
                        row.id == edit.id && row.automation_class.is_some() && row.editable
                    }) else {
                        continue;
                    };
                    // Control only. Refuse the whole backlog rather than splice
                    // together two unrelated prefixes after UI starvation.
                    if queue.len() >= 128 {
                        queue.clear();
                        queue.push_back(EditorAudioEvent::PluginEditorInput(None));
                        break;
                    }
                    let value = (edit.kind == ParameterEditKind::Perform)
                        .then(|| PluginParameterValue::new(edit.normalized).ok())
                        .flatten();
                    queue.push_back(EditorAudioEvent::PluginEditorInput(Some(Box::new(
                        hex_editor_backend::PluginEditorInput {
                            source: active,
                            binding,
                            query: inventory.query,
                            row: row.clone(),
                            clock: hex_session::automation_pass::AutomationPassClock {
                                content_frame: clock.arrangement_frame,
                                performance_frame: clock.performance_frame,
                                loop_pass: clock.loop_state.map_or(0, |state| state.pass),
                            },
                            sequence: edit.sequence,
                            value,
                            released,
                        },
                    ))));
                }
            }
            self.observe_recording_order(binding, batch.edits.as_slice());
            return self.batch_progress(active, read, &batch, live, playing, now);
        }
        ReceiptProgress::Waiting
    }

    fn batch_progress(
        &mut self,
        active: AppliedAudioSource,
        read: EditorRead,
        batch: &RecoveryEdits,
        live: bool,
        playing: bool,
        now: Instant,
    ) -> ReceiptProgress {
        if batch.pending_latency_restart.is_some() {
            // Capture must refuse even during notification backoff. Only the
            // normal poll loop owns the transport notice.
            if matches!(read, EditorRead::IdleSave { .. }) {
                return ReceiptProgress::Recover(active);
            }
            // A stopped preset can span multiple idle flushes. Recovery pauses
            // polling, so let the live reader finish first. The worker repeats
            // its uncovered restart until reactivation.
            if live && !playing && batch.edits.pending != 0 {
                return ReceiptProgress::Waiting;
            }
            if let Some(notice) = LatencyNotice::next_for(self.latency_notice, active, now) {
                self.latency_notice = Some(notice);
                return ReceiptProgress::Recover(active);
            }
        }
        if live && batch.edits.ready != 0 && !batch.edits.as_slice().is_empty() {
            return ReceiptProgress::ReadyBacklog;
        }
        if batch.edits.pending == 0 {
            return ReceiptProgress::QueueDrained;
        }
        ReceiptProgress::Waiting
    }

    /// Drive the same ordered reader while Save synchronously owns the Session
    /// worker. Keep normal touch and recovery delivery under their usual owners.
    pub(super) fn poll_idle_save_editor_input(
        &mut self,
        control: &mut PublicationControl,
        active: (AppliedAudioSource, u64),
        index: usize,
    ) -> Result<bool, &'static str> {
        self.poll_idle_editor_input_for_capture(
            control,
            active,
            index,
            "vst3 editor group is still open · finish editing, then try save again",
            "vst3 timing changed while preparing save · retry after audio recovers",
        )
    }

    /// Drive the ordered idle editor reader before a synchronous live state
    /// capture (Save or chain-edit live state carry-over).
    pub(super) fn poll_idle_editor_input_for_capture(
        &mut self,
        control: &mut PublicationControl,
        (active, epoch): (AppliedAudioSource, u64),
        index: usize,
        open_group_err: &'static str,
        timing_err: &'static str,
    ) -> Result<bool, &'static str> {
        let progress = self.poll_parameter_source(
            control,
            active,
            EditorRead::IdleSave { epoch },
            index,
            Instant::now(),
        );
        match progress {
            ReceiptProgress::QueueDrained if self.sources[index].open_editor_group.is_some() => {
                Err(open_group_err)
            }
            ReceiptProgress::QueueDrained => Ok(true),
            ReceiptProgress::Waiting | ReceiptProgress::ReadyBacklog => Ok(false),
            ReceiptProgress::Recover(_) => Err(timing_err),
        }
    }

    pub fn take_parameter_touch(&mut self) -> Option<EditorAudioEvent> {
        if let Some(input) = self.parameter_poll.editor_inputs.pop_front() {
            return Some(input);
        }
        self.sources.iter_mut().find_map(|source| {
            let touch = source.pending_touch.take()?;
            (source.accepted && !source.retiring).then_some(
                EditorAudioEvent::PluginParameterTouched {
                    source: touch.source,
                    binding: source.binding,
                    device: source.device,
                    parameter: touch.parameter,
                    sequence: touch.sequence,
                    value: touch.value,
                },
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(device: u64, active: AppliedAudioSource, parameter: u32) -> Source {
        Source {
            binding: Binding {
                root: 1,
                instance: device,
                graph: 3,
                epoch: 4,
            },
            owner: ProcessorChainOwner::Main,
            device,
            project_generation: active.context.project_generation,
            operation: SourceOperation::Reopen,
            authored: None,
            accepted: true,
            retiring: false,
            queued: true,
            observes_latency: true,
            editor_open: false,
            editor_transfer: false,
            editor_open_on_insert: false,
            edit_backlog: false,
            edit_recovery: None,
            open_editor_group: None,
            provider: None,
            editor_retirement: Default::default(),
            pending_touch: Some(Touch {
                source: active,
                parameter,
                sequence: 8,
                value: None,
            }),
            #[cfg(feature = "allocation-probe")]
            observed_latency_receipt: false,
            #[cfg(feature = "allocation-probe")]
            attempts: 0,
        }
    }
    #[test]
    fn main_power_off_refuses_an_admitted_read_without_its_retirement_lease() {
        let active = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 1,
                editor_revision: 2,
            },
            output_identity: 1,
            audio_revision: 3,
        };
        let mut plugins = Plugins::default();
        let mut original = source(7, active, 42);
        original.pending_touch = None;
        let binding = original.binding;
        plugins.sources.push(original);
        assert_eq!(
            plugins.power_off_binding(active.context, ProcessorChainOwner::Main, 7),
            Some(binding)
        );
        plugins.sources[0].edit_recovery = Some(PendingRead {
            recovery: true,
            source: active,
        });
        assert!(plugins.sources[0].editor_retirement.lease.is_none());
        assert_eq!(
            plugins.power_off_binding(active.context, ProcessorChainOwner::Main, 7),
            None
        );
        let retained = plugins.sources[0].edit_recovery.unwrap();
        assert_eq!(retained.source, active);
        assert!(retained.recovery);
        assert!(plugins.sources[0].accepted && !plugins.sources[0].retiring);
    }

    fn scheduling_sources() -> (AppliedAudioSource, Vec<Source>) {
        let active = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 3,
                editor_revision: 7,
            },
            output_identity: 2,
            audio_revision: 9,
        };
        let sources = (1..=24).map(|id| source(id, active, 42)).collect();
        (active, sources)
    }

    fn latency_batch(pending: u16) -> RecoveryEdits {
        let mut batch = RecoveryEdits {
            edits: Default::default(),
            pending_latency_restart: std::num::NonZeroU64::new(1),
        };
        batch.edits.pending = pending;
        batch
    }

    #[test]
    fn stopped_preset_drains_before_latency_recovery() {
        let (active, _) = scheduling_sources();
        let mut plugins = Plugins::default();
        let now = Instant::now();
        let read = EditorRead::Observe {
            recover_latency: true,
        };
        // A preset can still have callbacks on the main thread with none ready
        // in the worker handoff.
        for pending in [74, 65, 1, 0] {
            let batch = latency_batch(pending);
            let notice = poll_source_turn(false, || {
                plugins.batch_progress(active, read, &batch, true, false, now)
            });
            assert_eq!(
                notice,
                (pending == 0).then_some(active),
                "pending={pending}"
            );
        }
    }

    #[test]
    fn pending_latency_blocks_idle_capture_even_during_notice_backoff() {
        let (active, _) = scheduling_sources();
        let mut plugins = Plugins::default();
        let now = Instant::now();
        let batch = latency_batch(65);
        let observe = EditorRead::Observe {
            recover_latency: true,
        };
        let capture = EditorRead::IdleSave { epoch: 1 };
        assert!(matches!(
            plugins.batch_progress(active, observe, &batch, true, true, now),
            ReceiptProgress::Recover(_)
        ));
        assert!(matches!(
            plugins.batch_progress(active, capture, &latency_batch(0), true, false, now),
            ReceiptProgress::Recover(_)
        ));
    }

    #[test]
    fn delivered_live_backlog_can_request_again_before_the_next_turn() {
        let (active, _) = scheduling_sources();
        let mut reads = [
            ReceiptProgress::ReadyBacklog,
            ReceiptProgress::ReadyBacklog,
            ReceiptProgress::Recover(active),
        ]
        .into_iter();
        assert_eq!(poll_source_turn(true, || reads.next().unwrap()), None);
        assert!(matches!(reads.next(), Some(ReceiptProgress::Recover(_))));

        for (allow_followup, first) in [
            (true, ReceiptProgress::Waiting),
            (false, ReceiptProgress::ReadyBacklog),
            (true, ReceiptProgress::Recover(active)),
        ] {
            let expected = matches!(first, ReceiptProgress::Recover(_)).then_some(active);
            let mut reads = Some(first);
            assert_eq!(
                poll_source_turn(allow_followup, || reads.take().unwrap()),
                expected
            );
        }
    }

    #[test]
    fn editor_receipts_progress_between_background_reads_through_pending_and_backlog() {
        let (active, mut sources) = scheduling_sources();
        let mut schedule = PollSchedule::default();
        let now = Instant::now();
        sources[23].editor_open = true;
        assert_eq!(schedule.select(&sources, 3, None, now), [Some(0), Some(23)]);
        // The editor closes after submitting a read. Its exact pending reader
        // must still progress without waiting for 23 idle source polls.
        sources[23].editor_open = false;
        sources[23].edit_recovery = Some(PendingRead {
            recovery: true,
            source: active,
        });
        assert_eq!(
            schedule.select(&sources, 3, None, now + Duration::from_millis(5)),
            [None, Some(23)]
        );
        sources[23].edit_recovery = None;
        sources[23].edit_backlog = true;
        assert_eq!(
            schedule.select(&sources, 3, None, now + Duration::from_millis(6)),
            [None, Some(23)]
        );
        sources[23].edit_backlog = false;
        assert_eq!(
            schedule.select(&sources, 3, None, now + Duration::from_millis(7)),
            [None, None]
        );
        sources[7].editor_open = true;
        sources[23].editor_open = true;
        assert_eq!(
            schedule.select(&sources, 3, None, now + Duration::from_millis(8)),
            [None, Some(7)]
        );
        schedule.request_ordinary_poll();
        assert_eq!(
            schedule.select(&sources, 3, None, now + Duration::from_millis(9)),
            [Some(1), Some(23)],
            "requesting an immediate read preserves both fair rotations"
        );
    }

    #[test]
    fn sustained_editors_rotate_fairly_without_starving_background_or_duplicate_reads() {
        let (_, mut sources) = scheduling_sources();
        sources[2].editor_open = true;
        sources[7].edit_backlog = true;
        let mut schedule = PollSchedule::default();
        let now = Instant::now();
        let mut served = [0; 24];
        for turn in 0..24 {
            let selected =
                schedule.select(&sources, 3, None, now + Duration::from_millis(turn * 10));
            assert_eq!(selected[0], Some(turn as usize));
            assert_ne!(selected[0], selected[1]);
            assert!(matches!(selected[1], Some(2 | 7)));
            for index in selected.into_iter().flatten() {
                served[index] += 1;
            }
        }
        assert!(served.iter().all(|count| *count >= 1));
        assert!(served[2] >= 12 && served[7] >= 12);
    }

    #[test]
    fn recording_retains_ordinary_cadence_and_invalid_sources_are_never_expedited() {
        let (_, mut sources) = scheduling_sources();
        sources[0].editor_open = true;
        sources[1].editor_open = true;
        sources[1].retiring = true;
        sources[2].edit_backlog = true;
        sources[2].accepted = false;
        sources[3].editor_open = true;
        sources[3].project_generation = 99;
        sources[23].edit_backlog = true;
        let recording = Some(sources[0].binding);
        let now = Instant::now();
        let mut schedule = PollSchedule::default();
        assert_eq!(
            schedule.select(&sources, 3, recording, now),
            [Some(0), Some(23)]
        );
        assert_eq!(
            schedule.select(&sources, 3, recording, now + Duration::from_millis(5)),
            [None, Some(23)]
        );
        assert_eq!(
            schedule.select(&sources, 3, recording, now + Duration::from_millis(10)),
            [Some(0), Some(23)]
        );
        // Starting recording requests its first ordinary read immediately,
        // without resetting either source rotation.
        schedule.request_ordinary_poll();
        assert_eq!(
            schedule.select(&sources, 3, recording, now + Duration::from_millis(11)),
            [Some(0), Some(23)]
        );
    }

    #[test]
    fn coalesced_device_touches_survive_backpressure_and_retirement_suppresses_delivery() {
        let active = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 3,
                editor_revision: 7,
            },
            output_identity: 2,
            audio_revision: 9,
        };
        let mut plugins = Plugins::default();
        plugins.sources.push(source(10, active, 42));
        plugins.sources.push(source(20, active, 88));
        assert!(!plugins.idle()); // UI delivery has not taken either device.
        plugins.sources[0].pending_touch = Some(Touch {
            source: active,
            parameter: 43,
            sequence: 9,
            value: None,
        });
        assert!(matches!(
            plugins.take_parameter_touch(),
            Some(EditorAudioEvent::PluginParameterTouched {
                device: 10,
                parameter: 43,
                sequence: 9,
                ..
            })
        ));
        assert!(matches!(
            plugins.take_parameter_touch(),
            Some(EditorAudioEvent::PluginParameterTouched {
                device: 20,
                parameter: 88,
                ..
            })
        ));
        assert!(plugins.take_parameter_touch().is_none());
        assert!(plugins.idle());
        plugins.sources[0].pending_touch = Some(Touch {
            source: active,
            parameter: 43,
            sequence: 10,
            value: None,
        });
        plugins.sources[0].retiring = true;
        assert!(plugins.take_parameter_touch().is_none());
        plugins.sources[0].retiring = false;
        plugins.sources[0].pending_touch = Some(Touch {
            source: active,
            parameter: 43,
            sequence: 11,
            value: None,
        });
        plugins.output_closed();
        assert!(plugins.take_parameter_touch().is_none());
    }
    #[test]
    fn latest_touch_follows_native_intent_and_ignores_non_touch_markers() {
        let source = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 3,
                editor_revision: 7,
            },
            output_identity: 2,
            audio_revision: 9,
        };
        let edit = |sequence, id, kind| ParameterEdit {
            sequence,
            id,
            kind,
            normalized: if kind == ParameterEditKind::Perform {
                0.625
            } else {
                0.0
            },
            ..Default::default()
        };
        let edits = [
            edit(1, 42, ParameterEditKind::Perform),
            edit(2, 88, ParameterEditKind::Begin),
            edit(3, 42, ParameterEditKind::End),
            edit(4, 0, ParameterEditKind::GroupEnd),
        ];
        assert_eq!(
            latest_touch(source, &edits),
            Some(Touch {
                source,
                parameter: 88,
                sequence: 2,
                value: None,
            })
        );
        assert_eq!(latest_touch(source, &edits[2..]), None);
        assert_eq!(
            movements(&edits[2..]).collect::<Vec<_>>(),
            vec![(edits[2], true)]
        );
        assert_eq!(
            movements(&edits).collect::<Vec<_>>(),
            vec![(edits[0], true)]
        );
        assert_eq!(
            latest_touch(source, &edits[..1]).unwrap().value,
            Some(PluginParameterValue::new(0.625).unwrap())
        );
        let next = AppliedAudioSource {
            audio_revision: source.audio_revision + 1,
            ..source
        };
        let same = touch_for_read(source, source, &edits[..1]).unwrap();
        assert_eq!(same.value, Some(PluginParameterValue::new(0.625).unwrap()));
        let crossed = touch_for_read(next, source, &edits[..1]).unwrap();
        assert_eq!(
            (crossed.source, crossed.parameter, crossed.sequence),
            (next, 42, 1)
        );
        assert_eq!(crossed.value, None);
    }

    #[test]
    fn revoked_source_resumes_only_its_admitted_read_and_preserves_latency() {
        let source = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 3,
                editor_revision: 7,
            },
            output_identity: 2,
            audio_revision: 9,
        };
        let read = PendingRead {
            recovery: true,
            source,
        };
        let latency = std::num::NonZeroU64::new(9).unwrap();
        let received = continue_stopped_read(
            Err(NativeControlError::EditSourceNotLive),
            Some(read),
            |mode| {
                assert!(mode);
                Ok(StoppedEditProgress::Completed(Box::new(RecoveryEdits {
                    pending_latency_restart: Some(latency),
                    ..latency_batch(1)
                })))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(received.pending_latency_restart, Some(latency));
        // A revoked reader cannot request a further flush.
        let observe = EditorRead::Observe {
            recover_latency: true,
        };
        let mut plugins = Plugins::default();
        let notice = poll_source_turn(false, || {
            plugins.batch_progress(source, observe, &received, false, false, Instant::now())
        });
        assert_eq!(notice, Some(source));
        assert!(
            continue_stopped_read(
                Err(NativeControlError::EditSourceNotLive),
                None,
                |_| panic!("no admitted read")
            )
            .is_err()
        );
        assert!(
            continue_stopped_read(
                Err(NativeControlError::EditObservationBusy),
                Some(read),
                |_| panic!("live read is busy")
            )
            .is_err()
        );
        assert!(matches!(
            continue_stopped_read(
                Err(NativeControlError::EditSourceNotLive),
                Some(read),
                |_| Err(NativeControlError::StoppedEditWorkerFailed)
            ),
            Err(NativeControlError::StoppedEditWorkerFailed)
        ));
    }

    #[test]
    fn latency_notice_backs_off_for_same_source_and_resets_on_new_source() {
        let source_a = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 2,
                editor_revision: 10,
            },
            output_identity: 1,
            audio_revision: 100,
        };
        let source_b = AppliedAudioSource {
            audio_revision: 101,
            ..source_a
        };
        let start = Instant::now();

        let n0 = LatencyNotice::next_for(None, source_a, start).expect("first notice emits");
        assert!(
            LatencyNotice::next_for(Some(n0), source_a, start + Duration::from_millis(149))
                .is_none()
        );

        // Expected capped exponential backoff: 150ms, 300ms, 600ms, 1200ms, 2400ms, 4800ms, 5000ms.
        let mut current = n0;
        let mut now = start;
        for expected_ms in [150u64, 300, 600, 1_200, 2_400, 4_800, 5_000, 5_000] {
            assert!(
                LatencyNotice::next_for(
                    Some(current),
                    source_a,
                    now + Duration::from_millis(expected_ms - 1),
                )
                .is_none(),
                "must not fire before {expected_ms}ms"
            );
            now += Duration::from_millis(expected_ms);
            current = LatencyNotice::next_for(Some(current), source_a, now)
                .unwrap_or_else(|| panic!("must fire at {expected_ms}ms"));
        }

        // A new applied source resets backoff and emits immediately.
        let reset = LatencyNotice::next_for(Some(current), source_b, now)
            .expect("new source emits immediately");
        assert_eq!(reset.source, source_b);
        assert!(
            LatencyNotice::next_for(Some(reset), source_b, now + Duration::from_millis(150))
                .is_some()
        );
    }
}
