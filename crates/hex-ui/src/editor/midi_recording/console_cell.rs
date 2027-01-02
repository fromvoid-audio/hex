//! Record buttons in empty Console cells: start, finish, then launch the clip.
mod feedback;
mod join;
pub(super) mod scene;
mod sequence;
use super::*;
pub(in crate::editor) use feedback::CellFeedback;
use hex_engine::SessionPlaybackCommand;
use hex_project::{SceneId, SessionCellContent, TrackId};
pub(in crate::editor) use join::PendingJoin;

/// A cell recording step that waits for the transport, an edit or the audio.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct CellRecording<S = Step> {
    track: TrackId,
    scene: SceneId,
    generation: u64,
    step: S,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum Step {
    /// Begin the take. `playing` records that this already started playback.
    Begin { playing: bool },
    /// Launch the recorded clip once its audio is ready.
    Launch(hex_engine::session_playback::RecordedCell),
    /// The cut was delivered. Wait for this take's own acceptance.
    UndoAfterCommit(hex_engine::session_playback::RecordedCell),
    /// The worker accepted this exact clip. Wait for publication to settle.
    Undo {
        revision: u64,
        clip: hex_project::ClipId,
    },
}

impl Step {
    fn reservation(self) -> Option<hex_engine::session_playback::RecordedCell> {
        match self {
            Self::Begin { .. } | Self::Undo { .. } => None,
            Self::Launch(cell) | Self::UndoAfterCommit(cell) => Some(cell),
        }
    }
}

impl EditorView {
    // An Undo issued after the cut belongs to the new clip. Keep the
    // reservation until its own reply so the writer can finish and an
    // empty or refused take can never consume an older history entry.
    pub(in crate::editor) fn undo_sealed_cell(&mut self) -> bool {
        let Some(take) = self.session_grid.cell_recording.as_mut() else {
            return false;
        };
        if take.generation != self.project_generation {
            return false;
        }
        let cell = match take.step {
            Step::Begin { .. } => return false,
            Step::UndoAfterCommit(_) | Step::Undo { .. } => return true,
            Step::Launch(cell) => cell,
        };
        let Some(audio) = &self.audio else {
            return false;
        };
        let Some((cut, _)) = audio.control.console_boundary_for(cell) else {
            return false;
        };
        if audio
            .control
            .status()
            .is_none_or(|s| s.performance_frame.load(Acquire) < cut)
        {
            return false;
        }
        take.step = Step::UndoAfterCommit(cell);
        self.error = None;
        self.status = "undoing recorded clip".into();
        self.wake_poll();
        true
    }

    pub(in crate::editor) fn cell_audio_period(
        &self,
        track: TrackId,
        scene: SceneId,
    ) -> Option<hex_project::BeatTime> {
        let take = self.session_grid.cell_recording?;
        let cell = take.step.reservation()?;
        if (take.track, take.scene) != (track, scene) || take.generation != self.project_generation
        {
            return None;
        }
        self.audio
            .as_ref()?
            .control
            .console_period(cell)
            .map(hex_project::BeatTime::from_raw)
    }

    pub(in crate::editor) fn cell_records(&self, track: &hex_project::Track) -> bool {
        self.cell_records_midi(track) || self.cell_records_audio(track.id())
    }

    fn cell_records_midi(&self, track: &hex_project::Track) -> bool {
        track.instrument().is_some() && self.is_track_armed(track.id())
    }

    fn cell_records_audio(&self, track: TrackId) -> bool {
        self.is_track_armed(track)
            && self
                .state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .is_some_and(|track| !track.is_group() && track.instrument().is_none())
    }

    /// Include the last pending handoff for the selected clip preview.
    pub(in crate::editor) fn recording_cell(&self) -> Option<(TrackId, SceneId)> {
        self.active_recording_cell().or_else(|| {
            self.session_grid
                .cell_joins
                .last()
                .map(|j| (j.track, j.scene))
        })
    }

    pub(in crate::editor) fn active_recording_cell(&self) -> Option<(TrackId, SceneId)> {
        let waiting = self.session_grid.cell_recording;
        let waiting = waiting.map(|take| (take.track, take.scene));
        let binding = self.midi_editor.recorder.binding.as_ref();
        binding
            .and_then(|binding| binding.new_session_cell())
            .or_else(|| self.audio_scene_cell())
            .or_else(|| self.recording.audio.cell())
            .or(waiting)
    }

