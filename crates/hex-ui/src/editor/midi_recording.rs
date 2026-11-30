//! Transient take custody. The audio endpoint supplies delivered events; Session
//! pairs them and owns the source-bound edit. Only its exact terminal retires notes.
use super::*;
use hex_audio::midi_recording::{Receipt, Target};
use hex_engine::midi_capture::MidiCaptureBinding;
use hex_session::midi_recording::{
    MidiTake, MidiTakeBinding, RecordedMidiNote, RecordedNoteExpression,
};
use std::sync::{Arc, atomic::Ordering::Acquire};

#[cfg(feature = "ui-test-support")]
#[path = "midi_recording_pressure_fixture.rs"]
pub(crate) mod pressure_fixture;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Idle,
    Preparing,
    Capturing,
    Finishing,
    Ready,
    Interrupted,
    Committing,
}
#[derive(Default)]
pub(super) struct Recorder {
    mode: Mode,
    serial: u64,
    commit_serial: u64,
    pending_commit: Option<u64>,
    output_identity: Option<u64>,
    prepared_audio_revision: Option<u64>,
    binding: Option<Arc<MidiTakeBinding>>,
    generation: u64,
    revision: u64,
    input: Option<Arc<hex_engine::computer_keyboard::ComputerKeyboardInput>>,
    keys: Option<hex_engine::computer_keyboard::MidiKeyActivation>,
    target: Option<Target>,
    take: Option<MidiTake>,
    notes: Option<Arc<[RecordedMidiNote]>>,
    expressions: Option<Arc<[RecordedNoteExpression]>>,
    stop_frame: Option<u64>,
    commit_deferred_for_restore: bool,
    last_live_preview_frame: Option<u64>,
}

/// Live display snapshot of an in-progress (or pending-commit) Arrangement MIDI
/// recording take, rendered in realtime on the track lane and piano roll.
pub(super) struct LiveMidiRecordingPreview {
    pub(super) track: hex_project::TrackId,
    pub(super) clip: Option<hex_project::ClipId>,
    pub(super) start_frame: u64,
    pub(super) end_frame: u64,
    /// `(start_frame, end_frame, pitch, held)` in Arrangement timeline frames.
    pub(super) notes: Vec<(u64, u64, u8, bool)>,
}
impl Recorder {
    pub(super) fn blocks_edits(&self) -> bool {
        self.mode != Mode::Idle
    }
    /// True while the audio endpoint may still hold the `MIDI` recording bit in
    /// `publication_pending`, which causes `RestoreStoppedPlayback` to fail
    /// with `"native epoch output is not current or publication is pending"`.
    pub(super) fn capture_active_on_audio(&self) -> bool {
        matches!(
            self.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing
        )
    }
    pub(super) fn needs_poll(&self) -> bool {
        matches!(
            self.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing | Mode::Committing
        ) || (self.mode == Mode::Ready && self.commit_deferred_for_restore)
    }
    pub(super) fn accepts_commit(&self, id: u64) -> bool {
        self.mode == Mode::Ready && self.pending_commit == Some(id)
    }
    pub(super) fn preparing(&self) -> bool {
        self.mode == Mode::Preparing
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_test_preparing(&mut self) {
        self.mode = Mode::Preparing;
    }
    pub(super) fn target_track(&self) -> Option<hex_project::TrackId> {
        self.binding.as_ref().map(|binding| binding.track())
    }
    pub(super) fn label(&self) -> &'static str {
        match self.mode {
            Mode::Idle => "record midi into selected clip · start playback inside the clip first",
            Mode::Preparing => "preparing midi recording · click to cancel",
            Mode::Capturing | Mode::Finishing => "finish midi recording",
            Mode::Ready => "retry committing retained midi take",
            Mode::Interrupted => {
                "interrupted midi take retained · discard explicitly before retrying"
            }
            Mode::Committing => "committing midi take · waiting for acknowledgment",
        }
    }
    fn seal(&self) {
        if let Some((input, keys)) = self.input.as_ref().zip(self.keys) {
            let _ = input.seal_ordered_keys_on_control(keys);
        }
    }
    fn clear(&mut self) {
        self.seal();
        let serial = self.serial;
        let commit_serial = self.commit_serial;
        *self = Self {
            serial,
            commit_serial,
            ..Self::default()
        };
    }
}
impl EditorView {
    /// Snapshot of the currently recording (or pending-commit) Arrangement MIDI
    /// take for realtime painting on the track lane and open piano roll.
    pub(super) fn live_midi_recording_preview(&self) -> Option<LiveMidiRecordingPreview> {
        if self.midi_editor.recorder.generation != self.project_generation
            || !matches!(
                self.midi_editor.recorder.mode,
                Mode::Capturing | Mode::Finishing | Mode::Ready | Mode::Committing
            )
        {
            return None;
        }
        let binding = self.midi_editor.recorder.binding.as_ref()?;
        if !matches!(
            binding.capture_route(),
            hex_engine::midi_capture::MidiCaptureRoute::Arrangement
        ) {
            return None;
        }
        let start_frame = self
            .midi_editor
            .recorder
            .take
            .as_ref()
            .map_or_else(|| binding.first_frame(), MidiTake::first_frame);
        let mut live_end = if let Some(stop) = self.midi_editor.recorder.stop_frame {
            stop.max(start_frame)
        } else {
            self.audio_status()
                .map_or(start_frame, |status| status.position.load(Acquire))
                .max(start_frame)
        };
        if !binding.is_open_ended() {
            live_end = live_end.min(binding.end_frame());
        }
        let mut notes = Vec::new();
        if let Some(finalized) = self.midi_editor.recorder.notes.as_ref() {
            notes.reserve(finalized.len());
            for note in finalized.iter() {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((note.start_frame, end, note.pitch, false));
            }
        } else if let Some(take) = self.midi_editor.recorder.take.as_ref() {
            let completed = take.notes();
            notes.reserve(completed.len().saturating_add(16));
            for note in completed {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((note.start_frame, end, note.pitch, false));
            }
            for held in take.held_notes() {
                let end = live_end.max(held.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((held.start_frame, end, held.pitch, true));
            }
        }
        if !binding.is_open_ended() {
            live_end = live_end.min(binding.end_frame());
        }
        Some(LiveMidiRecordingPreview {
            track: binding.track(),
            clip: binding.clip(),
            start_frame,
            end_frame: live_end,
            notes,
        })
    }

    pub(super) fn live_midi_recording_preview_for_track(
        &self,
        track: hex_project::TrackId,
    ) -> Option<LiveMidiRecordingPreview> {
        self.live_midi_recording_preview()
            .filter(|preview| preview.track == track)
    }

    pub(super) fn midi_recording_published(
        &mut self,
        context: hex_engine::AudioSourceContext,
        request_id: Option<u64>,
        audio_revision: u64,
    ) {
        if self.midi_editor.recorder.preparing()
            && request_id == Some(self.computer_keyboard.request_id)
            && context.project_generation == self.midi_editor.recorder.generation
            && context.editor_revision == self.midi_editor.recorder.revision
            && self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                == self.midi_editor.recorder.output_identity
        {
            self.midi_editor.recorder.prepared_audio_revision = Some(audio_revision);
        }
    }
    pub(super) fn midi_take_not_submitted(&mut self, request: &Request) {
        if let Request::CommitMidiTake { request_id, .. } = request
            && self.midi_editor.recorder.pending_commit == Some(*request_id)
        {
            self.midi_editor.recorder.mode = Mode::Ready;
            self.midi_editor.recorder.pending_commit = None;
        }
    }
    pub(super) fn midi_service_disconnected(&mut self) {
        if self.midi_editor.recorder.mode == Mode::Committing {
            self.status = "midi commit outcome unknown · take retained".into();
        }
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing | Mode::Committing
        ) {
            self.midi_editor.recorder.seal();
            if let Some(audio) = &self.audio {
                audio.control.midi_cancel();
            }
            if let Some(take) = &mut self.midi_editor.recorder.take {
                take.interrupt();
            }
            self.midi_editor.recorder.mode = Mode::Interrupted;
        }
    }
    pub(super) fn midi_recording_preparation_failed(&mut self) {
        if self.midi_editor.recorder.preparing() {
            // Preparation failed before any take or note was captured; return
            // to idle rather than locking the editor in Interrupted custody.
            self.midi_editor.recorder.clear();
            self.record_mode.disarm_normal_record();
        }
    }
    /// Decide before priority Stop cancels its own input prefix. A known
    /// disconnect/refusal must stay interrupted, even if no callback has yet
    /// observed it. Cancel wins over the endpoint's subsequent normal Stop.
    pub(super) fn finish_midi_recording(&mut self) {
        if self.midi_editor.recorder.preparing() {
            self.midi_editor.recorder.clear();
            return;
        }
        if self.midi_editor.recorder.mode != Mode::Capturing {
            return;
        }
        let valid = self
            .midi_editor
            .recorder
            .input
            .as_ref()
            .zip(self.midi_editor.recorder.target)
            .is_some_and(|(input, target)| {
                input.recording_input_current_on_control(
                    target.capture.keys,
                    target.capture.output_epoch,
                    target.capture.hardware,
                )
            });
        if let Some(audio) = &self.audio {
            if valid {
                audio.control.midi_finish();
            } else {
                audio.control.midi_cancel();
            }
        }
        self.midi_editor.recorder.mode = Mode::Finishing;
    }
    pub(super) fn toggle_midi_recording(&mut self) {
        self.toggle_midi_recording_for_track(None);
    }

