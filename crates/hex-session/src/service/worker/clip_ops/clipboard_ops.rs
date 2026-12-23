//! Track ordering, clip grouping and clip/time-range clipboard worker operations.
use super::super::*;
use std::ops::ControlFlow;

const EMPTY_CLIPBOARD: &str = if cfg!(target_os = "macos") {
    "time clipboard is empty · cmd-x to cut or cmd-c to copy a selection"
} else {
    "time clipboard is empty · ctrl-x to cut or ctrl-c to copy a selection"
};

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::ReorderTracks { .. } | Request::ReparentTracks { .. } => {
            ctx.outcome.error = Some("track reorder target was not resolved".into());
        }

        Request::MoveExistingClips { .. } => {
            ctx.outcome.error = Some("clip move target was not resolved".into());
        }

        Request::CopyArrangementClipToConsoleTrack { .. } => {
            ctx.outcome.error = Some("console clip target was not resolved".into());
        }

        Request::DuplicateClips { .. }
        | Request::DuplicateAliasClips { .. }
        | Request::DuplicateSessionCell { .. } => {
            ctx.outcome.error = Some("clip duplication target was not resolved".into());
        }

        Request::GroupClips { .. } | Request::GroupTimeRange { .. } => {
            ctx.outcome.error = Some("clip grouping target was not resolved".into());
        }

        Request::TrackClipboard {
            action: TrackClipboardAction::Copy(tracks),
            ..
        } => {
            let cancellation = RequestCancellation::new(
                Arc::clone(&ctx.worker.doc.session.shutdown),
                Arc::clone(&ctx.worker.doc.document_intent),
                ctx.meta.request_document_intent,
            );
            match plugin_state_save::capture_tracks_for_clipboard(
                ctx.worker.doc.session.project(),
                &tracks,
                false,
                hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision,
                },
                &cancellation,
                ctx.worker.io.events.sampler_edit_audio(),
                "track copy cancelled",
            ) {
                Ok(captured) => {
                    ctx.worker.doc.track_clipboard = Some(Arc::new(captured));
                    ctx.outcome.status = Some("tracks copied".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::TrackClipboard { .. } => {
            ctx.outcome.error = Some("track clipboard request was not resolved".into())
        }

        Request::CopyClips(ids) => match ctx.worker.doc.session.project().capture_clips(&ids) {
            Ok(captured) => {
                ctx.worker.doc.range_clipboard =
                    Some(ArrangementClipboard::Clips(Arc::new(captured)));
                ctx.outcome.status = Some("clips copied".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason.to_string()),
        },

        Request::CutClips(ids) => match ctx.worker.doc.session.project().capture_clips(&ids) {
            Ok(captured) => {
                match resident_audio::execute_command(
                    &mut ctx.worker.doc.session,
                    Command::from(hex_project::ClipCommand::EditClips {
                        clips: ids,
                        edit: hex_project::ClipEdit::Delete,
                    }),
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision.saturating_add(1),
                    },
                    ctx.worker.io.events,
                    &mut ctx.worker.media.resident_snapshot,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(prepared),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                ) {
                    Ok((_, prepared)) => {
                        ctx.worker.doc.range_clipboard =
                            Some(ArrangementClipboard::Clips(Arc::new(captured)));
                        if !Arc::ptr_eq(
                            &ctx.worker.doc.session.project_arc(),
                            &ctx.worker.doc.state.project,
                        ) {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                        }
                        ctx.outcome.status = Some("clips cut".into());
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            }
            Err(reason) => ctx.outcome.error = Some(reason.to_string()),
        },

        Request::CopyTimeRange(range) => {
            match ctx.worker.doc.session.project().capture_time_range(&range) {
                Ok(captured) => {
                    ctx.worker.doc.range_clipboard =
                        Some(ArrangementClipboard::Range(Arc::new(captured)));
                    ctx.outcome.status = Some("time selection copied".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::CutTimeRange(range) => {
            let locked = ctx.worker.doc.automation_locked.load(Ordering::Acquire);
            match ctx.worker.doc.session.project().capture_time_range(&range) {
                Ok(captured) => {
                    match resident_audio::execute_command(
                        &mut ctx.worker.doc.session,
                        Command::from(hex_project::ClipCommand::DeleteTimeRange { range })
                            .with_locked_automation(locked),
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact.as_ref()),
                        hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                        },
                        ctx.worker.io.events,
                        &mut ctx.worker.media.resident_snapshot,
                        ctx.worker.io.export_lane.admission_with_resident_owners(
                            ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                                hex_engine::native_device_resources::ControlSamplerSelection {
                                    sources: ctx.worker.media.current_sources.as_ref(),
                                    prepared: Some(prepared),
                                }
                            }),
                            ctx.worker.media.resident_seek.as_ref(),
                            ctx.worker.media.resident_preview.as_ref(),
                        ),
                    ) {
                        Ok((_, prepared)) => {
                            ctx.worker.doc.range_clipboard =
                                Some(ArrangementClipboard::Range(Arc::new(captured)));
                            if !Arc::ptr_eq(
                                &ctx.worker.doc.session.project_arc(),
                                &ctx.worker.doc.state.project,
                            ) {
                                ctx.worker.doc.unsaved = true;
                                ctx.outcome.canonical.replacement_revision = Some(prepared);
                            }
                            ctx.outcome.status = Some("time selection cut".into());
                        }
                        Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                    }
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::PasteTimeRange { track, frame }
        | Request::PasteInPlace {
            track,
            frame,
            audition_timing: None,
        } => handle_paste(ctx, track, frame, None),

        Request::PasteInPlace {
            track,
            frame,
            audition_timing: Some(timing),
        } => handle_paste(ctx, track, frame, Some((track, frame, timing))),

        Request::PasteTimeRangeInto(target) => {
            let locked = ctx.worker.doc.automation_locked.load(Ordering::Acquire);
            if let Some(clipboard) = &ctx.worker.doc.range_clipboard {
                match resident_audio::execute_command(
                    &mut ctx.worker.doc.session,
                    match clipboard {
                        ArrangementClipboard::Range(clipboard) => {
                            Command::from(hex_project::ClipCommand::PasteTimeRangeInto {
                                clipboard: Arc::clone(clipboard),
                                target,
                            })
                            .with_locked_automation(locked)
                        }
                        ArrangementClipboard::Clips(clipboard) => {
                            Command::from(hex_project::ClipCommand::PasteClipsInto {
                                clipboard: Arc::clone(clipboard),
                                target,
                            })
                            .with_locked_automation(locked)
                        }
                    },
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision.saturating_add(1),
                    },
                    ctx.worker.io.events,
                    &mut ctx.worker.media.resident_snapshot,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(prepared),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                ) {
                    Ok((result, prepared)) => {
                        if !Arc::ptr_eq(
                            &ctx.worker.doc.session.project_arc(),
                            &ctx.worker.doc.state.project,
                        ) {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                            if matches!(clipboard, ArrangementClipboard::Clips(_))
                                && result != hex_project::Created::None
                            {
                                ctx.outcome.canonical.created = Some(result);
                            }
                            ctx.outcome.status = Some(
                                match clipboard {
                                    ArrangementClipboard::Range(_) => "time selection pasted",
                                    ArrangementClipboard::Clips(_) => "clips pasted",
                                }
                                .into(),
                            );
                        }
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            } else {
                ctx.outcome.error = Some(EMPTY_CLIPBOARD.into());
            }
        }

        Request::InsertTimeRange { track, frame } => {
            let locked = ctx.worker.doc.automation_locked.load(Ordering::Acquire);
            if let Some(clipboard) = &ctx.worker.doc.range_clipboard {
                match resident_audio::execute_command(
                    &mut ctx.worker.doc.session,
                    match clipboard {
                        ArrangementClipboard::Range(clipboard) => {
                            Command::from(hex_project::ClipCommand::InsertTimeRangeOnSourceTracks {
                                clipboard: Arc::clone(clipboard),
                                track,
                                frame,
                            })
                            .with_locked_automation(locked)
                        }
                        ArrangementClipboard::Clips(clipboard) => {
                            Command::from(hex_project::ClipCommand::PasteClips {
                                clipboard: Arc::clone(clipboard),
                                track,
                                frame,
                                insert: true,
                            })
                            .with_locked_automation(locked)
                        }
                    },
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision.saturating_add(1),
                    },
                    ctx.worker.io.events,
                    &mut ctx.worker.media.resident_snapshot,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(prepared),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                ) {
                    Ok((result, prepared)) => {
                        if !Arc::ptr_eq(
                            &ctx.worker.doc.session.project_arc(),
                            &ctx.worker.doc.state.project,
                        ) {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                        }
                        if matches!(clipboard, ArrangementClipboard::Clips(_)) {
                            ctx.outcome.canonical.created = Some(result);
                        }
                        ctx.outcome.status = Some("time selection inserted".into());
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            } else {
                ctx.outcome.error = Some(EMPTY_CLIPBOARD.into());
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}

fn handle_paste(
    ctx: &mut WorkerDispatch<'_>,
    track: hex_project::TrackId,
    frame: u64,
    audition: Option<(
        hex_project::TrackId,
        u64,
        hex_engine::playback::BrowserAuditionTiming,
    )>,
) {
    let locked = ctx.worker.doc.automation_locked.load(Ordering::Acquire);
    let Some(clipboard) = &ctx.worker.doc.range_clipboard else {
        ctx.outcome.error = Some(EMPTY_CLIPBOARD.into());
        return;
    };
    match resident_audio::execute_paste_command(
        &mut ctx.worker.doc.session,
        match clipboard {
            ArrangementClipboard::Range(clipboard) => {
                Command::from(hex_project::ClipCommand::PasteTimeRangeOnSourceTracks {
                    clipboard: Arc::clone(clipboard),
                    track,
                    frame,
                })
                .with_locked_automation(locked)
            }
            ArrangementClipboard::Clips(clipboard) => {
                Command::from(hex_project::ClipCommand::PasteClips {
                    clipboard: Arc::clone(clipboard),
                    track,
                    frame,
                    insert: false,
                })
                .with_locked_automation(locked)
            }
        },
        audition,
        ctx.worker
            .media
            .compiled
            .as_ref()
            .map(|(_, artifact)| artifact.as_ref()),
        hex_engine::AudioSourceContext {
            project_generation: ctx.worker.doc.project_generation,
            editor_revision: ctx.worker.doc.revision.saturating_add(1),
        },
        resident_audio::ResidentWorkerContext {
            events: ctx.worker.io.events,
            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(prepared),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            ),
        },
        &mut ctx.worker.media.resident_snapshot,
    ) {
        Ok((result, prepared)) => {
            if !Arc::ptr_eq(
                &ctx.worker.doc.session.project_arc(),
                &ctx.worker.doc.state.project,
            ) {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
            }
            // Clip pastes report the clips they created.
            if matches!(clipboard, ArrangementClipboard::Clips(_)) {
                ctx.outcome.canonical.created = Some(result);
            }
            ctx.outcome.status = Some(
                match clipboard {
                    ArrangementClipboard::Range(_) => "time selection pasted",
                    ArrangementClipboard::Clips(_) => "clips pasted",
                }
                .into(),
            );
        }
        Err(reason) => ctx.outcome.error = Some(reason.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_clips_rejects_empty_selection_cleanly() {
        let project = Project::new(48_000).unwrap();
        assert!(project.capture_clips(&[]).is_err());
    }
}
