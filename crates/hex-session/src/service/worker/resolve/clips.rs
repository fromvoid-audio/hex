//! Resolution of clip painting, move, copy, duplicate, and grouping edits.
use super::*;

impl WorkerLoop {
    pub(super) fn resolve_clip_edit(&self, request: &Request) -> Option<Result<Command, String>> {
        let WorkerLoopCore {
            session,
            revision,
            project_generation,
            device_gesture,
            tuning_gesture,
            pending_sampler_parameter,
            ..
        } = &self.core;
        let revision = *revision;
        let project_generation = *project_generation;
        match request {
            Request::PaintMidiClip(intent) => Some(intent.resolve(
                hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                },
                pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some(),
            )),
            Request::MoveExistingClips {
                project_generation: captured_generation,
                revision: captured_revision,
                command,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("clip move canceled · project changed".to_owned())
                } else if !match command {
                    Command::MoveClipWithOverwrite { .. }
                    | Command::MoveMidiClipWithOverwrite { .. }
                    | Command::CopyClipTo { .. }
                    | Command::CopyMidiClipTo { .. }
                    | Command::MoveClipToNewTrack { .. }
                    | Command::MoveMidiClipToNewTrack { .. }
                    | Command::CopyClipToNewTrack { .. }
                    | Command::CopyMidiClipToNewTrack { .. }
                    | Command::DuplicateAliasClipToNewTrack { .. } => true,
                    Command::MoveClipsWithOverwrite { clips, .. }
                    | Command::DuplicateAliasClipsAt { clips, .. } => {
                        !clips.is_empty() && clips.len() <= hex_project::MAX_CLIPS
                    }
                    _ => false,
                } {
                    Err("clip move canceled · invalid move request".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before moving clips".into())
                } else {
                    Ok(command.clone())
                },
            ),
            Request::CopyArrangementClipToConsoleTrack {
                project_generation: captured_generation,
                revision: captured_revision,
                source,
                before_track,
                scene,
                initial_gain,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("console clip insertion canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err(
                        "finish or cancel the active gesture before inserting a console clip"
                            .into(),
                    )
                } else if session.project().clip(*source).is_some() {
                    Ok(Command::CopyArrangementAudioClipToNewSessionTrack {
                        source: *source,
                        before_track: *before_track,
                        scene: *scene,
                        initial_gain: *initial_gain,
                    })
                } else if session.project().midi_clip(*source).is_some() {
                    Ok(Command::CopyArrangementMidiToNewSessionTrack {
                        source: *source,
                        before_track: *before_track,
                        scene: *scene,
                        initial_gain: *initial_gain,
                    })
                } else {
                    Err("arrangement source no longer exists".into())
                },
            ),
            Request::DuplicateClips {
                project_generation: captured_generation,
                revision: captured_revision,
                clips,
            }
            | Request::DuplicateAliasClips {
                project_generation: captured_generation,
                revision: captured_revision,
                clips,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("clip duplication canceled · project changed".to_owned())
                } else if clips.is_empty() || clips.len() > hex_project::MAX_CLIPS {
                    Err("clip duplication exceeds project limits".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before duplicating clips".into())
                } else {
                    Ok(if matches!(&request, Request::DuplicateAliasClips { .. }) {
                        Command::DuplicateAliasClips(clips.clone())
                    } else {
                        Command::DuplicateClips(clips.clone())
                    })
                },
            ),
            Request::DuplicateSessionCell {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                scene,
                alias,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("console duplication canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before duplicating clips".into())
                } else {
                    Ok(Command::DuplicateSessionCell {
                        track: *track,
                        scene: *scene,
                        alias: *alias,
                    })
                },
            ),
            Request::GroupClips {
                project_generation: captured_generation,
                revision: captured_revision,
                clips,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("clip grouping canceled · project changed".into())
                } else if clips.is_empty() || clips.len() > hex_project::MAX_CLIPS {
                    Err("invalid clip grouping selection count".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before grouping clips".into())
                } else {
                    Ok(Command::GroupClips(clips.clone()))
                },
            ),
            Request::GroupTimeRange {
                project_generation: captured_generation,
                revision: captured_revision,
                range,
                create_if_empty,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("clip grouping canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before grouping clips".into())
                } else if *create_if_empty {
                    Ok(Command::GroupTimeRangeOrCreate(range.clone()))
                } else {
                    Ok(Command::GroupTimeRange(range.clone()))
                },
            ),
            Request::GroupAudioEvents {
                project_generation: captured_generation,
                revision: captured_revision,
                clip,
                start,
                end,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("audio event grouping canceled · project changed".into())
                } else if start >= end {
                    Err("select audio events to group".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before grouping audio events".into())
                } else {
                    Ok(Command::GroupAudioEventRange {
                        clip: *clip,
                        start: *start,
                        end: *end,
                    })
                },
            ),
            _ => None,
        }
    }
}
