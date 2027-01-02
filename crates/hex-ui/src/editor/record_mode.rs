//! Transport recording orchestration (normal record + persistent MIDI,
//! automation, and overdub flags) and unified track arming.
mod pre_roll;
use super::{EditorMode, EditorView};
use hex_project::{Project, Track, TrackId};
pub(super) use pre_roll::AfterCount;
use std::sync::{Arc, Weak, atomic::Ordering::Acquire};

pub(super) const MISSED_INPUT_PUNCH: &str =
    "audio input was not ready at the punch · arm the track before recording";

/// A take keeps the exact applied source. Only an audio-equivalent comparison
/// can relate an older preparation revision to the current authored project.
pub(super) fn recording_source_is_current(
    state: &hex_session::service::ViewState,
    generation: u64,
    context: hex_engine::AudioSourceContext,
) -> bool {
    context.project_generation == generation
        && (context.editor_revision == state.revision
            || state.audio_authoring_revision(context) == Some(state.revision))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrackRecordKind {
    Midi,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureArm {
    Session,
    Single(TrackId, TrackRecordKind),
    Paired { midi: TrackId, audio: TrackId },
    Multiple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaptureAttemptKey {
    generation: u64,
    revision: u64,
    transport_epoch: u64,
    arm: CaptureArm,
    step_enabled: bool,
    worker_owned: bool,
    monitor_retiring: bool,
}

struct TrackArm {
    target: (u64, TrackId),
    locked: bool,
}

impl TrackArm {
    fn new(generation: u64, track: TrackId) -> Self {
        Self {
            target: (generation, track),
            locked: false,
        }
    }
}

pub(super) struct RecordMode {
    pre_roll: bool,
    count_in: Option<pre_roll::CountIn>,
    /// Persistent normal record toggle: can be enabled even when zero tracks are
    /// armed; capture starts automatically once playback is running and a track
    /// is armed.
    normal_record: bool,
    /// Persistent MIDI record flag (defaults ON): MIDI recording is enabled only
    /// while both normal record and this flag are enabled.
    midi_record: bool,
    /// Persistent automation flag. Writing also requires normal record, but no track arm.
    automation_record: bool,
    /// Persistent MIDI overdub toggle: when enabled, recording over an existing
    /// MIDI clip merges new notes into it; when disabled, recording replaces the
    /// covered time range with a new clip.
    midi_overdub: bool,
    /// Unified armed arrangement tracks (scoped by `project_generation`).
    armed_tracks: Vec<TrackArm>,
    /// The weak reference pins the snapshot identity without retaining its contents.
    armed_project: Weak<Project>,
    first_midi: Option<(u64, TrackId)>,
    /// Prevents repeating the same failed capture-start check on every tick until
    /// arming, transport, revision, or MIDI input state changes.
    blocked_capture_attempt: Option<CaptureAttemptKey>,
    /// Wait for any pending edit publication before starting playback.
    pending_play_for_record: bool,
}

impl Default for RecordMode {
    fn default() -> Self {
        Self {
            pre_roll: false,
            count_in: None,
            normal_record: false,
            midi_record: true,
            automation_record: false,
            midi_overdub: false,
            armed_tracks: Vec::new(),
            armed_project: Weak::new(),
            first_midi: None,
            blocked_capture_attempt: None,
            pending_play_for_record: false,
        }
    }
}

impl RecordMode {
    pub(super) fn normal_record_enabled(&self) -> bool {
        self.normal_record
    }

    pub(super) fn pending_play_for_record(&self) -> bool {
        self.pending_play_for_record || self.count_in.is_some()
    }

    pub(super) fn set_normal_record(&mut self, enabled: bool) {
        self.normal_record = enabled;
        self.blocked_capture_attempt = None;
        if !enabled {
            self.pending_play_for_record = false;
        }
    }

    /// End the current transport attempt without changing the user’s Record switch.
    pub(super) fn end_record_attempt(&mut self) {
        self.blocked_capture_attempt = None;
        self.pending_play_for_record = false;
    }

    pub(super) fn disarm_normal_record(&mut self) -> bool {
        self.end_record_attempt();
        let was_enabled = self.normal_record;
        self.normal_record = false;
        was_enabled
    }

    pub(super) fn midi_record_enabled(&self) -> bool {
        self.midi_record
    }

    pub(super) fn set_midi_record(&mut self, enabled: bool) {
        self.midi_record = enabled;
        self.blocked_capture_attempt = None;
    }

    pub(super) fn automation_record_enabled(&self) -> bool {
        self.automation_record
    }

    pub(super) fn set_automation_record(&mut self, enabled: bool) {
        self.automation_record = enabled;
    }

    pub(super) fn midi_overdub_enabled(&self) -> bool {
        self.midi_overdub
    }

    pub(super) fn set_midi_overdub(&mut self, enabled: bool) {
        self.midi_overdub = enabled;
    }

    pub(super) fn is_armed(&self, generation: u64, track: TrackId) -> bool {
        self.armed_tracks
            .iter()
            .any(|arm| arm.target == (generation, track))
    }

    pub(super) fn arm_locked(&self, generation: u64, track: TrackId) -> bool {
        self.armed_tracks
            .iter()
            .any(|arm| arm.target == (generation, track) && arm.locked)
    }

    pub(super) fn armed_tracks_for(&self, generation: u64) -> impl Iterator<Item = TrackId> + '_ {
        self.armed_tracks
            .iter()
            .filter(move |arm| arm.target.0 == generation)
            .map(|arm| arm.target.1)
    }

    pub(super) fn has_armed_tracks(&self, generation: u64) -> bool {
        self.armed_tracks
            .iter()
            .any(|arm| arm.target.0 == generation)
    }

    fn reconcile(
        &mut self,
        generation: u64,
        project: &Arc<Project>,
        replaced: bool,
    ) -> Option<(u64, TrackId)> {
        if replaced {
            self.normal_record = false;
            self.pending_play_for_record = false;
            self.armed_tracks.clear();
        }
        self.blocked_capture_attempt = None;
        self.first_midi = None;
        let mut first_audio = None;
        self.armed_tracks.retain(|arm| {
            let (owner, id) = arm.target;
            if owner != generation {
                return false;
            }
            let Some(track) = project.track(id).filter(|track| !track.is_group()) else {
                return false;
            };
            match classify_track(track) {
                TrackRecordKind::Midi => &mut self.first_midi,
                TrackRecordKind::Audio => &mut first_audio,
            }
            .get_or_insert((owner, id));
            true
        });
        self.armed_project = if self.armed_tracks.is_empty() {
            Weak::new()
        } else {
            Arc::downgrade(project)
        };
        first_audio
    }

    fn first_armed_instrument(&self, generation: u64, project: &Project) -> Option<TrackId> {
        if std::ptr::eq(self.armed_project.as_ptr(), project) {
            return self
                .first_midi
                .filter(|(owner, _)| *owner == generation)
                .map(|(_, id)| id);
        }
        // Incoming controller events can route against a newer snapshot
        // before its arms have been reconciled.
        self.armed_tracks_for(generation)
            .find(|id| project.track(*id).is_some_and(|t| t.instrument().is_some()))
    }
}

pub(super) const ARRANGEMENT_INPUTS: &str = "arm at most one audio track and one midi track in arrangement · use scene recording for multiple interface pairs";

/// Classify a hybrid track for normal recording: tracks with an instrument record
/// MIDI; tracks without an instrument record audio.
pub(super) fn classify_track(track: &Track) -> TrackRecordKind {
    if track.instrument().is_some() {
        TrackRecordKind::Midi
    } else {
        TrackRecordKind::Audio
    }
}

impl EditorView {
    pub(super) fn is_track_armed(&self, track: TrackId) -> bool {
        self.recording.mode.is_armed(self.project_generation, track)
            || self
                .recording
                .audio
                .is_audio_armed(self.project_generation, track)
    }

    pub(super) fn midi_record_enabled(&self) -> bool {
        self.recording.mode.midi_record_enabled()
    }

    pub(super) fn midi_record_label(&self) -> &'static str {
        if self.recording.mode.midi_record_enabled() {
            "midi record on · record midi while record is active"
        } else {
            "midi record off · click to enable midi recording"
        }
    }

    pub(super) fn toggle_midi_record(&mut self) {
        let next = !self.recording.mode.midi_record_enabled();
        self.recording.mode.set_midi_record(next);
        if !next {
            if self.midi_editor.recorder.blocks_edits() {
                self.toggle_midi_recording();
            }
            self.status = "midi record disabled".into();
        } else {
            self.status = if self.normal_record_active() {
                "midi record enabled"
            } else {
                "midi record enabled · press record to record midi"
            }
            .into();
            if self.recording.mode.normal_record_enabled() {
                self.try_begin_normal_record_capture();
            }
        }
        self.wake_poll();
    }

    pub(super) fn automation_record_enabled(&self) -> bool {
        self.recording.mode.automation_record_enabled()
    }

    pub(super) fn automation_record_armed(&self) -> bool {
        self.recording.mode.normal_record_enabled()
            && self.automation_record_enabled()
            && self.count_remaining().is_none()
    }

    pub(super) fn automation_record_active(&self) -> bool {
        self.automation_record_armed()
            && self.desired_playing(true)
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire))
    }

    pub(super) fn midi_overdub_enabled(&self) -> bool {
        self.recording.mode.midi_overdub_enabled()
    }

    pub(super) fn midi_overdub_label(&self) -> &'static str {
        if self.recording.mode.midi_overdub_enabled() {
            "midi overdub on · merge new notes into existing clips"
        } else {
            "midi overdub · merge new notes into existing clips instead of replacing"
        }
    }

    pub(super) fn toggle_midi_overdub(&mut self) {
        let next = !self.recording.mode.midi_overdub_enabled();
        self.recording.mode.set_midi_overdub(next);
        self.status = if next {
            "midi overdub enabled · new recordings merge into existing clips"
        } else {
            "midi overdub disabled · new recordings replace existing clips"
        }
        .into();
        self.wake_poll();
    }

    pub(super) fn normal_record_active(&self) -> bool {
        self.recording.mode.normal_record_enabled()
            || self.recording.audio.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
    }

    pub(super) fn normal_record_label(&self) -> &'static str {
        if self.recording.audio.blocks_edits() {
            return self.recording.audio.label();
        }
        if self.midi_editor.recorder.blocks_edits() {
            return self.midi_editor.recorder.label();
        }
        if self.recording.mode.normal_record_enabled() {
            return if self.automation_record_armed()
                || self.mode == EditorMode::Session
                || self.has_any_armed_track()
            {
                "record mode on · click to disable"
            } else {
                "record mode on · arm a track to record"
            };
        }
        "record automation or record audio or midi into armed tracks · `"
    }

    fn has_any_armed_track(&self) -> bool {
        self.recording
            .mode
            .has_armed_tracks(self.project_generation)
            || self
                .recording
                .audio
                .armed_track_for(self.project_generation)
                .is_some()
    }

    pub(super) fn automation_record_label(&self) -> &'static str {
        if self.automation_record_armed() {
            "automation record on · write during playback"
        } else if self.automation_record_enabled() {
            "automation record on · enable record to write during playback"
        } else {
            "automation record off · click to enable automation recording"
        }
    }

    /// A MIDI take owns its notes. During audio capture an explicit instrument
    /// selection takes precedence over the armed destination’s implicit input.
    pub(super) fn live_midi_target_track(&self, project: &Project) -> Option<TrackId> {
        if let Some(track) = self.midi_editor.recorder.target_track() {
            return Some(track);
        }
        let focus = self
            .time_selection_monitor()
            .map_or(self.selected_track, |gesture| gesture.monitor_track);
        if let Some(selected) = focus
            && project.track(selected).is_some_and(|track| {
                track.instrument().is_some_and(|instrument| {
                    self.is_track_armed(selected)
                        || (self.recording.audio.capture_active_on_audio()
                            && !instrument.bypassed()
                            && track.input_monitoring() != hex_project::InputMonitoring::Off)
                })
            })
        {
            return Some(selected);
        }
        self.recording
            .mode
            .first_armed_instrument(self.project_generation, project)
            .or_else(|| {
                let destination = self
                    .recording
                    .audio
                    .armed_track_for(self.project_generation)?;
                if focus != Some(destination) && !self.recording.audio.capture_active_on_audio() {
                    return None;
                }
                let mut instruments = super::track_io::audio_inputs(project, destination)
                    .filter_map(|(source, _)| {
                        let hex_project::RoutingOwner::Track(id) = source else {
                            return None;
                        };
                        let track = project.track(id)?;
                        (track.input_monitoring() != hex_project::InputMonitoring::Off
                            && !track.instrument()?.bypassed())
                        .then_some(id)
                    });
                // A mix of instruments has no implicit keyboard owner.
                let first = instruments.next()?;
                instruments.all(|id| id == first).then_some(first)
            })
            .or(focus)
    }

    pub(super) fn reconcile_record_arms(&mut self, project: &Arc<Project>, replaced: bool) {
        let audio = self
            .recording
            .mode
            .reconcile(self.project_generation, project, replaced);
        self.recording.audio.reconcile_audio_arm(project, replaced);
        self.recording.audio.set_armed_track(audio);
    }

    pub(super) fn release_unlocked_arms(&mut self) {
        let mode = &mut self.recording.mode;
        let before = mode.armed_tracks.len();
        mode.armed_tracks.retain(|arm| arm.locked);
        if before != mode.armed_tracks.len() {
            let audio = self
                .state
                .as_ref()
                .and_then(|state| mode.reconcile(self.project_generation, &state.project, false));
            self.recording.audio.set_armed_track(audio);
            self.recording.audio.mark_paused_input_target_changed();
        }
    }

    pub(super) fn toggle_track_arm_lock(&mut self, track: TrackId, generation: u64) {
        if generation != self.project_generation {
            return;
        }
        // Locking an already armed track changes only what happens at Stop.
        // A new arm goes through the same admission checks as a normal click.
        if !self.recording.mode.is_armed(generation, track) {
            self.toggle_track_arm(track, generation, true);
        }
        if let Some(arm) = self
            .recording
            .mode
            .armed_tracks
            .iter_mut()
            .find(|arm| arm.target == (generation, track))
        {
            arm.locked = !arm.locked;
            self.status = if arm.locked {
                "record arm locked · stays armed after stop"
            } else {
                "record arm unlocked · disarms on stop"
            }
            .into();
        }
    }

    pub(super) fn toggle_track_arm(&mut self, track: TrackId, generation: u64, additive: bool) {
        if generation != self.project_generation {
            return;
        }
        if self.recording.audio.blocks_edits() {
            self.error = Some("finish the audio recording before changing its armed track".into());
            return;
        }
        if self.midi_editor.recorder.blocks_edits() {
            self.error = Some("finish recording before changing armed tracks".into());
            return;
        }
        let Some(project) = self
            .state
            .as_ref()
            .map(|state| std::sync::Arc::clone(&state.project))
        else {
            return;
        };
        let Some(track_ref) = project.track(track).filter(|t| !t.is_group()) else {
            self.error = Some("recording requires an ordinary resident arrangement track".into());
            return;
        };
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            self.error = Some("verified streaming is playback only · reopen the project in resident mode to record".into());
            return;
        }
        let mode = &mut self.recording.mode;
        let armed = mode.is_armed(generation, track);
        if armed && (additive || mode.armed_tracks.len() == 1 || mode.arm_locked(generation, track))
        {
            mode.armed_tracks
                .retain(|arm| arm.target != (generation, track));
        } else {
            if !additive {
                mode.armed_tracks.clear();
            }
            mode.armed_tracks.push(TrackArm::new(generation, track));
        }
        let audio = mode.reconcile(generation, &project, false);
        self.recording.audio.set_armed_track(audio);
        self.recording.audio.mark_paused_input_target_changed();
        let now_armed = mode.is_armed(generation, track);
        self.status = if now_armed {
            match classify_track(track_ref) {
                TrackRecordKind::Midi => "track armed for midi recording",
                TrackRecordKind::Audio => "track armed for audio recording",
            }
        } else {
            "track disarmed"
        }
        .into();
        self.error = None;
        self.wake_poll();
    }

    pub(super) fn toggle_automation_record(&mut self) {
        let next = !self.recording.mode.automation_record_enabled();
        if !next {
            self.finish_automation_pass_before_stop();
        }
        self.recording.mode.set_automation_record(next);
        if next {
            self.status = if self.automation_record_armed() {
                "automation record enabled · move controls during playback"
            } else {
                "automation record enabled · turn on record to write"
            }
            .into();
        } else {
            self.disarm_automation_record_idle_targets();
            self.status = "automation record disabled".into();
        }
        self.wake_poll();
    }

    pub(super) fn disarm_normal_record(&mut self) {
        if self.session_grid.cell_recording.is_none() {
            self.cancel_pre_roll();
        }
        if self.automation_record_armed() {
            self.finish_automation_pass_before_stop();
        }
        self.recording.mode.disarm_normal_record();
        self.disarm_automation_record_idle_targets();
    }

    pub(super) fn toggle_normal_record(&mut self) {
        self.wake_poll();
        // Turning normal record OFF stops/finishes any active normal recording and
        // leaves the midi, automation, and overdub flags unchanged.
        if self.recording.audio.capture_active_on_audio() {
            self.disarm_normal_record();
            self.finish_midi_recording();
            self.toggle_audio_recording();
            return;
        }
        if self.midi_editor.recorder.blocks_edits() {
            self.disarm_normal_record();
            self.toggle_midi_recording();
            return;
        }
        if self.recording.audio.blocks_edits() {
            return;
        }
        if self.recording.mode.normal_record_enabled() {
            self.disarm_normal_record();
            self.status = "record mode disabled".into();
            return;
        }

        if self.count_remaining().is_some() {
            self.error = Some("finish the current pre-roll first".into());
            return;
        }

        // Reject the whole combination before triggering Play, starting
        // a count-in, or moving an already rolling transport.
        if self.mode == EditorMode::Arrangement
            && self.state.as_ref().is_some_and(|s| {
                self.capture_attempt(&s.project, s.revision, 0)
                    .is_some_and(|a| a.arm == CaptureArm::Multiple)
            })
        {
            self.error = Some(ARRANGEMENT_INPUTS.into());
            return;
        }
        // Normal record mode can always be armed, even when zero tracks are armed;
        // automation alone can record without an armed track.
        // Neither MIDI record nor automation record is auto-enabled here.
        self.recording.mode.set_normal_record(true);
        self.error = None;

        let has_target = self.automation_record_armed()
            || self.mode == EditorMode::Session
            || self.has_any_armed_track();
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        if playing {
            if has_target && self.begin_count(AfterCount::Punch) {
                if self.arrangement_punch().is_some() {
                    self.try_begin_normal_record_capture();
                }
                return;
            }
            self.try_begin_normal_record_capture();
            if !self.recording.audio.blocks_edits()
                && !self.midi_editor.recorder.blocks_edits()
                && self.error.is_none()
            {
                self.status = if has_target {
                    "record mode on"
                } else {
                    "record mode on · arm a track to record"
                }
                .into();
            }
        } else if self.start_playback_on_record_enabled() {
            if !self.persistence.opening_project && !self.persistence.close_prompt_open {
                if self.audio.is_some() {
                    if self.edit_pending()
                        || self.audio_pub.pending_playback.is_some()
                        || !self.audio_pub.playback_candidates.is_empty()
                    {
                        self.recording.mode.pending_play_for_record = true;
                    } else {
                        self.toggle_play();
                    }
                } else if has_target {
                    self.recording.mode.disarm_normal_record();
                    self.error = Some("audio output is unavailable".into());
                    return;
                }
            }
            if self.recording.mode.normal_record_enabled() {
                self.status = if has_target {
                    "starting playback for recording"
                } else {
                    "record mode on · arm a track to record"
                }
                .into();
            }
        } else {
            self.status = if has_target {
                "record mode armed · press play to record"
            } else {
                "record mode armed · arm a track and press play"
            }
            .into();
        }
    }

    pub(in crate::editor) fn starting_arrangement_input(&self) -> bool {
        self.recording.mode.normal_record_enabled()
            && self.armed_interface().is_some()
            && self.state.as_ref().is_some_and(|s| {
                self.capture_attempt(&s.project, s.revision, 0)
                    .is_some_and(|attempt| {
                        matches!(
                            attempt.arm,
                            CaptureArm::Single(_, TrackRecordKind::Audio)
                                | CaptureArm::Paired { .. }
                        )
                    })
            })
    }

    pub(in crate::editor) fn starting_arrangement_midi(&self) -> bool {
        self.mode == EditorMode::Arrangement
            && self.recording.mode.normal_record_enabled()
            && self.state.as_ref().is_some_and(|s| {
                self.capture_attempt(&s.project, s.revision, 0)
                    .is_some_and(|attempt| {
                        matches!(attempt.arm, CaptureArm::Single(_, TrackRecordKind::Midi))
                            && !attempt.step_enabled
                            && attempt.worker_owned
                    })
            })
    }

    pub(super) fn try_begin_normal_record_capture(&mut self) -> bool {
        // A console cell keeps the inputs until its own take is done.
        if !self.recording.mode.normal_record_enabled()
            || (self.count_remaining().is_some()
                && !(self.arrangement_punch().is_some()
                    && (self.starting_arrangement_midi() || self.starting_arrangement_input())))
            || self.session_grid.cell_recording.is_some()
            || self.recording.audio.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(status) = self.audio_status() else {
            return false;
        };
        if status.device_fault.load(Acquire) || status.render_fault.load(Acquire) {
            return false;
        }
        // The output may still report playing while it drains a Stop.
        if !status.playing.load(Acquire) || !self.desired_playing(true) {
            return false;
        }
        let revision = state.revision;
        let source_ready = status.recording_source().is_some_and(|source| {
            recording_source_is_current(state, self.project_generation, source.context)
        });
        if !source_ready {
            return false;
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.edit_pending()
            || self.persistence.audio_batch.is_some()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
            || self.recording.gain.has_retained_take()
            || self.recording.take_recovery.unresolved()
        {
            return false;
        }

        let Some(attempt_key) = self.capture_attempt(
            &state.project,
            revision,
            status.transport_epoch.load(Acquire),
        ) else {
            return false;
        };
        if self.recording.mode.blocked_capture_attempt == Some(attempt_key) {
            return false;
        }
        let (midi, audio) = match attempt_key.arm {
            CaptureArm::Session => (None, None),
            CaptureArm::Single(track, TrackRecordKind::Midi) => (Some(track), None),
            CaptureArm::Single(track, TrackRecordKind::Audio) => (None, Some(track)),
            CaptureArm::Paired { midi, audio } => (Some(midi), Some(audio)),
            CaptureArm::Multiple => {
                self.error = Some(ARRANGEMENT_INPUTS.into());
                self.recording.mode.blocked_capture_attempt = Some(attempt_key);
                return true;
            }
        };

        let record_midi = midi.is_some() || attempt_key.arm == CaptureArm::Session;
        if record_midi && (attempt_key.step_enabled || !attempt_key.worker_owned) {
            self.error =
                Some("finish pending edits and use resident playback before recording midi".into());
            self.recording.mode.blocked_capture_attempt = Some(attempt_key);
            return true;
        }
        if let Some(destination) = audio {
            if !super::audio_recording::NATIVE_RECORDING_SUPPORTED {
                self.error = Some("audio recording requires macos arm64 or windows x64".into());
                self.recording.mode.blocked_capture_attempt = Some(attempt_key);
                return true;
            }
            if self.armed_interface() == Some(destination) {
                let holding = self.session_grid.cell_start.is_some();
                let late = holding && status.performance_frame.load(Acquire) != 0;
                match self.interface_ready() {
                    Ok(true) if !late => {}
                    Ok(false) if !late && (holding || self.arrangement_punch().is_some()) => {
                        let waiting = "preparing audio input";
                        if self.status == waiting {
                            return false;
                        }
                        self.status = waiting.into();
                        return true;
                    }
                    // Preserve the cancelable binding while the old monitor still
                    // owns this input. Never prepare a MIDI partner in this state.
                    Ok(false)
                        if !late
                            && !record_midi
                            && self.recording.audio.paused_monitor_pending() => {}
                    result => {
                        self.disarm_normal_record();
                        self.error = Some(
                            result
                                .err()
                                .unwrap_or_else(|| MISSED_INPUT_PUNCH.into())
                                .into(),
                        );
                        return true;
                    }
                }
            }
            // The recorder pins the applied graph until Stop. Give a newly
            // selected keyboard time to connect before pinning the graph,
            // or its preparation would be refused as an edit during capture.
            if !record_midi
                && let Some((generation, source, _)) = self.controller_target()
                && super::track_io::audio_inputs(&state.project, destination)
                    .any(|(owner, _)| owner == hex_project::RoutingOwner::Track(source))
            {
                let keys = &self.recording.computer_keyboard;
                let hardware = self.controller_wants_live_notes() && !keys.hardware_retry_blocked;
                if (hardware || (keys.enabled && !keys.suspended))
                    && (!keys.prepared
                        || !keys.target.is_some_and(|(owner, _, track)| {
                            owner == generation && track == source
                        })
                        || (hardware && !self.controller_capture_ready())
                        || self.audio_publication_pending())
                {
                    let waiting = "preparing keyboard for track recording";
                    if self.status != waiting {
                        self.status = waiting.into();
                        return true;
                    }
                    return false;
                }
            }
            if attempt_key.monitor_retiring {
                self.error = Some("wait for software monitoring to finish stopping".into());
                self.recording.mode.blocked_capture_attempt = Some(attempt_key);
                return true;
            }
        }

        self.recording.mode.blocked_capture_attempt = None;
        if record_midi {
            self.toggle_midi_recording_for_track(midi);
            if self.midi_editor.recorder.preparing() {
                self.midi_editor.recorder.paired_audio = audio;
                // An already monitored input can be armed in this same
                // gesture, before another key or audio quantum arrives.
                if midi.is_some() && (audio.is_none() || audio == self.armed_interface()) {
                    self.tick_midi_recording();
                }
            }
        } else {
            self.toggle_audio_recording();
        }
        if !self.recording.audio.blocks_edits() && !self.midi_editor.recorder.blocks_edits() {
            self.recording.mode.blocked_capture_attempt = Some(attempt_key);
        }
        true
    }

    // Capture the same prerequisites used by the checks above so a
    // temporary refusal expires as soon as that prerequisite changes.
    fn capture_attempt(
        &self,
        project: &Project,
        revision: u64,
        transport_epoch: u64,
    ) -> Option<CaptureAttemptKey> {
        let generation = self.project_generation;
        let midi_enabled = self.midi_record_enabled();
        let routed_audio = self
            .recording
            .audio
            .armed_track_for(generation)
            .is_some_and(|id| super::track_io::audio_inputs(project, id).next().is_some());
        let arm = if self.mode == EditorMode::Session && !routed_audio {
            if !midi_enabled {
                return None;
            }
            CaptureArm::Session
        } else {
            let eligible = |id| {
                project
                    .track(id)
                    .filter(|t| !t.is_group())
                    .filter(|t| midi_enabled || classify_track(t) != TrackRecordKind::Midi)
            };
            let mut armed = self
                .recording
                .mode
                .armed_tracks_for(generation)
                .filter_map(eligible);
            let first = armed.next().or_else(|| {
                self.recording
                    .audio
                    .armed_track_for(generation)
                    .and_then(eligible)
            })?;
            match armed.next() {
                None => CaptureArm::Single(first.id(), classify_track(first)),
                Some(second)
                    if armed.next().is_none()
                        && classify_track(first) != classify_track(second) =>
                {
                    let (midi, audio) = if classify_track(first) == TrackRecordKind::Midi {
                        (first, second)
                    } else {
                        (second, first)
                    };
                    CaptureArm::Paired {
                        midi: midi.id(),
                        audio: audio.id(),
                    }
                }
                Some(_) => CaptureArm::Multiple,
            }
        };
        let midi = matches!(
            arm,
            CaptureArm::Session
                | CaptureArm::Paired { .. }
                | CaptureArm::Single(_, TrackRecordKind::Midi)
        );
        Some(CaptureAttemptKey {
            generation,
            revision,
            transport_epoch,
            arm,
            step_enabled: midi && self.midi_editor.step.enabled,
            worker_owned: midi && self.worker_owns_keyboard_publication(),
            monitor_retiring: matches!(
                arm,
                CaptureArm::Single(_, TrackRecordKind::Audio) | CaptureArm::Paired { .. }
            ) && self.recording.audio.waiting_for_monitor_retirement(),
        })
    }

    fn try_start_pending_record_playback(&mut self) -> bool {
        if !self.recording.mode.pending_play_for_record {
            return false;
        }
        if !self.recording.mode.normal_record_enabled()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            self.recording.mode.pending_play_for_record = false;
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(status) = self.audio_status() else {
            self.recording.mode.pending_play_for_record = false;
            return false;
        };
        if status.device_fault.load(Acquire) || status.render_fault.load(Acquire) {
            self.recording.mode.pending_play_for_record = false;
            return false;
        }
        if status.playing.load(Acquire) {
            self.recording.mode.pending_play_for_record = false;
            return false;
        }
        let source_ready = status.recording_source().is_some_and(|source| {
            recording_source_is_current(state, self.project_generation, source.context)
        });
        if !source_ready
            || self.edit_pending()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
        {
            return false;
        }
        self.recording.mode.pending_play_for_record = false;
        self.toggle_play();
        true
    }

    pub(super) fn tick_record_mode(&mut self) -> bool {
        let changed = self.tick_count();
        let started_play = self.try_start_pending_record_playback();
        self.try_begin_normal_record_capture() || started_play || changed
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, px};
    use hex_project::{Command, Created, Editor, Project};
    use std::sync::Arc;

    fn hybrid_project() -> (Project, TrackId, TrackId, TrackId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(audio_track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("audio track")
        };
        let Created::Track(midi_track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("midi track")
        };
        let vector = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: midi_track,
                    state: vector,
                },
            ))
            .unwrap();
        let Created::Track(second_audio) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio 2".into(),
            }))
            .unwrap()
        else {
            panic!("second audio track")
        };
        (
            editor.project().clone(),
            audio_track,
            midi_track,
            second_audio,
        )
    }

    #[test]
    fn armed_target_belongs_only_to_the_reconciled_snapshot_and_generation() {
        let (project, audio, midi, _) = hybrid_project();
        let project = Arc::new(project);
        let mut arms = super::RecordMode {
            armed_tracks: vec![TrackArm::new(1, audio), TrackArm::new(1, midi)],
            ..Default::default()
        };
        assert_eq!(arms.reconcile(1, &project, false), Some((1, audio)));
        for _ in 0..1000 {
            assert_eq!(arms.first_armed_instrument(1, &project), Some(midi));
        }
        assert_eq!(arms.first_armed_instrument(2, &project), None);
        let incoming = Project::new(48_000).unwrap();
        assert_eq!(arms.first_armed_instrument(1, &incoming), None);
        arms.armed_tracks.pop();
        arms.reconcile(1, &project, false);
        assert_eq!(arms.first_armed_instrument(1, &project), None);
        arms.armed_tracks[0].locked = true;
        assert_eq!(arms.reconcile(1, &project, true), None);
        assert!(!arms.has_armed_tracks(1));
    }

    #[test]
    fn hybrid_track_classification_follows_instrument_presence() {
        let (project, audio_track, midi_track, _) = hybrid_project();
        assert_eq!(
            classify_track(project.track(audio_track).unwrap()),
            TrackRecordKind::Audio
        );
        assert_eq!(
            classify_track(project.track(midi_track).unwrap()),
            TrackRecordKind::Midi
        );
    }

    #[gpui::test]
    fn routed_audio_arm_keeps_its_arrangement_target_in_the_console(cx: &mut TestAppContext) {
        let (project, audio, instrument, destination) = hybrid_project();
        let mut edits = hex_project::Editor::new(project, 8).unwrap();
        for source in [audio, instrument] {
            edits
                .execute(Command::from(
                    hex_project::RoutingCommand::AssignTrackAudioInput {
                        destination,
                        source: Some(hex_project::RoutingOwner::Track(source)),
                    },
                ))
                .unwrap();
            let (_, editor) = super::super::rendered_test_fixture::editor_window(
                cx,
                edits.project().clone(),
                Arc::default(),
            );
            editor.update(cx, |view, _| {
                view.toggle_track_arm(destination, view.project_generation, false);
                let state = Arc::clone(view.state.as_ref().unwrap());
                view.selected_track = Some(destination);
                assert_eq!(
                    view.live_midi_target_track(&state.project),
                    Some(if source == instrument {
                        instrument
                    } else {
                        destination
                    }),
                    "an audio arm should keep its instrument input playable"
                );
                for mode in [EditorMode::Arrangement, EditorMode::Session] {
                    view.mode = mode;
                    for midi in [false, true] {
                        view.recording.mode.set_midi_record(midi);
                        assert_eq!(
                            view.capture_attempt(&state.project, state.revision, 7)
                                .map(|key| key.arm),
                            Some(CaptureArm::Single(destination, TrackRecordKind::Audio))
                        );
                    }
                }
            });
        }
    }

    #[gpui::test]
    fn blocked_attempt_expires_on_step_exit_without_a_transport_change(cx: &mut TestAppContext) {
        let (project, audio, midi, other) = hybrid_project();
        let (_, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        editor.update(cx, |view, _| {
            let state = Arc::clone(view.state.as_ref().unwrap());
            let attempt =
                |view: &EditorView| view.capture_attempt(&state.project, state.revision, 7);
            view.mode = EditorMode::Arrangement;
            view.recording.mode.armed_tracks = vec![TrackArm::new(view.project_generation, midi)];
            view.midi_editor.step.enabled = true;
            let blocked = attempt(view).unwrap();
            assert_eq!(blocked.arm, CaptureArm::Single(midi, TrackRecordKind::Midi));
            assert_eq!(attempt(view), Some(blocked));
            view.midi_editor.step.enabled = false;
            assert_ne!(attempt(view), Some(blocked));
            view.recording
                .mode
                .armed_tracks
                .push(TrackArm::new(view.project_generation, audio));
            assert_eq!(
                attempt(view).unwrap().arm,
                CaptureArm::Paired { midi, audio }
            );
            view.recording.mode.armed_tracks.reverse();
            assert_eq!(
                attempt(view).unwrap().arm,
                CaptureArm::Paired { midi, audio }
            );
            view.recording.mode.set_midi_record(false);
            assert_eq!(
                attempt(view).unwrap().arm,
                CaptureArm::Single(audio, TrackRecordKind::Audio)
            );
            view.recording.mode.set_midi_record(true);
            view.recording
                .mode
                .armed_tracks
                .push(TrackArm::new(view.project_generation, other));
            assert_eq!(attempt(view).unwrap().arm, CaptureArm::Multiple);
            view.recording.mode.armed_tracks.remove(1);
            assert_eq!(attempt(view).unwrap().arm, CaptureArm::Multiple);
            view.mode = EditorMode::Session;
            assert_eq!(attempt(view).unwrap().arm, CaptureArm::Session);
        });
    }

    #[gpui::test]
    fn unsupported_linear_arms_do_not_start_or_interrupt_transport(cx: &mut TestAppContext) {
        use hex_project::TrackCommand;
        let mut f =
            super::super::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
                for name in ["input one", "input two"] {
                    edit(Command::from(TrackCommand::AddTrack { name: name.into() }));
                }
            });
        let editor = f.editor.clone();
        editor.update(cx, |v, _| {
            v.mode = EditorMode::Arrangement;
            v.settings.playback.preferences.start_playback_on_record = true;
            let ids = v
                .state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .iter()
                .filter(|t| t.instrument().is_none())
                .map(|t| t.id())
                .collect::<Vec<_>>();
            v.toggle_track_arm(ids[0], v.project_generation, false);
            v.toggle_track_arm(ids[1], v.project_generation, true);
            v.toggle_normal_record();
            assert!(!v.recording.mode.normal_record_enabled());
            assert!(!v.desired_playing(false));
            assert!(v.error.as_ref().is_some_and(|e| e.contains("one audio")));
        });
        f.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |v, _| {
            assert!(!v.audio_status().unwrap().playing.load(Acquire));
            v.toggle_play();
        });
        let mut block = [[0.0; 2]; 64];
        f.backend.render(&mut block).unwrap();
        assert!(
            block.iter().flatten().any(|s| s.abs() > 0.0001),
            "the fixture must be sounding"
        );
        let before = editor.update(cx, |v, _| {
            let at = v.audio_status().unwrap().performance_frame.load(Acquire);
            assert!(v.audio_status().unwrap().playing.load(Acquire));
            v.toggle_normal_record();
            assert!(!v.recording.mode.normal_record_enabled());
            assert!(!v.recording.audio.blocks_edits());
            at
        });
        block.fill([0.0; 2]);
        f.backend.render(&mut block).unwrap();
        assert!(
            block.iter().flatten().any(|s| s.abs() > 0.0001),
            "refused recording silenced playback"
        );
        editor.read_with(cx, |v, _| {
            assert_eq!(
                v.audio_status().unwrap().performance_frame.load(Acquire),
                before + 64
            )
        });
    }

    #[gpui::test]
    fn transport_groups_playback_and_record_flags_with_icon_only_controls(cx: &mut TestAppContext) {
        let (project, audio_track, midi_track, _) = hybrid_project();
        let (window, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        let playback_group = visual
            .debug_bounds("transport-playback-group")
            .expect("playback group");
        let flags_group = visual
            .debug_bounds("transport-record-flags-group")
            .expect("record flags group");
        let position_group = visual
            .debug_bounds("transport-position-group")
            .expect("position group");
        visual
            .debug_bounds("pre-roll-toggle")
            .expect("pre-roll button");
        let record_bounds = visual.debug_bounds("record-toggle").expect("record button");
        let midi_flag_bounds = visual
            .debug_bounds("midi-record-toggle")
            .expect("midi record flag");
        let auto_flag_bounds = visual
            .debug_bounds("automation-record-toggle")
            .expect("automation record flag");
        let overdub_bounds = visual
            .debug_bounds("midi-overdub-toggle")
            .expect("overdub flag");
        let capture_midi_bounds = visual
            .debug_bounds("capture-midi-toggle")
            .expect("capture midi");
        let capture_auto_bounds = visual
            .debug_bounds("capture-automation-toggle")
            .expect("capture automation");
        assert!(visual.debug_bounds("audio-record-toggle").is_none());

        // Record, loop, and section autoplay also render vector icons strictly inside their buttons.
        for (button_selector, icon_selector) in [
            ("record-toggle", "transport-record-icon"),
            ("transport-loop-toggle", "transport-loop-icon"),
            ("section-autoplay-toggle", "transport-section-autoplay-icon"),
        ] {
            let button = visual
                .debug_bounds(button_selector)
                .unwrap_or_else(|| panic!("missing button {button_selector}"));
            let icon = visual
                .debug_bounds(icon_selector)
                .unwrap_or_else(|| panic!("missing icon {icon_selector}"));
            assert!(
                icon.left() >= button.left()
                    && icon.right() <= button.right()
                    && icon.top() >= button.top()
                    && icon.bottom() <= button.bottom(),
                "{icon_selector} ({icon:?}) must fit inside {button_selector} ({button:?})"
            );
        }
        let loop_bounds = visual
            .debug_bounds("transport-loop-toggle")
            .expect("loop button");
        let autoplay_bounds = visual
            .debug_bounds("section-autoplay-toggle")
            .expect("section autoplay button");
        assert!(loop_bounds.right() < autoplay_bounds.left());

        // All five record/capture controls render vector icons inside the flags group.
        for icon_selector in [
            "transport-record-midi-icon",
            "transport-record-automation-icon",
            "transport-midi-overdub-icon",
            "transport-capture-midi-icon",
            "transport-capture-automation-icon",
        ] {
            let icon = visual
                .debug_bounds(icon_selector)
                .unwrap_or_else(|| panic!("missing icon {icon_selector}"));
            assert!(icon.left() >= flags_group.left() && icon.right() <= flags_group.right());
        }

        // Extra spacing separates play/stop/record from the record/capture flags group,
        // and the flags group from position/loop controls.
        assert!(record_bounds.right() <= playback_group.right());
        assert!(playback_group.right() + px(8.0) <= flags_group.left());
        assert!(flags_group.right() + px(8.0) <= position_group.left());
        assert!(midi_flag_bounds.right() < auto_flag_bounds.left());
        assert!(auto_flag_bounds.right() < overdub_bounds.left());
        assert!(overdub_bounds.right() < capture_midi_bounds.left());
        assert!(capture_midi_bounds.right() < capture_auto_bounds.left());

        // Defaults: midi record ON, automation record OFF, midi overdub OFF.
        editor.read_with(&visual, |view, _| {
            assert!(view.midi_record_enabled());
            assert!(!view.automation_record_enabled());
            assert!(!view.automation_record_active());
            assert!(!view.midi_overdub_enabled());
            assert!(!view.normal_record_active());
        });

        // MIDI record flag toggles OFF/ON independently.
        visual.simulate_click(midi_flag_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.midi_record_enabled());
            assert!(!view.normal_record_active());
            assert!(!view.automation_record_enabled());
        });
        visual.simulate_click(midi_flag_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.midi_record_enabled());
        });

        // MIDI overdub defaults OFF and toggles ON/OFF independently in the transport bar.
        visual.simulate_click(overdub_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.midi_overdub_enabled());
            assert!(!view.normal_record_active());
            assert!(!view.automation_record_enabled());
        });
        visual.simulate_click(overdub_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.midi_overdub_enabled());
        });

        let mode = visual
            .debug_bounds("transport-automation-mode")
            .expect("global mode");
        // Five 10 px mono glyphs need at least 25 px plus padding on both sides.
        assert!(mode.size.width >= px(35.0), "touch label: {mode:?}");
        assert!(auto_flag_bounds.right() < mode.left() && mode.right() < overdub_bounds.left());
        visual.simulate_click(mode.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.automation_write_mode(), None)
        });
        assert_eq!(visual.debug_bounds("transport-automation-mode"), Some(mode));
        // Automation recording never starts normal recording.
        visual.simulate_click(auto_flag_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.automation_record_enabled());
            assert!(!view.automation_record_active());
            assert!(!view.tracks.automation_view.enabled);
            assert_eq!(
                view.automation_release(),
                hex_engine::LiveOverrideRelease::Rejoin
            );
            assert!(!view.normal_record_active());
            assert!(!view.has_any_armed_track());
        });
        visual.simulate_click(auto_flag_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.automation_record_enabled());
        });

        visual.simulate_click(mode.center(), Modifiers::default());
        visual.run_until_parked();
        // Plain click arms exclusively; Cmd+click arms multiple tracks.
        let arm_audio = visual
            .debug_bounds(Box::leak(
                format!("track-audio-arm-{}", audio_track.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        let arm_midi = visual
            .debug_bounds(Box::leak(
                format!("track-audio-arm-{}", midi_track.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        visual.simulate_click(arm_audio, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.is_track_armed(audio_track));
            assert!(!view.is_track_armed(midi_track));
        });
        visual.simulate_click(arm_midi, Modifiers::secondary_key());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.is_track_armed(audio_track));
            assert!(view.is_track_armed(midi_track));
            // Armed MIDI track becomes live MIDI target even when another track is selected.
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(view.live_midi_target_track(project), Some(midi_track));
        });
    }

    #[gpui::test]
    fn automation_switch_during_playback_never_arms_audio_or_midi(cx: &mut TestAppContext) {
        let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
            cx,
            vec![Command::from(hex_project::TrackCommand::AddTrack {
                name: "unarmed".into(),
            })],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        editor.update(cx, |view, _| {
            view.set_mode(EditorMode::Session);
            view.toggle_play();
        });
        let deadline = crate::test_wait::hang_deadline();
        for enabled in [true, false] {
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                editor.update(cx, |view, cx| view.tick(cx));
                if editor.read_with(cx, |view, _| {
                    !view.edit_pending()
                        && view.audio_status().is_some_and(|s| s.playing.load(Acquire))
                }) {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            editor.update(cx, |view, _| {
                view.toggle_automation_record();
                assert_eq!(view.automation_record_enabled(), enabled);
                assert!(!view.automation_record_active());
                assert_eq!(view.mode, EditorMode::Session);
                assert!(!view.tracks.automation_view.enabled);
                assert!(!view.normal_record_active());
                assert!(!view.has_any_armed_track());
                assert!(view.error.is_none());
            });
        }
        editor.update(cx, |view, _| {
            let track = view.state.as_ref().unwrap().project.tracks()[0].id();
            view.toggle_track_arm(track, view.project_generation, false);
            assert!(view.is_track_armed(track));
            view.stop_from_transport();
            assert!(!view.is_track_armed(track));
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn midi_and_automation_flags_require_record(cx: &mut TestAppContext) {
        let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
            cx,
            vec![Command::from(hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            })],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let midi_track = editor.update(cx, |view, _| {
            view.state.as_ref().unwrap().project.tracks()[0].id()
        });
        // Insert Vector instrument via Service so worker + audio graph stay canonical.
        editor.update(cx, |view, _| {
            let vector = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
            )
            .unwrap();
            assert!(
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: midi_track,
                        state: vector,
                    }
                ),))
            );
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
            let ready = editor.read_with(cx, |view, _| {
                view.state
                    .as_ref()
                    .and_then(|s| s.project.track(midi_track))
                    .is_some_and(|t| t.instrument().is_some())
                    && !view.edit_pending()
            });
            if ready {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }

        // Defaults: MIDI record flag ON, automation record flag OFF.
        // Enabling Record never auto-enables automation record.
        editor.update(cx, |view, _| {
            view.recording.computer_keyboard.enabled = true;
            assert!(view.midi_record_enabled());
            assert!(!view.automation_record_enabled());
            assert!(view.start_playback_on_record_enabled());
            view.toggle_midi_record();
            assert!(!view.midi_record_enabled());
            view.toggle_normal_record();
            assert!(view.normal_record_active());
            assert!(
                !view.automation_record_enabled(),
                "enabling Record must not auto-enable automation record"
            );
            assert!(!view.automation_record_active());
            assert!(view.error.is_none());
            assert!(!view.midi_editor.recorder.blocks_edits());
        });
        for _ in 0..8 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
        }
        editor.read_with(cx, |view, _| {
            assert!(
                view.audio_status().is_some_and(|s| s.playing.load(Acquire)),
                "start_playback_on_record default must start playback when enabling record"
            );
            assert!(
                !view.midi_editor.recorder.blocks_edits(),
                "nothing should record while zero tracks are armed"
            );
            assert!(view.error.is_none());
        });

        // Arming the MIDI track while MIDI record flag is OFF must NOT start MIDI recording.
        editor.update(cx, |view, _| {
            view.toggle_track_arm(midi_track, view.project_generation, false);
            assert!(view.is_track_armed(midi_track));
            assert!(view.error.is_none());
        });
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
        }
        editor.read_with(cx, |view, _| {
            assert!(
                !view.midi_editor.recorder.blocks_edits(),
                "MIDI recording must stay disabled while the midi record flag is off"
            );
            assert!(view.error.is_none());
        });

        // A MIDI take needs host delivery confirmation for each quantum.
        // Enabling the MIDI record flag while Record and playback are active punches in MIDI.
        editor.update(cx, |view, _| {
            view.toggle_midi_record();
            assert!(view.midi_record_enabled());
        });
        for _ in 0..4 {
            fixture
                .backend
                .render_direct(&mut [[0.0; 2]; 64], &mut [0.; 128])
                .unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
        }
        editor.read_with(cx, |view, _| {
            assert!(
                view.midi_editor.recorder.blocks_edits(),
                "enabling the midi record flag while Record is active and playing must begin recording"
            );
        });

        // Turning automation record flag ON while Record is active activates automation recording,
        // and pressing Space stops cleanly while preserving both latched flag states.
        editor.update(cx, |view, _| {
            view.toggle_automation_record();
            assert!(view.automation_record_enabled());
            assert!(view.automation_record_active());
            view.toggle_play();
            assert!(view.recording.mode.normal_record_enabled());
            assert!(!view.automation_record_active());
            assert!(
                view.midi_record_enabled(),
                "midi record flag must stay enabled when recording stops"
            );
            assert!(
                view.automation_record_enabled(),
                "automation record flag must stay enabled when recording stops"
            );
            assert!(!view.is_track_armed(midi_track));
        });
        let mut wait_for_capture = |cx: &mut TestAppContext, running: bool| {
            let deadline = crate::test_wait::hang_deadline();
            loop {
                fixture
                    .backend
                    .render_direct(&mut [[0.0; 2]; 64], &mut [0.; 128])
                    .unwrap();
                editor.update(cx, |view, cx| view.tick(cx));
                if editor.read_with(cx, |view, _| {
                    assert!(view.recording.mode.normal_record_enabled());
                    assert!(
                        std::time::Instant::now() < deadline,
                        "{} {:?}",
                        view.status,
                        view.error
                    );
                    view.midi_editor.recorder.blocks_edits() == running
                        && view.automation_record_active() == running
                        && view.audio_status().is_some_and(|s| s.playing.load(Acquire)) == running
                }) {
                    break;
                }
                std::thread::yield_now();
            }
        };
        wait_for_capture(cx, false);
        editor.update(cx, |view, _| {
            view.toggle_track_arm_lock(midi_track, view.project_generation);
            view.toggle_play();
        });
        wait_for_capture(cx, true);
        editor.update(cx, |view, _| view.stop());
        wait_for_capture(cx, false);
        editor.update(cx, |view, _| {
            assert!(view.is_track_armed(midi_track));
            view.toggle_normal_record();
            assert!(!view.normal_record_active());
        });

        // With start_playback_on_record disabled, enabling normal record while
        // stopped arms record mode without starting playback or writing automation.
        editor.update(cx, |view, _| {
            view.settings.playback.preferences.start_playback_on_record = false;
            view.toggle_normal_record();
            assert!(view.normal_record_active());
            assert!(!view.automation_record_active());
            assert!(!view.midi_editor.recorder.blocks_edits());
        });
        for _ in 0..6 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
        }
        editor.read_with(cx, |view, _| {
            assert!(
                !view.audio_status().is_some_and(|s| s.playing.load(Acquire)),
                "disabling start_playback_on_record must keep transport stopped when arming record"
            );
            assert!(view.normal_record_active());
        });
        editor.update(cx, |view, _| {
            view.toggle_normal_record();
            assert!(!view.normal_record_active());
            assert!(
                view.automation_record_enabled(),
                "automation record flag must stay enabled when normal record turns off"
            );
            assert!(
                !view.automation_record_active(),
                "automation must stay idle while stopped"
            );
            // Turning MIDI record flag OFF while idle refuses direct toggle_midi_recording.
            view.toggle_midi_record();
            assert!(!view.midi_record_enabled());
            view.toggle_midi_recording();
            assert!(!view.midi_editor.recorder.blocks_edits());
            assert_eq!(
                view.status.as_str(),
                "midi record is off · enable midi record to record midi"
            );
            view.toggle_midi_record();
            assert!(view.midi_record_enabled());
            view.stop();
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn host_parameter_requires_both_flags_without_track_arm_and_finishes_before_pause(
        cx: &mut TestAppContext,
    ) {
        let (project, _, midi_track, _) = hybrid_project();
        let instrument_id = project
            .track(midi_track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let (_, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        editor.update(cx, |view, _| {
            assert!(!view.is_track_armed(midi_track));
            assert!(!view.automation_record_enabled());
            assert!(!view.automation_record_active());

            let revision = view.state.as_ref().unwrap().revision;
            let origin = hex_session::device_gesture::PluginParameterOrigin {
                context: hex_engine::AudioSourceContext {
                    project_generation: view.project_generation,
                    editor_revision: revision,
                },
                device: instrument_id,
                parameter: 7,
                page_first: 0,
                metadata_revision: 1,
                initial: hex_session::device_gesture::PluginParameterValue::new(0.25).unwrap(),
            };

            // Record ON alone (automation flag OFF) does not record during playback.
            view.recording.mode.set_normal_record(true);
            assert!(!view.automation_record_enabled());
            assert!(!view.automation_record_active());
            let mut record_only_client = hex_session::device_gesture::GestureClient::default();
            let record_only_key = view
                .recording
                .native_automation
                .begin_plugin_for_mode(
                    &mut record_only_client,
                    origin,
                    Some([0x2a; 16]),
                    true,
                    true,
                    view.device_writes_live_automation(origin.device).is_some(),
                )
                .unwrap();
            assert!(!view.owns_vst3_recording(record_only_key));

            view.recording.mode.set_normal_record(false);
            view.toggle_automation_record();
            assert_eq!(view.device_writes_live_automation(origin.device), None);
            view.recording.mode.set_normal_record(true);
            assert_eq!(
                view.device_writes_live_automation(origin.device),
                Some(hex_project::AutomationMode::Touch)
            );
            assert!(view.normal_record_active());
            assert!(!view.is_track_armed(midi_track));
            let mut stopped_client = hex_session::device_gesture::GestureClient::default();
            let stopped_key = view
                .recording
                .native_automation
                .begin_plugin_for_mode(
                    &mut stopped_client,
                    origin,
                    Some([0x2a; 16]),
                    false,
                    false,
                    view.device_writes_live_automation(origin.device).is_some(),
                )
                .unwrap();
            assert!(!view.owns_vst3_recording(stopped_key));

            let enabled = view.device_writes_live_automation(origin.device).is_some();
            let playing_key = view
                .recording
                .native_automation
                .begin_plugin_for_mode(
                    &mut view.device_panel.gesture,
                    origin,
                    Some([0x2a; 16]),
                    true,
                    true,
                    enabled,
                )
                .unwrap();
            assert!(view.owns_vst3_recording(playing_key));
            assert_eq!(
                view.device_panel.gesture.next_request(),
                Some(hex_session::device_gesture::GestureRequest::BeginPlugin {
                    key: playing_key,
                    origin,
                    recording: true,
                })
            );
            view.device_panel.gesture.mark_submitted();
            view.pause_from_play_toggle();
            assert!(view.device_panel.gesture.has_pending_terminal());
            assert_eq!(
                view.test_probes.last_transport_command, None,
                "pause must not invalidate an outstanding recorded release"
            );
            let now = std::time::Instant::now();
            let pending = view.audio_pub.deferred_record_pause;
            // Exercise the stalled-worker deadline independently of the prompt reply.
            assert!(view.tick_record_pause(now + std::time::Duration::from_secs(1)));
            assert_eq!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::Pause)
            );
            view.test_probes.last_transport_command = None;
            view.audio_pub.deferred_record_pause = pending;
            assert!(!view.tick_record_pause(now));
            use hex_session::device_gesture::{GestureAck, GesturePhase};
            let acknowledge = |phase, sequence| GestureAck {
                key: playing_key,
                phase,
                sequence,
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            };
            let client = &mut view.device_panel.gesture;
            assert!(client.acknowledge(&acknowledge(GesturePhase::Begin, 0)));
            let commit = client.next_request().unwrap();
            assert_eq!(commit.phase(), GesturePhase::Commit);
            client.mark_submitted();
            assert!(!view.tick_record_pause(now));
            assert!(
                view.device_panel
                    .gesture
                    .acknowledge(&acknowledge(GesturePhase::Commit, commit.sequence()))
            );
            assert!(view.tick_record_pause(now));
            assert_eq!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::Pause)
            );
            assert!(!view.tick_record_pause(now));

            // A new transport action supersedes a pending pause.
            view.test_probes.last_transport_command = None;
            view.audio_pub.deferred_record_pause = pending;
            view.stop();
            assert!(!view.tick_record_pause(now + std::time::Duration::from_secs(1)));
        });
    }

    #[gpui::test]
    fn midi_preparation_failure_clears_record_mode_and_preserves_live_midi_monitoring(
        cx: &mut TestAppContext,
    ) {
        let (project, audio_track, midi_track, _) = hybrid_project();
        let (_, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        editor.update(cx, |view, _| {
            // Select a different track than the armed MIDI track to also verify
            // receive/controller target routing agrees with live_midi_target_track.
            view.selected_track = Some(audio_track);
            view.toggle_track_arm(midi_track, view.project_generation, false);
            view.set_test_audition_port();
            let state = Arc::clone(view.state.as_ref().unwrap());
            let instrument = state
                .project
                .track(midi_track)
                .unwrap()
                .instrument()
                .unwrap()
                .id();
            assert_eq!(
                view.controller_target(),
                Some((view.project_generation, midi_track, instrument))
            );

            // Simulate PrepareComputerKeyboard in flight for MIDI recording.
            view.midi_editor.recorder.set_test_preparing();
            view.recording.computer_keyboard.request_id = 42;
            view.recording.computer_keyboard.target =
                Some((view.project_generation, state.revision, midi_track));
            view.recording.computer_keyboard.input =
                Some(Arc::new(hex_live_input::ComputerKeyboardInput::default()));
            assert!(view.normal_record_active());
            assert!(view.midi_editor.recorder.blocks_edits());

            // Deliver a preparation failure (e.g. VST3 monitoring does not support recording).
            let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
            let deadline = crate::test_wait::hang_deadline();
            let mut event = loop {
                if let Ok(event) = service.try_event() {
                    break event;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            };
            event.state = state;
            event.computer_keyboard_complete = Some(42);
            event.error = Some("vst3 monitoring does not support recording".into());
            view.receive(event);

            assert!(
                !view.normal_record_active(),
                "failed preparation must not trap hex in record mode"
            );
            assert!(!view.midi_editor.recorder.blocks_edits());
            assert!(
                !view.recording.computer_keyboard.hardware_retry_blocked,
                "failed recording prep must not permanently block live hardware MIDI"
            );
            assert!(!view.recording.computer_keyboard.suspended);
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|err| err.contains("vst3 monitoring does not support recording"))
            );
        });
    }

    #[gpui::test]
    fn record_and_automation_switches_preserve_playing_revision(cx: &mut TestAppContext) {
        let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
            cx,
            vec![Command::from(hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            })],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let midi_track = editor.update(cx, |view, _| {
            view.state.as_ref().unwrap().project.tracks()[0].id()
        });
        editor.update(cx, |view, _| {
            let vector = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
            )
            .unwrap();
            assert!(
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: midi_track,
                        state: vector,
                    }
                )))
            );
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
            let ready = editor.read_with(cx, |view, _| {
                view.state
                    .as_ref()
                    .and_then(|s| s.project.track(midi_track))
                    .is_some_and(|t| t.instrument().is_some())
                    && !view.edit_pending()
            });
            if ready {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        // An armed instrument with MIDI recording disabled can start playback
        // immediately. Neither recording switch should publish audio.
        editor.update(cx, |view, _| {
            view.settings.playback.preferences.start_playback_on_record = true;
            view.recording.mode.set_midi_record(false);
            view.recording.mode.set_automation_record(true);
            view.toggle_track_arm(midi_track, view.project_generation, false);
            view.toggle_normal_record();
            assert!(view.recording.mode.normal_record_enabled());
            assert!(view.recording.mode.automation_record_enabled());
            assert!(!view.automation_record_active());
            assert!(!view.recording.mode.pending_play_for_record());
            assert!(view.error.is_none());
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
            let playing = editor.read_with(cx, |view, _| {
                assert!(
                    view.error.is_none(),
                    "record play start must not fail with StreamActionBusy: {:?}",
                    view.error
                );
                view.audio_status().is_some_and(|s| s.playing.load(Acquire))
            });
            if playing {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            assert!(!view.recording.mode.pending_play_for_record());
            assert!(view.error.is_none());
        });

        // Punching out and back in must leave the sounding graph intact.
        let revision = fixture
            .backend
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire);
        for automation in [true, false] {
            for armed in [false, true] {
                editor.update(cx, |view, _| {
                    if automation {
                        view.toggle_automation_record();
                    } else {
                        view.toggle_normal_record();
                    }
                    assert_eq!(view.automation_record_active(), armed);
                });
                loop {
                    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                    editor.update(cx, |view, cx| view.tick(cx));
                    if editor.read_with(cx, |view, _| {
                        view.worker_requests_pending == 0 && !view.edit_pending()
                    }) {
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
                assert_eq!(
                    fixture
                        .backend
                        .status()
                        .unwrap()
                        .applied_revision
                        .load(Acquire),
                    revision
                );
            }
        }
        fixture.finish(cx);
    }
}