    /// Start recording into an empty cell. A second press ends the take and
    /// launches the new clip.
    pub(in crate::editor) fn toggle_cell_recording(&mut self, track: TrackId, scene: SceneId) {
        self.wake_poll();
        self.poll_next_midi_cell();
        self.poll_next_audio_cell();
        let track = if self.is_scene_destination(track, scene) {
            self.active_recording_cell().map_or(track, |cell| cell.0)
        } else {
            track
        };
        let cell = (track, scene);
        let taking = self.cell_take_runs();
        if self.active_recording_cell() == Some(cell) {
            if self
                .session_grid
                .cell_recording
                .is_some_and(|take| take.step.reservation().is_some())
            {
                return;
            }
            if !taking || self.cell_take_prepares() {
                self.cancel_cell_recording();
                return;
            }
            let Some(audio) = self.audio.as_ref() else {
                return;
            };
            let reservation = match audio
                .control
                .queue_console_finish(self.session_grid.quantization)
            {
                Ok(reservation) => reservation,
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    return;
                }
            };
            self.session_grid.cell_recording =
                Some(self.cell_step(cell, Step::Launch(reservation)));
            self.status = "recording · loop queued".into();
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if state.project.session_cell(track, scene).is_some() {
            self.error = Some("select an empty cell to record".into());
            return;
        }
        if !state
            .project
            .track(track)
            .is_some_and(|t| self.cell_records(t))
        {
            self.error = Some("arm the track to record".into());
            return;
        }
        if taking
            && self.midi_editor.recorder.scene.is_none()
            && self.queue_next_recording_cell(track, scene)
        {
            return;
        }
        if taking || self.active_recording_cell().is_some() || self.count_remaining().is_some() {
            self.error = Some("finish the current recording first".into());
            return;
        }
        if self.session_grid.cell_joins.len() >= hex_engine::session_playback::MAX_RECORDED_TRACKS {
            self.error =
                Some("all clip recording slots are in use · wait for a save or stop a clip".into());
            return;
        }
        self.error = None;
        self.session_grid.cell_recording =
            Some(self.cell_step(cell, Step::Begin { playing: false }));
        if !self.begin_count(crate::editor::record_mode::AfterCount::Cell)
            || self.counting_on_transport()
        {
            self.tick_cell_recording();
        }
    }

    /// Cancel a count or pending punch. Once capture starts, only an
    /// outstanding grid action may be withdrawn, never the take itself.
    pub(in crate::editor) fn cancel_cell_start_on(&mut self, track: TrackId) -> bool {
        let track = self.scene_leader(track);
        let Some((owner, scene)) = self.active_recording_cell() else {
            return false;
        };
        // A previous cell can still own its temporary loop during a new
        // count. Only a punch for this destination can protect a running take.
        let punched = self
            .audio
            .as_ref()
            .and_then(|a| a.control.console_capacity())
            .is_some_and(|room| {
                room.confirmed_cells > 0
                    && room.current.is_some_and(|cell| {
                        cell.track == owner.value() && cell.scene == scene.value()
                    })
            });
        if owner == track
            && self
                .session_grid
                .cell_recording
                .is_none_or(|take| take.step.reservation().is_none())
            && (!self.cell_take_runs() || self.cell_take_prepares() && !punched)
        {
            self.cancel_cell_recording();
            return true;
        }
        false
    }

    /// End a cell recording on this track without launching it.
    pub(in crate::editor) fn finish_cell_recording_on(&mut self, track: TrackId) -> bool {
        let leader = self.scene_leader(track);
        if self
            .active_recording_cell()
            .is_none_or(|(id, _)| id != leader)
        {
            return false;
        }
        self.wake_poll();
        if self
            .session_grid
            .cell_recording
            .is_some_and(|take| take.step.reservation().is_some())
            && self.audio.as_ref().is_some_and(|audio| {
                audio
                    .control
                    .request_console_action(SessionPlaybackCommand::StopTrack {
                        track,
                        quantization: self.session_grid.quantization,
                    })
            })
        {
            return true;
        }
        if !self.cell_take_runs() || self.cell_take_prepares() {
            self.cancel_cell_recording();
        } else {
            self.cancel_cell_launch();
            self.end_cell_take();
        }
        true
    }

    fn cell_take_runs(&self) -> bool {
        self.midi_editor.recorder.blocks_edits() || self.recording.audio.blocks_edits()
    }

    fn cell_take_prepares(&self) -> bool {
        let midi = &self.midi_editor.recorder;
        midi.preparing()
            || (self.audio_scene_only()
                && midi.mode == Mode::Capturing
                && self
                    .audio
                    .as_ref()
                    .and_then(|a| a.control.console_punch())
                    .is_none())
            || self.recording.audio.preparing()
            || (midi.mode == Mode::Capturing
                && midi.take.is_none()
                && midi
                    .binding
                    .as_ref()
                    .is_some_and(|b| b.new_session_cell().is_some()))
    }

