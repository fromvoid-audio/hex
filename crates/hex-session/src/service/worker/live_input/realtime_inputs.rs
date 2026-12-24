//! Live expression, tuning audition, resident seek, computer keyboard, and playback-restore handlers.
use super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::PrepareLiveExpression {
            input,
            revision: expected_revision,
        } => {
            let session = &ctx.worker.doc.session;
            let resident_publication = ctx.worker.io.events.resident_publication_enabled();
            // VerifiedStreaming bypasses the standalone playback event. It
            // needs the native publisher to install controller input even
            // when its mixed graph qualifies for ordinary preparation.
            if (session.audio_mode() == crate::DocumentAudioMode::VerifiedStreaming
                && !resident_publication)
                || (!session.uses_ordinary_worker_publication()
                    && ctx.worker.media.resident_snapshot.is_none())
            {
                input.cancel();
                ctx.outcome.error =
                    Some("controller input is unavailable for verified streaming audio".into());
            } else if input.project_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
                || input.is_cancelled()
            {
                if !resident_publication
                    || !ctx
                        .worker
                        .media
                        .resident_snapshot
                        .as_ref()
                        .and_then(|s| s.inputs.expression.as_ref())
                        .is_some_and(|old| Arc::ptr_eq(old, &input))
                {
                    input.cancel();
                }
                ctx.outcome.error = Some("controller input preparation is stale".into());
            } else if resident_publication {
                let result = (|| {
                    let snapshot = ctx.worker.media.resident_snapshot.as_mut().ok_or(
                        SessionError::Invalid("native controller source unavailable"),
                    )?;
                    let mut selected = snapshot.inputs.clone();
                    selected.expression = Some(Arc::clone(&input));
                    let metadata = ResidentPublicationMetadata {
                        source_origin: crate::service::ResidentSourceOrigin::Unknown,
                        clip_preview: None,
                        context: hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision,
                        },
                        device_preview: None,
                        tuning_preview: None,
                        seek_request: None,
                        stopped_restore: false,
                        computer_keyboard_request: None,
                        gain_recording_track: snapshot.prepared.gain_recording_track(),
                        requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                    };
                    let sink =
                        ctx.worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid(
                                "native controller output unavailable",
                            ))?;
                    resident_preview::publish_inputs(
                        &ctx.worker.doc.session,
                        resident_preview::PreviewTarget {
                            current: &mut ctx.worker.media.resident_snapshot,
                            preview: &mut ctx.worker.media.resident_preview,
                            sink,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(p),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                None,
                            ),
                        },
                        metadata,
                        ResidentPublicationPolicy::InheritRuntime,
                        selected,
                        Some(resident_audio::RequiredInput::Expression),
                    )
                })();
                match result {
                    Ok(hint) => {
                        ctx.worker.media.keyboard_tuning_hint = hint;
                        ctx.outcome.payload =
                            OutcomePayload::LiveInput(LiveInputOutcome::LiveExpression {
                                input: Arc::clone(&input),
                                note_only: false,
                            });
                        ctx.worker.media.live_expression = Some(input);
                    }
                    Err(reason) => {
                        if matches!(
                            reason,
                            SessionError::Invalid(resident_audio::LIVE_EXPRESSION_UNSUPPORTED)
                        ) {
                            ctx.outcome.payload =
                                OutcomePayload::LiveInput(LiveInputOutcome::LiveExpression {
                                    input: Arc::clone(&input),
                                    note_only: true,
                                });
                        } else {
                            if !ctx
                                .worker
                                .media
                                .resident_snapshot
                                .as_ref()
                                .and_then(|s| s.inputs.expression.as_ref())
                                .is_some_and(|old| Arc::ptr_eq(old, &input))
                            {
                                input.cancel();
                            }
                            ctx.outcome.error = Some(reason.to_string());
                        }
                    }
                }
            } else if let Some((_, prepared)) = ctx
                .worker
                .media
                .compiled
                .as_ref()
                .filter(|(compiled_revision, _)| *compiled_revision == ctx.worker.doc.revision)
            {
                let source = project_source_for_runtime_input(
                    &ctx.worker.doc.session,
                    ctx.worker.devices.tuning_gesture.snapshot(),
                    prepared,
                );
                let prepared =
                    source.and_then(|(source_project, source_prepared, is_preview)| {
                        let mut playback = native_playback(Arc::clone(&source_prepared));
                        let has_active_instrument = source_project
                            .track(input.track)
                            .and_then(hex_project::Track::instrument)
                            .is_some_and(|device| {
                                device.id() == input.instrument && !device.bypassed()
                            });
                        if has_active_instrument
                            && !playback.live_expression_supported_on_control(input.track)
                        {
                            return Ok(None);
                        }
                        let result = playback
                            .prepare_live_expression(&source_project, Arc::clone(&input))
                            .and_then(|()| {
                                if let Some((_, _, track, keyboard)) = ctx
                                    .worker
                                    .media
                                    .keyboard_activation
                                    .as_ref()
                                    .filter(|(generation, prepared_revision, _, keyboard)| {
                                        *generation == ctx.worker.doc.project_generation
                                            && *prepared_revision == ctx.worker.doc.revision
                                            && !keyboard.is_cancelled()
                                    })
                                {
                                    if let Some(hint) =
                                        ctx.worker.media.keyboard_tuning_hint.as_ref()
                                    {
                                        playback.prepare_computer_keyboard_for_controller_activation_with_tuning_hint(
                                            &source_project,
                                            *track,
                                            Arc::clone(keyboard),
                                            hint,
                                        )?;
                                    } else {
                                        playback.prepare_computer_keyboard_for_controller_activation(
                                            &source_project,
                                            *track,
                                            Arc::clone(keyboard),
                                        )?;
                                    }
                                }
                                Ok(())
                            });
                        if result.is_ok() && is_preview {
                            ctx.outcome.playback.preview_prepared = Some(source_prepared);
                            ctx.outcome.playback.preview_project = Some(source_project);
                        }
                        result
                            .map(|()| Some(playback))
                            .map_err(|error| error.to_string())
                    });
                match prepared {
                    Ok(Some(playback)) => {
                        ctx.outcome.payload =
                            OutcomePayload::LiveInput(LiveInputOutcome::LiveExpression {
                                input: Arc::clone(&input),
                                note_only: false,
                            });
                        if let Some(previous) =
                            ctx.worker.media.live_expression.replace(Arc::clone(&input))
                            && !Arc::ptr_eq(&previous, &input)
                        {
                            previous.cancel();
                        }
                        ctx.worker.media.keyboard_tuning_hint =
                            playback.computer_keyboard_tuning_hint();
                        ctx.outcome.playback.live_input_playback = Some(playback);
                    }
                    Ok(None) => {
                        ctx.outcome.payload =
                            OutcomePayload::LiveInput(LiveInputOutcome::LiveExpression {
                                input: Arc::clone(&input),
                                note_only: true,
                            });
                    }
                    Err(reason) => {
                        input.cancel();
                        ctx.outcome.error = Some(reason.to_string());
                    }
                }
            } else {
                input.cancel();
                ctx.outcome.error =
                    Some("controller input requires a compiled project revision".into());
            }
        }

        Request::PrepareTuningAudition {
            revision: expected_revision,
            input,
        } => {
            ctx.outcome.payload =
                OutcomePayload::LiveInput(LiveInputOutcome::TuningAudition(Arc::clone(&input)));
            if (!ctx.worker.doc.session.uses_ordinary_worker_publication()
                && ctx.worker.media.resident_snapshot.is_none())
                || expected_revision != ctx.worker.doc.revision
                || input.project_generation != ctx.worker.doc.project_generation
                || input.is_cancelled()
            {
                if !ctx.worker.io.events.resident_publication_enabled()
                    || !ctx
                        .worker
                        .media
                        .resident_snapshot
                        .as_ref()
                        .and_then(|s| s.inputs.audition.as_ref())
                        .is_some_and(|old| Arc::ptr_eq(old, &input))
                {
                    input.cancel();
                }
                ctx.outcome.error =
                    Some("tuning audition preparation is stale or unavailable".into());
            } else if ctx.worker.io.events.resident_publication_enabled() {
                let result =
                    (|| {
                        let snapshot =
                            ctx.worker.media.resident_snapshot.as_mut().ok_or(
                                SessionError::Invalid("native audition source unavailable"),
                            )?;
                        let mut selected = snapshot.inputs.clone();
                        selected.audition = Some(Arc::clone(&input));
                        let metadata = ResidentPublicationMetadata {
                            source_origin: crate::service::ResidentSourceOrigin::Unknown,
                            clip_preview: None,
                            context: hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            },
                            device_preview: None,
                            tuning_preview: None,
                            seek_request: None,
                            stopped_restore: false,
                            computer_keyboard_request: None,
                            gain_recording_track: snapshot.prepared.gain_recording_track(),
                            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                        };
                        let sink = ctx
                            .worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native audition output unavailable"))?;
                        resident_preview::publish_inputs(
                        &ctx.worker.doc.session,
                        resident_preview::PreviewTarget {
                            current: &mut ctx.worker.media.resident_snapshot,
                            preview: &mut ctx.worker.media.resident_preview,
                            sink,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(p),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                None,
                            ),
                        },
                        metadata,
                        ResidentPublicationPolicy::InheritRuntime,
                        selected,
                        Some(resident_audio::RequiredInput::Audition),
                    )
                    })();
                match result {
                    Ok(hint) => {
                        ctx.worker.media.keyboard_tuning_hint = hint;
                        ctx.worker.media.audition_activation = Some(input);
                        ctx.outcome.status = Some("tuning audition ready".into());
                    }
                    Err(reason) => {
                        if !ctx
                            .worker
                            .media
                            .resident_snapshot
                            .as_ref()
                            .and_then(|s| s.inputs.audition.as_ref())
                            .is_some_and(|old| Arc::ptr_eq(old, &input))
                        {
                            input.cancel();
                        }
                        ctx.outcome.error = Some(reason.to_string());
                    }
                }
            } else if let Some((_, canonical)) = ctx
                .worker
                .media
                .compiled
                .as_ref()
                .filter(|(candidate, _)| *candidate == ctx.worker.doc.revision)
            {
                match project_source_for_runtime_input(
                    &ctx.worker.doc.session,
                    ctx.worker.devices.tuning_gesture.snapshot(),
                    canonical,
                )
                .and_then(|(project, prepared, is_preview)| {
                    let mut playback = native_playback(Arc::clone(&prepared));
                    playback
                        .prepare_tuning_audition(&project, Arc::clone(&input))
                        .map_err(|error| error.to_string())?;
                    Ok((project, prepared, playback, is_preview))
                }) {
                    Ok((project, prepared, playback, is_preview)) => {
                        if let Some(previous) = ctx
                            .worker
                            .media
                            .audition_activation
                            .replace(Arc::clone(&input))
                            && !Arc::ptr_eq(&previous, &input)
                        {
                            previous.cancel();
                        }
                        ctx.outcome.playback.live_input_playback = Some(playback);
                        if is_preview {
                            ctx.outcome.playback.preview_project = Some(project);
                            ctx.outcome.playback.preview_prepared = Some(prepared);
                        }
                        ctx.outcome.status = Some("tuning audition ready".into());
                    }
                    Err(reason) => {
                        input.cancel();
                        ctx.outcome.error = Some(reason);
                    }
                }
            } else {
                input.cancel();
                ctx.outcome.error = Some("tuning audition requires a compiled project".into());
            }
        }

        Request::ResidentArrangementSeek(intent) => {
            let context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
            };
            let result = (|| -> Result<(), String> {
                let seek = ctx
                    .worker
                    .media
                    .resident_seek
                    .as_mut()
                    .ok_or("native seek worker unavailable")?;
                let current = ctx
                    .worker
                    .media
                    .resident_snapshot
                    .as_ref()
                    .ok_or("native seek source unavailable")?;
                let sink = ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or("native seek output unavailable")?;
                seek.submit(
                    intent.clone(),
                    &ctx.worker.doc.session,
                    current,
                    sink,
                    ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(p),
                            }
                        }),
                        None,
                        ctx.worker.media.resident_preview.as_ref(),
                    ),
                    context,
                )
            })();
            match result {
                Ok(()) => {
                    ctx.outcome.payload = OutcomePayload::LiveInput(LiveInputOutcome::SeekSubmitted)
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::PrepareComputerKeyboard {
            project_generation: generation,
            revision: expected_revision,
            request_id,
            track,
            input,
        } => {
            ctx.outcome.payload = OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard {
                request_id,
                expression: None,
            });
            if generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
                || input.is_cancelled()
            {
                ctx.outcome.error = Some("computer keyboard preparation is stale".into());
            } else if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
            {
                let result =
                    (|| {
                        let snapshot =
                            ctx.worker.media.resident_snapshot.as_mut().ok_or(
                                SessionError::Invalid("native keyboard source unavailable"),
                            )?;
                        let sink = ctx
                            .worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native keyboard output unavailable"))?;
                        let mut selected = snapshot.inputs.clone();
                        let paired = selected.pair_keyboard_expression(
                            ctx.worker.doc.session.project(),
                            generation,
                            track,
                            &input,
                        );
                        selected.keyboard = Some((track, Arc::clone(&input)));
                        let metadata = ResidentPublicationMetadata {
                            source_origin: crate::service::ResidentSourceOrigin::Unknown,
                            clip_preview: None,
                            context: hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            },
                            device_preview: None,
                            tuning_preview: None,
                            seek_request: None,
                            stopped_restore: false,
                            computer_keyboard_request: Some(request_id),
                            gain_recording_track: snapshot.prepared.gain_recording_track(),
                            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                        };
                        let hint = resident_preview::publish_inputs(
                        &ctx.worker.doc.session,
                        resident_preview::PreviewTarget {
                            current: &mut ctx.worker.media.resident_snapshot,
                            preview: &mut ctx.worker.media.resident_preview,
                            sink,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(p),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                None,
                            ),
                        },
                        metadata,
                        ResidentPublicationPolicy::InheritRuntime,
                        selected,
                        Some(resident_audio::RequiredInput::Keyboard),
                    )?;
                        let expression = paired.filter(|input| {
                            ctx.worker
                                .media
                                .resident_snapshot
                                .as_ref()
                                .and_then(|current| current.inputs.expression.as_ref())
                                .is_some_and(|bound| Arc::ptr_eq(bound, input))
                        });
                        Ok::<_, SessionError>((hint, expression))
                    })();
                match result {
                    Ok((hint, expression)) => {
                        if let Some(expression) = expression {
                            ctx.worker.media.live_expression = Some(Arc::clone(&expression));
                            ctx.outcome.payload =
                                OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard {
                                    request_id,
                                    expression: Some(expression),
                                });
                        }
                        ctx.worker.media.keyboard_activation = Some((
                            ctx.worker.doc.project_generation,
                            ctx.worker.doc.revision,
                            track,
                            input,
                        ));
                        ctx.worker.media.keyboard_tuning_hint = hint;
                    }
                    Err(reason) => {
                        if !ctx
                            .worker
                            .media
                            .resident_snapshot
                            .as_ref()
                            .and_then(|s| s.inputs.keyboard.as_ref())
                            .is_some_and(|(_, old)| Arc::ptr_eq(old, &input))
                        {
                            input.cancel();
                        }
                        ctx.outcome.error = Some(reason.to_string());
                    }
                }
            } else if ctx.meta.private_sampler {
                let activation = (|| -> Result<(), String> {
                    let (output, epoch) = input
                        .native_sampler_activation()
                        .ok_or("sampler keyboard requires an output-bound activation")?;
                    let device = ctx
                        .worker
                        .doc
                        .session
                        .project()
                        .track(track)
                        .and_then(|t| t.instrument())
                        .filter(|d| {
                            !d.bypassed()
                                && d.state().type_id().as_str() == Ok("hex.instrument.sampler")
                        })
                        .ok_or("sampler keyboard track is unavailable")?
                        .id();
                    ctx.worker.io.events.prepare_sampler_keyboard(
                        hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision,
                        },
                        output,
                        epoch,
                        track,
                        device,
                    )
                })();
                if let Err(reason) = activation {
                    input.cancel();
                    ctx.outcome.error = Some(reason);
                }
            } else if let Some((_, prepared)) = ctx
                .worker
                .media
                .compiled
                .as_ref()
                .filter(|(compiled_revision, _)| *compiled_revision == ctx.worker.doc.revision)
            {
                match project_source_for_runtime_input(
                    &ctx.worker.doc.session,
                    ctx.worker.devices.tuning_gesture.snapshot(),
                    prepared,
                ) {
                    Ok((source_project, source_prepared, is_preview)) => {
                        let mut playback = native_playback(source_prepared.clone());
                        match playback.prepare_computer_keyboard(
                            &source_project,
                            track,
                            Arc::clone(&input),
                        ) {
                            Ok(()) => {
                                ctx.worker.media.keyboard_activation = Some((
                                    ctx.worker.doc.project_generation,
                                    ctx.worker.doc.revision,
                                    track,
                                    input,
                                ));
                                ctx.worker.media.keyboard_tuning_hint =
                                    playback.computer_keyboard_tuning_hint();
                                ctx.outcome.playback.live_input_playback = Some(playback);
                                if is_preview {
                                    ctx.outcome.playback.preview_project = Some(source_project);
                                    ctx.outcome.playback.preview_prepared = Some(source_prepared);
                                }
                            }
                            Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                        }
                    }
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            } else {
                ctx.outcome.error =
                    Some("computer keyboard requires a compiled project revision".into());
            }
        }

        request @ (Request::RestorePlayback { .. } | Request::RepublishPausedPlayback) => {
            if let Request::RestorePlayback { generation } = &request {
                ctx.outcome.payload =
                    OutcomePayload::LiveInput(LiveInputOutcome::RestorePlayback {
                        generation: *generation,
                    });
            }
            let republish = matches!(&request, Request::RepublishPausedPlayback);
            let context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
            };
            if !republish
                && ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .is_some_and(|sink| sink.plugin_state_restore_pending(context))
            {
                // The exact fresh graph ACK gates the editor's cursor
                // restore and any held Play. Keep the existing owner.
                ctx.outcome.status = Some("restoring vst3 playback".into());
            } else if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
            {
                let result =
                    (|| {
                        let snapshot =
                            ctx.worker.media.resident_snapshot.as_mut().ok_or(
                                SessionError::Invalid("native restore source unavailable"),
                            )?;
                        let selected = snapshot.inputs.clone();
                        let metadata = ResidentPublicationMetadata {
                            source_origin: crate::service::ResidentSourceOrigin::Unknown,
                            clip_preview: None,
                            context,
                            device_preview: None,
                            tuning_preview: None,
                            seek_request: None,
                            stopped_restore: false,
                            computer_keyboard_request: None,
                            gain_recording_track: snapshot.prepared.gain_recording_track(),
                            requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                        };
                        let sink = ctx
                            .worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native restore output unavailable"))?;
                        resident_preview::publish_inputs(
                        &ctx.worker.doc.session,
                        resident_preview::PreviewTarget {
                            current: &mut ctx.worker.media.resident_snapshot,
                            preview: &mut ctx.worker.media.resident_preview,
                            sink,
                            admission: ctx.worker.io.export_lane.admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(p),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                None,
                            ),
                        },
                        metadata,
                        ResidentPublicationPolicy::InheritRuntime,
                        selected,
                        None,
                    )
                    })();
                match result {
                    Ok(hint) => {
                        ctx.worker.media.keyboard_tuning_hint = hint;
                        ctx.outcome.status = Some(
                            if republish {
                                "paused audio updated · effect tails reset"
                            } else {
                                "playback restored"
                            }
                            .into(),
                        );
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.to_string()),
                }
            } else {
                match ctx.worker.media.compiled.as_ref() {
                    Some((compiled_revision, prepared))
                        if *compiled_revision == ctx.worker.doc.revision =>
                    {
                        ctx.outcome.playback.restore_prepared = Some(Arc::clone(prepared));
                    }
                    _ => match compile(
                        &ctx.worker.doc.session,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact.as_ref()),
                    ) {
                        Ok(prepared) => {
                            ctx.worker.media.compiled =
                                Some((ctx.worker.doc.revision, Arc::clone(&prepared)));
                            ctx.worker.media.midi_preview = Arc::clone(prepared.midi_preview());
                            ctx.worker.doc.state = view_state(
                                &ctx.worker.doc.session,
                                Arc::clone(&ctx.worker.media.midi_preview),
                                ctx.worker.doc.revision,
                                ctx.worker.doc.project_generation,
                                ctx.worker.doc.unsaved,
                                ctx.worker
                                    .doc
                                    .document
                                    .as_ref()
                                    .map(|handle| handle.path.as_path()),
                            );
                            ctx.outcome.playback.restore_prepared = Some(prepared);
                        }
                        Err(reason) => {
                            ctx.worker.media.compiled = None;
                            ctx.outcome.error = Some(reason);
                        }
                    },
                }
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
    ControlFlow::Continue(())
}