    pub(super) fn toggle_midi_recording_for_track(
        &mut self,
        explicit_track: Option<hex_project::TrackId>,
    ) {
        match self.midi_editor.recorder.mode {
            Mode::Capturing => {
                self.finish_midi_recording();
                return;
            }
            Mode::Preparing => {
                self.midi_editor.recorder.clear();
                return;
            }
            Mode::Ready => {
                self.commit_midi_take();
                return;
            }
            Mode::Interrupted => {
                if self.midi_editor.recorder.take.is_none()
                    && self.midi_editor.recorder.notes.is_none()
                {
                    self.midi_editor.recorder.clear();
                    self.status = "midi recording cleared".into();
                } else {
                    self.error = Some(
                        "interrupted midi take retained · click × to discard before recording"
                            .into(),
                    );
                }
                return;
            }
            Mode::Idle => {}
            _ => return,
        }
        if self.edit_pending()
            || self.gain_recorder.blocks_edits()
            || self.audio_recorder.blocks_edits()
            || self.midi_editor.step.enabled
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || !matches!(self.mode, EditorMode::Arrangement | EditorMode::Session)
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || !self.worker_owns_keyboard_publication()
        {
            self.error =
                Some("finish pending edits and use resident playback before recording midi".into());
            return;
        }
        if !self.computer_keyboard.enabled && !self.controller_wants_live_notes() {
            self.error = Some(
                "enable the computer midi keyboard or configure a hardware input before recording"
                    .into(),
            );
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let grid = match self.resolve_input_grid() {
            Ok(grid) => grid,
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        let Some((playing, position, performance_frame)) = self.audio_status().map(|s| {
            (
                s.playing.load(Acquire),
                s.position.load(Acquire),
                s.performance_frame.load(Acquire),
            )
        }) else {
            self.error = Some("start playback before recording midi".into());
            return;
        };
        if !playing {
            self.error = Some("start playback before recording midi".into());
            return;
        }
        let overdub = self.midi_overdub_enabled();
        let (binding, current_frame) = if self.mode == EditorMode::Session {
            let Some(clip) = self.detail_clip_id() else {
                self.error = Some("select an existing console midi clip before recording".into());
                return;
            };
            let Some(track) = state.project.session_cells().iter().find_map(|cell| {
                matches!(cell.content(), hex_project::SessionCellContent::Midi(item) if item.id() == clip)
                    .then_some(cell.track())
            }) else {
                self.error = Some("select an existing console midi clip before recording".into());
                return;
            };
            let audible = self.audio_pub.audible_playback.as_ref().map(|candidate| {
                (
                    candidate.audio_revision,
                    candidate.state.revision,
                    candidate.project_generation,
                )
            });
            let snapshot = self.audio.as_ref().and_then(|audio| {
                self.session_grid.routes.matching_snapshot(
                    audio.control.output_identity()?,
                    audible,
                    state.revision,
                    self.project_generation,
                )
            });
            let Some(snapshot) = snapshot else {
                self.error =
                    Some("wait for the current console clip audio before recording".into());
                return;
            };
            let ready = self.session_grid.routes.routes_available(
                snapshot,
                &state.project,
                state.revision,
                self.project_generation,
            );
            let route = self
                .session_grid
                .routes
                .entry_for_track(snapshot, ready, track.value());
            let Some(origin) = route.and_then(|route| {
                (route.owner
                    == hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: clip.value(),
                    })
                .then_some(route.active_origin)
                .flatten()
            }) else {
                self.error = Some("launch the selected console midi clip before recording".into());
                return;
            };
            (
                MidiTakeBinding::capture_session_clip_with_overdub(
                    &state.project,
                    track,
                    clip,
                    origin,
                    snapshot.clock_anchor,
                    performance_frame,
                    grid,
                    overdub,
                ),
                performance_frame,
            )
        } else {
            let Some(track) = explicit_track.or(self.selected_track) else {
                self.error =
                    Some("select an arrangement midi track or clip before recording".into());
                return;
            };
            let binding = MidiTakeBinding::capture_track_with_overdub(
                &state.project,
                track,
                position,
                grid,
                overdub,
            );
            (binding, position)
        };
        let binding = match binding {
            Ok(binding) => Arc::new(binding),
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        let position_valid = match binding.loop_region() {
            Some((_, loop_end)) => current_frame < loop_end,
            None => (binding.first_frame()..binding.end_frame()).contains(&current_frame),
        };
        if !position_valid {
            self.error =
                Some("start playback inside the selected midi clip before recording".into());
            return;
        }
        self.midi_editor.recorder.generation = self.project_generation;
        self.midi_editor.recorder.revision = state.revision;
        self.midi_editor.recorder.binding = Some(binding);
        self.midi_editor.recorder.output_identity = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity());
        self.midi_editor.recorder.mode = Mode::Preparing;
        self.midi_editor.audition.clear();
        self.reprepare_controller_for_recording();
        self.cancel_computer_keyboard();
        self.computer_keyboard.suspended = false;
        self.tick_computer_keyboard();
        self.error = None;
        self.status = "preparing midi recording · waiting for admitted input".into();
    }
    pub(super) fn discard_midi_take(&mut self) {
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Capturing | Mode::Finishing | Mode::Committing
        ) {
            self.error = Some("finish the active recording or commit before discarding".into());
            return;
        }
        if let Some(audio) = &self.audio
            && audio.control.midi_target() == self.midi_editor.recorder.target
            && self.midi_editor.recorder.target.is_some()
        {
            audio.control.midi_cancel();
        }
        self.midi_editor.recorder.clear();
        self.status = "midi take discarded".into();
    }
    pub(super) fn observe_midi_take_completion(
        &mut self,
        completion: Option<hex_session::service::MidiTakeCompletion>,
    ) {
        let Some(completion) =
            completion.filter(|c| Some(c.request_id) == self.midi_editor.recorder.pending_commit)
        else {
            return;
        };
        if completion.accepted {
            self.midi_editor.recorder.clear();
        } else {
            self.midi_editor.recorder.mode = Mode::Ready;
            self.midi_editor.recorder.pending_commit = None;
        }
    }
    fn commit_midi_take(&mut self) {
        if self.midi_editor.recorder.mode != Mode::Ready {
            return;
        }
        // Stopping a VST3 track revokes its native endpoint until
        // RestoreStoppedPlayback or output recovery finishes. Defer submitting
        // CommitMidiTake until restoration completes so the graph source is live.
        if self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.recovery.generation().is_some()
        {
            self.midi_editor.recorder.commit_deferred_for_restore = true;
            self.status = "restoring audio · committing midi take next".into();
            return;
        }
        self.midi_editor.recorder.commit_deferred_for_restore = false;
        let Some(request_id) = self.midi_editor.recorder.commit_serial.checked_add(1) else {
            self.error = Some("midi commit identity exhausted".into());
            return;
        };
        let Some((binding, notes, stop_frame)) = self
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .zip(self.midi_editor.recorder.notes.as_ref())
            .zip(self.midi_editor.recorder.stop_frame)
            .map(|((binding, notes), end)| (Arc::clone(binding), Arc::clone(notes), end))
        else {
            return;
        };
        let expressions = self
            .midi_editor
            .recorder
            .expressions
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::from([]));
        // Keep immutable notes and binding until this request's own terminal,
        // including queue refusal and delayed service preparation.
        let request = Request::CommitMidiTake {
            request_id,
            project_generation: self.midi_editor.recorder.generation,
            revision: self.midi_editor.recorder.revision,
            binding,
            notes,
            expressions,
            stop_frame,
        };
        self.midi_editor.recorder.commit_serial = request_id;
        self.midi_editor.recorder.pending_commit = Some(request_id);
        if self.enqueue(request) {
            self.midi_editor.recorder.mode = Mode::Committing;
        } else {
            self.midi_editor.recorder.pending_commit = None;
        }
    }
    fn arm_prepared_midi_take(&mut self) -> Result<bool, &'static str> {
        if !self.computer_keyboard.prepared || !self.controller_capture_ready() {
            return Ok(false);
        }
        let binding = self
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .ok_or("midi take binding is missing")?;
        let input = self
            .computer_keyboard
            .input
            .as_ref()
            .ok_or("midi recording input was cancelled")?;
        let hardware = self.controller_capture_activation(input)?;
        let audio = self.audio.as_mut().ok_or("midi recording output closed")?;
        let status = audio
            .control
            .status()
            .ok_or("midi recording output closed")?;
        let Some(source) = status.recording_source().filter(|s| {
            s.context.project_generation == self.midi_editor.recorder.generation
                && s.context.editor_revision == self.midi_editor.recorder.revision
                && Some(s.output_identity) == self.midi_editor.recorder.output_identity
                && self
                    .midi_editor
                    .recorder
                    .prepared_audio_revision
                    .is_some_and(|revision| s.audio_revision >= revision)
        }) else {
            return Ok(false);
        };
        let Some(take_id) = self
            .midi_editor
            .recorder
            .serial
            .checked_add(1)
            .filter(|id| *id <= u64::MAX >> 2)
        else {
            return Err("midi take identity exhausted");
        };
        let output_epoch = input
            .output_epoch_on_control()
            .ok_or("midi recording output activation is unavailable")?;
        let keys = input
            .begin_ordered_keys_on_control()
            .map_err(|_| "midi recording input could not be activated")?;
        let target = Target {
            capture: MidiCaptureBinding {
                take_id,
                track: binding.track(),
                device: binding.instrument(),
                sample_rate: binding.sample_rate(),
                output_epoch,
                keys,
                hardware,
                first_frame: binding.first_frame(),
                end_frame: binding.end_frame(),
                loop_region: binding.loop_region(),
                route: binding.capture_route(),
            },
            project_generation: self.midi_editor.recorder.generation,
            canonical_revision: self.midi_editor.recorder.revision,
            audio_revision: source.audio_revision,
            output_identity: source.output_identity,
            transport_epoch: status.transport_epoch.load(Acquire),
        };
        if let Err(reason) = audio.control.midi_begin(target) {
            let _ = input.seal_ordered_keys_on_control(keys);
            return Err(reason);
        }
        self.midi_editor.recorder.serial = take_id;
        self.midi_editor.recorder.keys = Some(keys);
        self.midi_editor.recorder.input = Some(Arc::clone(input));
        self.midi_editor.recorder.target = Some(target);
        self.midi_editor.recorder.mode = Mode::Capturing;
        self.status = "midi recording requested · waiting for output".into();
        Ok(true)
    }
    pub(super) fn tick_midi_recording(&mut self) -> bool {
        if !self.midi_editor.recorder.blocks_edits() {
            // An explicit discard can precede a late terminal on a faulted
            // output. Drain that cancelled take so admission can be released.
            let mut changed = false;
            for _ in 0..1026 {
                if self
                    .audio
                    .as_mut()
                    .and_then(|audio| audio.control.midi_receipt())
                    .is_none()
                {
                    break;
                }
                changed = true;
            }
            return changed;
        }
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing
        ) && self.midi_editor.recorder.output_identity.is_some()
            && self.audio.as_ref().is_none_or(|audio| {
                audio.control.output_identity() != self.midi_editor.recorder.output_identity
                    || audio.control.status().is_none()
            })
        {
            self.midi_editor.recorder.seal();
            if let Some(take) = &mut self.midi_editor.recorder.take {
                take.interrupt();
            }
            self.midi_editor.recorder.mode = Mode::Interrupted;
            self.error = Some("midi output changed · incomplete take retained".into());
            return true;
        }
        if self.midi_editor.recorder.preparing() {
            if self.computer_keyboard.suspended {
                self.midi_editor.recorder.clear();
                self.error = Some("midi recording input preparation refused".into());
                return true;
            }
            match self.arm_prepared_midi_take() {
                Ok(changed) => {
                    if changed {
                        return true;
                    }
                }
                Err(reason) => {
                    self.midi_editor.recorder.clear();
                    self.error = Some(reason.into());
                    return true;
                }
            }
        }
        if self.midi_editor.recorder.mode == Mode::Ready
            && self.midi_editor.recorder.commit_deferred_for_restore
            && self.midi_editor.recorder.pending_commit.is_none()
            && self.audio_pub.stopped_playback_restore.is_none()
            && self.audio_pub.recovery.generation().is_none()
            && !self.has_output_fault_requiring_recovery()
        {
            self.midi_editor.recorder.commit_deferred_for_restore = false;
            self.commit_midi_take();
            return true;
        }
        let mut changed = false;
        // The callback's bounded ring is drained on control, without taking any
        // project/audio owner into GPUI. Terminal has independent queue capacity.
        for _ in 0..1026 {
            let receipt = self
                .audio
                .as_mut()
                .and_then(|audio| audio.control.midi_receipt());
            let Some(receipt) = receipt else {
                break;
            };
            if Some(receipt.target()) != self.midi_editor.recorder.target {
                continue;
            }
            changed = true;
            if self.midi_editor.recorder.mode == Mode::Interrupted {
                if matches!(receipt, Receipt::Finished { .. } | Receipt::Aborted { .. }) {
                    self.midi_editor.recorder.seal();
                }
                continue;
            }
            match receipt {
                Receipt::Armed {
                    target,
                    clock,
                    latency_frames,
                } => {
                    match MidiTake::new_with_latency_and_loop(
                        target.capture.first_frame,
                        target.capture.end_frame,
                        clock,
                        latency_frames,
                        target.capture.loop_region,
                    ) {
                        Ok(take) => {
                            self.midi_editor.recorder.take = Some(take);
                            self.status = "midi recording · next-block input timing".into();
                        }
                        Err(reason) => {
                            self.error = Some(reason.into());
                            if let Some(audio) = &self.audio {
                                audio.control.midi_cancel();
                            }
                            self.midi_editor.recorder.mode = Mode::Finishing;
                        }
                    }
                }
                Receipt::Note {
                    note,
                    content_frame,
                    ..
                } => {
                    if let Some(take) = &mut self.midi_editor.recorder.take
                        && let Err(reason) = take.push(note, content_frame)
                    {
                        self.error = Some(reason.into());
                        if let Some(audio) = &self.audio {
                            audio.control.midi_cancel();
                        }
                        self.midi_editor.recorder.mode = Mode::Finishing;
                    }
                }
                Receipt::Finished { clock, .. } => {
                    self.midi_editor.recorder.seal();
                    if clock.is_none() && self.midi_editor.recorder.take.is_none() {
                        self.midi_editor.recorder.clear();
                        continue;
                    }
                    let result = clock
                        .zip(self.midi_editor.recorder.take.as_mut())
                        .ok_or("midi take completion is missing delivered notes")
                        .and_then(|(clock, take)| take.finish(clock));
                    match result {
                        Ok(end) => {
                            self.midi_editor.recorder.stop_frame = Some(end);
                            self.midi_editor.recorder.notes = self
                                .midi_editor
                                .recorder
                                .take
                                .as_ref()
                                .map(|take| Arc::from(take.notes()));
                            self.midi_editor.recorder.expressions = self
                                .midi_editor
                                .recorder
                                .take
                                .as_ref()
                                .map(|take| Arc::from(take.note_expressions()));
                            self.midi_editor.recorder.mode = Mode::Ready;
                            self.commit_midi_take();
                        }
                        Err(reason) => {
                            self.midi_editor.recorder.mode = Mode::Interrupted;
                            self.error = Some(reason.into());
                        }
                    }
                }
                Receipt::Aborted { reason, .. } => {
                    self.status = "midi recording interrupted · take retained".into();
                    self.midi_editor.recorder.seal();
                    if let Some(take) = &mut self.midi_editor.recorder.take {
                        take.interrupt();
                    }
                    self.midi_editor.recorder.mode = Mode::Interrupted;
                    self.error = Some(
                        format!(
                            "midi recording interrupted · {} · take retained; discard explicitly",
                            super::user_errors::midi_abort(reason)
                        )
                        .into(),
                    );
                }
            }
        }
        if self.midi_editor.recorder.mode == Mode::Capturing
            && self.midi_editor.recorder.take.is_some()
            && let Some(pos) = self.audio_status().map(|s| s.position.load(Acquire))
            && self.midi_editor.recorder.last_live_preview_frame != Some(pos)
        {
            self.midi_editor.recorder.last_live_preview_frame = Some(pos);
            changed = true;
        }
        changed
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::midi_canvas::creation_tests::{fixture, pump};
    use super::*;
    use std::time::Instant;

    #[gpui::test]
    fn midi_take_survives_delayed_commit_and_refusal_while_document_actions_are_blocked(
        cx: &mut gpui::TestAppContext,
    ) {
        for substitute_source in [false, true] {
            let (mut visual, editor, _environment, clip) = fixture(cx);
            editor.update(&mut visual, |view, _| {
                let track = view.selected_track.unwrap();
                assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
                    track,
                    state: hex_project::default_instrument_state().unwrap()
                })));
            });
            pump(&editor, &mut visual);
            let retained = editor.update(&mut visual, |view, _| {
                let state = view.state.as_ref().unwrap();
                let project = if substitute_source {
                    hex_project::Project::from_snapshot(state.project.snapshot()).unwrap()
                } else {
                    (*state.project).clone()
                };
                let binding = Arc::new(
                    MidiTakeBinding::capture(&project, view.selected_track.unwrap(), clip).unwrap(),
                );
                let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
                    start_frame: 4_800,
                    end_frame: 9_600,
                    pitch: 60,
                    channel: 2,
                    velocity: 93,
                }]);
                view.midi_editor.recorder.binding = Some(binding);
                view.midi_editor.recorder.notes = Some(Arc::clone(&notes));
                view.midi_editor.recorder.stop_frame = Some(12_000);
                view.midi_editor.recorder.generation = view.project_generation;
                view.midi_editor.recorder.revision = state.revision;
                view.midi_editor.recorder.mode = Mode::Ready;
                assert!(!view.enqueue(Request::Edit(Command::AddMidiTrack {
                    name: "blocked".into()
                })));
                view.choose_project(
                    std::path::PathBuf::from("/tmp/midi-take-guard.hex"),
                    hex_session::DocumentAudioMode::Resident,
                );
                assert!(view.persistence.pending_open_path.is_none());
                view.commit_midi_take();
                assert!(view.midi_editor.recorder.mode == Mode::Committing);
                assert!(Arc::ptr_eq(
                    view.midi_editor.recorder.notes.as_ref().unwrap(),
                    &notes
                ));
                notes
            });
            // Complete repaints while the worker response is deliberately not
            // installed. Notes stay owned by this exact take, independent of UI focus.
            visual.run_until_parked();
            editor.update(&mut visual, |view, cx| {
                assert!(view.midi_editor.recorder.blocks_edits());
                assert!(Arc::ptr_eq(
                    view.midi_editor.recorder.notes.as_ref().unwrap(),
                    &retained
                ));
                cx.notify();
            });
            visual.run_until_parked();
            let deadline = crate::test_wait::hang_deadline();
            let event = loop {
                if let Ok(event) = editor.update(&mut visual, |view, _| view.service.try_event()) {
                    break event;
                }
                assert!(Instant::now() < deadline, "take worker did not respond");
                std::thread::yield_now();
            };
            editor.update(&mut visual, |view, _| {
                assert_eq!(
                    event.midi_take_complete.unwrap().accepted,
                    !substitute_source
                );
                view.receive(event);
                if substitute_source {
                    assert!(view.midi_editor.recorder.mode == Mode::Ready);
                    assert!(Arc::ptr_eq(
                        view.midi_editor.recorder.notes.as_ref().unwrap(),
                        &retained
                    ));
                    assert!(
                        view.state
                            .as_ref()
                            .unwrap()
                            .project
                            .midi_clip(clip)
                            .unwrap()
                            .notes()
                            .is_empty()
                    );
                    view.discard_midi_take();
                } else {
                    assert!(!view.midi_editor.recorder.blocks_edits());
                    assert_eq!(
                        view.state
                            .as_ref()
                            .unwrap()
                            .project
                            .midi_clip(clip)
                            .unwrap()
                            .notes()
                            .len(),
                        1
                    );
                }
                assert!(!view.midi_editor.recorder.blocks_edits());
            });
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod lifecycle_tests {
    use super::super::midi_canvas::creation_tests::{fixture, pump};
    use super::*;
    use std::time::Instant;

    pub(super) fn open_output() -> (
        hex_audio::WorkerPreparedOutput,
        hex_audio::worker_fixture::HeadlessBackend,
    ) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            match hex_audio::worker_fixture::open(48_000) {
                Ok((mut output, backend)) => {
                    output
                        .publication
                        .control()
                        .unwrap()
                        .configure_device_resource_publication_on_control(
                            hex_engine::AudioStorageLedgerReservation {
                                data_rows: 512,
                                handle_rows: 256,
                                root_rows: 128,
                                max_retained_bytes: 20_000_000,
                                max_construction_peak_bytes: 20_000_000,
                            },
                        )
                        .unwrap();
                    return (output, backend);
                }
                Err(error)
                    if error == "audio output is open or still shutting down"
                        && Instant::now() < deadline =>
                {
                    std::thread::yield_now()
                }
                Err(error) => panic!("{error}"),
            }
        }
    }
    pub(super) fn audio(client: hex_audio::prepared::Client) -> crate::EditorAudio {
        crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "headless".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        }
    }
    #[gpui::test]
    fn midi_recording_captures_input_quantization_before_worker_preparation(
        cx: &mut gpui::TestAppContext,
    ) {
        let _output_fixture_guard = crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
        let (mut visual, editor, _environment, clip) = fixture(cx);
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::default_instrument_state().unwrap(),
            })));
        });
        pump(&editor, &mut visual);
        let (project, generation, revision) = editor.read_with(&visual, |view, _| {
            (
                Arc::clone(&view.state.as_ref().unwrap().project),
                view.project_generation,
                view.state.as_ref().unwrap().revision,
            )
        });
        let prepared = Arc::new(
            hex_engine::PreparedRevision::prepare(
                &project,
                &Default::default(),
                Arc::new(hex_engine::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let (mut output, mut backend) = open_output();
        let client = output.take_client().unwrap();
        let mut playback =
            hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap();
        playback.apply(hex_engine::playback::PlaybackCommand::Play);
        output
            .publication
            .control()
            .unwrap()
            .publish_with_admission_and_source_on_control(
                playback,
                hex_audio::prepared::PublicationPolicy::InheritRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: generation,
                    editor_revision: revision,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        editor.update(&mut visual, |view, _| {
            view.audio = Some(audio(client));
            view.computer_keyboard.enabled = true;
            // This fixture authoring happened before it had an audio output.
            // Its offline candidate is redundant with the same canonical source
            // actually installed above; retire it on control, not as a fake ACK.
            if let Some(pending) = view.audio_pub.pending_playback.take() {
                assert_eq!(pending.project_revision, revision);
                assert_eq!(pending.project_generation, generation);
            }
            assert!(view.worker_owns_keyboard_publication());
            assert!(!view.edit_pending());
            // With overdub OFF (default), recording over an existing clip binds
            // an auto-created replacement clip rather than merging into `clip`.
            assert!(!view.midi_overdub_enabled());
            view.toggle_midi_recording();
            assert!(
                view.midi_editor.recorder.mode == Mode::Preparing,
                "{:?}",
                view.error
            );
            assert_eq!(
                view.midi_editor.recorder.binding.as_ref().unwrap().clip(),
                None
            );
            view.finish_midi_recording();
            view.cancel_computer_keyboard();
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, _| {
            if let Some(pending) = view.audio_pub.pending_playback.take() {
                assert_eq!(pending.project_revision, revision);
                assert_eq!(pending.project_generation, generation);
            }
            // With overdub ON, recording binds the existing selected clip and
            // merges new notes into it with frozen input quantization.
            view.toggle_midi_overdub();
            assert!(view.midi_overdub_enabled());
            view.toggle_midi_recording();
            assert!(
                view.midi_editor.recorder.mode == Mode::Preparing,
                "{:?}",
                view.error
            );
            view.set_input_quantization(hex_project::InputQuantization::Quarter);
            assert_eq!(
                view.input_quantization,
                hex_project::InputQuantization::Sixteenth
            );
            let binding = Arc::clone(view.midi_editor.recorder.binding.as_ref().unwrap());
            // Later display state cannot reinterpret the retained admission.
            view.input_quantization = hex_project::InputQuantization::Off;
            view.snap_grid = super::super::musical_time::SnapGrid::Off;
            let command = hex_session::midi_recording::finish_take(
                &project,
                &binding,
                &[RecordedMidiNote {
                    start_frame: 17_000,
                    end_frame: 18_000,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }],
                20_000,
            )
            .unwrap()
            .unwrap();
            let Command::AddMidiNotes {
                clip: target,
                notes,
            } = command
            else {
                panic!("take")
            };
            assert_eq!(target, clip);
            assert_eq!(
                notes[0].start,
                hex_project::BeatTime::from_ratio(3, 4).unwrap()
            );
            view.finish_midi_recording(); // cancel preparation, without a completed take
            view.cancel_computer_keyboard();
            view.audio.as_mut().unwrap().control.close();
            view.audio = None;
        });
        backend.close();
    }

    fn exercise_midi_recording_terminal(cx: &mut gpui::TestAppContext, case: u8) {
        let _output_fixture_guard = crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
        let (mut visual, editor, _environment, clip) = fixture(cx);
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::default_instrument_state().unwrap()
            })));
        });
        pump(&editor, &mut visual);
        let (project, revision, generation, track) = editor.read_with(&visual, |view, _| {
            (
                Arc::clone(&view.state.as_ref().unwrap().project),
                view.state.as_ref().unwrap().revision,
                view.project_generation,
                view.selected_track.unwrap(),
            )
        });
        let context = hex_engine::AudioSourceContext {
            project_generation: generation,
            editor_revision: revision,
        };
        let prepared = Arc::new(
            hex_engine::PreparedRevision::prepare(
                &project,
                &Default::default(),
                Arc::new(hex_engine::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let (mut output, mut backend) = open_output();
        let client = output.take_client().unwrap();
        let old_input = Arc::new(client.new_computer_keyboard_input_on_control().unwrap());
        let mut old =
            hex_engine::playback::Playback::try_from_prepared_with_session(Arc::clone(&prepared))
                .unwrap();
        old.prepare_computer_keyboard(&project, track, old_input)
            .unwrap();
        let old_revision = output
            .publication
            .control()
            .unwrap()
            .publish_with_admission_and_source_on_control(
                old,
                hex_audio::prepared::PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        let mut frames = [[0.0; 2]; 64];
        let mut host = [0.0; 128];
        backend.render_direct(&mut frames, &mut host).unwrap();
        let input = Arc::new(
            client
                .new_computer_keyboard_input_on_control()
                .unwrap()
                .with_recording_support()
                .unwrap(),
        );
        let mut next =
            hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap();
        next.prepare_computer_keyboard(&project, track, Arc::clone(&input))
            .unwrap();
        let new_revision = output
            .publication
            .control()
            .unwrap()
            .publish_with_admission_and_source_on_control(
                next,
                hex_audio::prepared::PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        editor.update(&mut visual, |view, _| {
            view.audio = Some(audio(client));
            view.computer_keyboard.enabled = true;
            view.computer_keyboard.prepared = true; // worker submission has completed
            view.computer_keyboard.request_id = 42;
            view.computer_keyboard.input = Some(Arc::clone(&input));
            view.midi_editor.recorder.mode = Mode::Preparing;
            view.midi_editor.recorder.binding = Some(Arc::new(
                MidiTakeBinding::capture(&project, track, clip).unwrap(),
            ));
            view.midi_editor.recorder.generation = generation;
            view.midi_editor.recorder.revision = revision;
            view.midi_editor.recorder.output_identity =
                view.audio.as_ref().unwrap().control.output_identity();
            view.midi_recording_published(context, Some(42), new_revision);
            assert_eq!(
                view.audio
                    .as_ref()
                    .unwrap()
                    .status()
                    .unwrap()
                    .recording_source()
                    .unwrap()
                    .audio_revision,
                old_revision
            );
            assert!(!view.arm_prepared_midi_take().unwrap());
            assert!(view.audio.as_ref().unwrap().control.midi_target().is_none());
        });
        backend.render_direct(&mut frames, &mut host).unwrap();
        editor.update(&mut visual, |view, _| {
            view.audio
                .as_mut()
                .unwrap()
                .control
                .command(hex_engine::PlaybackCommand::Play)
                .unwrap();
        });
        backend.render_direct(&mut frames, &mut host).unwrap();
        editor.update(&mut visual, |view, _| {
            assert!(view.arm_prepared_midi_take().unwrap());
        });
        input.set_key(0, Some((60, 100, 1))).unwrap();
        input.set_key(0, None).unwrap();
        backend.render_direct(&mut frames, &mut host).unwrap();
        let captured = editor.update(&mut visual, |view, _| {
            assert!(view.tick_midi_recording());
            let notes = view
                .midi_editor
                .recorder
                .take
                .as_ref()
                .unwrap()
                .notes()
                .to_vec();
            assert_eq!(notes.len(), 1);
            // Close and replace without any tick seeing an absent endpoint.
            if case == 0 {
                view.audio.as_mut().unwrap().control.close();
            }
            notes
        });
        if case != 0 {
            if case == 1 {
                input.cancel();
            } // disconnect before Stop, without a callback
            editor.update(&mut visual, |view, _| {
                view.stop();
                if case == 2 {
                    view.stop();
                }
            });
            backend.render_direct(&mut frames, &mut host).unwrap();
            editor.update(&mut visual, |view, _| {
                if case == 1 {
                    let before = view.state.as_ref().unwrap().project.snapshot();
                    let revision = view.state.as_ref().unwrap().revision;
                    assert!(view.tick_midi_recording());
                    assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
                    assert!(view.midi_editor.recorder.blocks_edits());
                    assert!(view.midi_editor.recorder.pending_commit.is_none());
                    assert!(view.error.as_ref().unwrap().contains("cancelled"));
                    assert_eq!(view.state.as_ref().unwrap().revision, revision);
                    assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
                } else {
                    let terminal = view.audio.as_mut().unwrap().control.midi_receipt().unwrap();
                    assert!(matches!(terminal, Receipt::Finished { clock: Some(_), .. }));
                }
                assert!(
                    view.audio
                        .as_mut()
                        .unwrap()
                        .control
                        .midi_receipt()
                        .is_none()
                );
                assert_eq!(
                    view.midi_editor.recorder.take.as_ref().unwrap().notes(),
                    captured
                );
                assert!(
                    view.state
                        .as_ref()
                        .unwrap()
                        .project
                        .midi_clip(clip)
                        .unwrap()
                        .notes()
                        .is_empty()
                );
                if case == 1 {
                    view.discard_midi_take();
                    assert!(!view.midi_editor.recorder.blocks_edits());
                } else {
                    view.midi_editor.recorder.clear();
                }
                view.audio.as_mut().unwrap().control.close();
                view.audio = None;
            });
            backend.close();
            drop(output);
            return;
        }
        backend.close();
        drop(output);
        let (mut replacement, mut replacement_backend) = open_output();
        let replacement_client = replacement.take_client().unwrap();
        editor.update(&mut visual, |view, _| {
            view.audio = Some(audio(replacement_client));
            assert!(view.audio.as_ref().unwrap().status().is_some());
            assert!(view.tick_midi_recording());
            assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
            assert_eq!(
                view.midi_editor.recorder.take.as_ref().unwrap().notes(),
                captured
            );
            view.discard_midi_take();
            assert!(!view.midi_editor.recorder.blocks_edits());
            view.audio.as_mut().unwrap().control.close();
            view.audio = None;
        });
        replacement_backend.close();
    }

    #[gpui::test]
    fn midi_recording_retains_take_on_same_tick_output_replacement(cx: &mut gpui::TestAppContext) {
        exercise_midi_recording_terminal(cx, 0);
    }

    #[gpui::test]
    fn midi_recording_retains_take_when_input_disconnect_races_stop(cx: &mut gpui::TestAppContext) {
        exercise_midi_recording_terminal(cx, 1);
    }

    #[gpui::test]
    fn midi_recording_stop_twice_finishes_once(cx: &mut gpui::TestAppContext) {
        exercise_midi_recording_terminal(cx, 2);
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn midi_recording_worker_closure_distinguishes_unsubmitted_from_unknown_commit(
    cx: &mut gpui::TestAppContext,
) {
    use super::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
            track: view.selected_track.unwrap(),
            state: hex_project::default_instrument_state().unwrap()
        })));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let binding = Arc::new(
            MidiTakeBinding::capture(&state.project, view.selected_track.unwrap(), clip).unwrap(),
        );
        let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
            start_frame: 1,
            end_frame: 10,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }]);
        view.midi_editor.recorder.notes = Some(Arc::clone(&notes));
        view.midi_editor.recorder.binding = Some(Arc::clone(&binding));
        view.midi_editor.recorder.mode = Mode::Committing;
        view.midi_editor.recorder.pending_commit = Some(77);
        let request = Request::CommitMidiTake {
            request_id: 77,
            project_generation: view.project_generation,
            revision: state.revision,
            binding,
            notes: Arc::clone(&notes),
            expressions: Arc::from([]),
            stop_frame: 11,
        };
        view.midi_service_disconnected();
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        assert!(view.status.contains("outcome unknown"));
        assert!(Arc::ptr_eq(
            view.midi_editor.recorder.notes.as_ref().unwrap(),
            &notes
        ));
        // A retained Closed(request) subsequently proves this particular queued
        // attempt was never submitted. Only that evidence makes Retry safe.
        view.midi_take_not_submitted(&request);
        assert!(view.midi_editor.recorder.mode == Mode::Ready);
        assert!(Arc::ptr_eq(
            view.midi_editor.recorder.notes.as_ref().unwrap(),
            &notes
        ));
        view.midi_editor.recorder.mode = Mode::Committing;
        view.midi_editor.recorder.pending_commit = Some(78);
        view.midi_service_disconnected();
        view.midi_take_not_submitted(&request); // wrong attempt cannot authorize retry
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        view.toggle_midi_recording();
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        view.discard_midi_take();
        assert!(!view.midi_editor.recorder.blocks_edits());
    });
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn stopped_vst3_restore_is_admitted_and_defers_midi_take_commit_until_restored(
    cx: &mut gpui::TestAppContext,
) {
    use super::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
            track,
            state: hex_project::default_instrument_state().unwrap(),
        })));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let track = view.selected_track.unwrap();
        let binding = Arc::new(MidiTakeBinding::capture(&state.project, track, clip).unwrap());
        let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
            start_frame: 4_800,
            end_frame: 9_600,
            pitch: 64,
            channel: 0,
            velocity: 100,
        }]);
        view.midi_editor.recorder.binding = Some(binding);
        view.midi_editor.recorder.notes = Some(notes);
        view.midi_editor.recorder.stop_frame = Some(12_000);
        view.midi_editor.recorder.generation = view.project_generation;
        view.midi_editor.recorder.revision = state.revision;
        view.midi_editor.recorder.mode = Mode::Finishing;

        // While MIDI capture is still active/finishing on audio, stopped VST3
        // restore must wait (enter WaitingForEdits) so RestoreStoppedPlayback
        // is not submitted while publication_pending.recording_active() is set.
        assert!(view.midi_editor.recorder.blocks_edits());
        assert!(view.midi_editor.recorder.capture_active_on_audio());
        assert!(view.edit_pending());
        assert!(view.edit_pending_for_stopped_restore());
        assert!(!view.enqueue(Request::Edit(Command::AddMidiTrack {
            name: "blocked".into(),
        })));

        // Once Receipt::Finished drains on control (Mode::Ready), audio-side
        // capture is cleared so stopped VST3 restore is admitted even though
        // ordinary project edits remain blocked until CommitMidiTake finishes.
        view.midi_editor.recorder.mode = Mode::Ready;
        assert!(view.midi_editor.recorder.blocks_edits());
        assert!(!view.midi_editor.recorder.capture_active_on_audio());
        assert!(view.edit_pending());
        assert!(!view.edit_pending_for_stopped_restore());
        assert!(view.enqueue(Request::RestoreStoppedPlayback));
        view.audio_pub.stopped_playback_restore =
            Some(super::audio_admission::StoppedPlaybackRestore::Preparing);

        // When the audio callback finishes the take while restoration is still
        // in flight, CommitMidiTake must defer instead of hitting an unavailable
        // stop-revoked native source.
        view.commit_midi_take();
        assert_eq!(view.midi_editor.recorder.mode, Mode::Ready);
        assert!(view.midi_editor.recorder.pending_commit.is_none());
        assert!(view.midi_editor.recorder.commit_deferred_for_restore);
        assert!(view.midi_editor.recorder.needs_poll());

        // Once stopped restoration clears, the next tick automatically commits
        // the retained MIDI take.
        view.audio_pub.stopped_playback_restore = None;
        assert!(view.tick_midi_recording());
        assert_eq!(view.midi_editor.recorder.mode, Mode::Committing);
        assert!(view.midi_editor.recorder.pending_commit.is_some());
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.midi_editor.recorder.mode, Mode::Idle);
        assert!(!view.midi_editor.recorder.blocks_edits());
        let state = view.state.as_ref().unwrap();
        let committed = state.project.midi_clip(clip).unwrap();
        assert_eq!(committed.notes().len(), 1);
        assert_eq!(committed.notes()[0].pitch(), 64);
    });
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn live_midi_recording_paints_completed_and_held_notes_on_arrangement_lane(
    cx: &mut gpui::TestAppContext,
) {
    use super::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
            track,
            state: hex_project::default_instrument_state().unwrap(),
        })));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let track = view.selected_track.unwrap();
        let grid = view.resolve_input_grid().unwrap();
        let binding =
            Arc::new(MidiTakeBinding::capture_track(&state.project, track, 0, grid).unwrap());
        let origin = hex_engine::midi_capture::MidiCaptureClock {
            content_frame: 0,
            performance_frame: 0,
            loop_pass: 0,
        };
        let input = hex_engine::computer_keyboard::ComputerKeyboardInput::with_output_activation(
            Arc::new(Default::default()),
        )
        .unwrap()
        .with_recording_support()
        .unwrap();
        let source = hex_engine::midi_capture::MidiCaptureSource::Computer {
            activation: input.begin_ordered_keys_on_control().unwrap(),
            key: 0,
            press_token: 1,
        };
        let mut take = MidiTake::new(0, 192_000, origin).unwrap();
        // Completed note: pitch 60, frames 4_800..14_400.
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 4_800,
                event: hex_engine::midi_capture::MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            },
            4_800,
        )
        .unwrap();
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 14_400,
                event: hex_engine::midi_capture::MidiCaptureEvent::Off,
            },
            14_400,
        )
        .unwrap();
        // Currently held note: pitch 64, started at 19_200, not yet released.
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 2,
                performance_frame: 19_200,
                event: hex_engine::midi_capture::MidiCaptureEvent::On {
                    pitch: 64,
                    velocity: 100,
                },
            },
            19_200,
        )
        .unwrap();

        view.midi_editor.recorder.generation = view.project_generation;
        view.midi_editor.recorder.revision = state.revision;
        view.midi_editor.recorder.binding = Some(binding);
        view.midi_editor.recorder.take = Some(take);
        view.midi_editor.recorder.mode = Mode::Capturing;

        let preview = view
            .live_midi_recording_preview_for_track(track)
            .expect("live preview must be available while capturing");
        assert_eq!(preview.notes.len(), 2);
        assert_eq!(preview.notes[0], (4_800, 14_400, 60, false));
        assert_eq!(preview.notes[1].0, 19_200);
        assert_eq!(preview.notes[1].2, 64);
        assert!(preview.notes[1].3);
        cx.notify();
    });
    visual.run_until_parked();

    let clip_bounds = visual
        .debug_bounds("live-midi-recording-clip")
        .expect("live recording clip must paint on arrangement track lane");
    assert!(f32::from(clip_bounds.size.width) > 0.0);
    let note_bounds = visual
        .debug_bounds("live-midi-recording-notes")
        .expect("live recorded notes must paint inside live recording clip");
    assert!(f32::from(note_bounds.size.width) > 0.0);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn overdub_with_selected_clip_stays_open_ended_across_subsequent_clip_boundary(
    cx: &mut gpui::TestAppContext,
) {
    use super::midi_canvas::creation_tests::{fixture, pump};
    use hex_project::{BeatTime, Command, MidiNoteInsert};
    use std::sync::Arc;

    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, clip1) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::InsertInstrument {
            track,
            state: hex_project::default_instrument_state().unwrap(),
        })));
    });
    pump(&editor, &mut visual);

    // Place a second clip right after clip1 so overdubbing from clip1 hits clip2.
    let (track, clip1_end_beat) = editor.read_with(&visual, |view, _| {
        let track = view.selected_track.unwrap();
        let c1 = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.id() == clip1)
            .unwrap();
        (
            track,
            BeatTime::from_raw(c1.start().raw() + c1.length().raw()),
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::PlaceMidiClipWithNotes {
            track,
            start: clip1_end_beat,
            length: BeatTime::from_quarters(4).unwrap(),
            notes: vec![MidiNoteInsert {
                active: true,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                pitch: 67,
                channel: 0,
                velocity: 90,
            }],
        })));
    });
    pump(&editor, &mut visual);

    let (project, generation, revision, clip1_end_frame) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let end_frame = state
            .project
            .tempo_map()
            .beat_to_frame(clip1_end_beat)
            .unwrap();
        (
            Arc::clone(&state.project),
            view.project_generation,
            state.revision,
            end_frame,
        )
    });
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &Default::default(),
            Arc::new(hex_engine::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let (mut output, mut backend) = lifecycle_tests::open_output();
    let client = output.take_client().unwrap();
    let mut playback =
        hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap();
    playback.apply(hex_engine::playback::PlaybackCommand::Play);
    output
        .publication
        .control()
        .unwrap()
        .publish_with_admission_and_source_on_control(
            playback,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    backend
        .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
        .unwrap();

    editor.update(&mut visual, |view, _| {
        view.audio = Some(lifecycle_tests::audio(client));
        view.computer_keyboard.enabled = true;
        view.selected_track = Some(track);
        view.selected_clip = Some(clip1);
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
        }
        view.toggle_midi_overdub();
        assert!(view.midi_overdub_enabled());

        // Start overdubbing with clip1 selected via transport record path (explicit track).
        view.toggle_midi_recording_for_track(Some(track));
        assert_eq!(view.midi_editor.recorder.mode, Mode::Preparing);
        let binding = view
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .expect("overdub binding");
        assert_eq!(
            binding.end_frame(),
            hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            "overdubbing with a selected clip must stay open-ended past clip1_end_frame ({clip1_end_frame}) so crossing into clip2 never auto-finishes or cuts off held notes"
        );
        // Verify a note held across clip1_end_frame into clip2 survives un-truncated and merges both clips.
        let sustained_start = clip1_end_frame / 2;
        let sustained_end = clip1_end_frame + 24_000;
        let cmd = hex_session::midi_recording::finish_take(
            &project,
            binding,
            &[RecordedMidiNote {
                start_frame: sustained_start,
                end_frame: sustained_end,
                pitch: 64,
                channel: 0,
                velocity: 100,
            }],
            sustained_end + 1_000,
        )
        .unwrap()
        .unwrap();
        let Command::PlaceMidiClipWithNotes { notes, .. } = cmd else {
            panic!("expected merged clip command across clip1 and clip2");
        };
        let held_note = notes
            .iter()
            .find(|n| n.pitch == 64)
            .expect("sustained held note must be present");
        let expected_end_beat = project.tempo_map().frame_to_beat(sustained_end).unwrap();
        let expected_start_beat = project.tempo_map().frame_to_beat(sustained_start).unwrap();
        assert_eq!(
            held_note.start.raw() + held_note.duration.raw(),
            expected_end_beat.raw(),
            "held note must extend through release past clip1 boundary ({expected_start_beat:?}..{expected_end_beat:?})"
        );
        assert!(
            notes.iter().any(|n| n.pitch == 67),
            "existing clip2 notes must be preserved in merged overdub clip"
        );
        view.finish_midi_recording();
        view.cancel_computer_keyboard();
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
        }
        // Also verify toggle_midi_recording() (no explicit track) stays open-ended.
        view.toggle_midi_recording();
        assert_eq!(
            view.midi_editor.recorder.mode,
            Mode::Preparing,
            "{:?}",
            view.error
        );
        let binding = view
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .expect("overdub binding");
        assert_eq!(
            binding.end_frame(),
            hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            "toggle_midi_recording with overdub and selected clip must stay open-ended"
        );
        view.finish_midi_recording();
        view.cancel_computer_keyboard();
        view.audio.as_mut().unwrap().control.close();
        view.audio = None;
    });
    backend.close();
}
