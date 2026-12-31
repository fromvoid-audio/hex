//! Console placement is resolved on control-side candidate metadata, never by ID guesses.
use crate::{SessionError, import_batch::AudioBatchDestination};
use hex_project::{
    Command, Created, Project, SceneId, SessionCellContent, SessionSceneTarget, TrackId,
};

/// One source targets a stable cell/row, or creates one normal track and an explicit scene target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleDestination {
    Cell {
        track: TrackId,
        scene: SceneId,
    },
    InsertScene {
        track: TrackId,
        before: Option<SceneId>,
    },
    NewTrack {
        before_track: Option<TrackId>,
        scene: SessionSceneTarget,
    },
}

impl ConsoleDestination {
    /// The same read-only policy used by UI preview and worker admission.
    pub fn validate(self, project: &Project) -> Result<(), SessionError> {
        validate(project, self, 1)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ResolvedCell {
    pub track: TrackId,
    pub scene: SceneId,
}

pub(crate) fn validate(
    project: &Project,
    target: ConsoleDestination,
    count: usize,
) -> Result<(), SessionError> {
    if count != 1 {
        return Err(SessionError::Invalid(
            "console drop requires one audio source",
        ));
    }
    let (track, scene) = match target {
        ConsoleDestination::Cell { track, scene } => (track, Some(scene)),
        ConsoleDestination::InsertScene { track, before } => {
            SessionSceneTarget::Insert { before }.validate(project)?;
            (track, before)
        }
        ConsoleDestination::NewTrack {
            before_track,
            scene,
        } => {
            if project.tracks().len() >= hex_project::MAX_TRACKS {
                return Err(SessionError::Invalid("track limit reached"));
            }
            if before_track.is_some_and(|id| project.track(id).is_none()) {
                return Err(SessionError::Invalid(
                    "track insertion anchor no longer exists",
                ));
            }
            scene.validate(project)?;
            return Ok(());
        }
    };
    project
        .track(track)
        .ok_or(SessionError::Invalid("console track no longer exists"))?;
    if scene.is_some_and(|id| !project.scenes().iter().any(|s| s.id() == id)) {
        return Err(SessionError::Invalid("console scene no longer exists"));
    }
    Ok(())
}

pub(crate) fn prefix(
    project: &Project,
    destination: AudioBatchDestination,
    count: usize,
    track_name: &str,
    new_track_gain: Option<f32>,
    auto_color_group_tracks: bool,
) -> Result<(Vec<Command>, Option<ResolvedCell>), SessionError> {
    let AudioBatchDestination::Console(target) = destination else {
        return Ok((Vec::new(), None));
    };
    validate(project, target, count)?;
    let mut commands = Vec::new();
    commands
        .try_reserve_exact(3)
        .map_err(|_| SessionError::Allocation)?;
    let cell = match target {
        ConsoleDestination::Cell { track, scene } => {
            if project.session_cell(track, scene).is_some() {
                commands.push(Command::from(hex_project::ClipCommand::ClearSessionCell {
                    track,
                    scene,
                }));
            }
            ResolvedCell { track, scene }
        }
        ConsoleDestination::InsertScene { track, before } => {
            let command = Command::from(hex_project::ClipCommand::InsertScene {
                name: format!("scene {}", project.scenes().len() + 1),
                before,
            });
            // Preview allocates the actual ID on a single cloned candidate.
            // The unchanged canonical batch repeats that command; it never scans
            // for a latest ID or commits throwaway history.
            let (_, Created::Scene(scene)) = project.preview_command(command.clone())? else {
                return Err(SessionError::Invalid(
                    "console insertion did not create a scene",
                ));
            };
            commands.push(command);
            ResolvedCell { track, scene }
        }
        ConsoleDestination::NewTrack {
            before_track,
            scene,
        } => {
            let command = Command::from(hex_project::TrackCommand::InsertTrack {
                name: track_name.into(),
                before_track,
            })
            .with_auto_group_color(auto_color_group_tracks);
            let (mut projected, Created::Track(track)) =
                project.preview_command(command.clone())?
            else {
                return Err(SessionError::Invalid(
                    "console insertion did not create a track",
                ));
            };
            commands.push(command);
            if let Some(gain) = new_track_gain {
                let gain_command = Command::from(hex_project::TrackCommand::Gain { track, gain });
                projected = projected.preview_command(gain_command.clone())?.0;
                commands.push(gain_command);
            }
            let scene = match scene {
                SessionSceneTarget::Existing(scene) => scene,
                SessionSceneTarget::Insert { before } => {
                    let command = Command::from(hex_project::ClipCommand::InsertScene {
                        name: format!("scene {}", project.scenes().len() + 1),
                        before,
                    });
                    let (_, Created::Scene(scene)) = projected.preview_command(command.clone())?
                    else {
                        return Err(SessionError::Invalid(
                            "console insertion did not create a scene",
                        ));
                    };
                    commands.push(command);
                    scene
                }
            };
            ResolvedCell { track, scene }
        }
    };
    Ok((commands, Some(cell)))
}

pub(crate) fn normalize(
    project: &Project,
    results: &[Created],
    cell: Option<ResolvedCell>,
    count: usize,
) -> Result<Vec<Created>, SessionError> {
    let mut created = Vec::new();
    created
        .try_reserve_exact(count)
        .map_err(|_| SessionError::Allocation)?;
    if let Some(cell) = cell {
        let Some(SessionCellContent::Audio(audio)) = project.session_cell(cell.track, cell.scene)
        else {
            return Err(SessionError::Invalid(
                "console import candidate has no audio cell",
            ));
        };
        let mut clips = results.iter().filter_map(|result| {
            if let Created::SessionClip(id) = result {
                Some(*id)
            } else {
                None
            }
        });
        if clips.next() != Some(audio.id()) || clips.next().is_some() {
            return Err(SessionError::Invalid(
                "console import result differs from exact cell",
            ));
        }
        created.push(Created::Imported {
            track: cell.track,
            asset: audio.asset(),
            clip: audio.id(),
        });
    } else {
        for result in results
            .iter()
            .filter(|result| matches!(result, Created::Imported { .. }))
        {
            if created.len() == count {
                return Err(SessionError::Invalid("audio import has extra results"));
            }
            created.push(*result);
        }
    }
    if created.len() != count {
        return Err(SessionError::Invalid("audio import result count differs"));
    }
    Ok(created)
}

/// One live recording. Its destination is the final cell in the batch.
/// Earlier windows refer to this same file, in original recording order.
#[derive(Debug)]
pub struct ConsoleRecording {
    pub(crate) earlier: Vec<hex_project::CapturedAudioCell>,
    pub(crate) frames: Option<u64>,
}

impl ConsoleRecording {
    pub(crate) fn validate(
        &self,
        project: &Project,
        destination: AudioBatchDestination,
    ) -> Result<(), SessionError> {
        let AudioBatchDestination::Console(ConsoleDestination::Cell { track, scene }) = destination
        else {
            return Err(SessionError::Invalid(
                "recording needs an existing console destination",
            ));
        };
        if self.earlier.len() >= hex_project::MAX_SCENES {
            return Err(SessionError::Invalid("too many recorded audio cells"));
        }
        let mut previous = 0;
        for (i, cell) in self.earlier.iter().enumerate() {
            if cell.end_frame <= previous
                || self.frames.is_none_or(|frames| cell.end_frame >= frames)
                || cell.period == Some(hex_project::BeatTime::ZERO)
                || (cell.track, cell.scene) == (track, scene)
                || self.earlier[..i]
                    .iter()
                    .any(|other| (other.track, other.scene) == (cell.track, cell.scene))
            {
                return Err(SessionError::Invalid(
                    "invalid or repeated recording boundary",
                ));
            }
            validate(
                project,
                ConsoleDestination::Cell {
                    track: cell.track,
                    scene: cell.scene,
                },
                1,
            )?;
            previous = cell.end_frame;
        }
        if self
            .earlier
            .iter()
            .map(|c| (c.track, c.scene))
            .chain([(track, scene)])
            .any(|(id, scene)| project.session_cell(id, scene).is_some())
        {
            return Err(SessionError::Invalid(
                "recording destination is occupied · take retained",
            ));
        }
        Ok(())
    }
}

/// Both media backends must reserve all recording history before publishing.
/// Only ordinary imports may carry setup commands that replace existing cells.
pub(crate) fn execute_import<T>(
    editor: &mut hex_project::Editor,
    mut commands: Vec<Command>,
    options: super::AudioImportOptions,
    recording: Option<&ConsoleRecording>,
    prepare: impl FnOnce(&Project, &[Created]) -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    if let Some(recording) = recording {
        let Some(command) = commands.pop().filter(|_| commands.is_empty()) else {
            return Err(SessionError::Invalid(
                "recording requires one empty destination",
            ));
        };
        if !matches!(
            command.as_clip(),
            Some(hex_project::ClipCommand::ImportPreparedSessionAudioClip {playback_frames,..})
                if recording.frames.is_none_or(|expected| expected == *playback_frames)
        ) {
            return Err(SessionError::Invalid(
                "recorded file differs from the confirmed take",
            ));
        }
        return editor
            .execute_audio_cells_prepared(command, &recording.earlier, prepare)
            .map(|(_, value)| value);
    }
    editor
        .execute_grouped_audio_imports_prepared(
            commands,
            options.warp,
            options.new_track_gain,
            options.history_group,
            options.recording_offset,
            prepare,
        )
        .map(|(_, value)| value)
}
