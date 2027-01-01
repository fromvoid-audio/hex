//! Recovery checkpoint scheduling, preview/playback selection, export preparation, and event assembly.
use super::super::*;
use super::{CanonicalPublication, PendingDelivery, apply_outcome_payload};

impl WorkerLoop {
    pub(super) fn finalize_delivery(
        &mut self,
        exec: RequestExecution,
        published: CanonicalPublication,
    ) -> PendingDelivery {
        let RequestMeta {
            request_document_intent: _,
            open_token: _,
            suppress_request_complete: _,
            revision_before_request,
            save_correlation,
            defaults_directory: _,
            recording_barrier_completion: _,
            publication_wait_failure: _,
            retiring_editor_replacement_failure: _,
            repeated_device_insert: _,
            loading_track_catalog: _,
            replacing_catalog_instrument: _,
            time_range_copy,
            track_switch_request: _,
            midi_note_update,
            locator_add,
            arrangement_paste: _,
            arrangement_duplicate: _,
            seek_intent,
            rate_transition: _,
            private_sampler: _,
            plugin_parameter_observation,
            bounce_complete,
            import_decode,
            mut device_automation_take_complete,
            adopted_device_draft,
            failed_plugin_adoption,
            comparison_binding: _,
            sampler_load_complete,
            pending_unit_originals: _,
        } = exec.meta;
        let RequestOutcome {
            mut status,
            mut error,
            request_complete,
            canonical:
                CanonicalOutcome {
                    replacement_revision: _,
                    replacement_sources: _,
                    installed_verified_source: _,
                    comparison_changed: _,
                    preference_changed,
                    project_replaced,
                    created,
                    cut_clipboard: _,
                    cut_device_clipboard: _,
                    failed_plugin_publication_confirmed,
                    committed_redo,
                    resident_edit_source_unavailable,
                },
            playback:
                PlaybackPreviewOutcome {
                    gesture_ack,
                    gesture_request,
                    tuning_gesture_ack,
                    tuning_gesture_request,
                    gesture_protocol_ack,
                    mut preview_prepared,
                    mut preview_project,
                    restore_prepared,
                    live_input_playback: computer_keyboard_playback,
                    tuning_input_publication: _,
                },
            async_lanes:
                AsyncLaneCompletions {
                    mut plugin_effect_complete,
                    sampler_edit_complete,
                    mut stopped_playback_restore_complete,
                    mut stopped_playback_restore_cancelled,
                },
            mut payload,
        } = exec.outcome;
        let CanonicalPublication {
            canonical_changed,
            canonical_prepared,
            committed_arrangement_duplicate,
            committed_arrangement_paste,
            committed_track_switch,
        } = published;

        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    document_intent,
                    revision,
                    unsaved,
                    project_generation,
                    state,
                    document,
                    media_base,
                    recovery,
                    journal,
                    recovery_tracker,
                    ..
                },
            media:
                CoreMediaState {
                    resident_seek,
                    compiled,
                    current_sources,
                    resident_snapshot,
                    resident_preview,
                    audition_activation,
                    live_expression,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    pending_plugin_effect,
                    pending_stopped_restore,
                    ..
                },
            lanes:
                CoreLaneState {
                    export_lane,
                    native_automation_take,
                    plugin_recording,
                    recording_barrier,
                    ..
                },
        } = core;
        let revision = *revision;
        let unsaved = *unsaved;
        let project_generation = *project_generation;
        if let Some(untitled_path) = recovery.as_deref() {
            let ctx = recovery::RecoveryContext {
                session,
                base: media_base.as_deref(),
                document: document.as_ref(),
                untitled: untitled_path,
                journal,
                generation: project_generation,
            };
            let metric = if committed_arrangement_duplicate.is_some()
                || (time_range_copy && canonical_changed && error.is_none())
            {
                Some("duplicate_recovery_us")
            } else if committed_arrangement_paste {
                Some("paste_recovery_us")
            } else if committed_track_switch {
                Some("track_switch_recovery_us")
            } else if locator_add && canonical_changed && error.is_none() {
                Some("locator_recovery_us")
            } else if midi_note_update && canonical_changed && error.is_none() {
                // Worker-side recovery scheduling only; excludes background fsync,
                // audio publication and client receipt. Refused/unchanged edits have no sample.
                Some("midi_note_recovery_us")
            } else {
                None
            };
            if !unsaved {
                match recovery_tracker.clear_for_saved(ctx, || events.poll()) {
                    Ok(Some(_)) => {
                        status = Some(
                            "previous recovery journal preserved beside its original slot".into(),
                        );
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        let message = format!("automatic recovery: {reason}");
                        error = Some(match error {
                            Some(existing) => format!("{existing}; {message}"),
                            None => message,
                        });
                    }
                }
            } else if revision != revision_before_request || preference_changed {
                let scheduled = match metric {
                    Some(field) => {
                        events.measure_recovery(field, || recovery_tracker.schedule_async(ctx))
                    }
                    None => recovery_tracker.schedule_async(ctx),
                };
                match scheduled {
                    Ok(completed) => {
                        for done in completed {
                            match done.result {
                                Ok(Some(_)) => {
                                    status = Some(
                                        "previous recovery journal preserved beside its original slot"
                                            .into(),
                                    );
                                }
                                Ok(None) => {}
                                Err(reason) => {
                                    let message = format!("automatic recovery: {reason}");
                                    error = Some(match error {
                                        Some(existing) => format!("{existing}; {message}"),
                                        None => message,
                                    });
                                }
                            }
                        }
                    }
                    Err(reason) => {
                        let message = format!("automatic recovery: {reason}");
                        error = Some(match error {
                            Some(existing) => format!("{existing}; {message}"),
                            None => message,
                        });
                    }
                }
            }
        }
        if let Some(preview) = resident_preview.as_ref() {
            preview_project = Some(Arc::clone(&preview.project));
            preview_prepared = Some(Arc::clone(&preview.snapshot.prepared));
        }
        let device_preview = match (
            device_gesture.snapshot(),
            preview_project.clone(),
            preview_prepared.as_ref(),
        ) {
            (Some(snapshot), Some(project), Some(prepared)) => Some(DevicePreview {
                identity: resident_preview.as_ref().map_or(
                    DevicePreviewIdentity {
                        project_generation,
                        key: snapshot.key,
                        sequence: snapshot.sequence,
                        canonical_revision: revision,
                    },
                    |preview| {
                        preview.device_identity().unwrap_or(DevicePreviewIdentity {
                            project_generation,
                            key: snapshot.key,
                            sequence: snapshot.sequence,
                            canonical_revision: revision,
                        })
                    },
                ),
                state: events.measure_edit_view(|| {
                    preview_view_state(state, project.clone(), Arc::clone(prepared))
                }),
            }),
            _ => None,
        };
        let tuning_preview = match (
            tuning_gesture.snapshot(),
            preview_project.as_ref(),
            preview_prepared.as_ref(),
        ) {
            (Some(snapshot), Some(project), Some(prepared)) => Some(TuningPreview {
                identity: resident_preview
                    .as_ref()
                    .and_then(resident_preview::Preview::tuning_identity)
                    .unwrap_or(TuningPreviewIdentity {
                        project_generation,
                        key: snapshot.key,
                        sequence: snapshot.sequence,
                        canonical_revision: revision,
                    }),
                state: preview_view_state(state, project.clone(), Arc::clone(prepared)),
            }),
            _ => None,
        };
        let playback_uses_preview = preview_prepared.is_some();
        // A canonical rebase must replace its canonical audition candidate.
        // Ordinary gesture publications already carry the prepared live-keyboard
        // input and tuning hint, so keep that specialized preview intact.
        let prefer_rebased_preview = canonical_changed && playback_uses_preview;
        let seek_submitted = matches!(
            payload,
            OutcomePayload::LiveInput(LiveInputOutcome::SeekSubmitted)
        );
        if let Some(intent) = seek_intent.as_ref().filter(|_| !seek_submitted)
            && let Some(seek) = resident_seek.as_mut()
        {
            seek.reject(
                intent,
                error
                    .clone()
                    .unwrap_or_else(|| "native seek unavailable".into()),
            );
        }
        let mut playback = if events.resident_publication_enabled()
            || hex_engine::native_device_resources::requires_private_sampler_sources(
                session.project(),
            )
            || session.audio_mode() == DocumentAudioMode::VerifiedStreaming
        {
            None
        } else if computer_keyboard_playback.is_some() && !prefer_rebased_preview {
            computer_keyboard_playback
        } else if let Some(prepared) = preview_prepared {
            Some(native_playback(prepared))
        } else if let Some(prepared) = canonical_prepared {
            Some(native_playback(prepared))
        } else {
            restore_prepared.map(native_playback)
        };
        if let (Some(candidate), Some(input)) = (
            playback.as_mut(),
            audition_activation
                .as_ref()
                .filter(|input| !input.is_cancelled()),
        ) {
            let project = if playback_uses_preview {
                tuning_preview
                    .as_ref()
                    .map(|preview| preview.state.project.as_ref())
                    .unwrap_or_else(|| session.project())
            } else {
                session.project()
            };
            if let Err(reason) = candidate.prepare_tuning_audition(project, Arc::clone(input)) {
                error = Some(reason.to_string());
                playback = None; // keep the previously installed runtime audible
            }
        }
        if let Some(input) = live_expression.as_ref() {
            if input.project_generation != project_generation {
                input.cancel();
            }
            if let Some(playback) = playback.as_mut() {
                let source_project = if playback_uses_preview {
                    device_preview
                        .as_ref()
                        .map(|preview| preview.state.project.as_ref())
                        .or_else(|| {
                            tuning_preview
                                .as_ref()
                                .map(|preview| preview.state.project.as_ref())
                        })
                        .unwrap_or_else(|| session.project())
                } else {
                    session.project()
                };
                if playback
                    .prepare_live_expression(source_project, Arc::clone(input))
                    .is_err()
                {
                    input.cancel();
                }
            }
        }
        let (mut export_job, mut export_completion) = match std::mem::take(&mut payload) {
            OutcomePayload::Document(DocumentOutcome::ExportJob(job)) => (Some(*job), None),
            OutcomePayload::Document(DocumentOutcome::ExportCompletion(event)) => {
                (None, Some(event))
            }
            other => {
                payload = other;
                (None, None)
            }
        };
        if let Some(job) = export_job.as_mut() {
            let streamed = job.streamed.is_some();
            let verified_only = session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && !session.uses_ordinary_worker_publication()
                && resident_snapshot.is_none();
            let needs_private = audio_sink::requires_plugin_profile(session.project());
            let result = if needs_private {
                let preflight = export_lane.preflight_private_job(job);
                let control = job
                    .controlled
                    .as_ref()
                    .map(|c| c.control.clone())
                    .unwrap_or_default();
                let cancellation = RequestCancellation::new(
                    Arc::clone(&session.shutdown),
                    Arc::clone(document_intent),
                    document_intent.load(Ordering::Acquire),
                )
                .with_bounce(&control);
                let context = hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                };
                preflight.and_then(|()| match events.resident_audio() {
                    Some(sink) => {
                        let prepared = {
                            let admission = export_lane.admission_with_resident_owners(
                                compiled.as_ref().map(|(_, prepared)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: current_sources.as_ref(),
                                        prepared: Some(prepared),
                                    }
                                }),
                                resident_seek.as_ref(),
                                resident_preview.as_ref(),
                            );
                            resident_audio::prepare_private_export(
                                session,
                                context,
                                sink,
                                admission,
                                resident_snapshot.as_ref(),
                                &cancellation,
                                &control,
                            )
                        };
                        prepared.and_then(|(snapshot, owner)| {
                            job.prepared = Arc::clone(&snapshot.prepared);
                            job.foreign = Some(owner);
                            export_lane.prepare_private_job(
                                job,
                                session,
                                &snapshot,
                                export_lane::PrivateJobOwners {
                                    live: resident_snapshot.as_ref(),
                                    sink,
                                    seeks: resident_seek.as_ref(),
                                    preview: resident_preview.as_ref(),
                                },
                            )
                        })
                    }
                    None => Err("private vst3 export is unavailable for this output".into()),
                })
            } else {
                export_lane.prepare_job(
                    job,
                    session,
                    current_sources.as_ref().filter(|_| !streamed),
                    resident_snapshot.as_ref().filter(|_| !verified_only).zip(
                        events
                            .resident_audio()
                            .map(|sink| &*sink as &dyn WorkerAudioSink),
                    ),
                    resident_seek.as_ref(),
                    resident_preview.as_ref(),
                )
            };
            if let Err(reason) = result {
                let failed = export_job.take();
                if let Some(job) = failed {
                    export_completion = Some(ExportEvent {
                        revision: job.revision,
                        path: job.path.clone(),
                        result: Err(reason.into()),
                    });
                }
            }
        }
        // A lease resolved for this request but not consumed is released here.
        events.finish_stopped_fence();
        if pending_plugin_effect.as_ref().is_some_and(|pending| {
            !pending.matches_context(hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            }) || pending.insertion.control.is_cancelled()
                || pending_sampler_parameter.is_some()
                || device_gesture.snapshot().is_some_and(|gesture| {
                    pending
                        .independent_eq_gesture(session.project(), gesture.target)
                        .is_none()
                })
                || tuning_gesture.snapshot().is_some()
        }) && let Some(pending) = pending_plugin_effect.take()
        {
            plugin_effect_complete.push(pending.finish(events.sampler_edit_audio(), false));
        }
        if pending_stopped_restore.is_some_and(|captured| {
            captured
                != hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                }
                || device_gesture.snapshot().is_some()
                || tuning_gesture.snapshot().is_some()
        }) {
            *pending_stopped_restore = None;
            if let Some(sink) = events.resident_audio() {
                sink.cancel_stopped_playback_restore();
            }
            stopped_playback_restore_complete = true;
            stopped_playback_restore_cancelled = true;
        }
        let mut extra_automation_completions = Vec::new();
        if !plugin_recording.pending() {
            let current = hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            };
            if canonical_changed
                && error.is_none()
                && let Some(snapshot) = resident_snapshot.as_ref()
                && let Some((before, after)) = snapshot.loop_predecessor.zip(snapshot.submission)
                && Some(after) == snapshot.first_submission
                && after.context == current
            {
                native_automation_take.follow_loop_switch(before, after);
            }
            // Recorded SDK input retains its original writer until the actual
            // source observation has drained its last point and interruption.
            let retained_deferred = native_automation_take.interrupt_if_source_changed(current);
            for completion in retained_deferred {
                if device_automation_take_complete.is_none() {
                    device_automation_take_complete = Some(completion);
                } else {
                    extra_automation_completions.push(completion);
                }
            }
        }
        if let Some(completion) = device_automation_take_complete.as_mut() {
            if let Some((path, _)) = adopted_device_draft {
                let recovery_finish = failed_plugin_adoption.as_ref().map(|adoption| {
                    let publication = plugin_recording::classify_recovery_publication(
                        error.is_some(),
                        revision_before_request,
                        revision,
                        failed_plugin_publication_confirmed,
                    );
                    let result = plugin_recording::finish_failed_adoption(
                        plugin_recording,
                        native_automation_take,
                        adoption,
                        publication,
                    );
                    (publication, result)
                });
                if failed_plugin_adoption.is_some()
                    && failed_plugin_publication_confirmed
                    && revision != revision_before_request
                    && error.is_some()
                {
                    let reason = error
                        .as_deref()
                        .unwrap_or("recovery acknowledgement failed");
                    error = Some(format!(
                        "device automation take committed · recovery custody retained · {reason}"
                    ));
                    completion.progress =
                        DeviceAutomationTakeProgress::CommittedWithRetainedCustody(path);
                } else if error.is_none() && revision != revision_before_request {
                    if recovery_finish.as_ref().is_some_and(|(publication, _)| {
                        *publication != plugin_recording::RecoveryPublication::Committed
                    }) {
                        error = Some("device automation take committed · recovery custody retained · publication identity changed".into());
                        completion.progress =
                            DeviceAutomationTakeProgress::CommittedWithRetainedCustody(path);
                    } else if let Some((_, Err(reason))) = recovery_finish {
                        error = Some(format!(
                            "device automation take committed · recovery custody retained · {reason}"
                        ));
                        completion.progress =
                            DeviceAutomationTakeProgress::CommittedWithRetainedCustody(path);
                    } else {
                        completion.progress = DeviceAutomationTakeProgress::Committed;
                        status = Some("device automation take committed".into());
                    }
                } else {
                    let reason = error
                        .as_deref()
                        .unwrap_or("device automation take did not change the lane");
                    error = Some(native_automation_recording::retained_error(&path, reason));
                    completion.progress = DeviceAutomationTakeProgress::Retained(path);
                }
            } else if error.is_some() {
                completion.progress = DeviceAutomationTakeProgress::Refused;
            }
        }
        let import_truncation = import_decode.refused().cloned();
        if let (Some(message), Some(path)) = (&mut error, import_decode.recovered_path()) {
            *message = format!(
                "{message} · recovered source retained at {}",
                hex_storage::text::verbatim(path.display())
            );
        }
        if error.is_none()
            && let Some(note) = import_decode.recovery_note()
        {
            status = Some(match status {
                Some(status) => format!("{status} · {note}"),
                None => note,
            });
        }
        if let Some(ack) = gesture_ack.as_ref() {
            recording_barrier.complete(
                ack,
                hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                },
            );
        }
        let document_format_upgrade_required = document
            .as_ref()
            .is_some_and(|handle| handle.requires_save_confirmation());
        let recovery_failure = recovery_tracker.failure();
        let active_device_gesture = device_gesture.snapshot();
        let active_tuning_gesture = tuning_gesture.snapshot();
        // The inverse stack now owns the exact operation, including for
        // graph changes that completed on a later audio acknowledgement.
        let history_feedback = committed_redo.filter(|_| error.is_none()).and_then(|redo| {
            let action = session.editor.next_history_description(!redo)?;
            let direction = if redo { "redo" } else { "undo" };
            Some(format!("{direction} · {action}"))
        });
        let (undo, redo) = session.history_descriptions();
        let history_summary = Some(Arc::new(HistorySummary { undo, redo }));
        let mut event = Event {
            history_feedback,
            history_summary,
            state: Arc::clone(state),
            playback,
            status,
            error,
            resident_edit_source_unavailable,
            recovery_failure: recovery_failure.clone(),
            request_complete,
            sampler_load_complete,
            sampler_edit_complete,
            plugin_effect_complete,
            device_insert_proposal_complete: None,
            device_insert_confirmation: None,
            device_insert_complete: None,
            plugin_parameter_observation,
            plugin_parameters: None,
            plugin_parameter_conversion: None,
            computer_keyboard_complete: None,
            midi_take_complete: None,
            device_automation_take_complete,
            tuning_audition_complete: None,
            live_expression_complete: None,
            live_expression_note_only: None,
            bounce_complete,
            audio_batch_complete: None,
            audio_batch_failure: None,
            import_truncation,
            save_complete: false,
            save_correlation: None,
            save_confirmation_required: false,
            document_format_upgrade_required,
            open_complete: false,
            project_replaced,
            stopped_playback_restore_complete,
            stopped_playback_restore_cancelled,
            created,
            duplicate_complete: false,
            restore_complete: None,
            device_preview,
            gesture_ack,
            gesture_protocol_ack,
            gesture_request,
            active_device_gesture,
            tuning_preview,
            tuning_gesture_ack,
            tuning_gesture_request,
            active_tuning_gesture,
            tuning_library: None,
            default_template_exists: None,
        };
        apply_outcome_payload(&mut event, payload, save_correlation);
        let outcome = events.capture_outcome(event);
        // An event that carries only the current state and one completion.
        let bare_event = |request_complete, device_automation_take_complete| Event {
            state: Arc::clone(state),
            playback: None,
            status: None,
            error: None,
            history_feedback: None,
            history_summary: None,
            resident_edit_source_unavailable: None,
            recovery_failure: recovery_failure.clone(),
            request_complete,
            sampler_load_complete: None,
            sampler_edit_complete: None,
            plugin_effect_complete: Vec::new(),
            device_insert_proposal_complete: None,
            device_insert_confirmation: None,
            device_insert_complete: None,
            plugin_parameter_observation: false,
            plugin_parameters: None,
            plugin_parameter_conversion: None,
            computer_keyboard_complete: None,
            midi_take_complete: None,
            device_automation_take_complete,
            tuning_audition_complete: None,
            live_expression_complete: None,
            live_expression_note_only: None,
            bounce_complete: None,
            audio_batch_complete: None,
            audio_batch_failure: None,
            import_truncation: None,
            save_complete: false,
            save_correlation: None,
            save_confirmation_required: false,
            document_format_upgrade_required,
            open_complete: false,
            project_replaced: false,
            stopped_playback_restore_complete: false,
            stopped_playback_restore_cancelled: false,
            created: None,
            duplicate_complete: false,
            restore_complete: None,
            device_preview: None,
            gesture_ack: None,
            gesture_protocol_ack: false,
            gesture_request: false,
            active_device_gesture,
            tuning_preview: None,
            tuning_gesture_ack: None,
            tuning_gesture_request: false,
            active_tuning_gesture,
            tuning_library: None,
            default_template_exists: None,
        };
        let take_events = extra_automation_completions
            .into_iter()
            .map(|completion| bare_event(false, Some(completion)));
        // Requests that overtook a save complete after it, in submission order.
        let overtaking_events =
            std::iter::repeat_with(|| bare_event(true, None)).take(events.take_owed_completions());
        let extra_outcomes = take_events
            .chain(overtaking_events)
            .map(|event| events.capture_outcome(event))
            .collect();
        PendingDelivery {
            outcome,
            extra_outcomes,
            export_job,
            export_completion,
        }
    }
}
