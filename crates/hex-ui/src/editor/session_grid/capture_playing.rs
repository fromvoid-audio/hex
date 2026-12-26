//! Save the clips that play now as a new scene.
use super::*;

impl EditorView {
    /// Copy what the audio engine confirms is playing. A launch that is only
    /// queued does not count, and a track on the arrangement gets no cell.
    pub(super) fn save_playing_clips_as_scene(&mut self) {
        let Some(state) = self.state.as_ref() else {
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
        let Some(snapshot) = snapshot.filter(|snapshot| {
            self.session_grid.routes.routes_available(
                *snapshot,
                &state.project,
                state.revision,
                self.project_generation,
            )
        }) else {
            self.error = Some("wait for audio to catch up before saving a scene".into());
            return;
        };
        let owner = |track: TrackId| {
            self.session_grid
                .routes
                .entry_for_track(snapshot, true, track.value())
                .map(|entry| entry.owner)
        };
        let clips: Vec<_> = state
            .project
            .session_cells()
            .iter()
            .filter_map(|cell| {
                let clip = cell.clip_id()?;
                let playing = SessionRouteOwner::Session {
                    clip_id: clip.value(),
                };
                (owner(cell.track()) == Some(playing)).then_some(clip)
            })
            .collect();
        if clips.is_empty() {
            self.error = Some("launch a console clip before saving a scene".into());
            return;
        }
        let stopped = state
            .project
            .tracks()
            .iter()
            .filter(|track| {
                !track.is_group() && owner(track.id()) == Some(SessionRouteOwner::Silence)
            })
            .map(|track| track.id())
            .collect();
        let name = format!("scene {}", state.project.scenes().len() + 1);
        self.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SceneFromClips {
                name,
                clips,
                stopped,
            },
        )));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;
