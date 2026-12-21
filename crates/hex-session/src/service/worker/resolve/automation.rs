//! Resolution of device automation, automation take, and plugin editor recording edits.
use super::*;

impl WorkerLoop {
    pub(super) fn resolve_automation_edit(
        &mut self,
        request: &Request,
        exec: &mut RequestExecution,
    ) -> Option<Result<Command, String>> {
        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    recovery,
                    revision,
                    media_base,
                    project_generation,
                    ..
                },
            media: CoreMediaState {
                resident_snapshot, ..
            },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    ..
                },
            lanes:
                CoreLaneState {
                    native_automation_take,
                    plugin_recording,
                    ..
                },
        } = core;
        let revision = *revision;
        let project_generation = *project_generation;
        let automation_source_error = match request {
            Request::DeviceAutomation {
                project_generation: generation,
                revision: source_revision,
                ..
            }
            | Request::DeviceAutomationControl {
                project_generation: generation,
                revision: source_revision,
                ..
            } => {
                if *generation != project_generation || *source_revision != revision {
                    Some(
                        "automation edit refused · project changed · retry from the current parameter",
                    )
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active parameter gesture before editing automation")
                } else {
                    None
                }
            }
            _ => None,
        };

        let mut device_automation_take_complete = None;
        let mut adopted_device_draft = None;
        let mut failed_plugin_adoption = None;
        let resolved_edit = match request {
            Request::StartPluginEditorRecording { request_id, input } => {
                let result = (|| {
                    let current = hex_engine::AudioSourceContext {
                        project_generation,
                        editor_revision: revision,
                    };
                    if input.context != current
                        || pending_sampler_parameter.is_some()
                        || device_gesture.snapshot().is_some()
                        || tuning_gesture.snapshot().is_some()
                        || (!session.uses_ordinary_worker_publication()
                            && resident_snapshot.is_none())
                        || !events.resident_publication_enabled()
                    {
                        return Err(
                            "vst3 editor recording requires the current resident source".into()
                        );
                    }
                    let device = session
                        .project()
                        .device(input.target.device())
                        .filter(|device| !device.bypassed())
                        .ok_or("vst3 editor recording device changed")?;
                    if vst3_automation_class(device.state()) != Some(input.target.class()) {
                        return Err("vst3 editor recording class changed".into());
                    }
                    let target = match input.target {
                        PluginEditorRecordingTarget::Single {
                            device: id,
                            class,
                            parameter,
                            ..
                        } => {
                            let reading = device
                                .automation_target(hex_project::DeviceAutomationTarget::Vst3 {
                                    parameter,
                                })
                                .is_some_and(hex_project::DeviceAutomation::is_reading);
                            PluginEditorRecordingTarget::Single {
                                device: id,
                                class,
                                parameter,
                                reading,
                            }
                        }
                        PluginEditorRecordingTarget::Group(group) => {
                            if group.ids().iter().any(|&parameter| {
                                device
                                    .automation_target(hex_project::DeviceAutomationTarget::Vst3 {
                                        parameter,
                                    })
                                    .is_none_or(|lane| lane.vst3_class != Some(group.class()))
                            }) {
                                return Err(
                                    "assign each vst3 group parameter to an automation lane first"
                                        .into(),
                                );
                            }
                            input.target
                        }
                    };
                    let sink = events
                        .resident_audio()
                        .ok_or("vst3 output is unavailable")?;
                    plugin_recording::Preparation {
                        state: plugin_recording,
                        lane: native_automation_take,
                        document_base: media_base.as_deref(),
                        recovery: recovery.as_deref(),
                        may_defer: false,
                        deferred: false,
                    }
                    .begin_editor(
                        session,
                        PluginEditorRecordingInput { target, ..*input },
                        *request_id,
                        sink,
                    )
                })();
                let mut completion = DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: DeviceAutomationTakeProgress::Refused,
                };
                let resolved = match result {
                    Ok(progress) => {
                        completion.progress = progress;
                        None
                    }
                    Err(reason) => Some(Err(reason)),
                };
                device_automation_take_complete = Some(completion);
                resolved
            }
            Request::StopPluginEditorRecording { request_id, key } => {
                let stopped = events.resident_audio().is_some_and(|sink| {
                    plugin_recording::Preparation {
                        state: plugin_recording,
                        lane: native_automation_take,
                        document_base: media_base.as_deref(),
                        recovery: recovery.as_deref(),
                        may_defer: false,
                        deferred: false,
                    }
                    .stop_editor(*key, *request_id, sink)
                });
                device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: if stopped {
                        DeviceAutomationTakeProgress::Pending
                    } else {
                        DeviceAutomationTakeProgress::Refused
                    },
                });
                (!stopped).then(|| Err("vst3 editor take is no longer active".into()))
            }
            Request::ContinuePluginEditorRecording { request_id } => {
                use native_automation_recording::Step;
                let current = hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                };
                plugin_recording
                    .finish_editor(*request_id, native_automation_take)
                    .and_then(|outcome| {
                        let mut completion = DeviceAutomationTakeCompletion {
                            request_id: *request_id,
                            progress: DeviceAutomationTakeProgress::Refused,
                        };
                        let resolved = match outcome.result {
                            Ok(Step::Commit(command, path))
                                if outcome.scope.context() == current =>
                            {
                                adopted_device_draft = Some((path, outcome.scope.target.into()));
                                Some(Ok(*command))
                            }
                            Ok(Step::Commit(_, path)) => {
                                completion.progress = DeviceAutomationTakeProgress::Retained(path);
                                None
                            }
                            Ok(Step::Progress(progress)) => {
                                completion.progress = progress;
                                None
                            }
                            Err(reason) => Some(Err(reason)),
                        };
                        device_automation_take_complete = Some(completion);
                        resolved
                    })
            }
            Request::QueryDeviceAutomationCloseSafety { request_id }
            | Request::PreparePluginEditorClose { request_id, .. } => {
                let context = hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                };
                let attempt = match request {
                    Request::PreparePluginEditorClose {
                        context: expected,
                        attempt,
                        ..
                    } => Some((*expected, attempt)),
                    _ => None,
                };
                let progress = if attempt.is_some_and(|(expected, attempt)| {
                    expected != context || !attempt.upgrade().is_some_and(|owner| owner.is_valid())
                }) {
                    DeviceAutomationTakeProgress::ClosePluginEditor(
                        PluginEditorCloseAdmission::Refused,
                    )
                } else if !native_automation_take.close_safe() || !plugin_recording.close_safe() {
                    DeviceAutomationTakeProgress::CloseBlocked
                } else if let Some(blocker) = events
                    .resident_audio()
                    .and_then(|sink| sink.retiring_editor_close_blocker())
                {
                    DeviceAutomationTakeProgress::CloseRetiringEditor(blocker)
                } else if let Some((_, attempt)) = attempt {
                    let admission = events.sampler_edit_audio().map_or(
                        PluginEditorCloseAdmission::Held {
                            admitted_edits: false,
                        },
                        |sink| sink.prepare_plugin_editor_close(context, attempt),
                    );
                    DeviceAutomationTakeProgress::ClosePluginEditor(admission)
                } else {
                    DeviceAutomationTakeProgress::CloseSafe
                };
                device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress,
                });
                None
            }
            Request::QueryFailedPluginAutomation { request_id } => {
                let gesture_active = pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some();
                let result = plugin_recording::failed_custody(
                    plugin_recording,
                    native_automation_take,
                    gesture_active,
                );
                let mut completion = DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: DeviceAutomationTakeProgress::Refused,
                };
                let resolved = match result {
                    Ok(progress) => {
                        completion.progress = progress;
                        None
                    }
                    Err(reason) => Some(Err(reason)),
                };
                device_automation_take_complete = Some(completion);
                resolved
            }
            Request::InspectSealedAutomationRecovery { request_id, path } => {
                let mut completion = DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: DeviceAutomationTakeProgress::Refused,
                };
                let resolved = match native_automation_recording::inspect_sealed_file(path) {
                    Ok(file) => {
                        completion.progress =
                            DeviceAutomationTakeProgress::SealedFile(Box::new(file));
                        None
                    }
                    Err(reason) => Some(Err(reason)),
                };
                device_automation_take_complete = Some(completion);
                resolved
            }
            Request::RecoverDeviceAutomationTake {
                request_id,
                context,
                target,
                expected,
                path,
                identity,
            } => {
                let current = hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                };
                let result = if *context != current
                    || pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                    || !plugin_recording::generic_sealed_recovery_idle(
                        plugin_recording,
                        native_automation_take,
                    )
                    || (!session.uses_ordinary_worker_publication() && resident_snapshot.is_none())
                    || !events.resident_publication_enabled()
                {
                    Err("sealed recovery requires the idle current resident source".into())
                } else {
                    native_automation_recording::recover_sealed(
                        session,
                        media_base.as_deref(),
                        *target,
                        *expected,
                        path,
                        *identity,
                    )
                };
                device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: DeviceAutomationTakeProgress::Refused,
                });
                Some(match result {
                    Ok((command, publication)) => {
                        adopted_device_draft = Some((path.clone(), publication));
                        Ok(*command)
                    }
                    Err(reason) => Err(reason),
                })
            }
            Request::DeviceAutomationTake {
                request_id,
                scope,
                action,
            } => {
                use native_automation_recording::Step;
                let current = hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                };
                let document_base = media_base.as_deref();
                let gesture_active = pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some();
                let result = if matches!(
                    action,
                    DeviceAutomationTakeAction::BeginPluginLatch(_)
                        | DeviceAutomationTakeAction::ChangePluginLatch(_)
                        | DeviceAutomationTakeAction::ReleasePluginLatch
                ) {
                    if scope.context() != current
                        || gesture_active
                        || !plugin_recording.close_safe()
                    {
                        Err("vst3 latch requires the current resident source".into())
                    } else if let Some(sink) = events.resident_audio() {
                        native_automation_take.plugin_latch(
                            session,
                            document_base,
                            *scope,
                            action,
                            sink,
                            recovery.as_deref(),
                        )
                    } else {
                        Err("vst3 latch output unavailable".into())
                    }
                } else if matches!(
                    action,
                    DeviceAutomationTakeAction::Begin | DeviceAutomationTakeAction::BeginLatch
                ) {
                    (|| {
                        if scope.context() != current
                            || gesture_active
                            || (!session.uses_ordinary_worker_publication()
                                && resident_snapshot.is_none())
                            || !events.resident_publication_enabled()
                        {
                            return Err(
                                "device automation take requires the current resident source"
                                    .into(),
                            );
                        }
                        let unarmed_native_submission = match scope.target {
                            DeviceCaptureTarget::Native(native) => resident_snapshot
                                .as_ref()
                                .filter(|snap| {
                                    snap.prepared.supports_native_parameter_input(native)
                                })
                                .and_then(|snap| snap.submission)
                                .filter(|sub| sub.context == current),
                            _ => None,
                        };
                        let source = events
                            .resident_audio()
                            .ok_or("native automation output unavailable")?
                            .device_automation_source(
                                current,
                                scope.target,
                                unarmed_native_submission,
                            )?
                            .ok_or("automation target is not available on the playing output")?;
                        let directory = match recovery.as_deref().and_then(Path::parent) {
                            Some(directory) => directory.join("automation-drafts"),
                            None => automation_draft::default_directory()?,
                        };
                        let begin = if matches!(action, DeviceAutomationTakeAction::BeginLatch) {
                            native_automation_recording::Lane::begin_latch
                        } else {
                            native_automation_recording::Lane::begin
                        };
                        begin(
                            native_automation_take,
                            session,
                            document_base,
                            *scope,
                            source,
                            &directory,
                        )
                    })()
                } else if let DeviceAutomationTakeAction::CopyFailedPlugin {
                    destination,
                    max_events,
                } = action
                {
                    plugin_recording::start_failed_copy(
                        plugin_recording,
                        native_automation_take,
                        *scope,
                        destination,
                        *max_events,
                        gesture_active,
                    )
                } else if matches!(action, DeviceAutomationTakeAction::InspectFailedPluginCopy) {
                    plugin_recording::inspect_failed_copy(
                        plugin_recording,
                        native_automation_take,
                        *scope,
                        gesture_active,
                    )
                } else if let DeviceAutomationTakeAction::KeepFailedPluginCopy {
                    path,
                    receipt,
                    max_events,
                } = action
                {
                    plugin_recording::keep_failed_copy(
                        plugin_recording,
                        native_automation_take,
                        *scope,
                        path,
                        *receipt,
                        *max_events,
                        gesture_active,
                    )
                } else if let DeviceAutomationTakeAction::AdoptFailedPluginCopy { max_events } =
                    action
                {
                    (|| {
                        if scope.context() != current
                            || gesture_active
                            || (!session.uses_ordinary_worker_publication()
                                && resident_snapshot.is_none())
                            || !events.resident_publication_enabled()
                        {
                            return Err(
                                "vst3 recovery requires the current idle resident source".into()
                            );
                        }
                        let source = events
                            .resident_audio()
                            .ok_or("vst3 recovery output unavailable")?
                            .device_automation_source(current, scope.target, None)?;
                        let (command, adoption) = plugin_recording::prepare_failed_adoption(
                            plugin_recording,
                            native_automation_take,
                            session,
                            document_base,
                            *scope,
                            source,
                            *max_events,
                        )?;
                        let path = adoption.path.clone();
                        failed_plugin_adoption = Some(adoption);
                        Ok(Step::Commit(command, path))
                    })()
                } else if gesture_active
                    && matches!(
                        action,
                        DeviceAutomationTakeAction::PrepareNativeRecovery
                            | DeviceAutomationTakeAction::CopyNativeRecovery { .. }
                            | DeviceAutomationTakeAction::KeepNativeRecoveryCopy { .. }
                    )
                {
                    Err("native recovery requires a quiescent gesture".into())
                } else if gesture_active
                    && matches!(
                        action,
                        DeviceAutomationTakeAction::Poll
                            | DeviceAutomationTakeAction::PollDeferred
                            | DeviceAutomationTakeAction::CommitDeferred
                    )
                {
                    // A take must never finalize somebody else's active edit.
                    Ok(Step::Progress(DeviceAutomationTakeProgress::Pending))
                } else {
                    native_automation_take.receive(session, document_base, current, *scope, action)
                };
                let mut completion = DeviceAutomationTakeCompletion {
                    request_id: *request_id,
                    progress: DeviceAutomationTakeProgress::Refused,
                };
                let resolved = match result {
                    Ok(Step::Progress(progress)) => {
                        completion.progress = progress;
                        None
                    }
                    Ok(Step::Commit(command, path)) => {
                        adopted_device_draft = Some((path, scope.target.into()));
                        Some(Ok(*command))
                    }
                    Err(reason) => Some(Err(reason)),
                };
                device_automation_take_complete = Some(completion);
                resolved
            }
            Request::DeviceAutomation {
                project_generation: _,
                revision: _,
                device,
                target,
                vst3_class,
                points,
            } => Some(if let Some(reason) = automation_source_error {
                Err(reason.into())
            } else if !device_automation_control::accepts_lane_target(
                session,
                *device,
                *target,
                *vst3_class,
            ) {
                Err("automation edit refused · target no longer available".into())
            } else {
                Ok(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                        device: *device,
                        target: *target,
                        points: points.clone(),
                    },
                ))
            }),
            Request::DeviceAutomationControl { edit, .. } => Some(match automation_source_error {
                Some(reason) => Err(reason.into()),
                None => device_automation_control::command(session, edit),
            }),
            _ => None,
        };
        exec.meta.device_automation_take_complete = device_automation_take_complete;
        exec.meta.adopted_device_draft = adopted_device_draft;
        exec.meta.failed_plugin_adoption = failed_plugin_adoption;
        resolved_edit
    }
}
