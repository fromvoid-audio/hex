//! Request admission and recovery/publication/stopped fences on [`WorkerLoop`].
use super::*;

mod gesture_finalize;

pub(super) enum AdmissionStep {
    Admitted(Box<(Request, RequestExecution)>),
    Skip,
    Shutdown,
}

fn is_rate_replacement(request: &Request, session: &Session) -> bool {
    match request {
        Request::ChangeProjectSampleRate { .. } => true,
        Request::Undo => project_rate::history_needs_replacement(session, false),
        Request::Redo => project_rate::history_needs_replacement(session, true),
        _ => false,
    }
}

fn requires_recovery_flush(request: &Request, session: &Session) -> bool {
    match request {
        Request::SaveNew(_)
        | Request::CollectSamples(_)
        | Request::SaveVersion(_)
        | Request::SaveProjectAs { .. }
        | Request::SaveCurrent
        | Request::SaveCurrentWithFormatUpgrade { .. }
        | Request::SaveDefaultTemplate
        | Request::RestartRecovery(_) => true,
        other => other.is_project_open() || is_rate_replacement(other, session),
    }
}

impl WorkerLoop {
    pub(super) fn admit_and_fence_request(&mut self, queued: QueuedRequest) -> AdmissionStep {
        if matches!(&queued.request, Request::ContinueRecovery) {
            if !self.harvest_ready_recovery() {
                return AdmissionStep::Shutdown;
            }
            return AdmissionStep::Skip;
        }
        if self.core.doc.recovery_tracker.async_ready() && !self.harvest_ready_recovery() {
            return AdmissionStep::Shutdown;
        }
        if requires_recovery_flush(&queued.request, &self.core.doc.session)
            && self.core.doc.recovery_tracker.has_pending()
            && !self.flush_pending_recovery()
        {
            return AdmissionStep::Shutdown;
        }
        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    document_intent,
                    revision,
                    project_generation,
                    ..
                },
            media:
                CoreMediaState {
                    resident_snapshot,
                    resident_preview,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    pending_plugin_effect,
                    ..
                },
            lanes:
                CoreLaneState {
                    native_automation_take,
                    plugin_recording,
                    recording_barrier,
                    ..
                },
        } = core;
        let revision = *revision;
        let project_generation = *project_generation;
        let mut queued = queued;
        let gesture_will_commit =
            device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some();
        let replacing_project = queued.request.is_project_open()
            || (!(matches!(&queued.request, Request::Undo | Request::Redo) && gesture_will_commit)
                && is_rate_replacement(&queued.request, session));
        if replacing_project {
            if !plugin_recording.close_safe() {
                queued.recording_barrier = Some(recording_barrier::Completion::Failed(
                    "finish or recover the vst3 automation take before replacing the project",
                ));
            } else if !native_automation_take.close_safe() {
                queued.recording_barrier = Some(recording_barrier::Completion::Failed(
                    "finish or recover the device automation take before replacing the project",
                ));
            }
        }
        if plugin_recording.editor_active()
            && matches!(
                &queued.request,
                Request::SaveNew(_)
                    | Request::CollectSamples(_)
                    | Request::SaveVersion(_)
                    | Request::SaveProjectAs { .. }
                    | Request::SaveCurrent
                    | Request::SaveCurrentWithFormatUpgrade { .. }
                    | Request::SaveDefaultTemplate
                    | Request::Undo
                    | Request::Redo
                    | Request::TakeBackSplit { .. }
                    | Request::Export(_)
                    | Request::ExportRange { .. }
                    | Request::DeviceGesture(_)
            )
        {
            queued.recording_barrier = Some(recording_barrier::Completion::Failed(
                "finish the plug-in editor automation take first",
            ));
        }
        let queued = recording_barrier.admit(
            queued,
            plugin_recording.barrier_terminal(device_gesture.snapshot()),
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            },
            document_intent.load(Ordering::Acquire),
        );
        let clip_audition_release = resident_preview
            .as_ref()
            .and_then(resident_preview::Preview::clip_target)
            .is_some_and(|target| target.matches_release(&queued.request));
        // A move can arrive before its cancelled audition reaches the
        // callback. A scope or device-graph edit can also arrive before an
        // earlier graph is applied. Keep their FIFO place and bound the wait
        // before native preparation tries to borrow the preceding graph's sources.
        let queued = if events.resident_publication_enabled()
            && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some())
            && (clip_audition_release
                || (matches!(&queued.request, Request::ContinuePluginEffect)
                    && pending_plugin_effect.as_ref().is_some_and(|pending| {
                        pending.matches_context(hex_engine::AudioSourceContext {
                            project_generation,
                            editor_revision: revision,
                        }) && !pending.insertion.control.is_cancelled()
                    }))
                || defers_behind_resident_publication(&queued.request))
        {
            match events.defer_publication(queued) {
                Some(queued) => queued,
                None => return AdmissionStep::Skip,
            }
        } else {
            queued
        };
        let publication_wait_failure = queued.publication_wait_failure;
        // Requests whose handler takes the stopped Arrangement lease first begin
        // it here; a live callback that has not answered parks the request and
        // returns this worker to its loop (see `stopped_arrangement`, #4544).
        let fence_recovery = if events.resident_publication_enabled()
            && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some())
            && !gesture_will_commit
            && pending_sampler_parameter.is_none()
        {
            match &queued.request {
                Request::EditArrangementSection {
                    project_generation: captured_generation,
                    revision: captured_revision,
                    command,
                } if *captured_generation == project_generation
                    && *captured_revision == revision
                    && arrangement_sections::is_command(command)
                    && command.requires_section_publication() =>
                {
                    Some(true)
                }
                Request::Undo | Request::Redo => {
                    let redo = matches!(&queued.request, Request::Redo);
                    if project_rate::history_needs_replacement(session, redo) {
                        None
                    } else if session.editor.next_history_requires_stopped_bounce(redo) {
                        Some(false)
                    } else if session.section_history_requires_publication(redo) {
                        Some(true)
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let queued = if let Some(recover) = fence_recovery {
            let source = hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            };
            match events.defer_stopped_fence(queued, source, recover) {
                Some(queued) => queued,
                None => return AdmissionStep::Skip,
            }
        } else {
            queued
        };
        events.begin_diagnostics(&queued, project_generation, revision);
        events.begin_request(
            document_intent,
            queued.document_intent,
            queued.publication_waited,
        );
        let request_document_intent = queued.document_intent;
        let open_token = queued.open_token;
        let save_correlation = queued.save_correlation;
        if let Some(template) = queued.track_template {
            session.editor.set_default_track_template(template);
        }
        let defaults_directory = queued.native_device_defaults;
        let defaults_root = defaults_directory.as_deref().map(PathBuf::as_path);
        let recording_barrier_completion = queued.recording_barrier;
        let (request, import_decode) = truncated_import::admit(queued.request);
        let replacing_project = request.is_project_open() || is_rate_replacement(&request, session);
        let retiring_editor_replacement_failure = if replacing_project {
            events
                .sampler_edit_audio()
                .and_then(|sink| sink.retiring_editor_close_blocker())
                .map(|blocker| match blocker {
                    RetiringEditorCloseBlocker::Transferring => {
                        "vst3 editor changes are still transferring · retry opening the project"
                    }
                    RetiringEditorCloseBlocker::Unresolved => {
                        "resolve the retiring vst3 editor changes before replacing the project"
                    }
                })
        } else {
            None
        };
        let request_complete = !queued.suppress_request_complete
            && !matches!(
                &request,
                Request::ContinueSamplerEdit
                    | Request::ContinuePluginEffect
                    | Request::ContinueDeviceInsert
                    | Request::ContinuePluginEditor
                    | Request::ContinuePluginEditorRecording { .. }
                    | Request::ContinueRetiringEditorReplay
                    | Request::ContinuePluginParameters
                    | Request::ContinuePluginParameterConversion
                    | Request::ContinuePluginStateRestore
                    | Request::ContinueStoppedPlaybackRestore
                    | Request::ResidentArrangementSeek(_)
            );
        let mut outcome = RequestOutcome::new(request_complete);
        let mut repeated_device_insert = false;
        let loading_track_catalog = matches!(&request, Request::LoadTrackCatalogDevice { .. });
        let replacing_catalog_instrument = matches!(
            &request,
            Request::LoadTrackCatalogDevice {
                placement: TrackCatalogPlacement::ReplaceInstrument(_),
                ..
            }
        );
        if let Some(control) = request.builtin_device_insert_control() {
            if control.claim() {
                outcome.with_device_insert(|insert| insert.proposal = Some(Arc::clone(control)));
            } else {
                repeated_device_insert = true;
            }
        }
        let track_switch_request =
            matches!(&request, Request::Edit(command) if is_track_switch(command));
        let midi_note_update = matches!(
            &request,
            Request::Edit(command)
                if matches!(
                    command.as_midi(),
                    Some(
                        hex_project::MidiCommand::UpdateMidiNote { .. }
                            | hex_project::MidiCommand::UpdateMidiNotes { .. }
                            | hex_project::MidiCommand::UpdateMidiNotesWithSourceExtent { .. }
                            | hex_project::MidiCommand::UpdateMidiNotesWithSourcePrefix { .. }
                    )
                )
        );
        let time_range_copy = matches!(
            &request,
            Request::Edit(command)
                if matches!(
                    command.unwrap_locked().as_clip(),
                    Some(hex_project::ClipCommand::CopyTimeRangeTo { .. })
                )
        );
        let locator_add = matches!(
            &request,
            Request::Edit(command)
                if matches!(
                    command.as_section(),
                    Some(hex_project::SectionCommand::AddArrangementLocator { .. })
                )
        );
        let arrangement_paste = matches!(
            &request,
            Request::PasteTimeRange { .. }
                | Request::PasteInPlace { .. }
                | Request::PasteTimeRangeInto(_)
                | Request::PasteOverClips(_)
                | Request::InsertTimeRange { .. }
        );
        let section_copy = matches!(
            &request,
            Request::EditArrangementSection { command, .. } if is_section_copy(command)
        );
        let arrangement_duplicate = section_copy
            || matches!(
                &request,
                Request::DuplicateClips { .. } | Request::DuplicateAliasClips { .. }
            );
        let seek_intent = match &request {
            Request::ResidentArrangementSeek(intent) => Some(intent.clone()),
            _ => None,
        };
        if publication_wait_failure.is_some()
            && matches!(&request, Request::ContinuePluginEffect)
            && let Some(pending) = pending_plugin_effect.take()
        {
            outcome
                .async_lanes
                .plugin_effect_complete
                .push(pending.finish(events.sampler_edit_audio(), false));
        }
        let plugin_parameter_observation = request.is_read_only_observation();
        if replacing_project
            && retiring_editor_replacement_failure.is_none()
            && recording_barrier::failure(recording_barrier_completion).is_none()
            && let Some(gain) = pending_sampler_parameter.take()
        {
            gain.cancel().store(true, Ordering::Release);
            outcome.async_lanes.sampler_edit_complete = Some(gain.request_id());
            if let Some(audio) = events.sampler_edit_audio() {
                audio.cancel_sampler_edit();
            }
        }
        if let Request::CommitMidiTake { request_id, .. } = &request {
            outcome.payload = OutcomePayload::Clip(ClipOutcome::MidiTake(MidiTakeCompletion {
                request_id: *request_id,
                accepted: false,
            }));
        }
        let bounce_complete = match &request {
            Request::BounceArrangement { control, .. }
            | Request::SaveLibraryItem { control, .. }
            | Request::CollectBouncedSamples { control, .. }
            | Request::PasteBounce { control, .. } => Some(control.clone()),
            _ => None,
        };
        let rate_transition = match &request {
            Request::ChangeProjectSampleRate { choice, .. } => {
                Some(project_rate::Transition::Apply(*choice))
            }
            Request::Undo | Request::Redo if !gesture_will_commit => {
                let redo = matches!(&request, Request::Redo);
                project_rate::history_needs_replacement(session, redo)
                    .then_some(project_rate::Transition::History { redo })
            }
            _ => None,
        };
        let revision_before_request = revision;
        // Resolve source-bound UI edits on the worker before any gesture barrier. Invalid identities
        // and requests during a live draft cannot commit unrelated gesture history.
        // A valid request then uses the exact generic Edit publication path below,
        // including Created selection and keyboard/tuning preparation.
        let _ = defaults_root;
        AdmissionStep::Admitted(Box::new((
            request,
            RequestExecution {
                meta: RequestMeta {
                    request_document_intent,
                    open_token,
                    suppress_request_complete: queued.suppress_request_complete,
                    revision_before_request,
                    save_correlation,
                    defaults_directory,
                    recording_barrier_completion,
                    publication_wait_failure,
                    retiring_editor_replacement_failure,
                    repeated_device_insert,
                    loading_track_catalog,
                    replacing_catalog_instrument,
                    time_range_copy,
                    track_switch_request,
                    midi_note_update,
                    locator_add,
                    arrangement_paste,
                    arrangement_duplicate,
                    seek_intent,
                    rate_transition,
                    private_sampler: false,
                    plugin_parameter_observation,
                    bounce_complete,
                    import_decode,
                    device_automation_take_complete: None,
                    adopted_device_draft: None,
                    failed_plugin_adoption: None,
                    comparison_binding: None,
                    sampler_load_complete: None,
                    pending_unit_originals: Vec::new(),
                },
                outcome,
            },
        )))
    }
}
