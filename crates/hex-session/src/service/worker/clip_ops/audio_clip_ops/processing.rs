//! Audio clip bounce, conversion, silence removal, gain-lane, and arrangement-section request handling.
use super::*;
use crate::remove_silence::SilenceAction;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::ArmGainRecording {
            project_generation: expected_generation,
            revision: expected_revision,
            track,
        } => {
            if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                ctx.outcome.error = Some("gain recording arm refused · project changed".into());
            } else if ctx.worker.devices.device_gesture.snapshot().is_some()
                || ctx.worker.devices.tuning_gesture.snapshot().is_some()
            {
                ctx.outcome.error =
                    Some("gain recording arm refused · active gesture is still applying".into());
            } else if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
            {
                let result = (|| {
                    let current = ctx
                        .worker
                        .media
                        .resident_snapshot
                        .as_ref()
                        .ok_or(SessionError::Invalid("native gain source unavailable"))?;
                    let sink = ctx
                        .worker
                        .io
                        .events
                        .resident_audio()
                        .ok_or(SessionError::Invalid("native gain output unavailable"))?;
                    ctx.worker.doc.session.prepare_resident_gain_recording(
                        track,
                        hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision,
                        },
                        sink,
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
                        current,
                    )
                })();
                match result {
                    Ok(snapshot) => {
                        ctx.worker.media.compiled =
                            Some((ctx.worker.doc.revision, Arc::clone(&snapshot.prepared)));
                        ctx.worker.media.resident_snapshot = Some(snapshot);
                        ctx.outcome.status = Some("gain recording target prepared".into());
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            } else {
                match ctx.worker.doc.session.prepare_gain_recording(
                    track,
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                ) {
                    Ok(prepared) => {
                        ctx.outcome.playback.restore_prepared = Some(prepared);
                        ctx.outcome.status = Some("gain recording target prepared".into());
                    }
                    Err(reason) => {
                        ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                            &reason.to_string(),
                        ))
                    }
                }
            }
        }

        Request::GainLane {
            project_generation: expected_generation,
            revision: expected_revision,
            track,
            edit,
        } => {
            if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                ctx.outcome.error = Some("gain draft refused · project changed".into());
            } else if ctx.worker.doc.session.project().track(track).is_none() {
                ctx.outcome.error = Some("gain draft refused · track no longer exists".into());
            } else if ctx.worker.devices.device_gesture.snapshot().is_some() {
                ctx.outcome.error =
                    Some("gain draft refused · device edit is still applying".into());
            } else {
                let before = ctx.worker.doc.session.project_arc();
                match resident_audio::execute_command(
                    &mut ctx.worker.doc.session,
                    edit.command(track),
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
                    Ok((result, prepared))
                        if ctx.worker.doc.session.project_changed_since(&before) =>
                    {
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision = Some(prepared);
                        ctx.outcome.canonical.created = Some(result);
                        ctx.outcome.status = Some("gain edit committed".into());
                    }
                    Ok(_) => ctx.outcome.status = Some("no change".into()),
                    Err(reason) => {
                        ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                            &reason.to_string(),
                        ))
                    }
                }
            }
        }

        Request::PasteBounce {
            project_generation: captured_generation,
            revision: captured_revision,
            track,
            frame,
            control,
        } => {
            let target = match &ctx.worker.doc.range_clipboard {
                Some(ArrangementClipboard::Clips(clipboard)) => {
                    Ok(hex_project::BounceTarget::PasteClipboard {
                        source: hex_project::BouncePasteSource::Clips(Arc::clone(clipboard)),
                        track,
                        start: frame,
                    })
                }
                Some(ArrangementClipboard::Range(clipboard)) => {
                    Ok(hex_project::BounceTarget::PasteClipboard {
                        source: hex_project::BouncePasteSource::Range(Arc::clone(clipboard)),
                        track,
                        start: frame,
                    })
                }
                None => Err("time clipboard is empty · copy a selection first".to_owned()),
            };
            match target {
                Ok(target) => execute_arrangement_bounce(
                    ctx,
                    captured_generation,
                    captured_revision,
                    target,
                    false,
                    hex_project::BounceAdoption::NewTracks,
                    control,
                ),
                Err(reason) => {
                    if !control.is_finished() {
                        control.cancel();
                    }
                    ctx.outcome.error = Some(reason);
                }
            }
        }

        Request::BounceArrangement {
            project_generation: captured_generation,
            revision: captured_revision,
            target,
            in_place,
            adoption,
            control,
        } => {
            execute_arrangement_bounce(
                ctx,
                captured_generation,
                captured_revision,
                target,
                in_place,
                adoption,
                control,
            );
        }

        Request::SaveLibraryItem {
            project_generation,
            revision,
            track,
            clip,
            directory,
            control,
        } => {
            match save_library_item(
                ctx,
                project_generation,
                revision,
                library_save::Selection { track, clip },
                &directory,
                &control,
            ) {
                Ok(status) => ctx.outcome.status = Some(status),
                Err(reason) => {
                    control.cancel();
                    ctx.outcome.error = Some(reason);
                }
            }
        }

        Request::CollectBouncedSamples {
            project_generation,
            revision,
            clips,
            directory,
            control,
        } => {
            let spec = crate::arrangement_bounce::SampleCollection {
                target: crate::arrangement_bounce::SampleTarget::Wavs(&clips),
                directory: &directory,
                control: &control,
            };
            match collect_bounced_samples(ctx, project_generation, revision, spec) {
                Ok(1) => ctx.outcome.status = Some("bounced 1 sample".into()),
                Ok(count) => ctx.outcome.status = Some(format!("bounced {count} samples")),
                Err(reason) => {
                    control.cancel();
                    ctx.outcome.error = Some(reason);
                }
            }
        }

        Request::ConvertClip {
            project_generation: expected_generation,
            revision: expected_revision,
            clip,
            to_audio,
        } => {
            let result = if expected_generation != ctx.worker.doc.project_generation
                || super::super::reconcile_barrier_revision(
                    expected_revision,
                    ctx.meta.revision_before_request,
                    ctx.worker.doc.revision,
                ) != ctx.worker.doc.revision
            {
                Err("clip conversion canceled · project changed".to_owned())
            } else if to_audio {
                project_save::bounce_directory(ctx.worker.doc.document.as_ref(), ctx.worker.doc.recovery.as_deref()).and_then(|root| {
                    if let Some(sink) = ctx.worker.io.events.resident_audio() {
                        return resident_audio::bounce_clip(
                            &mut ctx.worker.doc.session,
                            clip,
                            &root,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
                            ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, p)| hex_engine::native_device_resources::ControlSamplerSelection {
                                    sources: ctx.worker.media.current_sources.as_ref(), prepared: Some(p),
                                }),
                                ctx.worker.media.resident_seek.as_ref(), ctx.worker.media.resident_preview.as_ref(),
                            ),
                            &mut ctx.worker.media.resident_snapshot,
                        );
                    }
                    ctx.worker.doc.session.bounce_midi_clip_with_admission(
                        clip,
                        &root,
                        ctx.worker.media.compiled.as_ref().map(|(_, artifact)| artifact.as_ref()),
                        |session, prepared| ctx.worker.io.export_lane.admission_with_resident_owners(ctx.worker.media.compiled.as_ref().map(|(_, p)| hex_engine::native_device_resources::ControlSamplerSelection { sources: ctx.worker.media.current_sources.as_ref(), prepared: Some(p) }), ctx.worker.media.resident_seek.as_ref(), ctx.worker.media.resident_preview.as_ref()).check_legacy_stage(session, std::slice::from_ref(prepared)),
                    )
                })
            } else {
                Err(hex_project::AUDIO_TO_MIDI_UNSUPPORTED.to_owned())
            };
            match result {
                Ok((result, prepared)) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.canonical.created = Some(result);
                    ctx.outcome.status = Some("clip bounced to audio".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::RemoveClipSilence {
            project_generation: expected_generation,
            revision: expected_revision,
            clips,
            time_range,
            config,
            action,
        } => {
            // Only direct removal may follow a gesture finalized by this
            // request. Preview and Apply must see the exact displayed revision.
            let revision = if matches!(action, SilenceAction::Direct) {
                super::super::reconcile_barrier_revision(
                    expected_revision,
                    ctx.meta.revision_before_request,
                    ctx.worker.doc.revision,
                )
            } else {
                expected_revision
            };
            let planned = if expected_generation != ctx.worker.doc.project_generation
                || revision != ctx.worker.doc.revision
            {
                Err("remove silence cancelled · project changed".to_owned())
            } else {
                let cancellation = RequestCancellation::new(
                    Arc::clone(&ctx.worker.doc.session.shutdown),
                    Arc::clone(&ctx.worker.doc.document_intent),
                    ctx.meta.request_document_intent,
                );
                let preview_cancel = match &action {
                    SilenceAction::Preview { cancel, .. } => Some(cancel),
                    _ => None,
                };
                ctx.worker
                    .doc
                    .session
                    .plan_remove_clip_silence(&clips, time_range, config, || {
                        cancellation.is_cancelled()
                            || preview_cancel
                                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                    })
                    .map_err(|error| error.to_string())
            };
            if let SilenceAction::Preview { reply, .. } = action {
                let _ = reply.try_send(planned);
            } else {
                match planned {
                    Ok(plans) => {
                        let fade_ms = match action {
                            SilenceAction::Apply { expected, fade_ms } if plans == expected => {
                                fade_ms
                            }
                            SilenceAction::Direct => None,
                            _ => {
                                ctx.outcome.error =
                                    Some("silence ranges changed · preview again".into());
                                return ControlFlow::Continue(());
                            }
                        };
                        let summary = crate::remove_silence::summarize_plans(
                            ctx.worker.doc.session.project(),
                            &plans,
                        );
                        if !summary.changed() {
                            ctx.outcome.status =
                                Some(summary.status_message_for_scope(time_range.is_some()));
                        } else {
                            match resident_audio::execute_command(
                                &mut ctx.worker.doc.session,
                                Command::from(hex_project::ClipCommand::RemoveClipSilence {
                                    fade_ms,
                                    clips: plans,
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
                                    ctx.worker.doc.unsaved = true;
                                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                                    ctx.outcome.status = Some(
                                        summary.status_message_for_scope(time_range.is_some()),
                                    );
                                }
                                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                            }
                        }
                    }
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            }
        }

        Request::EditArrangementSection {
            project_generation: captured_generation,
            revision: captured_revision,
            command,
        } => {
            if captured_generation != ctx.worker.doc.project_generation
                || captured_revision != ctx.worker.doc.revision
            {
                ctx.outcome.error = Some("arrangement section target changed".into());
            } else if !arrangement_sections::is_command(&command) {
                ctx.outcome.error =
                    Some("section request requires a structural marker command".into());
            } else {
                let context = hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision.saturating_add(1),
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
                match arrangement_sections::command(
                    &mut ctx.worker.doc.session,
                    command,
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    context,
                    ctx.worker.io.events,
                    &mut ctx.worker.media.resident_snapshot,
                    admission,
                ) {
                    Ok((result, prepared)) => {
                        if !Arc::ptr_eq(
                            &ctx.worker.doc.session.project_arc(),
                            &ctx.worker.doc.state.project,
                        ) {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                        }
                        ctx.outcome.canonical.created = Some(result);
                        ctx.outcome.status = Some("arrangement section edited".into());
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}

fn execute_arrangement_bounce(
    ctx: &mut WorkerDispatch<'_>,
    captured_generation: u64,
    captured_revision: u64,
    target: hex_project::BounceTarget,
    in_place: bool,
    adoption: hex_project::BounceAdoption,
    control: hex_export::ExportControl,
) {
    let scene_capture = matches!(target, hex_project::BounceTarget::ConsoleScene { .. });
    let grouping = target.is_clip_render();
    let paste_bounce = target.is_paste_clipboard();
    let sends_removed = match &target {
        hex_project::BounceTarget::MergedTracks(ids) => ctx
            .worker
            .doc
            .session
            .project()
            .merged_tracks_share_sends(ids)
            .is_ok_and(|shared| !shared),
        _ => false,
    };
    let mut kept = 0;
    let result = if captured_generation != ctx.worker.doc.project_generation
        || captured_revision != ctx.worker.doc.revision
    {
        Err("bounce cancelled · project changed".into())
    } else if grouping
        && (ctx.worker.devices.pending_sampler_parameter.is_some()
            || ctx.worker.devices.device_gesture.snapshot().is_some()
            || ctx.worker.devices.tuning_gesture.snapshot().is_some())
    {
        Err("finish or cancel the active gesture before grouping clips".into())
    } else if control.is_cancelled()
        || ctx.worker.doc.session.shutdown.load(Ordering::Acquire)
        || ctx.worker.doc.document_intent.load(Ordering::Acquire)
            != ctx.meta.request_document_intent
    {
        control.cancel();
        Err("bounce cancelled".into())
    } else {
        keep_originals(ctx, &target, in_place, &control).and_then(|(originals, stored)| {
            let bounced = bounce_to_project(ctx, target, in_place, adoption, &control);
            match &bounced {
                Ok(_) => {
                    kept = originals.len();
                    keep_waiting(ctx, originals);
                }
                Err(_) => stored.discard(),
            }
            bounced
        })
    };
    match result {
        Ok((result, prepared)) => {
            ctx.worker.doc.unsaved = true;
            ctx.outcome.canonical.replacement_revision = Some(prepared);
            ctx.outcome.canonical.created = Some(result);
            ctx.outcome.status = Some(
                if scene_capture {
                    "scene copied to console"
                } else if grouping {
                    "audio grouped into one clip"
                } else if paste_bounce {
                    "pasted bounced audio"
                } else {
                    match kept {
                        0 => "arrangement bounced to audio",
                        _ if sends_removed => {
                            "bounced to audio without the tracks' different sends · originals kept in bounced tracks"
                        }
                        1 => "bounced to audio · original kept in bounced tracks",
                        _ => "bounced to audio · originals kept in bounced tracks",
                    }
                }
                .into(),
            );
        }
        Err(reason) => {
            if !control.is_finished() {
                control.cancel();
            }
            ctx.outcome.error = Some(reason);
        }
    }
}

/// Store the tracks this bounce prints before any audio is rendered, so a full
/// or read-only disk refuses the bounce while the project is unchanged.
fn keep_originals(
    ctx: &mut WorkerDispatch<'_>,
    target: &hex_project::BounceTarget,
    in_place: bool,
    control: &hex_export::ExportControl,
) -> Result<(Vec<bounced_tracks::Original>, bounced_tracks::Stored), String> {
    let doc = &ctx.worker.doc;
    let cancellation = RequestCancellation::new(
        Arc::clone(&doc.session.shutdown),
        Arc::clone(&doc.document_intent),
        ctx.meta.request_document_intent,
    )
    .with_bounce(control);
    let originals = bounced_tracks::capture(
        doc.session.project(),
        target,
        in_place,
        doc.media_base.as_deref(),
        hex_engine::AudioSourceContext {
            project_generation: doc.project_generation,
            editor_revision: doc.revision,
        },
        &cancellation,
        ctx.worker.io.events.sampler_edit_audio(),
    )?;
    let stored = bounced_tracks::store(
        &originals,
        doc.document.as_ref(),
        doc.recovery.as_deref(),
        &cancellation,
    )?;
    Ok((originals, stored))
}

/// An unsaved project gets its originals with the first save to a folder.
fn keep_waiting(ctx: &mut WorkerDispatch<'_>, originals: Vec<bounced_tracks::Original>) {
    let doc = &mut ctx.worker.doc;
    if bounced_tracks::project_root(doc.document.as_ref()).is_ok_and(|root| root.is_none()) {
        doc.bounced_tracks.add(doc.project_generation, originals);
    }
}

fn bounce_to_project(
    ctx: &mut WorkerDispatch<'_>,
    target: hex_project::BounceTarget,
    in_place: bool,
    adoption: hex_project::BounceAdoption,
    control: &hex_export::ExportControl,
) -> Result<(hex_project::Created, Arc<PreparedRevision>), String> {
    let root = project_save::bounce_directory(
        ctx.worker.doc.document.as_ref(),
        ctx.worker.doc.recovery.as_deref(),
    )?;
    let auto_color_group_tracks = ctx
        .worker
        .doc
        .auto_color_group_tracks
        .load(Ordering::Acquire);
    if let Some(sink) = ctx.worker.io.events.resident_audio() {
        let context = hex_engine::AudioSourceContext {
            project_generation: ctx.worker.doc.project_generation,
            editor_revision: ctx.worker.doc.revision.saturating_add(1),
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
        let cancellation = RequestCancellation::new(
            Arc::clone(&ctx.worker.doc.session.shutdown),
            Arc::clone(&ctx.worker.doc.document_intent),
            ctx.meta.request_document_intent,
        )
        .with_bounce(control);
        resident_audio::bounce_arrangement(
            &mut ctx.worker.doc.session,
            resident_audio::ResidentBounceContext {
                target,
                in_place,
                adoption,
                directory: &root,
                control,
                cancellation: &cancellation,
                context,
                admission,
                auto_color_group_tracks,
            },
            sink,
            &mut ctx.worker.media.resident_snapshot,
        )
    } else {
        ctx.worker.doc.session.bounce_arrangement_with_options(
            crate::arrangement_bounce::BounceArrangementOptions {
                target,
                in_place,
                adoption,
                directory: &root,
                control,
                previous: ctx.worker.media.compiled.as_ref().map(|(_, p)| p.as_ref()),
                streamed: ctx.worker.io.events.streamed_bouncer(),
                auto_color_group_tracks,
            },
        )
    }
}

fn collect_bounced_samples(
    ctx: &mut WorkerDispatch<'_>,
    generation: u64,
    revision: u64,
    spec: crate::arrangement_bounce::SampleCollection<'_>,
) -> Result<usize, String> {
    let doc = &ctx.worker.doc;
    if generation != doc.project_generation || revision != doc.revision {
        return Err("bounce cancelled · project changed".into());
    }
    let cancellation = RequestCancellation::new(
        Arc::clone(&doc.session.shutdown),
        Arc::clone(&doc.document_intent),
        ctx.meta.request_document_intent,
    )
    .with_bounce(spec.control);
    if cancellation.is_cancelled() {
        return Err("bounce cancelled".into());
    }
    let Some(sink) = ctx.worker.io.events.resident_audio() else {
        return doc
            .session
            .collect_samples(spec, ctx.worker.io.events.streamed_bouncer(), || {
                cancellation.is_cancelled()
            });
    };
    let media = &ctx.worker.media;
    let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
        media.compiled.as_ref().map(|(_, prepared)| {
            hex_engine::native_device_resources::ControlSamplerSelection {
                sources: media.current_sources.as_ref(),
                prepared: Some(prepared),
            }
        }),
        media.resident_seek.as_ref(),
        media.resident_preview.as_ref(),
    );
    let preparation = resident_audio::ResidentBouncePreparation {
        control: spec.control,
        cancellation: &cancellation,
        context: hex_engine::AudioSourceContext {
            project_generation: generation,
            editor_revision: revision.saturating_add(1),
        },
        admission,
    };
    resident_audio::collect_samples(
        &doc.session,
        spec,
        preparation,
        sink,
        media.resident_snapshot.as_ref(),
    )
}

fn save_library_item(
    ctx: &mut WorkerDispatch<'_>,
    generation: u64,
    revision: u64,
    selection: library_save::Selection,
    directory: &std::path::Path,
    control: &hex_export::ExportControl,
) -> Result<String, String> {
    let doc = &ctx.worker.doc;
    if generation != doc.project_generation || revision != doc.revision {
        return Err("library save cancelled · project changed".into());
    }
    let cancellation = RequestCancellation::new(
        Arc::clone(&doc.session.shutdown),
        Arc::clone(&doc.document_intent),
        ctx.meta.request_document_intent,
    )
    .with_bounce(control);
    if cancellation.is_cancelled() {
        return Err("library save cancelled".into());
    }
    let directory = directory.canonicalize().map_err(project_save::display)?;
    if !directory.is_dir() {
        return Err("choose a library folder".into());
    }
    // Capture original PCM facts before library isolation assigns new asset IDs.
    let image = recovery::project_for_save(&doc.session, doc.media_base.as_deref())?;
    let item = selection.capture(
        &image,
        doc.media_base.as_deref(),
        &directory,
        hex_engine::AudioSourceContext {
            project_generation: generation,
            editor_revision: revision,
        },
        &cancellation,
        ctx.worker.io.events.sampler_edit_audio(),
    )?;
    let mut preview = || {
        let scratch = tempfile::tempdir().map_err(project_save::display)?;
        let spec = crate::arrangement_bounce::SampleCollection {
            target: crate::arrangement_bounce::SampleTarget::Preview {
                track: selection.track,
                clip: selection.clip,
            },
            directory: scratch.path(),
            control,
        };
        collect_bounced_samples(ctx, generation, revision, spec)?;
        library_save::read_preview(
            &scratch.path().join("preview.wav"),
            item.project.sample_rate(),
        )
    };
    let (frames, status) = match preview() {
        Ok(frames) => (frames, "saved to library".to_owned()),
        Err(reason) => (Vec::new(), format!("saved without preview · {reason}")),
    };
    if cancellation.is_cancelled() {
        return Err("library save cancelled".into());
    }
    let overview = selection
        .clip
        .and_then(|id| library_save::overview(&ctx.worker.doc.state, id))
        .unwrap_or_default();
    let prepared = hex_storage::library_item::prepare_new(
        &item.path,
        &item.project,
        &frames,
        &overview,
        |relative| {
            item.originals
                .get(relative)
                .cloned()
                .ok_or(hex_storage::StorageError::Invalid("missing clip sample"))
        },
        || cancellation.is_cancelled(),
    )
    .map_err(project_save::display)?;
    control
        .seal_prepared_adoption()
        .map_err(project_save::display)?;
    prepared.publish().map_err(project_save::display)?;
    Ok(status)
}