    /// End the running take. One that is already ending keeps going.
    fn end_cell_take(&mut self) {
        if self.midi_editor.recorder.blocks_edits() {
            self.finish_midi_recording();
        } else if self.recording.audio.capture_active_on_audio() {
            self.toggle_audio_take(None);
        }
    }

    fn cell_step(&self, (track, scene): (TrackId, SceneId), step: Step) -> CellRecording {
        CellRecording {
            track,
            scene,
            generation: self.project_generation,
            step,
        }
    }

    pub(in crate::editor) fn starting_cell_transport(&self) -> bool {
        self.session_grid.cell_recording.is_some_and(|take| {
            take.generation == self.project_generation
                && matches!(take.step, Step::Begin { playing: true })
        })
    }

    fn release_cell_start(&mut self) {
        if let Some((output, ticket)) = self.session_grid.cell_start.take()
            && let Some(audio) = self.audio.as_ref()
            && audio.control.output_identity() == Some(output)
        {
            audio.control.release_console_start(ticket);
        }
    }

    pub(in crate::editor) fn cancel_cell_launch(&mut self) {
        self.release_cell_start();
        self.cancel_scene_loops();
        let pending = self.session_grid.cell_recording.take();
        self.clear_unused_scene();
        if pending.is_some() || self.counting_cell() {
            self.cancel_pre_roll();
        }
        if let Some(audio) = &self.audio {
            match pending.map(|take| take.step) {
                Some(Step::Launch(cell) | Step::UndoAfterCommit(cell)) => {
                    audio.control.cancel_console_cell(cell)
                }
                Some(Step::Begin { .. } | Step::Undo { .. }) => {}
                None if self.active_recording_cell().is_some() => {
                    audio.control.cancel_console_capture()
                }
                None => {}
            }
        }
    }

    pub(in crate::editor) fn cancel_cell_recording(&mut self) {
        self.cancel_cell_launch();
        if self.midi_editor.recorder.preparing() {
            self.midi_editor.recorder.clear();
        } else if self.midi_editor.recorder.mode == Mode::Capturing
            && self.midi_editor.recorder.take.is_none()
        {
            self.finish_midi_recording();
        }
        if self.recording.audio.preparing() {
            self.toggle_audio_take(None);
        }
        self.status = "recording cancelled".into();
    }

