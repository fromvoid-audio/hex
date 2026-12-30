//! Record buttons in empty Console cells: start, finish, then launch the clip.
use super::*;
use hex_engine::{LaunchQuantization, SessionPlaybackCommand};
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
    Launch,
}

impl EditorView {
    /// Whether an empty cell of this track shows a record button.
    pub(in crate::editor) fn cell_records_midi(&self, track: &hex_project::Track) -> bool {
        track.instrument().is_some() && self.is_track_armed(track.id())
    }

    /// The cell that is recording or about to.
    pub(in crate::editor) fn recording_cell(&self) -> Option<(TrackId, SceneId)> {
        let waiting = self.session_grid.cell_recording;
        let waiting = waiting.map(|take| (take.track, take.scene));
        let binding = self.midi_editor.recorder.binding.as_ref();
        binding
            .and_then(|binding| binding.new_session_cell())
            .or(waiting)
    }

    /// Start recording into an empty cell. A second press ends the take and
    /// launches the new clip.
    pub(in crate::editor) fn toggle_cell_recording(&mut self, track: TrackId, scene: SceneId) {
        self.wake_poll();
        let cell = (track, scene);
        let taking = self.midi_editor.recorder.blocks_edits();
        if self.recording_cell() == Some(cell) {
            if !taking || self.midi_editor.recorder.preparing() {
                self.cancel_cell_recording();
                return;
            }
            self.session_grid.cell_recording = Some(self.cell_step(cell, Step::Launch));
            self.toggle_midi_take(Some(track), Some(scene));
            return;
        }
        if taking || self.recording_cell().is_some() || self.recording.audio.blocks_edits() {
            self.error = Some("finish the current recording first".into());
            return;
        }
        self.error = None;
        self.session_grid.cell_recording =
            Some(self.cell_step(cell, Step::Begin { playing: false }));
        self.tick_cell_recording();
    }

    /// End a cell recording on this track without launching it.
    pub(in crate::editor) fn finish_cell_recording_on(&mut self, track: TrackId) -> bool {
        if self.recording_cell().is_none_or(|(id, _)| id != track) {
            return false;
        }
        self.wake_poll();
        if !self.midi_editor.recorder.blocks_edits() || self.midi_editor.recorder.preparing() {
            self.cancel_cell_recording();
        } else {
            self.session_grid.cell_recording = None;
            self.finish_midi_recording();
        }
        true
    }

    fn cell_step(&self, (track, scene): (TrackId, SceneId), step: Step) -> CellRecording {
        CellRecording {
            track,
            scene,
            generation: self.project_generation,
            step,
        }
    }

    fn cancel_cell_recording(&mut self) {
        self.session_grid.cell_recording = None;
        if self.midi_editor.recorder.preparing() {
            self.midi_editor.recorder.clear();
        }
        self.status = "midi recording cancelled".into();
    }

    pub(in crate::editor) fn tick_cell_recording(&mut self) -> bool {
        let Some(take) = self.session_grid.cell_recording else {
            return false;
        };
        if take.generation != self.project_generation {
            self.session_grid.cell_recording = None;
            return true;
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
            _ => None,
        };
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        match take.step {
            Step::Launch => {
                // An empty take leaves the cell empty, and Stop also cancels.
                let Some(clip) = clip.filter(|_| self.desired_playing(playing)) else {
                    self.session_grid.cell_recording = None;
                    return true;
                };
                if self.normal_start_source().is_none()
                    || self.applied_project_revision() != Some(revision)
                {
                    return false;
                }
                self.session_grid.cell_recording = None;
                self.queue_session_launch_batch(
                    SessionPlaybackCommand::LaunchClip {
                        clip,
                        quantization: LaunchQuantization::Immediate,
                    },
                    revision,
                );
                true
            }
            Step::Begin { playing: requested } => {
                if !self.is_track_armed(take.track) {
                    self.cancel_cell_recording();
                    return true;
                }
                if self.audio.is_none() {
                    self.cancel_cell_recording();
                    self.error = Some("recording requires an audio output".into());
                    return true;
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
                self.session_grid.cell_recording = None;
                self.toggle_midi_take(Some(take.track), Some(take.scene));
                if self.midi_editor.recorder.preparing() {
                    self.silence_track_for_take(take.track, revision);
                }
                true
            }
        }
    }

    /// The new clip takes the track over, like any other launch on it.
    fn silence_track_for_take(&mut self, track: TrackId, revision: u64) {
        self.queue_playback_action(
            hex_engine::PlaybackAction::Session(SessionPlaybackCommand::StopTrack {
                track,
                quantization: LaunchQuantization::Immediate,
            }),
            Some(revision),
        );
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
