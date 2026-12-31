//! Record buttons in empty Console cells: start, finish, then launch the clip.
mod feedback;
mod join;
use super::*;
pub(in crate::editor) use feedback::CellFeedback;
use hex_engine::SessionPlaybackCommand;
use hex_project::{SceneId, SessionCellContent, TrackId};

/// A cell recording step that waits for the transport, an edit or the audio.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct CellRecording {
    track: TrackId,
    scene: SceneId,
    generation: u64,
    step: Step,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Begin the take. `playing` records that this already started playback.
    Begin { playing: bool },
    /// Launch the recorded clip once its audio is ready.
    Launch(hex_engine::session_playback::RecordedCell),
    /// The exact commit was observed. Keep it until audio acknowledges it.
    Join(join::Join),
}

impl Step {
    fn reservation(self) -> Option<hex_engine::session_playback::RecordedCell> {
        match self {
            Self::Begin { .. } => None,
            Self::Launch(cell) => Some(cell),
            Self::Join(join) => Some(join.cell),
        }
    }
}

impl EditorView {
    /// Whether an empty cell of this track shows a record button.
    pub(in crate::editor) fn cell_audio_period(
        &self,
        track: TrackId,
        scene: SceneId,
    ) -> Option<hex_project::BeatTime> {
        let take = self.session_grid.cell_recording?;
        let Step::Launch(cell) = take.step else {
            return None;
        };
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
        let audio = &self.recording.audio;
        self.state
            .as_ref()
            .and_then(|state| state.project.track(track))
            .is_some_and(|track| track.instrument().is_none())
            && audio.is_audio_armed(self.project_generation, track)
    }

    /// The cell that is recording or about to.
    pub(in crate::editor) fn recording_cell(&self) -> Option<(TrackId, SceneId)> {
        let waiting = self.session_grid.cell_recording;
        let waiting = waiting.map(|take| (take.track, take.scene));
        let binding = self.midi_editor.recorder.binding.as_ref();
        binding
            .and_then(|binding| binding.new_session_cell())
            .or_else(|| self.recording.audio.cell())
            .or(waiting)
    }

    /// Start recording into an empty cell. A second press ends the take and
    /// launches the new clip.
    pub(in crate::editor) fn toggle_cell_recording(&mut self, track: TrackId, scene: SceneId) {
        self.wake_poll();
        let cell = (track, scene);
        let taking = self.cell_take_runs();
        if self.recording_cell() == Some(cell) {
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
        if taking || self.recording_cell().is_some() || self.count_remaining().is_some() {
            self.error = Some("finish the current recording first".into());
            return;
        }
        self.error = None;
        self.session_grid.cell_recording =
            Some(self.cell_step(cell, Step::Begin { playing: false }));
        if !self.begin_count(crate::editor::record_mode::AfterCount::Cell) {
            self.tick_cell_recording();
        }
    }

    /// Cancel a count or pending punch. Once capture starts, only an
    /// outstanding grid action may be withdrawn, never the take itself.
    pub(in crate::editor) fn cancel_cell_start_on(&mut self, track: TrackId) -> bool {
        if self.recording_cell().is_some_and(|(id, _)| id == track)
            && !self
                .session_grid
                .cell_recording
                .is_some_and(|take| take.step.reservation().is_some())
            && (!self.cell_take_runs() || self.cell_take_prepares())
        {
            self.cancel_cell_recording();
            return true;
        }
        false
    }

    /// End a cell recording on this track without launching it.
    pub(in crate::editor) fn finish_cell_recording_on(&mut self, track: TrackId) -> bool {
        if self.recording_cell().is_none_or(|(id, _)| id != track) {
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
        if self.session_grid.cell_recording.is_some() {
            self.cancel_pre_roll();
        }
        self.session_grid.cell_recording = None;
        if let Some(audio) = &self.audio {
            audio.control.cancel_console_loop();
        }
    }

    fn cancel_cell_recording(&mut self) {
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
        if self.session_grid.cell_start.is_some()
            && !self.starting_cell_transport()
            && !self.cell_take_prepares()
        {
            self.release_cell_start();
        }
        if self.session_grid.cell_recording.is_none()
            && let Some((track, scene)) = self.recording.audio.cell()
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
            return false;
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
                let clip = match take.step {
                    Step::Join(join) => Some(join.clip),
                    _ => None,
                };
                self.cell_result(take, clip, false);
                self.cancel_cell_launch();
                return true;
            }
            // The render can retire the temporary source on the same callback
            // that applies the join. Preserve its pending receipt until polled.
            if matches!(take.step, Step::Join(join) if join.ticket.is_some()) {
                return false;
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
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let revision = state.revision;
        let clip = match state.project.session_cell(take.track, take.scene) {
            Some(SessionCellContent::Midi(clip)) => Some(clip.id()),
            Some(SessionCellContent::Audio(clip)) => Some(clip.id()),
            _ => None,
        };
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        match take.step {
            Step::Launch(_) => {
                // Capture settled without a matching commit (e.g. no notes).
                self.cancel_cell_launch();
                true
            }
            Step::Join(join) => {
                if clip != Some(join.clip) || !self.desired_playing(playing) {
                    self.cancel_cell_launch();
                    return true;
                }
                self.try_join_cell(take, join, revision)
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
                if self.count_remaining().is_some() {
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
                        self.toggle_play();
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
                self.session_grid.cell_recording = None;
                if audio {
                    self.toggle_audio_take(Some(take.scene));
                } else {
                    self.toggle_midi_take(Some(take.track), Some(take.scene));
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
