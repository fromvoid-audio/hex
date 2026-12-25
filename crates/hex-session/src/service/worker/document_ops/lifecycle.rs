//! Recovery, project sample-rate changes, undo/redo, and media relinking worker handlers.

use super::*;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) {
    let history_direction = match &request {
        Request::Undo => Some(false),
        Request::Redo => Some(true),
        _ => None,
    };
    match request {
        Request::ContinueRecovery => {}

        // A split needs none of the special history routes below, so Undo's
        // ordinary route restores the project and its playback.
        Request::TakeBackSplit {
            project_generation,
            revision,
        } => {
            let doc = &ctx.worker.doc;
            if project_generation != doc.project_generation
                || revision != doc.revision
                || !doc.session.editor.next_undo_is_clip_split()
            {
                return;
            }
            handle(ctx, Request::Undo);
            if ctx.outcome.canonical.committed_redo.take().is_some() {
                ctx.worker.doc.session.editor.discard_next_redo();
                ctx.outcome.status = None;
            }
        }

        Request::ChangeProjectSampleRate {
            project_generation: captured,
            revision: captured_revision,
            ..
        } if captured != ctx.worker.doc.project_generation
            || super::super::reconcile_barrier_revision(
                captured_revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            ) != ctx.worker.doc.revision =>
        {
            ctx.outcome.error = Some("project changed · sample rate request cancelled".into());
        }

        Request::ChangeProjectSampleRate { .. } | Request::Undo | Request::Redo
            if match &request {
                Request::ChangeProjectSampleRate { .. } => ctx.meta.rate_transition.is_some(),
                Request::Undo => {
                    project_rate::history_needs_replacement(&ctx.worker.doc.session, false)
                }
                Request::Redo => {
                    project_rate::history_needs_replacement(&ctx.worker.doc.session, true)
                }
                _ => false,
            } =>
        {
            let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p.as_ref()),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            );
            let transition = match &request {
                Request::ChangeProjectSampleRate { .. } => ctx.meta.rate_transition.take(),
                Request::Undo => Some(project_rate::Transition::History { redo: false }),
                Request::Redo => Some(project_rate::Transition::History { redo: true }),
                _ => None,
            };
            if let Some(transition) = transition {
                let cancellation = RequestCancellation::new(
                    Arc::clone(&ctx.worker.doc.session.shutdown),
                    Arc::clone(&ctx.worker.doc.document_intent),
                    ctx.worker.doc.document_intent.load(Ordering::Acquire),
                );
                match project_rate::replace(
                    &mut ctx.worker.doc.session,
                    project_rate::RateReplaceContext {
                        transition,
                        history_capacity: ctx.worker.doc.history_capacity,
                        media_base: ctx.worker.doc.media_base.as_deref(),
                        context: hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision,
                        },
                        cancellation: &cancellation,
                        current: ctx.worker.media.resident_snapshot.as_ref(),
                        admission,
                    },
                    ctx.worker.io.events,
                ) {
                    Ok(Some(prepared)) => {
                        resident_audio::adopt_document_snapshot(
                            &mut ctx.worker.media.resident_snapshot,
                            prepared.resident,
                        );
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.project_replaced = true;
                        ctx.outcome.canonical.replacement_revision = Some(prepared.prepared);
                        ctx.outcome.canonical.replacement_sources = Some(prepared.sources);
                        ctx.outcome.canonical.committed_redo = history_direction;
                        ctx.outcome.status = Some("project sample rate updated".into());
                    }
                    Ok(None) => {
                        ctx.outcome.status = Some("project sample rate already selected".into())
                    }
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            }
        }

        Request::ChangeProjectSampleRate { .. } => {
            ctx.outcome.error = Some("project sample rate choice could not be resolved".into());
        }
        // `truncated_import::admit` unwraps every recovery at receipt.
        Request::RecoverTruncatedImport(_) => {
            ctx.outcome.error = Some("truncated import recovery was not admitted".into());
        }

        Request::RestartRecovery(intent) => {
            let result = if ctx.worker.devices.device_gesture.snapshot().is_some()
                || ctx.worker.devices.tuning_gesture.snapshot().is_some()
            {
                Err("finish the active value edit before restarting recovery".into())
            } else if let Some(untitled) = ctx.worker.doc.recovery.as_deref() {
                ctx.worker.doc.recovery_tracker.restart(
                    recovery::RecoveryContext {
                        session: &ctx.worker.doc.session,
                        base: ctx.worker.doc.media_base.as_deref(),
                        document: ctx.worker.doc.document.as_ref(),
                        untitled,
                        journal: &mut ctx.worker.doc.journal,
                        generation: ctx.worker.doc.project_generation,
                    },
                    ctx.worker.doc.revision,
                    intent,
                )
            } else {
                Err("automatic recovery is not enabled".into())
            };
            match result {
                Ok(()) => {
                    ctx.outcome.status =
                        Some("automatic recovery restarted · previous journal preserved".into())
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::RelinkMedia(relinks) => {
            let count = relinks.len();
            let mut replacement_sources = None;
            let result = if ctx.worker.io.events.resident_publication_enabled() {
                ctx.worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or(SessionError::Invalid("native worker unavailable"))
                    .and_then(|sink| {
                        resident_audio::relink_files(
                            &mut ctx.worker.doc.session,
                            relinks,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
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
                            &mut ctx.worker.media.resident_snapshot,
                        )
                    })
            } else {
                resident_audio::partition_relinks(ctx.worker.doc.session.project(), relinks)
                    .and_then(|partitioned| {
                        let clip_relinks = partitioned.clip;
                        let device_relinks = partitioned.device;
                        let reference_relinks = partitioned.reference;
                        let mut last_revision = None;
                        if !device_relinks.is_empty() {
                            let allowance = ctx
                                .worker
                                .doc
                                .session
                                .relink_frame_allowance(&device_relinks)?;
                            let resident_audio::DecodedDeviceRelinks {
                                paths,
                                originals,
                                expected_facts,
                            } = resident_audio::decode_device_relinks(
                                &ctx.worker.doc.session,
                                device_relinks,
                                allowance,
                            )?;
                            let command =
                                Command::from(hex_project::ClipCommand::RelinkAssets(paths));
                            let cancel = AtomicBool::new(false);
                            let limits = ctx.worker.doc.session.native_reservation.ok_or(
                                SessionError::Invalid("resident native reservation unavailable"),
                            )?;
                            if originals.is_empty() {
                                let media = ctx.worker.doc.session.media_bank();
                                let table = ctx.worker.doc.session.sine_table();
                                let transforms = &ctx.worker.doc.session.audio_transforms;
                                let waveforms = &ctx.worker.doc.session.audio_clip_waveforms;
                                let native_assets = &ctx.worker.doc.session.native_assets;
                                let (_, (prepared, sources)) = ctx
                                    .worker
                                    .doc
                                    .session
                                    .editor
                                    .execute_prepared(command, |candidate| {
                                        let sources = if hex_engine::native_device_resources::requires_private_sampler_sources(candidate) {
                                            Some(
                                                hex_engine::native_device_resources::ControlSamplerSources::prepare_on_control(
                                                    native_assets,
                                                    candidate,
                                                    limits.storage.max_retained_bytes,
                                                    limits.max_scan_frames,
                                                    &cancel,
                                                )?,
                                            )
                                        } else {
                                            None
                                        };
                                        let prepared = match sources.as_ref() {
                                            Some(sources) => hex_engine::PreparedRevision::prepare_control_sampler_export(
                                                candidate,
                                                &media.resident,
                                                table,
                                                transforms,
                                                sources,
                                            )?,
                                            None => crate::prepare_with_waveforms(
                                                candidate,
                                                &media,
                                                table,
                                                None,
                                                transforms,
                                                waveforms,
                                            )?,
                                        };
                                        Ok::<_, SessionError>((Arc::new(prepared), sources))
                                    })?;
                                replacement_sources = Some(sources);
                                last_revision = Some(prepared);
                            } else {
                                let (_, (prepared, sources)) = ctx
                                    .worker
                                    .doc
                                    .session
                                    .execute_command_with_native_originals_prepared(
                                        command,
                                        originals,
                                        &cancel,
                                        |_, candidate, media, table, transforms, waveforms, stage, _| {
                                            for (id, expected) in &expected_facts {
                                                if stage.original_source_facts_on_control(*id)? != *expected {
                                                    return Err(SessionError::Invalid(
                                                        "original media content differs from saved source identity",
                                                    ));
                                                }
                                            }
                                            let sources = if hex_engine::native_device_resources::requires_private_sampler_sources(candidate) {
                                                Some(
                                                    hex_engine::native_device_resources::ControlSamplerSources::prepare_staged_on_control(
                                                        stage,
                                                        candidate,
                                                        limits.storage.max_retained_bytes,
                                                        limits.max_scan_frames,
                                                        &cancel,
                                                    )?,
                                                )
                                            } else {
                                                None
                                            };
                                            let prepared = match sources.as_ref() {
                                                Some(sources) => hex_engine::PreparedRevision::prepare_control_sampler_export(
                                                    candidate,
                                                    &media.resident,
                                                    table,
                                                    transforms,
                                                    sources,
                                                )?,
                                                None => crate::prepare_with_waveforms(
                                                    candidate,
                                                    media,
                                                    table,
                                                    None,
                                                    transforms,
                                                    waveforms,
                                                )?,
                                            };
                                            Ok((Arc::new(prepared), sources))
                                        },
                                        |_, _, _| Ok(()),
                                    )?;
                                replacement_sources = Some(sources);
                                last_revision = Some(prepared);
                            }
                        }
                        if !clip_relinks.is_empty() {
                            let allowance = ctx
                                .worker
                                .doc
                                .session
                                .relink_frame_allowance(&clip_relinks)?;
                            let prepared = resident_audio::decode_relinks(
                                &ctx.worker.doc.session,
                                clip_relinks,
                                allowance,
                            )?;
                            let expected = ctx.worker.doc.session.project_arc();
                            let revision = ctx.worker.doc.session.relink_offline_media_revision(
                                prepared,
                                &expected,
                                ctx.worker
                                    .media
                                    .compiled
                                    .as_ref()
                                    .map(|(_, artifact)| artifact.as_ref()),
                            )?;
                            last_revision = Some(revision);
                        }
                        if !reference_relinks.is_empty() {
                            let paths = resident_audio::verify_reference_relinks(
                                &ctx.worker.doc.session,
                                reference_relinks,
                            )?;
                            let command =
                                Command::from(hex_project::ClipCommand::RelinkAssets(paths));
                            let (_, revision) =
                                ctx.worker.doc.session.command_prepared_revision(
                                    command,
                                    ctx.worker
                                        .media
                                        .compiled
                                        .as_ref()
                                        .map(|(_, artifact)| artifact.as_ref()),
                                )?;
                            last_revision = Some(revision);
                        }
                        last_revision
                            .ok_or(SessionError::Invalid("relink must contain 1..4096 files"))
                    })
            };
            match result {
                Ok(prepared) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    if let Some(sources) = replacement_sources {
                        ctx.outcome.canonical.replacement_sources = Some(sources);
                    }
                    ctx.outcome.status = Some(format!("relinked {count} files"));
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
                && ctx
                    .worker
                    .doc
                    .session
                    .editor
                    .next_history_requires_stopped_bounce(matches!(&request, Request::Redo)) =>
        {
            let context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision.saturating_add(1),
            };
            let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(p),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            );
            let prefence =
                ctx.worker
                    .io
                    .events
                    .take_stopped_fence(hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision,
                    });
            let result = ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    resident_audio::bounce_history(
                        &mut ctx.worker.doc.session,
                        matches!(request, Request::Redo),
                        context,
                        sink,
                        admission,
                        &mut ctx.worker.media.resident_snapshot,
                        prefence,
                    )
                });
            match result {
                Ok(Some(prepared)) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.canonical.committed_redo = history_direction;
                    ctx.outcome.status = Some("bounce history committed".into());
                }
                Ok(None) => ctx.outcome.status = Some("no history change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
                && ctx
                    .worker
                    .doc
                    .session
                    .section_history_requires_publication(matches!(&request, Request::Redo)) =>
        {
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
            match arrangement_sections::history(
                &mut ctx.worker.doc.session,
                matches!(request, Request::Redo),
                context,
                ctx.worker.io.events,
                &mut ctx.worker.media.resident_snapshot,
                admission,
            ) {
                Ok(Some(prepared)) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.canonical.committed_redo = history_direction;
                    ctx.outcome.status = Some("section history committed".into());
                }
                Ok(None) => ctx.outcome.status = Some("no history change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
                && ctx.worker.media.resident_snapshot.is_some()
                && ctx
                    .worker
                    .doc
                    .session
                    .section_history_marker_only(matches!(&request, Request::Redo)) =>
        {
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
            match arrangement_sections::marker_history(
                &mut ctx.worker.doc.session,
                matches!(request, Request::Redo),
                hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision.saturating_add(1),
                },
                ctx.worker.io.events,
                &mut ctx.worker.media.resident_snapshot,
                admission,
            ) {
                Ok(Some(prepared)) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.canonical.committed_redo = history_direction;
                    ctx.outcome.status = Some("section history committed".into());
                }
                Ok(None) => ctx.outcome.status = Some("no history change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some()) =>
        {
            let redo = matches!(request, Request::Redo);
            let context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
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
            let mut pending_history = None;
            let result = ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    pending_history = ctx.worker.doc.session.stage_resident_graph_history(
                        redo,
                        context,
                        sink,
                        admission,
                        ctx.worker.media.resident_snapshot.as_ref(),
                        ctx.meta.request_document_intent,
                    )?;
                    if pending_history.is_some() {
                        return Ok(None);
                    }
                    ctx.worker.doc.session.history_resident_snapshot(
                        redo,
                        hex_engine::AudioSourceContext {
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            ..context
                        },
                        sink,
                        admission,
                        ctx.worker.media.resident_snapshot.as_ref(),
                    )
                });
            match result {
                Ok(Some(snapshot)) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision =
                        Some(Arc::clone(&snapshot.prepared));
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                    ctx.outcome.canonical.committed_redo = history_direction;
                    ctx.outcome.status = Some("history committed".into());
                }
                Ok(None) if pending_history.is_some() => {
                    ctx.worker.devices.pending_device_insert = pending_history;
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("history pending · waiting for audio".into());
                }
                Ok(None) => ctx.outcome.status = Some("no history change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo)
            if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && ctx
                    .worker
                    .doc
                    .session
                    .has_verified_hosted_history(matches!(request, Request::Redo))
                && ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .is_some_and(|sink| sink.confirms_verified_device_inserts()) =>
        {
            let result = ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    ctx.worker.doc.session.stage_verified_hosted_history(
                        matches!(request, Request::Redo),
                        &ctx.worker.doc.state,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, prepared)| prepared.as_ref()),
                        sink,
                        ctx.meta.request_document_intent,
                    )
                });
            match result {
                Ok(staged) => {
                    ctx.worker.devices.pending_device_insert = Some(staged);
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("history pending · waiting for audio".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        request @ (Request::Undo | Request::Redo) => {
            let redo = matches!(request, Request::Redo);
            let group_history = if ctx.worker.doc.session.audio_mode()
                == DocumentAudioMode::VerifiedStreaming
                && let Some(sink) = ctx.worker.io.events.resident_audio()
                && sink.confirms_verified_device_inserts()
            {
                ctx.worker.doc.session.stage_verified_group_history(
                    redo,
                    &ctx.worker.doc.state,
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, prepared)| prepared.as_ref()),
                    sink,
                    ctx.meta.request_document_intent,
                )
            } else {
                Ok(None)
            };
            match group_history {
                Ok(Some(staged)) => {
                    ctx.worker.devices.pending_device_insert = Some(staged);
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("history pending · waiting for audio".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                Ok(None) => {
                    let previous = ctx
                        .worker
                        .media
                        .compiled
                        .as_ref()
                        .filter(|_| ctx.worker.comparison_binding.is_some())
                        .map(|(_, artifact)| artifact);
                    let finish =
                        |source: &Project, target: &Project, prepared: &Arc<PreparedRevision>| {
                            prepare_tuning_input_publication(
                                source,
                                target,
                                prepared,
                                hex_engine::AudioSourceContext {
                                    project_generation: ctx.worker.doc.project_generation,
                                    editor_revision: ctx.worker.doc.revision,
                                },
                                TuningInputState {
                                    activation: ctx.worker.media.keyboard_activation.as_ref(),
                                    hint: ctx.worker.media.keyboard_tuning_hint.as_ref(),
                                    audition: ctx.worker.media.audition_activation.as_ref(),
                                },
                                false,
                            )
                        };
                    let history_result = if ctx.worker.doc.session.audio_mode()
                        == DocumentAudioMode::VerifiedStreaming
                        && let Some(sink) = ctx.worker.io.events.resident_audio()
                    {
                        ctx.worker.doc.session.comparison_history_verified(
                            redo,
                            previous,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
                            finish,
                        )
                    } else {
                        ctx.worker
                            .doc
                            .session
                            .comparison_history(redo, previous, finish)
                    };
                    match history_result {
                        Ok(Some(outcome)) => {
                            ctx.worker.doc.unsaved = true;
                            if outcome.metadata_only {
                                ctx.outcome.canonical.comparison_changed = true;
                            } else {
                                ctx.outcome.canonical.replacement_revision = Some(outcome.prepared);
                            }
                            ctx.outcome.playback.tuning_input_publication =
                                outcome.completed.flatten();
                            ctx.outcome.canonical.committed_redo = history_direction;
                            ctx.outcome.status = Some(
                                if redo {
                                    "redo committed"
                                } else {
                                    "undo committed"
                                }
                                .into(),
                            );
                        }
                        Ok(None) => {
                            ctx.outcome.status = Some(
                                if redo {
                                    "nothing to redo"
                                } else {
                                    "nothing to undo"
                                }
                                .into(),
                            )
                        }
                        Err(reason) => {
                            ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                                &reason.to_string(),
                            ))
                        }
                    }
                }
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
}
