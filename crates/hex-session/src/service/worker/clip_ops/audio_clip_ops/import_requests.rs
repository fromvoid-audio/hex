//! Audio file, batch, and project-sample import request handling on the session worker.
use super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    let auto_color_group_tracks = ctx
        .worker
        .doc
        .auto_color_group_tracks
        .load(Ordering::Acquire);
    match request {
        Request::GroupAudioEvents { .. } => {
            ctx.outcome.error = Some("audio event grouping target was not resolved".into());
        }

        Request::ReplaceClipSampleFile {
            clip,
            event,
            expected_asset,
            path,
            ..
        } => {
            if let Err(error) = replace_file(ctx, clip, event, expected_asset, path) {
                ctx.outcome.error = Some(error);
            }
        }
        Request::InsertProjectSample {
            project_generation: _,
            revision: _,
            asset,
            destination,
            new_track_gain,
            warp,
            audition_timing,
        } => {
            let cancellation = RequestCancellation::new(
                Arc::clone(&ctx.worker.doc.session.shutdown),
                Arc::clone(&ctx.worker.doc.document_intent),
                ctx.meta.request_document_intent,
            );
            let mut admit = || {
                if cancellation.is_cancelled() {
                    Err(SessionError::Invalid(
                        "sample insertion canceled · project changed",
                    ))
                } else {
                    Ok(())
                }
            };
            let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(prepared),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            );
            let mut imported_resident = None;
            let result = if ctx.worker.doc.session.audio_mode() != DocumentAudioMode::Resident {
                Err(SessionError::Invalid(
                    "project sample placement requires resident audio",
                ))
            } else if let Some(sink) = ctx.worker.io.events.resident_audio() {
                ctx.worker.doc.session.place_existing_asset_revision_using(
                    crate::import_batch::ProjectSampleImport {
                        asset,
                        destination,
                        new_track_gain,
                        warp,
                        auto_color_group_tracks,
                    },
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    &mut admit,
                    |input, admit| {
                        let snapshot = resident_audio::prepare_import_playback(
                            input,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
                            admission,
                            ctx.worker.media.resident_snapshot.as_ref(),
                            resident_audio::ImportPlayback::samples(
                                destination,
                                audition_timing,
                                &cancellation,
                            ),
                            admit,
                        )?;
                        let prepared = Arc::clone(&snapshot.prepared);
                        imported_resident = Some(snapshot);
                        Ok(prepared)
                    },
                )
            } else {
                admission
                    .check_legacy_stage(&ctx.worker.doc.session, &[])
                    .and_then(|()| {
                        ctx.worker.doc.session.place_existing_asset_revision_using(
                            crate::import_batch::ProjectSampleImport {
                                asset,
                                destination,
                                new_track_gain,
                                warp,
                                auto_color_group_tracks,
                            },
                            ctx.worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, artifact)| artifact.as_ref()),
                            &mut admit,
                            crate::import_batch::prepare_asset_free,
                        )
                    })
            };
            match result {
                Ok((result, prepared)) => {
                    if let Some(snapshot) = imported_resident {
                        ctx.worker.media.resident_snapshot = Some(snapshot);
                    }
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.created = Some(result);
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.status = Some("project sample inserted".into());
                }
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
                }
            }
        }

        Request::ImportAudioBatch {
            work,
            paths,
            destination,
            context,
            control,
            options,
            audition_timing,
        } => {
            let options = crate::import_batch::AudioImportOptions {
                auto_color_group_tracks: options.auto_color_group_tracks || auto_color_group_tracks,
                ..options
            };
            ctx.outcome.payload = OutcomePayload::Clip(ClipOutcome::AudioBatch {
                complete: Some(Arc::clone(&control)),
                failure: None,
            });
            let timing = if paths.len() == 1 {
                audition_timing
            } else {
                None
            };
            let actual = AudioBatchContext {
                project_generation: ctx.worker.doc.project_generation,
                revision: ctx.worker.doc.revision,
                active_gesture: ctx.worker.devices.device_gesture.snapshot().is_some(),
            };
            let mut imported_resident = None;
            use crate::import_batch_decode::AudioBatchWork;
            let sequence =
                matches!(&work, AudioBatchWork::Recording(run) if !run.earlier.is_empty());
            let stale = match &work {
                AudioBatchWork::Inline | AudioBatchWork::Recording(_) => context != actual,
                _ => {
                    context.project_generation != actual.project_generation || actual.active_gesture
                }
            };
            let result = if stale {
                Err(crate::import_batch_decode::AudioBatchError::ContextChanged)
            } else {
                AudioBatchImport::capture_for_work(
                    paths,
                    destination,
                    &ctx.worker.doc.session,
                    actual,
                    Arc::clone(&control),
                    options,
                    &work,
                )
                .and_then(|job| {
                    let stage = |mut job: AudioBatchImport, session: &mut Session| -> Result<Option<AudioBatchImport>, crate::import_batch_decode::AudioBatchError> {
                        use crate::import_batch_decode::BackgroundAudioRead;
                        match work {
                            AudioBatchWork::Inline => Ok(Some(job)),
                            AudioBatchWork::Recording(recording) => job.for_recording(recording).map(Some),
                            AudioBatchWork::Plan(reply) => {
                                let read = BackgroundAudioRead::new(job, session)?;
                                reply.try_send(read).map_err(|_| SessionError::Invalid("import preparation receiver closed"))?;
                                if let Some(group) = options.history_group {
                                    session.editor.begin_track_import(group);
                                }
                                Ok(None)
                            }
                            AudioBatchWork::Install(prepared) => {
                                prepared.attach(&mut job, session)?;
                                Ok(Some(job))
                            }
                        }
                    };
                    if (ctx.worker.doc.session.uses_ordinary_worker_publication()
                        || ctx.worker.media.resident_snapshot.is_some())
                        && let Some(sink) = ctx.worker.io.events.resident_audio()
                    {
                        let admission = ctx.worker.io.export_lane.admission_with_resident_owners(ctx.worker.media.compiled.as_ref().map(|(_, prepared)| hex_engine::native_device_resources::ControlSamplerSelection { sources: ctx.worker.media.current_sources.as_ref(), prepared: Some(prepared) }), ctx.worker.media.resident_seek.as_ref(), ctx.worker.media.resident_preview.as_ref());
                        let allowance = resident_audio::import_frame_allowance(
                            &ctx.worker.doc.session, sink, admission, ctx.worker.media.resident_snapshot.as_ref())?;
                        let Some(job) = stage(job.with_pcm_frame_allowance(allowance), &mut ctx.worker.doc.session)? else { return Ok(None); };
                        let cancellation = RequestCancellation::new(
                            Arc::clone(&ctx.worker.doc.session.shutdown),
                            Arc::clone(&ctx.worker.doc.document_intent),
                            ctx.meta.request_document_intent,
                        ).with_audio_batch(&control);
                        return job.run_with_storage_admission_using(
                            &mut ctx.worker.doc.session, ctx.worker.media.compiled.as_ref().map(|(_, prepared)| prepared.as_ref()), || actual,
                            |session, prepared| admission.check_legacy_stage(session, prepared),
                            |input, admit| {
                                let snapshot = resident_audio::prepare_import_playback(input,
                                    hex_engine::AudioSourceContext { project_generation: ctx.worker.doc.project_generation, editor_revision: ctx.worker.doc.revision.saturating_add(1) }, sink, admission, ctx.worker.media.resident_snapshot.as_ref(), resident_audio::ImportPlayback::samples(destination, timing, &cancellation), admit)?;
                                let prepared = Arc::clone(&snapshot.prepared);
                                imported_resident = Some(snapshot);
                                Ok(prepared)
                            }).map(Some);
                    }
                    let Some(job) = stage(job, &mut ctx.worker.doc.session)? else {return Ok(None);};
                    job.run_with_storage_admission(
                        &mut ctx.worker.doc.session,
                        ctx.worker.media.compiled.as_ref().map(|(_, artifact)| artifact.as_ref()),
                        || actual,
                        |session, prepared| ctx.worker.io.export_lane.admission_with_resident_owners(ctx.worker.media.compiled.as_ref().map(|(_, p)| hex_engine::native_device_resources::ControlSamplerSelection { sources: ctx.worker.media.current_sources.as_ref(), prepared: Some(p) }), ctx.worker.media.resident_seek.as_ref(), ctx.worker.media.resident_preview.as_ref()).check_legacy_stage(session, prepared),
                    ).map(Some)
                })
            };
            match result {
                Ok(None) => {
                    ctx.outcome.payload = OutcomePayload::Clip(ClipOutcome::AudioBatch {
                        complete: None,
                        failure: None,
                    });
                }
                Ok(Some((_, prepared))) => {
                    if let Some(snapshot) = imported_resident {
                        ctx.worker.media.resident_snapshot = Some(snapshot);
                    }
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.status = Some(
                        if sequence {
                            "clips recorded · undo one cell at a time"
                        } else {
                            "audio batch imported · one undo"
                        }
                        .into(),
                    );
                }
                Err(reason) => {
                    control.refuse();
                    ctx.outcome.error = Some(reason.to_string());
                    if let crate::import_batch_decode::AudioBatchError::Member {
                        member,
                        path,
                        source,
                    } = reason
                    {
                        ctx.outcome.payload = OutcomePayload::Clip(ClipOutcome::AudioBatch {
                            complete: Some(Arc::clone(&control)),
                            failure: Some(AudioBatchMemberFailure {
                                member,
                                path,
                                explanation: source.to_string(),
                            }),
                        });
                    }
                }
            }
        }

        request @ (Request::Import(_)
        | Request::ImportToTrack { .. }
        | Request::ImportToTrackWithOverwrite { .. }
        | Request::ImportToNewTrack { .. }
        | Request::ImportToNewTrackWithGain { .. }
        | Request::ImportToSession { .. })
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some()) =>
        {
            let result = (|| {
                let (path, destination, overwrite, gain) = match request {
                    Request::Import(path) => (
                        path,
                        AudioBatchDestination::NewTracks {
                            before_track: None,
                            start: 0,
                        },
                        false,
                        None,
                    ),
                    Request::ImportToTrack { path, track, start } => (
                        path,
                        AudioBatchDestination::Track { track, start },
                        false,
                        None,
                    ),
                    Request::ImportToTrackWithOverwrite { path, track, start } => (
                        path,
                        AudioBatchDestination::Track { track, start },
                        true,
                        None,
                    ),
                    Request::ImportToNewTrack {
                        path,
                        before_track,
                        start,
                    } => (
                        path,
                        AudioBatchDestination::NewTracks {
                            before_track,
                            start,
                        },
                        false,
                        None,
                    ),
                    Request::ImportToNewTrackWithGain {
                        path,
                        before_track,
                        start,
                        gain,
                    } => (
                        path,
                        AudioBatchDestination::NewTracks {
                            before_track,
                            start,
                        },
                        false,
                        Some(gain),
                    ),
                    Request::ImportToSession { path, track, scene } => (
                        path,
                        AudioBatchDestination::Console(
                            crate::import_batch::ConsoleDestination::Cell { track, scene },
                        ),
                        false,
                        None,
                    ),
                    _ => return Err(SessionError::Invalid("audio import request changed")),
                };
                let sink = ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or(SessionError::Invalid("native worker unavailable"))?;
                resident_audio::import_file(
                    &mut ctx.worker.doc.session,
                    path,
                    destination,
                    crate::import_batch::AudioImportOptions {
                        overwrite,
                        new_track_gain: gain,
                        auto_color_group_tracks,
                        ..Default::default()
                    },
                    resident_audio::ResidentSinkContext {
                        context: hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                        },
                        sink,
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
                    ctx.worker.import_decode,
                )
            })();
            match result {
                Ok(prepared) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.status = Some("audio imported".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::Import(path) => match import(
            &mut ctx.worker.doc.session,
            path,
            ctx.worker
                .media
                .compiled
                .as_ref()
                .map(|(_, artifact)| artifact.as_ref()),
            ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            ),
            ctx.worker.import_decode,
        ) {
            Ok(prepared) => {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
                ctx.outcome.status = Some("audio imported".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason),
        },

        Request::ImportToTrack { path, track, start } => match import_to_track(
            &mut ctx.worker.doc.session,
            path,
            track,
            start,
            false,
            AudioImportContext {
                previous: ctx
                    .worker
                    .media
                    .compiled
                    .as_ref()
                    .map(|(_, artifact)| artifact.as_ref()),
                admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                    ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: ctx.worker.media.current_sources.as_ref(),
                            prepared: Some(p),
                        }
                    }),
                    ctx.worker.media.resident_seek.as_ref(),
                    ctx.worker.media.resident_preview.as_ref(),
                ),
                decode: ctx.worker.import_decode,
                auto_color_group_tracks,
            },
        ) {
            Ok(prepared) => {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
                ctx.outcome.status = Some("audio imported to selected track".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason),
        },

        Request::ImportToTrackWithOverwrite { path, track, start } => {
            match import_to_track(
                &mut ctx.worker.doc.session,
                path,
                track,
                start,
                true,
                AudioImportContext {
                    previous: ctx
                        .worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(p),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                    decode: ctx.worker.import_decode,
                    auto_color_group_tracks,
                },
            ) {
                Ok(prepared) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.status = Some("audio imported, overlapping clips cut".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::ImportToNewTrack {
            path,
            before_track,
            start,
        } => match import_to_new_track(
            &mut ctx.worker.doc.session,
            path,
            before_track,
            start,
            AudioImportContext {
                previous: ctx
                    .worker
                    .media
                    .compiled
                    .as_ref()
                    .map(|(_, artifact)| artifact.as_ref()),
                admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                    ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: ctx.worker.media.current_sources.as_ref(),
                            prepared: Some(p),
                        }
                    }),
                    ctx.worker.media.resident_seek.as_ref(),
                    ctx.worker.media.resident_preview.as_ref(),
                ),
                decode: ctx.worker.import_decode,
                auto_color_group_tracks,
            },
        ) {
            Ok(prepared) => {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
                ctx.outcome.status = Some("audio imported to new track".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason),
        },

        Request::ImportToNewTrackWithGain {
            path,
            before_track,
            start,
            gain,
        } => match import_to_new_track_with_gain(
            &mut ctx.worker.doc.session,
            path,
            before_track,
            start,
            gain,
            AudioImportContext {
                previous: ctx
                    .worker
                    .media
                    .compiled
                    .as_ref()
                    .map(|(_, artifact)| artifact.as_ref()),
                admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                    ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: ctx.worker.media.current_sources.as_ref(),
                            prepared: Some(p),
                        }
                    }),
                    ctx.worker.media.resident_seek.as_ref(),
                    ctx.worker.media.resident_preview.as_ref(),
                ),
                decode: ctx.worker.import_decode,
                auto_color_group_tracks,
            },
        ) {
            Ok(prepared) => {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
                ctx.outcome.status = Some("audio imported to new track".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason),
        },

        Request::ImportToSession { path, track, scene } => match import_to_session(
            &mut ctx.worker.doc.session,
            path,
            track,
            scene,
            ctx.worker
                .media
                .compiled
                .as_ref()
                .map(|(_, artifact)| artifact.as_ref()),
            ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            ),
            ctx.worker.import_decode,
        ) {
            Ok(prepared) => {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
                ctx.outcome.status = Some("audio source imported to session".into());
            }
            Err(reason) => ctx.outcome.error = Some(reason),
        },

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}