    pub(in crate::editor) fn tick_cell_recording(&mut self) -> bool {
        let switched = self.poll_next_audio_cell();
        if self.session_grid.cell_start.is_some()
            && !self.starting_cell_transport()
            && !self.cell_take_prepares()
        {
            let waiting_for_play = self.starting_arrangement_midi()
                && self
                    .audio_status()
                    .is_some_and(|s| !s.playing.load(Acquire))
                && self.desired_playing(false);
            let waiting_for_input = self.starting_arrangement_input()
                && !self.recording.audio.blocks_edits()
                && self
                    .desired_playing(self.audio_status().is_some_and(|s| s.playing.load(Acquire)));
            if !waiting_for_play && !waiting_for_input {
                self.release_cell_start();
            }
        }
        if self.session_grid.cell_recording.is_none()
            && let Some((track, scene)) = self.recording.audio.cell().or_else(|| {
                self.recording_scene()
                    .and_then(|_| self.active_recording_cell())
            })
            && let Some(cell) = self
                .audio
                .as_ref()
                .and_then(|a| a.control.console_limit_finish())
            && (cell.track, cell.scene) == (track.value(), scene.value())
        {
            self.session_grid.cell_recording =
                Some(self.cell_step((track, scene), Step::Launch(cell)));
            self.status = "recording limit reached · playing loop".into();
        }
        let Some(take) = self.session_grid.cell_recording else {
            return switched;
        };
        if take.generation != self.project_generation {
            self.cancel_cell_launch();
            return true;
        }
        if let Some(cell) = take.step.reservation() {
            if self.has_output_fault_requiring_recovery()
                || self
                    .audio_status()
                    .is_none_or(|status| status.shutdown_complete.load(Acquire))
            {
                self.cell_result(take, None, false);
                self.cancel_cell_launch();
                return true;
            }
            let Some(audio) = self.audio.as_ref() else {
                return false;
            };
            use hex_audio::sample_recording::ConsoleFinish;
            match audio.control.console_finish(cell) {
                ConsoleFinish::Recording => {
                    self.session_grid.cell_recording = None;
                    self.status = "recording".into();
                    return true;
                }
                ConsoleFinish::Stopped => {
                    self.session_grid.cell_recording = None;
                    return true;
                }
                ConsoleFinish::Stopping => return false,
                ConsoleFinish::Queued => {}
            }
        }
        // The recorder, file writer and project edit can each outlive a tick.
        // An empty slot is only conclusive after all three have settled.
        if take.step.reservation().is_some()
            && (self.cell_take_runs() || self.recording.audio.pending_commit_path.is_some())
        {
            return false;
        }
        if self.edit_pending() || self.audio_publication_pending() {
            return false;
        }
        if self.state.is_none() {
            return false;
        }
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        match take.step {
            Step::Undo { revision, clip } => {
                self.session_grid.cell_recording = None;
                if self.state.as_ref().is_some_and(|s| {
                    s.revision == revision
                        && s.project
                            .session_cell(take.track, take.scene)
                            .and_then(SessionCellContent::clip_id)
                            == Some(clip)
                }) {
                    self.enqueue(Request::Undo);
                } else {
                    self.error =
                        Some("the project changed before the recorded clip could be undone".into());
                }
                true
            }
            Step::Launch(_) | Step::UndoAfterCommit(_) => {
                // Capture settled without a matching commit (e.g. no notes).
                self.cancel_cell_launch();
                true
            }
            Step::Begin { playing: requested } => {
                if !self.is_track_armed(take.track) {
                    self.cancel_cell_recording();
                    return true;
                }
                if self.audio.is_none() {
                    self.cancel_cell_recording();
                    self.cell_result(take, None, false);
                    self.error = Some("select an audio output to record".into());
                    return true;
                }
                // A rolling count can prepare while the transport advances.
                // A stopped count still owns the preview clock exclusively.
                if self.count_remaining().is_some() && !self.counting_on_transport() {
                    return false;
                }
                // A faulted output restarts through the play request below.
                if self.normal_start_source().is_none()
                    && !self.has_output_fault_requiring_recovery()
                {
                    return false;
                }
                if !playing || !self.desired_playing(playing) {
                    if !requested {
                        self.session_grid.cell_recording = Some(CellRecording {
                            step: Step::Begin { playing: true },
                            ..take
                        });
                        // A cancelled pending punch can leave its transport
                        // start in flight. A second toggle would pause it.
                        if !self.desired_playing(playing) && !self.play_start_waiting() {
                            self.toggle_play();
                        }
                    } else if !self.desired_playing(playing) && !self.play_start_waiting() {
                        self.cancel_cell_recording();
                    }
                    return true;
                }
                if self.current_route_snapshot().is_none() {
                    return false;
                }
                let audio = self.cell_records_audio(take.track);
                if audio
                    && (!self.audio_take_source_ready()
                        || self.recording.audio.waiting_for_monitor_retirement())
                {
                    return false;
                }
                match self.prepare_scene_inputs() {
                    Ok(true) => {}
                    Ok(false) => return false,
                    Err(why) => {
                        self.cancel_cell_recording();
                        self.error = Some(why.into());
                        return true;
                    }
                }
                self.session_grid.cell_recording = None;
                if self.audio_scene_only() {
                    if let Err(why) = self.arm_audio_scene() {
                        self.clear_unused_scene();
                        self.error = Some(why.into())
                    }
                } else if audio {
                    self.toggle_audio_take(Some((take.track, take.scene)));
                } else {
                    self.toggle_midi_take(Some(take.track), Some(take.scene));
                    self.clear_unused_scene();
                }
                true
            }
        }
    }

    fn audio_take_source_ready(&self) -> bool {
        let source = self
            .audio_status()
            .and_then(|status| status.recording_source());
        self.state
            .as_ref()
            .zip(source)
            .is_some_and(|(state, source)| {
                crate::editor::record_mode::recording_source_is_current(
                    state,
                    self.project_generation,
                    source.context,
                )
            })
    }

    fn play_start_waiting(&self) -> bool {
        self.settings.playback.pending.is_some()
            || self.audio_pub.deferred_play.is_some()
            || self.audio_pub.deferred_toggle_play.is_some()
    }

    /// The Console routes published by the audio of the displayed project.
    pub(super) fn current_route_snapshot(
        &self,
    ) -> Option<hex_audio::prepared::SessionRouteSnapshot> {
        let audible = self.audio_pub.audible_playback.as_ref().map(|candidate| {
            (
                candidate.audio_revision,
                candidate.state.revision,
                candidate.project_generation,
            )
        });
        self.session_grid.routes.matching_snapshot(
            self.audio.as_ref()?.control.output_identity()?,
            audible,
            self.state.as_ref()?.revision,
            self.project_generation,
        )
    }
}
