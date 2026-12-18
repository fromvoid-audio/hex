//! Device gestures, parameter automation, modulation and native recording arming worker operations.
use super::super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::DeviceGesture(gesture) => {
            let gesture = *gesture;
            let independent_plugin_eq = ctx
                .worker
                .devices
                .device_gesture
                .snapshot()
                .filter(|active| active.key == gesture.key())
                .and_then(|active| {
                    ctx.worker
                        .devices
                        .pending_plugin_effect
                        .as_ref()?
                        .independent_eq_gesture(ctx.worker.doc.session.project(), active.target)
                });
            ctx.outcome.playback.gesture_request = true;
            ctx.outcome.playback.gesture_protocol_ack = true;
            let mut deferred = false;
            let gesture_phase = gesture.phase();
            let is_begin_plugin = matches!(gesture, GestureRequest::BeginPlugin { .. });
            let is_change = matches!(
                gesture,
                GestureRequest::Change { .. }
                    | GestureRequest::ChangePlugin { .. }
                    | GestureRequest::ChangePair { .. }
                    | GestureRequest::ChangeSnapshot { .. }
                    | GestureRequest::ChangeEqCreation { .. }
            );
            let is_begin = matches!(
                gesture,
                GestureRequest::Begin { .. }
                    | GestureRequest::BeginTrackGains { .. }
                    | GestureRequest::BeginPlugin { .. }
                    | GestureRequest::BeginSnapshot { .. }
                    | GestureRequest::BeginEqCreation { .. }
            );
            let outcome =
                if is_begin
                    && (ctx.worker.devices.tuning_gesture.snapshot().is_some()
                        || ctx.worker.devices.pending_stopped_restore.is_some())
                {
                    let reason = if ctx.worker.devices.pending_stopped_restore.is_some() {
                        "restoring stopped playback"
                    } else {
                        "project tuning gesture is active"
                    };
                    crate::device_gesture::GestureOutcome {
                        ack: GestureAck {
                            preview_retained: false,
                            source_lost: false,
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
                    && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                        || ctx.worker.media.resident_snapshot.is_some())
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
                    let mut outcome = ctx.worker.devices.device_gesture.handle_prepared(
                        &mut ctx.worker.doc.session,
                        gesture.clone(),
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact),
                        ctx.worker.doc.project_generation,
                        |session, operation| {
                            let sink = ctx.worker.io.events.resident_audio().ok_or(
                                SessionError::Invalid("native preview output unavailable"),
                            )?;
                            let mut recording = plugin_recording::Preparation {
                                state: ctx.worker.io.plugin_recording,
                                lane: ctx.worker.io.native_automation_take,
                                document_base: ctx.worker.doc.media_base.as_deref(),
                                recovery: ctx.worker.doc.recovery.as_deref(),
                                may_defer: matches!(
                                    gesture_phase,
                                    crate::device_gesture::GesturePhase::Commit
                                        | crate::device_gesture::GesturePhase::Cancel
                                ),
                                deferred: false,
                            };
                            if let crate::device_gesture::GesturePreparation::Plugin(operation) =
                                operation
                            {
                                let result = resident_preview::plugin_parameter::operation_using(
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
                                    Some(&mut recording),
                                );
                                deferred |= recording.deferred;
                                return result;
                            }
                            resident_preview::device_operation(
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
                    );
                    let live_preview_retained = ctx
                        .worker
                        .io
                        .events
                        .resident_audio()
                        .is_some_and(|sink| sink.has_live_parameter_preview(outcome.ack.key));
                    if !deferred
                        && !live_preview_retained
                        && ctx
                            .worker
                            .media
                            .resident_preview
                            .as_ref()
                            .and_then(resident_preview::Preview::device_identity)
                            .is_none_or(|preview| preview.key != outcome.ack.key)
                    {
                        ctx.worker
                            .devices
                            .device_gesture
                            .retire_unpublished_native_terminal(&mut outcome.ack);
                    }
                    outcome
                } else if ctx.worker.doc.session.audio_mode()
                    == DocumentAudioMode::VerifiedStreaming
                    && audio_sink::requires_plugin_profile(ctx.worker.doc.session.project())
                    && ctx.worker.io.events.resident_audio().is_some()
                {
                    let previous = ctx
                        .worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact);
                    ctx.worker.devices.device_gesture.handle_verified(
                        &mut ctx.worker.doc.session,
                        gesture.clone(),
                        previous,
                        ctx.worker.doc.project_generation,
                        |session, operation| {
                            let sink = ctx.worker.io.events.resident_audio().ok_or(
                                SessionError::Invalid("native preview output unavailable"),
                            )?;
                            session.verified_device_gesture_operation(
                                operation,
                                previous,
                                hex_engine::AudioSourceContext {
                                    project_generation: ctx.worker.doc.project_generation,
                                    editor_revision: ctx.worker.doc.revision,
                                },
                                sink,
                            )
                        },
                    )
                } else {
                    ctx.worker.devices.device_gesture.handle(
                        &mut ctx.worker.doc.session,
                        gesture.clone(),
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact),
                        ctx.worker.doc.project_generation,
                    )
                };
            // Begin may renew a stopped native epoch before metadata
            // admission. Retain the new canonical resources even if
            // the subsequent target validation refuses this gesture.
            if is_begin_plugin
                && ctx.worker.media.resident_preview.is_none()
                && let Some(snapshot) = ctx.worker.media.resident_snapshot.as_ref()
            {
                ctx.worker.media.compiled =
                    Some((ctx.worker.doc.revision, Arc::clone(&snapshot.prepared)));
            }
            let native_terminal_accepted = ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
                && outcome.ack.accepted
                && matches!(
                    gesture_phase,
                    crate::device_gesture::GesturePhase::Commit
                        | crate::device_gesture::GesturePhase::Cancel
                );
            if outcome.ack.accepted
                && outcome.canonical_changed
                && let Some(device) = independent_plugin_eq
                && let Some(pending) = ctx.worker.devices.pending_plugin_effect.as_mut()
            {
                pending.rebase_after_accepted_eq_write(
                    hex_engine::AudioSourceContext {
                        project_generation: ctx.worker.doc.project_generation,
                        editor_revision: ctx.worker.doc.revision,
                    },
                    ctx.worker.doc.session.project(),
                    device,
                );
            }
            if deferred {
                ctx.outcome.request_complete = false;
                ctx.worker
                    .io
                    .plugin_recording
                    .defer(gesture, ctx.meta.suppress_request_complete);
                ctx.outcome.playback.gesture_protocol_ack = false;
                ctx.outcome.playback.gesture_request = false;
            } else {
                ctx.worker.io.plugin_recording.attempt(&gesture);
                ctx.outcome.playback.gesture_ack = Some(outcome.ack);
            }
            if let Some(prepared) = outcome.playback {
                if native_terminal_accepted && !outcome.canonical_changed {
                    ctx.worker.media.compiled =
                        Some((ctx.worker.doc.revision, Arc::clone(&prepared)));
                }
                if outcome.canonical_changed {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                } else if is_change {
                    ctx.outcome.playback.preview_prepared = Some(prepared);
                    ctx.outcome.playback.preview_project = outcome.preview_project;
                } else {
                    ctx.outcome.playback.restore_prepared = Some(prepared);
                }
            }
        }

        Request::ReplaceDeviceModulation { .. } => {
            ctx.outcome.error = Some("modulation target was not resolved".into());
        }

        Request::DeviceAutomation { .. } | Request::DeviceAutomationControl { .. } => {
            ctx.outcome.error = Some("automation target was not resolved".into());
        }

        Request::SetDeviceParameter {
            device,
            parameter,
            value,
        } => {
            let patched = ctx
                .worker
                .doc
                .session
                .native_device_class(device)
                .map_err(|reason| {
                    hex_storage::text::lowercase_outside_verbatim(&reason.to_string())
                })
                .and_then(|class| {
                    let entry = ctx
                        .worker
                        .doc
                        .session
                        .project()
                        .device(device)
                        .ok_or_else(|| "device is missing".to_owned())?;
                    hex_engine::patch_native_device_parameter_for_class(
                        class,
                        entry.state(),
                        parameter,
                        value,
                    )
                    .map_err(|reason| {
                        hex_storage::text::lowercase_outside_verbatim(&reason.to_string())
                    })
                });
            match patched {
                Ok(state) => {
                    let before_project = ctx.worker.doc.session.project_arc();
                    let command = crate::device_gesture::manual_device_edit(
                        &ctx.worker.doc.session,
                        device,
                        state,
                        [parameter],
                        true,
                    );
                    match resident_audio::execute_command(
                        &mut ctx.worker.doc.session,
                        command,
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
                        Ok((_, prepared))
                            if ctx
                                .worker
                                .doc
                                .session
                                .project_changed_since(&before_project) =>
                        {
                            if let Some(pending) = ctx.worker.devices.pending_plugin_effect.as_mut()
                            {
                                pending.rebase_after_accepted_eq_write(
                                    hex_engine::AudioSourceContext {
                                        project_generation: ctx.worker.doc.project_generation,
                                        editor_revision: ctx.worker.doc.revision,
                                    },
                                    ctx.worker.doc.session.project(),
                                    device,
                                );
                            }
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                            ctx.outcome.status = Some(
                                if ctx.worker.io.events.resident_publication_enabled()
                                    && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                                        || ctx.worker.media.resident_snapshot.is_some())
                                {
                                    "resident edit accepted · waiting for audio"
                                } else {
                                    "device parameter changed"
                                }
                                .into(),
                            );
                        }
                        Ok(_) => ctx.outcome.status = Some("no change".into()),
                        Err(reason) => {
                            ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                                &reason.to_string(),
                            ))
                        }
                    }
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::DeviceAutomationTake { .. }
        | Request::StartPluginEditorRecording { .. }
        | Request::StopPluginEditorRecording { .. }
        | Request::ContinuePluginEditorRecording { .. }
        | Request::QueryFailedPluginAutomation { .. }
        | Request::InspectSealedAutomationRecovery { .. }
        | Request::QueryDeviceAutomationCloseSafety { .. }
        | Request::PreparePluginEditorClose { .. }
        | Request::RecoverDeviceAutomationTake { .. } => {}

        Request::ArmNativeParameterRecording {
            project_generation: expected_generation,
            revision: expected_revision,
            target,
        } => {
            let result =
                (|| {
                    if expected_generation != ctx.worker.doc.project_generation
                        || expected_revision != ctx.worker.doc.revision
                    {
                        return Err(SessionError::Invalid(
                            "automation arm refused · project changed",
                        ));
                    }
                    if ctx.worker.io.native_automation_take.busy() {
                        return Err(SessionError::Invalid(
                            "finish the current automation take before changing its arm",
                        ));
                    }
                    if ctx.worker.devices.device_gesture.snapshot().is_some()
                        || ctx.worker.devices.tuning_gesture.snapshot().is_some()
                    {
                        return Err(SessionError::Invalid(
                            "automation arm refused · active gesture is still applying",
                        ));
                    }
                    if !ctx.worker.io.events.resident_publication_enabled()
                        || !(ctx.worker.doc.session.uses_ordinary_worker_publication()
                            || ctx.worker.media.resident_snapshot.is_some())
                    {
                        return Err(SessionError::Invalid(
                            "device automation recording requires ordinary resident playback",
                        ));
                    }
                    let current = ctx.worker.media.resident_snapshot.as_ref().ok_or(
                        SessionError::Invalid("native automation source unavailable"),
                    )?;
                    let sink =
                        ctx.worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid(
                                "native automation output unavailable",
                            ))?;
                    let input = target
                        .map(|(device, target)| {
                            hex_engine::native_parameter_input_target(
                                ctx.worker.doc.session.project(),
                                device,
                                target,
                            )
                        })
                        .transpose()?;
                    ctx.worker
                        .doc
                        .session
                        .prepare_resident_native_parameter_recording(
                            input,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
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
                            current,
                        )
                })();
            match result {
                Ok(snapshot) => {
                    ctx.worker.media.compiled =
                        Some((ctx.worker.doc.revision, Arc::clone(&snapshot.prepared)));
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                    ctx.outcome.status = Some(if target.is_some() {
                        "device automation target prepared".into()
                    } else {
                        "device automation recording disarmed".into()
                    });
                }
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
                }
            }
        }

        Request::SetAutomationRecord {
            project_generation: expected_generation,
            revision: expected_revision,
            enabled,
        } => {
            if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
                || ctx.worker.io.native_automation_take.busy()
                || ctx.worker.devices.device_gesture.snapshot().is_some()
                || ctx.worker.devices.tuning_gesture.snapshot().is_some()
            {
                return ControlFlow::Continue(());
            }
            let previous = ctx.worker.doc.session.automation_record_enabled;
            if previous == enabled {
                return ControlFlow::Continue(());
            }
            ctx.worker.doc.session.automation_record_enabled = enabled;
            if !ctx.worker.io.events.resident_publication_enabled()
                || !(ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
            {
                return ControlFlow::Continue(());
            }
            let Some(current) = ctx.worker.media.resident_snapshot.as_ref() else {
                return ControlFlow::Continue(());
            };
            let Some(sink) = ctx.worker.io.events.resident_audio() else {
                return ControlFlow::Continue(());
            };
            let result = ctx.worker.doc.session.prepare_resident_automation_inputs(
                hex_engine::AudioSourceContext {
                    project_generation: ctx.worker.doc.project_generation,
                    editor_revision: ctx.worker.doc.revision,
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
                current,
            );
            match result {
                Ok(snapshot) => {
                    ctx.worker.media.compiled =
                        Some((ctx.worker.doc.revision, Arc::clone(&snapshot.prepared)));
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                }
                Err(reason) => {
                    ctx.worker.doc.session.automation_record_enabled = previous;
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ));
                }
            }
        }
        Request::FlushAutomationPass {
            project_generation: expected_generation,
            revision: expected_revision,
        }
        | Request::FlushOwnerAutomation {
            project_generation: expected_generation,
            revision: expected_revision,
            ..
        } => {
            if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                return ControlFlow::Continue(());
            }
        }
        Request::CommitAutomationPass {
            project_generation: expected_generation,
            revision: expected_revision,
            pass,
        } => {
            if expected_generation != ctx.worker.doc.project_generation
                || expected_revision != ctx.worker.doc.revision
            {
                return ControlFlow::Continue(());
            }
            if pass.is_empty() {
                return ControlFlow::Continue(());
            }
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                    || ctx.worker.media.resident_snapshot.is_some())
            {
                let worker = &mut ctx.worker;
                let context = hex_engine::AudioSourceContext {
                    project_generation: expected_generation,
                    editor_revision: expected_revision.saturating_add(1),
                };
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
                let result = worker
                    .io
                    .events
                    .resident_audio()
                    .ok_or(SessionError::Invalid(
                        "automation playback output unavailable",
                    ))
                    .and_then(|sink| {
                        worker.doc.session.automation_pass_resident_snapshot(
                            pass,
                            resident_audio::ResidentSinkContext {
                                context,
                                sink,
                                admission,
                            },
                            worker.media.resident_snapshot.as_ref(),
                        )
                    });
                match result {
                    Ok(snapshot) => {
                        worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision =
                            Some(Arc::clone(&snapshot.prepared));
                        worker.media.resident_snapshot = Some(snapshot);
                    }
                    Err(reason) => {
                        ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                            &reason.to_string(),
                        ));
                    }
                }
                return ControlFlow::Continue(());
            }
            let previous = ctx
                .worker
                .media
                .compiled
                .as_ref()
                .map(|(_, rev)| rev.as_ref());
            match ctx
                .worker
                .doc
                .session
                .commit_automation_pass(pass, previous)
            {
                Ok(committed) => {
                    if committed.commands_applied > 0 || committed.mode_downgraded {
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision = committed.prepared;
                    }
                }
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ));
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
    use super::super::native_device_name;

    #[test]
    fn native_device_name_returns_registered_name_for_known_effect() {
        let catalog =
            hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Effect)
                .unwrap();
        let first = catalog.first().unwrap();
        assert_eq!(
            native_device_name(hex_engine::NativeDeviceClass::Effect, first.type_id),
            Ok(first.name.clone())
        );
    }
}