fn replace_file(
    ctx: &mut WorkerDispatch<'_>,
    clip: hex_project::ClipId,
    event: Option<hex_project::AudioEventSampleTarget>,
    expected_asset: hex_project::AssetId,
    path: PathBuf,
) -> Result<(), String> {
    let worker = &mut ctx.worker;
    let session = &mut worker.doc.session;
    if session.audio_mode() != DocumentAudioMode::Resident {
        return Err("file replacement requires resident audio".into());
    }
    if session
        .project()
        .clip(clip)
        .is_none_or(|source| source.asset() != expected_asset)
    {
        return Err("clip media changed since selection".into());
    }
    let cancellation = RequestCancellation::new(
        Arc::clone(&session.shutdown),
        Arc::clone(&worker.doc.document_intent),
        ctx.meta.request_document_intent,
    );
    let mut admit = || {
        if cancellation.is_cancelled() {
            Err(SessionError::Invalid(
                "sample replacement canceled · project changed",
            ))
        } else {
            Ok(())
        }
    };
    let path = absolute_document_path(&path)?;
    let display = |e: SessionError| hex_storage::text::lowercase_outside_verbatim(&e.to_string());
    admit().map_err(display)?;
    let prepared = match session.unchanged_resident_import(&path) {
        Some(member) => member,
        None => decode_resident_member(session, path, worker.import_decode)?,
    };
    admit().map_err(display)?;
    let admission = worker.io.export_lane.admission_with_resident_owners(
        worker.media.compiled.as_ref().map(|(_, prepared)| {
            hex_engine::native_device_resources::ControlSamplerSelection {
                sources: worker.media.current_sources.as_ref(),
                prepared: Some(prepared),
            }
        }),
        worker.media.resident_seek.as_ref(),
        worker.media.resident_preview.as_ref(),
    );
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(display)?;
    let previous = worker.media.compiled.as_ref().map(|(_, p)| p.as_ref());
    let mut resident = None;
    let (_, revision) = session
        .replace_prepared_audio_clip_with(
            prepared,
            clip,
            event,
            expected_asset,
            previous,
            |input| {
                if let Some(sink) = worker.io.events.resident_audio() {
                    let context = hex_engine::AudioSourceContext {
                        project_generation: worker.doc.project_generation,
                        editor_revision: worker.doc.revision.checked_add(1).ok_or(
                            SessionError::Invalid("sample replacement revision exhausted"),
                        )?,
                    };
                    let snapshot = resident_audio::prepare_import_playback(
                        input,
                        context,
                        sink,
                        admission,
                        worker.media.resident_snapshot.as_ref(),
                        resident_audio::ImportPlayback::Samples {
                            audition: None,
                            cancellation: &cancellation,
                        },
                        &mut admit,
                    )?;
                    let revision = Arc::clone(&snapshot.prepared);
                    resident = Some(snapshot);
                    Ok(revision)
                } else {
                    let revision = crate::import_reuse::prepare_resident_revision(input)?;
                    admit()?;
                    Ok(revision)
                }
            },
        )
        .map_err(display)?;
    if let Some(snapshot) = resident {
        worker.media.resident_snapshot = Some(snapshot);
    }
    worker.doc.unsaved = true;
    ctx.outcome.canonical.replacement_revision = Some(revision);
    ctx.outcome.status = Some(
        match event {
            Some(hex_project::AudioEventSampleTarget::Place { .. }) => "added audio event",
            _ => "clip sample replaced",
        }
        .into(),
    );
    Ok(())
}
