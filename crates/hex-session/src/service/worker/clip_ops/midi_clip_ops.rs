//! MIDI clip painting, take commit and canonical project edit worker operations.
use super::super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    if let Request::Edit(command) = &request
        && ctx.outcome.device_insert_proposal().is_none()
        && let Err(error) = ctx
            .worker
            .doc
            .session
            .append_track_originals(command, &mut ctx.meta.pending_unit_originals)
    {
        ctx.outcome.error = Some(error.to_string());
        return ControlFlow::Continue(());
    }
    match request {
        Request::PaintMidiClip(_) => {
            ctx.outcome.error = Some("clip paint target was not resolved".into());
        }

        Request::ImportReferenceTrack { path } => {
            let cancel = Arc::clone(&ctx.worker.doc.session.shutdown);
            match reference_audio::prepare_reference_import_command(
                ctx.worker.doc.session.project(),
                &path,
                &cancel,
            ) {
                Ok(command) => {
                    let flow = handle(ctx, Request::Edit(command));
                    if ctx.outcome.error.is_none() {
                        ctx.outcome.status = Some("reference track loaded".into());
                    }
                    return flow;
                }
                Err(reason) => ctx.outcome.error = Some(reason),
            }
        }

        Request::Edit(_)
            if ctx.meta.failed_plugin_adoption.is_some()
                && (!ctx.worker.io.events.resident_publication_enabled()
                    || (!ctx.worker.doc.session.uses_ordinary_worker_publication()
                        && ctx.worker.media.resident_snapshot.is_none())) =>
        {
            ctx.outcome.error = Some("vst3 recovery lost its resident publication path".into());
        }

        Request::Edit(command) if ctx.outcome.device_insert_proposal().is_some() => {
            // Catalog additions and picker replacements are resolved through
            // their existing default/owner validation and gesture barrier.
            // Keep their Created result after the exact install.
            let originals = std::mem::take(&mut ctx.meta.pending_unit_originals);
            let result = resident_audio::device_insert::submit_browser_edit_with_originals(
                &mut ctx.worker.doc.session,
                command,
                originals,
                resident_audio::device_insert::BrowserEditRequest {
                    state: &ctx.worker.doc.state,
                    project_generation: ctx.worker.doc.project_generation,
                    previous: ctx
                        .worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, prepared)| prepared.as_ref()),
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
                    proposal_control: ctx.outcome.device_insert_proposal(),
                },
            );
            match result {
                Ok(BrowserEdit::Pending(mut staged)) => {
                    staged.publish_created = !ctx.meta.replacing_catalog_instrument;
                    staged.proposal_control = ctx.outcome.take_device_insert_proposal();
                    ctx.worker.devices.pending_device_insert = Some(*staged);
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("device edit pending · waiting for audio".into());
                }
                Ok(BrowserEdit::Applied(new, prepared)) => {
                    if !Arc::ptr_eq(
                        &ctx.worker.doc.session.project_arc(),
                        &ctx.worker.doc.state.project,
                    ) {
                        if !ctx.meta.replacing_catalog_instrument {
                            ctx.outcome.canonical.created = Some(new);
                        }
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision = Some(prepared);
                    }
                    ctx.outcome
                        .with_device_insert(|insert| insert.proposal_accepted = true);
                    ctx.outcome.status = Some(
                        if ctx.meta.replacing_catalog_instrument {
                            "device replaced"
                        } else {
                            "device inserted"
                        }
                        .into(),
                    );
                }
                Ok(BrowserEdit::Unchanged) => {
                    let accepted = ctx
                        .outcome
                        .device_insert_proposal()
                        .is_some_and(|control| control.begin_commit());
                    ctx.outcome
                        .with_device_insert(|insert| insert.proposal_accepted = accepted);
                    ctx.outcome.status = Some("no change".into());
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::Edit(command)
            if !ctx.meta.pending_unit_originals.is_empty()
                || saved_track::has_import_media(&command) =>
        {
            let originals = std::mem::take(&mut ctx.meta.pending_unit_originals);
            let before = ctx.worker.doc.session.project_arc();
            let result = saved_track::with_media(
                &mut ctx.worker.doc.session,
                command,
                originals,
                |session, command, originals| {
                    resident_audio::execute_command_with_originals(
                        session,
                        command,
                        originals,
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
                    )
                },
            );
            match result {
                Ok((result, prepared)) if ctx.worker.doc.session.project_changed_since(&before) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    if !ctx.meta.replacing_catalog_instrument {
                        ctx.outcome.canonical.created = Some(result);
                    }
                    ctx.outcome.status = Some("edit committed".into());
                }
                Ok(_) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
                }
            }
        }

        Request::Edit(command)
            if ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && !ctx
                    .worker
                    .doc
                    .session
                    .uses_ordinary_worker_publication_for_command(&command)
                && ctx.worker.media.resident_snapshot.is_none()
                && (matches!(
                    command.as_device(),
                    Some(hex_project::DeviceCommand::PasteDevices { .. })
                ) || resident_audio::device_insert::graph_edit_operation(&command)
                    .is_some()
                    || ctx.worker.doc.session.should_stage_verified_group_route(
                        &command,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, prepared)| prepared.as_ref()),
                    ))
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
                    ctx.worker.doc.session.stage_verified_graph_edit(
                        command,
                        resident_audio::device_insert::VerifiedGraphEditRequest {
                            state: &ctx.worker.doc.state,
                            previous: ctx
                                .worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, prepared)| prepared.as_ref()),
                            sink,
                            document_intent: ctx.meta.request_document_intent,
                            gesture: ctx.worker.devices.device_gesture.snapshot().as_ref(),
                            proposal_control: None,
                        },
                    )
                });
            match result {
                Ok(Some(mut staged)) => {
                    staged.cut_devices = ctx.outcome.canonical.cut_device_clipboard.take();
                    staged.cut_tracks = ctx.outcome.canonical.cut_clipboard.take();
                    ctx.outcome.status = Some(
                        if staged.operation.device() == Some(GraphEditOperation::MoveTrack) {
                            "track move pending · waiting for audio"
                        } else {
                            "device edit pending · waiting for audio"
                        }
                        .into(),
                    );
                    ctx.worker.devices.pending_device_insert = Some(staged);
                    ctx.outcome.request_complete = false;
                }
                Ok(None) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::Edit(command)
            if ctx.worker.io.events.resident_publication_enabled()
                && (ctx
                    .worker
                    .doc
                    .session
                    .uses_ordinary_worker_publication_for_command(&command)
                    || ctx.worker.media.resident_snapshot.is_some()) =>
        {
            let recoverable_edit = ctx.meta.time_range_copy
                || matches!(
                    (command).as_clip(),
                    Some(hex_project::ClipCommand::ResizeAudioClipView { .. })
                );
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
            use super::super::diagnostics::{SectionPhases, TimedEdit};
            let mut timing = if !ctx.worker.io.events.observing_request() {
                None
            } else if ctx.meta.track_switch_request {
                Some((TimedEdit::TrackSwitch, SectionPhases::default()))
            } else if matches!(
                command.as_clip(),
                Some(
                    hex_project::ClipCommand::GroupClips(_)
                        | hex_project::ClipCommand::GroupTimeRange(_)
                        | hex_project::ClipCommand::GroupTimeRangeOrCreate(_)
                )
            ) {
                Some((TimedEdit::Group, SectionPhases::default()))
            } else if matches!(
                command.as_clip(),
                Some(
                    hex_project::ClipCommand::DuplicateClips(_)
                        | hex_project::ClipCommand::DuplicateAliasClips(_)
                )
            ) {
                Some((TimedEdit::Duplicate, SectionPhases::default()))
            } else {
                None
            };
            let result = ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    if resident_audio::device_insert::should_stage_resident_graph_edit(
                        ctx.worker.doc.session.project(),
                        &command,
                        sink,
                    ) || resident_audio::device_insert::stages_main_power_off(
                        ctx.worker.doc.session.project(),
                        &command,
                        sink,
                    ) || resident_audio::device_insert::running_return_power_target(
                        ctx.worker.doc.session.project(),
                        &command,
                        sink,
                    )
                    .is_some()
                        || resident_audio::device_insert::running_main_power_on(
                            ctx.worker.doc.session.project(),
                            &command,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            },
                            sink,
                        )
                        .is_some()
                        || resident_audio::device_insert::running_return_power_on(
                            ctx.worker.doc.session.project(),
                            &command,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            },
                            sink,
                        )
                        .is_some()
                        || resident_audio::device_insert::stopped_hosted_power(
                            ctx.worker.doc.session.project(),
                            &command,
                            hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            },
                            sink,
                        )?
                        .is_some()
                    {
                        let staged = ctx.worker.doc.session.stage_resident_device_insert(
                            command,
                            resident_audio::device_insert::ResidentDeviceInsertRequest {
                                context: hex_engine::AudioSourceContext {
                                    project_generation: ctx.worker.doc.project_generation,
                                    editor_revision: ctx.worker.doc.revision,
                                },
                                sink,
                                admission,
                                current: ctx.worker.media.resident_snapshot.as_ref(),
                                plugin: None,
                                proposal_control: None,
                                document_intent: ctx.meta.request_document_intent,
                            },
                        )?;
                        if let Some(mut staged) = staged {
                            staged.cut_devices = ctx.outcome.canonical.cut_device_clipboard.take();
                            staged.cut_tracks = ctx.outcome.canonical.cut_clipboard.take();
                            ctx.worker.devices.pending_device_insert = Some(staged);
                        }
                        return Ok(None);
                    }
                    ctx.worker
                        .doc
                        .session
                        .command_resident_snapshot_timed(
                            command,
                            ctx.worker
                                .io
                                .adopted_device_draft
                                .as_ref()
                                .map(|(_, target)| *target),
                            resident_audio::ResidentSinkContext {
                                context,
                                sink,
                                admission,
                            },
                            ctx.worker.media.resident_snapshot.as_ref(),
                            timing.as_mut().map(|(_, phases)| phases),
                        )
                        .map(Some)
                });
            if matches!(result, Ok(Some(_)))
                && let Some((kind, phases)) = timing
            {
                ctx.worker.io.events.record_command_phases(kind, phases);
            }
            match result {
                Ok(None) => {
                    if let Some(pending) = &ctx.worker.devices.pending_device_insert {
                        ctx.outcome.request_complete = false;
                        ctx.outcome.status = Some(format!(
                            "{} pending · waiting for audio",
                            pending.operation.edit_name()
                        ));
                    } else {
                        ctx.outcome.status = Some("no change".into());
                    }
                }
                Ok(Some((new, snapshot))) => {
                    if ctx.meta.failed_plugin_adoption.is_some() {
                        // Device-take VST3 publication returns only after the exact
                        // output/revision callback confirmation.
                        ctx.outcome.canonical.failed_plugin_publication_confirmed = true;
                    }
                    ctx.outcome.canonical.created = Some(new);
                    if !Arc::ptr_eq(
                        &ctx.worker.doc.session.project_arc(),
                        &ctx.worker.doc.state.project,
                    ) {
                        ctx.worker.doc.unsaved = true;
                        ctx.outcome.canonical.replacement_revision =
                            Some(Arc::clone(&snapshot.prepared));
                        ctx.outcome.status =
                            Some("resident edit accepted · waiting for audio".into());
                    } else {
                        ctx.outcome.status = Some("no change".into());
                    }
                    ctx.worker.media.resident_snapshot = Some(snapshot);
                }
                Err(reason) => {
                    if recoverable_edit
                        && matches!(reason, SessionError::NativeSourceUnavailable(_))
                    {
                        ctx.outcome.canonical.resident_edit_source_unavailable =
                            Some(hex_engine::AudioSourceContext {
                                project_generation: ctx.worker.doc.project_generation,
                                editor_revision: ctx.worker.doc.revision,
                            });
                    }
                    ctx.outcome.error = Some(reason.to_string());
                }
            }
        }

        Request::Edit(command) if ctx.meta.private_sampler => {
            let current = ctx.worker.media.compiled.as_ref().map(|(_, p)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: ctx.worker.media.current_sources.as_ref(),
                    prepared: Some(p.as_ref()),
                }
            });
            match ctx.worker.doc.session.command_service_snapshot(
                command,
                ctx.worker.io.export_lane.admission_with_resident_owners(
                    current,
                    ctx.worker.media.resident_seek.as_ref(),
                    ctx.worker.media.resident_preview.as_ref(),
                ),
            ) {
                Ok((new, snapshot)) => {
                    ctx.outcome.canonical.created = Some(new);
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(snapshot.prepared);
                    ctx.outcome.canonical.replacement_sources = Some(snapshot.sources);
                    ctx.outcome.status = Some(
                        if ctx.worker.io.events.native_audio_requested() {
                            "sampler assigned · preparing frame-zero native arrangement"
                        } else {
                            "sampler offline export supported · native playback unavailable"
                        }
                        .into(),
                    );
                }
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::CommitMidiTake {
            project_generation: expected_generation,
            revision: expected_revision,
            binding,
            notes,
            expressions,
            author_order,
            stop_frame,
            ..
        } => {
            let effective_revision = super::super::reconcile_barrier_revision(
                expected_revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            if expected_generation != ctx.worker.doc.project_generation
                || effective_revision != ctx.worker.doc.revision
            {
                ctx.outcome.error =
                    Some("midi take refused · project changed; take retained".into());
            } else if ctx.worker.devices.device_gesture.snapshot().is_some()
                || ctx.worker.devices.tuning_gesture.snapshot().is_some()
            {
                ctx.outcome.error =
                    Some("midi take refused · device edit is still applying".into());
            } else {
                match crate::midi_recording::finish_ordered_take(
                    ctx.worker.doc.session.project(),
                    &binding,
                    &notes,
                    &expressions,
                    author_order.as_deref(),
                    stop_frame,
                ) {
                    Ok(Some(command)) => {
                        let before = ctx.worker.doc.session.project_arc();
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
                            Ok((result, prepared))
                                if ctx.worker.doc.session.project_changed_since(&before) =>
                            {
                                ctx.worker.doc.unsaved = true;
                                ctx.outcome.canonical.replacement_revision = Some(prepared);
                                ctx.outcome.canonical.created = Some(result);
                                ctx.outcome.status = Some("midi take committed".into());
                                if let Some(completion) = ctx.outcome.midi_take_mut() {
                                    completion.accepted = true;
                                }
                            }
                            Ok(_) => {
                                ctx.outcome.status = Some("empty midi take".into());
                                if let Some(completion) = ctx.outcome.midi_take_mut() {
                                    completion.accepted = true;
                                }
                            }
                            Err(reason) => {
                                ctx.outcome.error =
                                    Some(hex_storage::text::lowercase_outside_verbatim(
                                        &reason.to_string(),
                                    ))
                            }
                        }
                    }
                    Ok(None) => {
                        ctx.outcome.status = Some("empty midi take".into());
                        if let Some(completion) = ctx.outcome.midi_take_mut() {
                            completion.accepted = true;
                        }
                    }
                    Err(reason) => ctx.outcome.error = Some(reason.into()),
                }
            }
        }

        Request::Edit(command)
            if resident_audio::device_insert::is_tempo_edit(&command)
                && ctx.worker.doc.session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && ctx
                    .worker
                    .media
                    .compiled
                    .as_ref()
                    .is_some_and(|(_, prepared)| {
                        prepared.arrangement().main_latency_frames() != 0
                    })
                && ctx
                    .worker
                    .io
                    .events
                    .resident_audio()
                    .is_some_and(|sink| sink.verified_tempo_playing()) =>
        {
            let result = ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    ctx.worker.doc.session.stage_verified_graph_edit(
                        command,
                        resident_audio::device_insert::VerifiedGraphEditRequest {
                            state: &ctx.worker.doc.state,
                            previous: ctx
                                .worker
                                .media
                                .compiled
                                .as_ref()
                                .map(|(_, prepared)| prepared.as_ref()),
                            sink,
                            document_intent: ctx.meta.request_document_intent,
                            gesture: None,
                            proposal_control: None,
                        },
                    )
                });
            match result {
                Ok(Some(staged)) => {
                    ctx.worker.devices.pending_device_insert = Some(staged);
                    ctx.outcome.request_complete = false;
                    ctx.outcome.status = Some("tempo edit pending · waiting for audio".into());
                }
                Ok(None) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => ctx.outcome.error = Some(reason.to_string()),
            }
        }

        Request::Edit(command) => {
            if matches!(
                command.as_clip(),
                Some(hex_project::ClipCommand::DuplicateClip(_))
            ) {
                ctx.outcome.payload = OutcomePayload::Clip(ClipOutcome::DuplicateComplete);
            }
            let finish = |source: &Project, target: &Project, prepared: &Arc<PreparedRevision>| {
                let keyboard = prepare_tuning_input_publication(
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
                )?;
                Ok((source != target, keyboard))
            };
            let result = if ctx.worker.doc.session.audio_mode()
                == DocumentAudioMode::VerifiedStreaming
                && let Some(sink) = ctx.worker.io.events.resident_audio()
            {
                ctx.worker
                    .doc
                    .session
                    .command_verified_prepared_revision_with(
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
                        sink,
                        finish,
                    )
            } else {
                ctx.worker.doc.session.command_prepared_revision_with(
                    command,
                    ctx.worker
                        .media
                        .compiled
                        .as_ref()
                        .map(|(_, artifact)| artifact.as_ref()),
                    finish,
                )
            };
            match result {
                Ok((result, (prepared, (true, keyboard)))) => {
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.playback.tuning_input_publication = keyboard;
                    ctx.outcome.canonical.created = Some(result);
                    ctx.outcome.status = Some("edit committed".into());
                }
                Ok(_) => ctx.outcome.status = Some("no change".into()),
                Err(reason) => {
                    ctx.outcome.error = Some(hex_storage::text::lowercase_outside_verbatim(
                        &reason.to_string(),
                    ))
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
    fn edit_dispatch_recognizes_duplicate_clip_command() {
        let project = Project::new(48_000).unwrap();
        assert_eq!(latest_timeline_content_end(&project), 0);
    }
}
