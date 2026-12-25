//! Native device add, replace, and A/B comparison worker operations.
use super::super::super::*;
use super::super::native_device_name;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) {
    match request {
        Request::AddNativeDevice {
            track: track_id,
            class,
            type_id,
            before,
        } => {
            let command = match class {
                hex_engine::NativeDeviceClass::MidiProcessor if before.is_some() => Err(
                    hex_engine::Invalid("midi processors cannot be inserted at an effect anchor"),
                ),
                hex_engine::NativeDeviceClass::MidiProcessor => {
                    hex_engine::default_native_device_state_for_class(class, *type_id).map(
                        |state| {
                            Command::from(hex_project::DeviceCommand::InsertMidiProcessor {
                                track: track_id,
                                state,
                            })
                        },
                    )
                }
                hex_engine::NativeDeviceClass::Effect => {
                    hex_engine::default_native_device_state_for_class(class, *type_id).map(
                        |state| {
                            Command::from(hex_project::DeviceCommand::InsertDevice {
                                track: track_id,
                                before,
                                state,
                            })
                        },
                    )
                }
                hex_engine::NativeDeviceClass::Instrument if before.is_some() => Err(
                    hex_engine::Invalid("instruments cannot be inserted at an effect anchor"),
                ),
                hex_engine::NativeDeviceClass::Instrument => ctx
                    .worker
                    .doc
                    .session
                    .project()
                    .track(track_id)
                    .ok_or(hex_engine::Invalid("track no longer exists"))
                    .and_then(|_| {
                        if ctx
                            .worker
                            .doc
                            .session
                            .project()
                            .own_instrument(track_id)
                            .is_some()
                        {
                            return Err(hex_engine::Invalid("instrument slot is already occupied"));
                        }
                        let device_name = native_device_name(class, *type_id)
                            .map_err(|_| hex_engine::Invalid("native device is not registered"))?;
                        hex_engine::default_native_device_state_for_class(class, *type_id).map(
                            |state| {
                                Command::from(hex_project::DeviceCommand::LoadInstrument {
                                    track: track_id,
                                    replacing: None,
                                    state,
                                    device_name,
                                })
                            },
                        )
                    }),
            };
            let command = command
                .map_err(|error| error.to_string())
                .and_then(|command| {
                    device_defaults::initialize(
                        &ctx.worker.doc.session,
                        command,
                        class,
                        ctx.worker.defaults_root,
                    )
                });
            match command {
                Ok(prepared) => {
                    let before_project = ctx.worker.doc.session.project_arc();
                    match resident_audio::device_insert::submit_browser_edit_with_originals(
                        &mut ctx.worker.doc.session,
                        prepared.command,
                        prepared.originals,
                        resident_audio::device_insert::BrowserEditRequest {
                            state: &ctx.worker.doc.state,
                            project_generation: ctx.worker.doc.project_generation,
                            previous: ctx
                                .worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, artifact)| artifact.as_ref()),
                            events: ctx.worker.io.events,
                            resident: &mut ctx.worker.media.resident_snapshot,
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
                            document_intent: ctx.meta.request_document_intent,
                            proposal_control: None,
                        },
                    ) {
                        Ok(BrowserEdit::Pending(staged)) => {
                            ctx.worker.devices.pending_device_insert = Some(*staged);
                            ctx.outcome.request_complete = false;
                            ctx.outcome.status =
                                Some("device edit pending · waiting for audio".into());
                        }
                        Ok(BrowserEdit::Applied(result, prepared))
                            if ctx
                                .worker
                                .doc
                                .session
                                .project_changed_since(&before_project) =>
                        {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                            ctx.outcome.canonical.created = Some(result);
                            ctx.outcome.status = Some("device added".into());
                        }
                        Ok(BrowserEdit::Applied(..) | BrowserEdit::Unchanged) => {
                            ctx.outcome.status = Some("no change".into())
                        }
                        Err(reason) => {
                            ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                                &reason.to_string(),
                            ))
                        }
                    }
                }
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
                }
            }
        }

        Request::ReplaceNativeDevice {
            device,
            class,
            type_id,
        } => {
            let replacement = ctx
                .worker
                .doc
                .session
                .native_device_class(device)
                .map_err(|reason| {
                    hex_storage::text::lowercase_outside_verbatim(&reason.to_string())
                })
                .and_then(|actual_class| {
                    if actual_class != class {
                        return Err("replacement class does not match device".to_owned());
                    }
                    hex_engine::default_native_device_state_for_class(class, *type_id).map_err(
                        |reason| hex_storage::text::lowercase_outside_verbatim(&reason.to_string()),
                    )
                })
                .and_then(|state| {
                    device_defaults::initialize(
                        &ctx.worker.doc.session,
                        Command::from(hex_project::DeviceCommand::ReplaceDeviceState {
                            device,
                            state,
                        }),
                        class,
                        ctx.worker.defaults_root,
                    )
                });
            match replacement {
                Ok(prepared) => {
                    let before_project = ctx.worker.doc.session.project_arc();
                    let ordinary = ctx
                        .worker
                        .doc
                        .session
                        .uses_ordinary_worker_publication_for_command(&prepared.command)
                        || ctx.worker.media.resident_snapshot.is_some();
                    let confirmed_output =
                        ctx.worker.io.events.resident_audio().is_some_and(|sink| {
                            if ordinary {
                                sink.confirms_device_inserts()
                                    && sink.resident_publication_readiness()
                                        != ResidentPublicationReadiness::NoOutput
                            } else {
                                sink.confirms_verified_device_inserts()
                            }
                        });
                    let proposal =
                        confirmed_output.then(|| Arc::new(PluginEffectControl::default()));
                    match resident_audio::device_insert::submit_browser_edit_with_originals(
                        &mut ctx.worker.doc.session,
                        prepared.command,
                        prepared.originals,
                        resident_audio::device_insert::BrowserEditRequest {
                            state: &ctx.worker.doc.state,
                            project_generation: ctx.worker.doc.project_generation,
                            previous: ctx
                                .worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, artifact)| artifact.as_ref()),
                            events: ctx.worker.io.events,
                            resident: &mut ctx.worker.media.resident_snapshot,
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
                            document_intent: ctx.meta.request_document_intent,
                            proposal_control: proposal.as_ref(),
                        },
                    ) {
                        Ok(BrowserEdit::Pending(mut staged)) => {
                            staged.operation = resident_audio::device_insert::Operation::Device(
                                GraphEditOperation::ReplaceDevice,
                            );
                            staged.publish_created = false;
                            staged.proposal_control = proposal;
                            ctx.worker.devices.pending_device_insert = Some(*staged);
                            ctx.outcome.request_complete = false;
                            ctx.outcome.status =
                                Some("device replacement pending · waiting for audio".into());
                        }
                        Ok(BrowserEdit::Applied(_, prepared))
                            if ctx
                                .worker
                                .doc
                                .session
                                .project_changed_since(&before_project) =>
                        {
                            ctx.worker.doc.unsaved = true;
                            ctx.outcome.canonical.replacement_revision = Some(prepared);
                            ctx.outcome.status = Some("device replaced".into());
                        }
                        Ok(BrowserEdit::Applied(..) | BrowserEdit::Unchanged) => {
                            ctx.outcome.status = Some("no change".into())
                        }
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

        Request::CompareDevice {
            mut owner,
            expected,
            action,
        } => {
            owner.revision = reconcile_barrier_revision(
                owner.revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            let command = device_comparison::command(
                &ctx.worker.doc.session,
                ctx.worker.doc.project_generation,
                ctx.worker.doc.revision,
                owner,
                expected,
                action,
            );
            match command {
                Ok(command) => {
                    let before = ctx.worker.doc.session.project_arc();
                    let outcome = if ctx.worker.io.events.resident_publication_enabled()
                        && (ctx.worker.doc.session.uses_ordinary_worker_publication()
                            || ctx.worker.media.resident_snapshot.is_some())
                    {
                        ctx.worker
                            .io
                            .events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native worker unavailable"))
                            .and_then(|sink| {
                                ctx.worker.doc.session.comparison_resident_snapshot(
                                    command,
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
                                    ctx.worker.media.resident_snapshot.as_ref(),
                                    ctx.worker.comparison_binding.is_some(),
                                )
                            })
                            .map(|(created, outcome)| {
                                let completed = outcome.completed.map(|snapshot| {
                                    ctx.worker.media.resident_snapshot = Some(snapshot);
                                });
                                (
                                    created,
                                    crate::comparison_transition::ComparisonTransition {
                                        prepared: outcome.prepared,
                                        completed,
                                        metadata_only: outcome.metadata_only,
                                    },
                                )
                            })
                    } else if ctx.worker.doc.session.audio_mode()
                        == DocumentAudioMode::VerifiedStreaming
                        && audio_sink::requires_plugin_profile(ctx.worker.doc.session.project())
                        && let Some(sink) = ctx.worker.io.events.resident_audio()
                    {
                        ctx.worker.doc.session.comparison_command_verified(
                            command,
                            ctx.worker
                                .media
                                .compiled
                                .as_ref()
                                .filter(|_| ctx.worker.comparison_binding.is_some())
                                .map(|(_, artifact)| artifact),
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision.saturating_add(1),
                            },
                            sink,
                        )
                    } else {
                        ctx.worker.doc.session.comparison_command(
                            command,
                            ctx.worker
                                .media
                                .compiled
                                .as_ref()
                                .filter(|_| ctx.worker.comparison_binding.is_some())
                                .map(|(_, artifact)| artifact),
                        )
                    };
                    match outcome {
                        Ok((_, outcome))
                            if ctx.worker.doc.session.project_changed_since(&before) =>
                        {
                            ctx.worker.doc.unsaved = true;
                            if outcome.metadata_only {
                                ctx.outcome.canonical.comparison_changed = true;
                            } else {
                                ctx.outcome.canonical.replacement_revision = Some(outcome.prepared);
                            }
                            ctx.outcome.status = Some(
                                match action {
                                    hex_project::DeviceComparisonAction::Switch => {
                                        "device comparison switched"
                                    }
                                    hex_project::DeviceComparisonAction::CopyToInactive
                                    | hex_project::DeviceComparisonAction::CopyFrom(_) => {
                                        "device comparison copied"
                                    }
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

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
}
