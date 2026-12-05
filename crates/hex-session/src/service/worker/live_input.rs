//! Live input, computer keyboard, tuning audition, expression, resident seek and audio restart operations.
use super::*;
use std::ops::ControlFlow;

pub(crate) fn compile(
    session: &Session,
    previous: Option<&PreparedRevision>,
) -> Result<Arc<PreparedRevision>, String> {
    session
        .compile_prepared_revision(previous)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

pub(crate) fn project_source_for_runtime_input(
    session: &Session,
    tuning: Option<TuningGestureSnapshot>,
    canonical: &Arc<PreparedRevision>,
) -> Result<(Arc<Project>, Arc<PreparedRevision>, bool), String> {
    if let Some(snapshot) = tuning {
        session
            .preview_tuning(snapshot.tuning, Some(canonical))
            .map(|(project, prepared)| (project, prepared, true))
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
    } else {
        Ok((
            Arc::new(session.project().clone()),
            Arc::clone(canonical),
            false,
        ))
    }
}

pub(crate) fn native_playback(prepared: Arc<PreparedRevision>) -> Playback {
    match Playback::try_from_prepared_with_session(Arc::clone(&prepared)) {
        Ok(playback) => playback,
        Err(error) => Playback::from_prepared_with_session_unavailable(prepared, error),
    }
}

pub(crate) type TuningInputPublication = (
    Playback,
    Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>,
);

/// Borrowed keyboard activation, tuning hint, and audition input state used when
/// preparing tuning-sensitive playback publications.
pub(crate) struct TuningInputState<'a> {
    pub(crate) activation: Option<&'a (
        u64,
        u64,
        hex_project::TrackId,
        Arc<hex_live_input::ComputerKeyboardInput>,
    )>,
    pub(crate) hint: Option<&'a hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>,
    pub(crate) audition: Option<&'a Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
}

