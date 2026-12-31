//! Resolution of clip painting, move, copy, duplicate, and grouping edits.
use super::*;

impl WorkerLoop {
    pub(super) fn resolve_clip_edit(
        &mut self,
        request: &Request,
        exec: &RequestExecution,
    ) -> Option<Result<Command, String>> {
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    revision,
                    auto_color_group_tracks,
                    project_generation,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    ..
                },
            ..
        } = &self.core;
        let revision = *revision;
        let project_generation = *project_generation;
        let auto_color = auto_color_group_tracks.load(Ordering::Acquire);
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
                    Command::Clip(cmd) => match cmd.as_ref() {
                        hex_project::ClipCommand::PlaceConsoleSelection {
                            placements,
                            target,
                            ..
                        } => {
                            !placements.is_empty()
                                && placements.len() <= hex_project::MAX_SESSION_CELLS
                                && !matches!(
                                    target,
                                    hex_project::SessionColumnTarget::WithChain {
                                        setups: Some(_),
                                        ..
                                    }
                                )
                        }
                        hex_project::ClipCommand::TransferSessionClips {
                            placements,
                            target,
                            copy,
                        } => {
                            !placements.is_empty()
                                && placements.len() <= hex_project::MAX_SESSION_CELLS
                                && match target {
                                    hex_project::SessionColumnTarget::WithChain {
                                        setups, ..
                                    } => setups.is_none() && !*copy,
                                    _ => true,
                                }
                        }
                        hex_project::ClipCommand::MoveClipWithOverwrite { .. }
                        | hex_project::ClipCommand::CopyClipTo { .. }
                        | hex_project::ClipCommand::CopyTimeRangeToConsole { .. }
                        | hex_project::ClipCommand::ExchangeSectionAlternative { .. }
                        | hex_project::ClipCommand::CaptureSectionAlternative(_)
                        | hex_project::ClipCommand::CopyArrangementSceneToConsole { .. }
                        | hex_project::ClipCommand::CopyArrangementClipToConsoleCell { .. }
                        | hex_project::ClipCommand::CopyConsoleClipToArrangement { .. }
                        | hex_project::ClipCommand::MoveClipToNewTrack { .. }
                        | hex_project::ClipCommand::MoveClipWithChain { setup: None, .. }
                        | hex_project::ClipCommand::CopyClipToNewTrack { .. }
                        | hex_project::ClipCommand::DuplicateAliasClipToNewTrack { .. } => true,
                        hex_project::ClipCommand::MoveClipsWithOverwrite { clips, .. }
                        | hex_project::ClipCommand::MoveClipsToNewTracks { clips, .. }
                        | hex_project::ClipCommand::DuplicateAliasClipsAt { clips, .. }
                        | hex_project::ClipCommand::DuplicateAliasClipsToNewTracks {
                            clips, ..
                        } => !clips.is_empty() && clips.len() <= hex_project::MAX_CLIPS,
                        _ => false,
                    },
                    Command::Midi(cmd) => matches!(
                        cmd.as_ref(),
                        hex_project::MidiCommand::MoveMidiClipWithOverwrite { .. }
                            | hex_project::MidiCommand::CopyMidiClipTo { .. }
                            | hex_project::MidiCommand::MoveMidiClipToNewTrack { .. }
                            | hex_project::MidiCommand::CopyMidiClipToNewTrack { .. }
                    ),
                    _ => false,
                } {
                    Err("clip move canceled · invalid move request".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before moving clips".into())
                } else {
                    use hex_project::{ClipCommand, ClipTrackSetup, SessionColumnTarget};
                    let project = session.project();
                    let mut capture = |sources: &[hex_project::TrackId], before| {
                        let projected = if let Some(audio) = self.events.sampler_edit_audio() {
                            plugin_state_save::project_with_current_plugins(
                                project,
                                &hex_project::TrackSelectionIds::new(sources)
                                    .map_err(|error| error.to_string())?,
                                hex_engine::AudioSourceContext {
                                    project_generation,
                                    editor_revision: revision,
                                },
                                &RequestCancellation::new(
                                    Arc::clone(&session.shutdown),
                                    Arc::clone(&self.core.doc.document_intent),
                                    exec.meta.request_document_intent,
                                ),
                                audio,
                                "clip move cancelled",
                            )?
                        } else {
                            None
                        };

                        let current = projected.as_ref().unwrap_or(project);
                        sources
                            .iter()
                            .map(|&id| {
                                ClipTrackSetup::capture(current, id, before)
                                    .map(|setup| (id, setup))
                                    .map_err(|e| e.to_string())
                            })
                            .collect::<Result<std::collections::BTreeMap<_, _>, String>>()
                    };
                    (|| {
                        let resolved = match command.as_clip() {
                            Some(ClipCommand::MoveClipWithChain {
                                clip,
                                source,
                                before_track,
                                position,
                                ..
                            }) => {
                                let setup = capture(&[*source], *before_track)?
                                    .remove(source)
                                    .ok_or("missing source setup")?;
                                Command::from(ClipCommand::MoveClipWithChain {
                                    clip: *clip,
                                    source: *source,
                                    before_track: *before_track,
                                    position: *position,
                                    setup: Some(Arc::new(setup)),
                                })
                            }
                            Some(ClipCommand::PlaceConsoleSelection {
                                placements,
                                target: SessionColumnTarget::WithChain { before, .. },
                                group,
                            }) => {
                                let ids: std::collections::BTreeSet<_> =
                                    placements.iter().map(|p| p.source_track).collect();
                                let setups =
                                    capture(&ids.into_iter().collect::<Vec<_>>(), *before)?;
                                Command::from(ClipCommand::PlaceConsoleSelection {
                                    placements: placements.clone(),
                                    target: SessionColumnTarget::WithChain {
                                        before: *before,
                                        setups: Some(Arc::new(setups)),
                                    },
                                    group: *group,
                                })
                            }
                            Some(ClipCommand::TransferSessionClips {
                                placements,
                                target: SessionColumnTarget::WithChain { before, .. },
                                ..
                            }) => {
                                let ids: std::collections::BTreeSet<_> =
                                    placements.iter().map(|p| p.track).collect();
                                let setups =
                                    capture(&ids.into_iter().collect::<Vec<_>>(), *before)?;
                                Command::from(ClipCommand::TransferSessionClips {
                                    placements: placements.clone(),
                                    target: SessionColumnTarget::WithChain {
                                        before: *before,
                                        setups: Some(Arc::new(setups)),
                                    },
                                    copy: false,
                                })
                            }
                            _ => command.clone(),
                        };
                        Ok(resolved.with_auto_group_color(auto_color))
                    })()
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
                    Ok(Command::from(
                        hex_project::ClipCommand::CopyArrangementAudioClipToNewSessionTrack {
                            source: *source,
                            before_track: *before_track,
                            scene: *scene,
                            initial_gain: *initial_gain,
                        },
                    )
                    .with_auto_group_color(auto_color))
                } else if session.project().midi_clip(*source).is_some() {
                    Ok(Command::from(
                        hex_project::ClipCommand::CopyArrangementMidiToNewSessionTrack {
                            source: *source,
                            before_track: *before_track,
                            scene: *scene,
                            initial_gain: *initial_gain,
                        },
                    )
                    .with_auto_group_color(auto_color))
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
                        Command::from(hex_project::ClipCommand::DuplicateAliasClips(clips.clone()))
                    } else {
                        Command::from(hex_project::ClipCommand::DuplicateClips(clips.clone()))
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
                    Ok(Command::from(
                        hex_project::ClipCommand::DuplicateSessionCell {
                            track: *track,
                            scene: *scene,
                            alias: *alias,
                        },
                    ))
                },
            ),
            Request::DuplicateSessionCells {
                only,
                project_generation: captured_generation,
                revision: captured_revision,
                tracks,
                scenes,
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
                    Ok(Command::from(
                        hex_project::ClipCommand::DuplicateSessionCells {
                            only: only.clone(),
                            tracks: tracks.clone(),
                            scenes: scenes.clone(),
                            alias: *alias,
                        },
                    ))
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
                    Ok(Command::from(hex_project::ClipCommand::GroupClips(
                        clips.clone(),
                    )))
                },
            ),
            Request::GroupTimeRange {
                project_generation: captured_generation,
                revision: captured_revision,
                range,
                mode,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("clip grouping canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before grouping clips".into())
                } else if let hex_project::TimeRangeGrouping::LoopDuplicate { extend } = *mode {
                    Ok(Command::from(hex_project::ClipCommand::LoopTimeRange {
                        range: range.clone(),
                        extend,
                    }))
                } else if *mode == hex_project::TimeRangeGrouping::Repeat {
                    Ok(Command::from(hex_project::ClipCommand::RegroupAudioLoop(
                        range.clone(),
                    )))
                } else if *mode == hex_project::TimeRangeGrouping::CreateIfEmpty {
                    Ok(Command::from(
                        hex_project::ClipCommand::GroupTimeRangeOrCreate(range.clone()),
                    ))
                } else {
                    Ok(Command::from(hex_project::ClipCommand::GroupTimeRange(
                        range.clone(),
                    )))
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
                    Ok(Command::from(
                        hex_project::ClipCommand::GroupAudioEventRange {
                            clip: *clip,
                            start: *start,
                            end: *end,
                        },
                    ))
                },
            ),
            _ => None,
        }
    }
}