pub(crate) fn prepare_tuning_input_publication(
    source: &Project,
    target: &Project,
    prepared: &Arc<PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    inputs: TuningInputState<'_>,
    allow_unchanged: bool,
) -> Result<Option<TuningInputPublication>, crate::SessionError> {
    let generation = context.project_generation;
    let revision = context.editor_revision;
    let keyboard = inputs
        .activation
        .filter(|(old_generation, old_revision, _, input)| {
            !input.is_cancelled()
                && *old_generation == generation
                && *old_revision == revision
                && source.same_except_tuning(target)
                && (allow_unchanged || source.tuning() != target.tuning())
        });
    let audition = inputs
        .audition
        .filter(|input| input.project_generation == generation && !input.is_cancelled());
    if keyboard.is_none() && audition.is_none() {
        return Ok(None);
    }
    let mut playback = native_playback(Arc::clone(prepared));
    let next_hint = if let Some((_, _, track, input)) = keyboard {
        let hint = inputs.hint.ok_or(crate::SessionError::Invalid(
            "computer keyboard tuning hint is missing",
        ))?;
        playback.prepare_computer_keyboard_for_tuning(target, *track, Arc::clone(input), hint)?;
        Some(
            playback
                .computer_keyboard_tuning_hint()
                .ok_or(crate::SessionError::Invalid(
                    "computer keyboard tuning hint was not prepared",
                ))?,
        )
    } else {
        None
    };
    if let Some(input) = audition {
        playback.prepare_tuning_audition(target, Arc::clone(input))?;
    }
    Ok(Some((playback, next_hint)))
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::RestartAudio {
            project_generation: expected,
            request_id,
        } => {
            if expected != ctx.worker.doc.project_generation || request_id == 0 {
                ctx.outcome.error = Some("audio restart request is stale".into());
            } else {
                match ctx
                    .worker
                    .io
                    .events
                    .restart_audio(ctx.worker.doc.project_generation, request_id)
                {
                    Ok(()) => {
                        if let Some(retired) =
                            ctx.worker.devices.device_gesture.retire_native_on_restart()
                        {
                            if ctx
                                .worker
                                .media
                                .resident_preview
                                .as_ref()
                                .and_then(resident_preview::Preview::device_identity)
                                .is_some_and(|preview| preview.key == retired.key)
                            {
                                ctx.worker.media.resident_preview = None;
                            }
                            ctx.outcome.playback.gesture_ack = Some(retired);
                        }
                        ctx.outcome.status = Some("restarting audio".into());
                        let context = hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision,
                        };
                        if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
                            && let Some(sink) = ctx.worker.io.events.resident_audio()
                            && !sink.plugin_state_restore_pending(context)
                        {
                            let admission = ctx
                                .worker
                                .io
                                .export_lane
                                .admission_with_resident_owners(
                                ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: ctx.worker.media.current_sources.as_ref(),
                                        prepared: Some(prepared),
                                    }
                                }),
                                ctx.worker.media.resident_seek.as_ref(),
                                None,
                            );
                            let metadata = ResidentPublicationMetadata {
                                source_origin: crate::service::ResidentSourceOrigin::Unknown,
                                clip_preview: None,
                                context,
                                device_preview: None,
                                tuning_preview: None,
                                seek_request: None,
                                stopped_restore: false,
                                computer_keyboard_request: None,
                                gain_recording_track: ctx
                                    .worker
                                    .media
                                    .resident_snapshot
                                    .as_ref()
                                    .and_then(|snapshot| snapshot.prepared.gain_recording_track()),
                                requires_preroll: ctx
                                    .worker
                                    .media
                                    .resident_snapshot
                                    .as_ref()
                                    .is_some_and(|snapshot| {
                                        snapshot.prepared.arrangement_seek_requires_preroll()
                                    }),
                            };
                            // Restart is an explicit output shutdown, independent of authoring. Replay
                            // the actual canonical/preview owner through offline custody while its old
                            // book retires. Old monitor clients belong to the relinquished Client.
                            if let Err(reason) = resident_preview::publish_inputs(
                                &ctx.worker.doc.session,
                                resident_preview::PreviewTarget {
                                    current: &mut ctx.worker.media.resident_snapshot,
                                    preview: &mut ctx.worker.media.resident_preview,
                                    sink,
                                    admission,
                                },
                                metadata,
                                ResidentPublicationPolicy::InstallFreshRuntime,
                                resident_audio::RuntimeInputs::default(),
                                None,
                            ) {
                                ctx.outcome.error =
                                    Some(format!("audio restart graph unavailable: {reason}"));
                            }
                        }
                    }
                    Err(reason) => ctx.outcome.error = Some(reason),
                }
            }
        }

        Request::TuningGesture(gesture) => {
            ctx.outcome.playback.tuning_gesture_request = true;
            ctx.outcome.playback.gesture_protocol_ack = true;
            let outcome =
                if matches!(gesture, TuningGestureRequest::Begin { .. })
                    && (ctx.worker.devices.device_gesture.snapshot().is_some()
                        || ctx.worker.devices.pending_stopped_restore.is_some())
                {
                    let reason = if ctx.worker.devices.pending_stopped_restore.is_some() {
                        "restoring stopped playback"
                    } else {
                        "device gesture is active"
                    };
                    crate::tuning_gesture::TuningGestureOutcome {
                        ack: TuningGestureAck {
                            preview_retained: false,
                            key: gesture.key(),
                            phase: gesture.phase(),
                            sequence: gesture.sequence(),
                            accepted: false,
                            reason: Some(reason.into()),
                        },
                        playback: None,
                        preview_project: None,
                        canonical_changed: false,
                    }
                } else if ctx.worker.io.events.resident_publication_enabled()
                    && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
                {
                    let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: ctx.worker.media.current_sources.as_ref(),
                                prepared: Some(prepared),
                            }
                        }),
                        ctx.worker.media.resident_seek.as_ref(),
                        None,
                    );
                    ctx.worker.devices.tuning_gesture.handle_prepared(
                        &mut ctx.worker.doc.session,
                        gesture,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact),
                        ctx.worker.doc.project_generation,
                        |session, operation| {
                            let sink =
                                ctx.worker.io.events.resident_audio().ok_or(
                                    SessionError::Invalid("native tuning output unavailable"),
                                )?;
                            resident_preview::tuning_operation(
                                session,
                                operation,
                                hex_engine::AudioSourceContext {
                                    project_generation: ctx.worker.doc.project_generation,
                                    editor_revision: ctx.worker.doc.revision,
                                },
                                resident_preview::PreviewTarget {
                                    current: &mut ctx.worker.media.resident_snapshot,
                                    preview: &mut ctx.worker.media.resident_preview,
                                    sink,
                                    admission,
                                },
                            )
                        },
                    )
                } else {
                    ctx.worker.devices.tuning_gesture.handle_with(
                        &mut ctx.worker.doc.session,
                        gesture,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact),
                        ctx.worker.doc.project_generation,
                        |source, target, prepared| {
                            ctx.outcome.playback.tuning_input_publication =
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
                                    true,
                                )?;
                            Ok(())
                        },
                    )
                };
            let native_terminal_accepted = ctx.worker.io.events.resident_publication_enabled()
                && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
                && outcome.ack.accepted
                && matches!(
                    gesture.phase(),
                    crate::tuning_gesture::TuningGesturePhase::Commit
                        | crate::tuning_gesture::TuningGesturePhase::Cancel
                );
            ctx.outcome.playback.tuning_gesture_ack = Some(outcome.ack.clone());
            if let Some(prepared) = outcome.playback {
                if native_terminal_accepted && !outcome.canonical_changed {
                    ctx.worker.media.compiled =
                        Some((ctx.worker.doc.revision, Arc::clone(&prepared)));
                }
                if outcome.canonical_changed {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                } else if matches!(gesture, TuningGestureRequest::Change { .. }) {
                    ctx.outcome.playback.preview_prepared = Some(prepared);
                    ctx.outcome.playback.preview_project = outcome.preview_project;
                } else {
                    ctx.outcome.playback.restore_prepared = Some(prepared);
                }
            }
        }

        Request::PreparePausedInputMonitor { request, reply } => {
            let result = (|| {
                let context = request.source.context;
                if context.project_generation != ctx.worker.doc.project_generation
                    || ctx.worker.doc.state.audio_authoring_revision(context)
                        != Some(ctx.worker.doc.revision)
                    || ctx.worker.doc.session.audio_mode() != DocumentAudioMode::Resident
                {
                    return Err("paused input monitor source changed".into());
                }
                let sink = ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or("paused input monitor output is unavailable")?;
                let snapshot = ctx
                    .worker
                    .media
                    .resident_snapshot
                    .as_ref()
                    .ok_or("paused input monitor graph is unavailable")?;
                ctx.worker
                    .doc
                    .session
                    .prepare_resident_paused_input_monitor(
                        request,
                        snapshot,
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
                    )
            })();
            let _ = reply.try_send(result);
        }

        Request::RestoreStoppedPlayback | Request::ContinueStoppedPlaybackRestore => {
            ctx.outcome.async_lanes.stopped_playback_restore_complete = true;
            if ctx.worker.devices.device_gesture.snapshot().is_some() {
                ctx.outcome.error =
                    Some("finish the device gesture before restoring stopped playback".into());
            } else if ctx.worker.devices.tuning_gesture.snapshot().is_some() {
                ctx.outcome.error =
                    Some("finish the tuning gesture before restoring stopped playback".into());
            } else if ctx.worker.io.events.resident_publication_enabled()
                && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
            {
                let result = (|| {
                    let context = hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision,
                    };
                    if ctx
                        .worker
                        .devices
                        .pending_stopped_restore
                        .is_some_and(|old| old != context)
                    {
                        return Err(SessionError::Invalid("stopped restore source changed"));
                    }
                    let sink = ctx
                        .worker
                        .io
                        .events
                        .resident_audio()
                        .ok_or(SessionError::Invalid("native restore output unavailable"))?;
                    match sink
                        .prepare_stopped_playback_restore(context)
                        .map_err(SessionError::NativeAudio)?
                    {
                        Some(false) => {
                            ctx.worker.devices.pending_stopped_restore = Some(context);
                            ctx.outcome.async_lanes.stopped_playback_restore_complete = false;
                            return Ok(());
                        }
                        Some(true) => {
                            let snapshot = ctx.worker.doc.session.restore_resident_snapshot(
                                context, sink,
                                ctx.worker.io.export_lane.admission_with_resident_owners(ctx.worker.media.compiled.as_ref().map(|(_, p)| hex_engine::native_device_resources::ControlSamplerSelection { sources: ctx.worker.media.current_sources.as_ref(), prepared: Some(p) }), ctx.worker.media.resident_seek.as_ref(), None),
                                ctx.worker.media.resident_snapshot.as_ref(),
                            )?;
                            ctx.worker.media.compiled =
                                Some((ctx.worker.doc.revision, Arc::clone(&snapshot.prepared)));
                            ctx.worker.media.resident_snapshot = Some(snapshot);
                            ctx.worker.media.resident_preview = None;
                            ctx.worker.devices.pending_stopped_restore = None;
                            return Ok(());
                        }
                        None => {}
                    }
                    let snapshot = ctx.worker.media.resident_snapshot.as_mut().ok_or(
                        SessionError::Invalid("current playback revision is unavailable"),
                    )?;
                    let selected = snapshot.inputs.clone();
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
                        stopped_restore: true,
                        computer_keyboard_request: None,
                        gain_recording_track: snapshot.prepared.gain_recording_track(),
                        requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                    };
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
                        ResidentPublicationPolicy::InstallFreshRuntime,
                        selected,
                        None,
                    )?;
                    Ok(())
                })();
                match result {
                    Ok(_) => ctx.outcome.status = Some("restoring stopped playback".into()),
                    Err(reason) => {
                        ctx.worker.devices.pending_stopped_restore = None;
                        if let Some(sink) = ctx.worker.io.events.resident_audio() {
                            sink.cancel_stopped_playback_restore();
                        }
                        ctx.outcome.error = Some(reason.to_string());
                    }
                }
            } else if let Some((compiled_revision, prepared)) = ctx.worker.media.compiled.as_ref()
                && *compiled_revision == ctx.worker.doc.revision
            {
                ctx.outcome.playback.restore_prepared = Some(Arc::clone(prepared));
                ctx.outcome.status = Some("restoring stopped playback".into());
            } else {
                ctx.outcome.error = Some("current playback revision is unavailable".into());
            }
        }

        Request::PrepareLiveExpression {
            input,
            revision: expected_revision,
        } => {
            if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming {
                input.cancel();
                ctx.outcome.error =
                    Some("controller input is unavailable for verified streaming audio".into());
            } else if input.project_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
                || input.is_cancelled()
            {
                if !ctx.worker.io.events.resident_publication_enabled()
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
            } else if ctx.worker.io.events.resident_publication_enabled() {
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
                                    .media.keyboard_activation
                                    .as_ref()
                                    .filter(|(generation, prepared_revision, _, keyboard)| {
                                        *generation == ctx.worker.doc.project_generation
                                            && *prepared_revision == ctx.worker.doc.revision
                                            && !keyboard.is_cancelled()
                                    })
                                {
                                    if let Some(hint) = ctx.worker.media.keyboard_tuning_hint.as_ref() {
                                        playback.prepare_computer_keyboard_for_controller_activation_with_tuning_hint(&source_project, *track, Arc::clone(keyboard), hint)?;
                                    } else {
                                        playback.prepare_computer_keyboard_for_controller_activation(&source_project, *track, Arc::clone(keyboard))?;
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
            if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming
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
            ctx.outcome.payload =
                OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard { request_id });
            if generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
                || input.is_cancelled()
            {
                ctx.outcome.error = Some("computer keyboard preparation is stale".into());
            } else if ctx.worker.io.events.resident_publication_enabled()
                && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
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
                        Some(resident_audio::RequiredInput::Keyboard),
                    )
                    })();
                match result {
                    Ok(hint) => {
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
                && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::Resident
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_produces_prepared_revision_for_fresh_session() {
        let session = Session::new(48_000, 4, 0).expect("session");
        let prepared = compile(&session, None).expect("compile");
        let playback = native_playback(prepared);
        assert!(playback.prepared_revision().is_some());
    }
}
