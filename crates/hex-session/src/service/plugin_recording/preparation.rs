//! Active gesture preparation, observation draining, failure retention, and commit/finish lifecycle.
use super::*;

/// Borrowed audio sink, current snapshot, and admission context for post-gesture recording.
pub(in super::super) struct RecordingAfterTarget<'a, 'b> {
    pub(in super::super) sink: &'a mut dyn WorkerAudioSink,
    pub(in super::super) current: &'a mut Option<resident_audio::Snapshot>,
    pub(in super::super) admission: sampler_export::Admission<'b>,
}

impl Preparation<'_> {
    pub(in super::super) fn handles(&self, operation: PluginGesturePreparation) -> bool {
        if let PluginGesturePreparation::Begin { recording, .. } = operation {
            return recording;
        }
        self.state
            .active
            .as_ref()
            .is_some_and(|active| active.key == snapshot(operation).key)
            || self.state.retired == Some(snapshot(operation).key)
    }

    fn pending_result(&mut self) -> PreparedGesture {
        self.deferred = self.may_defer;
        Err(SessionError::Invalid(
            "vst3 recording is waiting for durable take admission",
        ))
    }

    pub(in super::super) fn before(
        &mut self,
        session: &mut Session,
        operation: PluginGesturePreparation,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        current: &mut Option<resident_audio::Snapshot>,
        admission: sampler_export::Admission<'_>,
    ) -> Option<PreparedGesture> {
        if matches!(operation, PluginGesturePreparation::Begin { .. }) {
            return (self.lane.busy()
                || self.state.active.is_some()
                || self.state.failed.is_some()
                || self.state.terminal.is_some())
            .then(|| {
                Err(SessionError::Invalid(
                    "recover or finish the previous automation take first",
                ))
            });
        }
        self.drive(session, context, sink);
        if self.state.retired == Some(snapshot(operation).key) {
            return Some(Err(SessionError::PluginSourceLost(
                "vst3 recording source ended · original take retained for recovery".into(),
            )));
        }
        if self
            .state
            .active
            .as_ref()
            .is_some_and(|active| matches!(active.outcome, Some(Err(_))))
        {
            if !self.may_defer {
                return Some(Err(SessionError::Invalid(
                    "vst3 take writer failed; release the gesture to retain recovery",
                )));
            }
            self.retain_failed_observations(context, sink);
            if !self
                .state
                .active
                .as_ref()
                .is_some_and(|active| active.ended)
            {
                let already_requested = self
                    .state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.restore_requested);
                if !already_requested {
                    let snapshot = snapshot(operation);
                    let Some(initial) = snapshot.plugin_value else {
                        return Some(Err(SessionError::Invalid(
                            "plugin recording value is unavailable",
                        )));
                    };
                    let device = match snapshot.target {
                        crate::device_gesture::GestureTarget::PluginParameter {
                            device, ..
                        } => device,
                        _ => {
                            return Some(Err(SessionError::Invalid(
                                "plugin recording target changed",
                            )));
                        }
                    };
                    let Some(device) = session.project().device(device) else {
                        return Some(Err(SessionError::PluginSourceLost(
                            "plugin recording device changed".into(),
                        )));
                    };
                    let class = observation_class(session, snapshot);
                    let result =
                        sink.prepare_plugin_parameter_gesture(PluginParameterGestureInput {
                            context,
                            operation: PluginGesturePreparation::Restore { snapshot, initial },
                            canonical_state: device.state(),
                            reading_class: class,
                            isolated_class: class,
                            confirm_delivery: true,
                            record_touch: true,
                            instrument: session
                                .project()
                                .native_sources()
                                .iter()
                                .any(|source| source.instrument().id() == device.id()),
                        });
                    if let Some(active) = self.state.active.as_mut() {
                        active.restore_requested = true;
                    }
                    self.retain_failed_observations(context, sink);
                    if let Err(PluginParameterGestureError::SourceLost(reason)) = result {
                        return Some(Err(SessionError::PluginSourceLost(reason)));
                    }
                }
                if !self
                    .state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.ended)
                {
                    if self.state.active.as_ref().is_some_and(|active| {
                        active
                            .deadline
                            .is_some_and(|deadline| Instant::now() >= deadline)
                    }) {
                        return Some(Err(SessionError::Invalid(
                            "vst3 restoration is still pending; retry release to recover the retained take",
                        )));
                    }
                    return Some(self.pending_result());
                }
            }
            return Some(self.finish(session, operation, context, sink, current, admission));
        }
        if self
            .state
            .active
            .as_ref()
            .is_some_and(|active| active.sealing || active.outcome.is_some())
        {
            if matches!(operation, PluginGesturePreparation::Preview(_)) {
                return Some(Err(SessionError::Invalid("vst3 recording is finishing")));
            }
            return Some(self.finish(session, operation, context, sink, current, admission));
        }
        self.state
            .active
            .as_ref()
            .is_some_and(|active| active.pending.is_some())
            .then(|| self.pending_result())
    }

    pub(in super::super) fn after(
        &mut self,
        session: &mut Session,
        operation: PluginGesturePreparation,
        context: hex_engine::AudioSourceContext,
        result: Result<PluginParameterGestureResult, PluginParameterGestureError>,
        target: RecordingAfterTarget<'_, '_>,
    ) -> PreparedGesture {
        let RecordingAfterTarget {
            sink,
            current,
            admission,
        } = target;
        if let PluginGesturePreparation::Begin { snapshot, .. } = operation {
            result.map_err(host_error)?;
            let admitted = (|| {
                let observation = sink
                    .take_plugin_parameter_observation()
                    .ok_or("vst3 recording did not provide its original ready observation")?;
                self.admit_ready(session, context, snapshot.key, observation)
            })();
            if let Err(reason) = admitted {
                // No SDK point has been sent. Release the admitted empty hold
                // before refusing Begin; no invented clock or take is created.
                let initial = snapshot
                    .plugin_value
                    .ok_or(SessionError::Invalid("plugin initial value is unavailable"))?;
                let device = session
                    .project()
                    .device(match snapshot.target {
                        crate::device_gesture::GestureTarget::PluginParameter {
                            device, ..
                        } => device,
                        _ => return Err(SessionError::Invalid("plugin recording target changed")),
                    })
                    .ok_or(SessionError::Invalid("plugin recording device changed"))?;
                let _ = sink.prepare_plugin_parameter_gesture(PluginParameterGestureInput {
                    context,
                    operation: PluginGesturePreparation::Restore { snapshot, initial },
                    canonical_state: device.state(),
                    reading_class: observation_class(session, snapshot),
                    isolated_class: observation_class(session, snapshot),
                    confirm_delivery: true,
                    record_touch: true,
                    instrument: session
                        .project()
                        .native_sources()
                        .iter()
                        .any(|source| source.instrument().id() == device.id()),
                });
                for _ in 0..4 {
                    if sink.take_plugin_parameter_observation().is_none() {
                        break;
                    }
                }
                return Err(SessionError::NativeAudio(reason));
            }
            return Ok(None);
        }
        let lost_path = if matches!(result, Err(PluginParameterGestureError::SourceLost(_))) {
            self.state.active.as_mut().map(|active| {
                active.source_lost = true;
                active.path.clone()
            })
        } else {
            None
        };
        self.drive(session, context, sink);
        result.map_err(|error| match (error, lost_path) {
            (PluginParameterGestureError::SourceLost(reason), Some(path)) => {
                SessionError::PluginSourceLost(native_automation_recording::retained_error(
                    &path, &reason,
                ))
            }
            (error, _) => host_error(error),
        })?;
        if matches!(
            operation,
            PluginGesturePreparation::Commit(_) | PluginGesturePreparation::Restore { .. }
        ) {
            self.finish(session, operation, context, sink, current, admission)
        } else {
            Ok(None)
        }
    }

    pub(super) fn admit_ready(
        &mut self,
        session: &Session,
        context: hex_engine::AudioSourceContext,
        expected_key: crate::device_gesture::GestureKey,
        observation: PluginParameterObservation,
    ) -> Result<(), String> {
        let scope = DeviceAutomationTakeScope::from_plugin_ready(context, &observation)?;
        let (key, source, continuous_base) = match observation {
            PluginParameterObservation::Ready {
                key,
                source,
                continuous_base,
                ..
            } => (key, source, continuous_base),
            PluginParameterObservation::Grouped(group)
                if group.receipt == Vst3EditorGroupReceipt::Ready =>
            {
                (group.key, group.source, None)
            }
            _ => return Err("vst3 recording did not begin with ready".into()),
        };
        if key != expected_key {
            return Err("vst3 recording ready belongs to another gesture".into());
        }
        let directory = match self.recovery.and_then(Path::parent) {
            Some(directory) => directory.join("automation-drafts"),
            None => automation_draft::default_directory()?,
        };
        self.lane
            .begin(session, self.document_base, scope, source, &directory)?;
        self.state.active = Some(Active {
            continuous_base,
            key,
            scope,
            source,
            has_points: false,
            path: self
                .lane
                .path()
                .ok_or("admitted automation draft has no recovery identity")?
                .to_owned(),
            source_lost: false,
            pending: None,
            released: false,
            ended: false,
            failed_observations: [const { None }; 2],
            failed_editor: None,
            editor_request: None,
            editor_start_error: None,
            interrupted: false,
            sealing: false,
            restore_requested: false,
            outcome: None,
            deadline: None,
        });
        self.state.retired = None;
        Ok(())
    }

    pub(in super::super) fn drive(
        &mut self,
        session: &Session,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) {
        if self
            .state
            .active
            .as_ref()
            .is_some_and(|active| matches!(active.outcome, Some(Err(_))))
        {
            self.retain_failed_observations(context, sink);
            self.retire_detached(context);
            return;
        }
        let Some(active) = self.state.active.as_mut() else {
            return;
        };
        // The sink bounds its queue. Limit control work even when callers poll
        // during a UI publication stall; do not pop beyond a blocked original.
        for _ in 0..4 {
            if active.pending.is_none() && !active.sealing {
                active.pending = sink.take_plugin_parameter_observation().map(|observation| {
                    DeviceAutomationTakeAction::PluginObservation(Box::new(observation))
                });
            }
            let Some(action) = active.pending.as_ref() else {
                break;
            };
            active.has_points |= matches!(action, DeviceAutomationTakeAction::PluginObservation(observation)
            if matches!(**observation,
                PluginParameterObservation::Delivered(_)
                | PluginParameterObservation::Grouped(Vst3EditorGroupObservation {
                    receipt: Vst3EditorGroupReceipt::Applied(_), ..
                })
            ));
            match self
                .lane
                .receive(session, self.document_base, context, active.scope, action)
            {
                Ok(Step::Progress(DeviceAutomationTakeProgress::Backpressured)) => break,
                Ok(Step::Progress(progress)) => {
                    if let DeviceAutomationTakeAction::PluginObservation(observation) = action {
                        let restored = matches!(
                            **observation,
                            PluginParameterObservation::Restored(_)
                                | PluginParameterObservation::Grouped(Vst3EditorGroupObservation {
                                    receipt: Vst3EditorGroupReceipt::Finished(_),
                                    ..
                                })
                        );
                        let interrupted = matches!(
                            **observation,
                            PluginParameterObservation::Interrupted { .. }
                                | PluginParameterObservation::Grouped(Vst3EditorGroupObservation {
                                    receipt: Vst3EditorGroupReceipt::Interrupted,
                                    ..
                                })
                        );
                        active.released |= restored;
                        active.interrupted |= interrupted;
                        active.source_lost |= interrupted;
                        active.ended |= restored
                            || interrupted
                            || matches!(
                                **observation,
                                PluginParameterObservation::Unchanged { .. }
                            );
                    }
                    active.sealing |= progress == DeviceAutomationTakeProgress::Sealing;
                    active.pending = None;
                }
                Ok(Step::Commit(_, _)) => {
                    active.outcome = Some(Err(
                        "unexpected take adoption during receipt admission".into()
                    ));
                    break;
                }
                Err(reason) => {
                    let _ = self.lane.receive(
                        session,
                        self.document_base,
                        context,
                        active.scope,
                        &DeviceAutomationTakeAction::Interrupt,
                    );
                    active.sealing = true;
                    active.outcome = Some(Err(reason));
                    break;
                }
            }
        }
        // Poll writer ACKs even while the pointer is stationary. A failed
        // append must release its loans and report interruption without waiting
        // for another SDK point; SDK release still has independent custody.
        if active.outcome.is_none() {
            match self.lane.receive(
                session,
                self.document_base,
                context,
                active.scope,
                &DeviceAutomationTakeAction::Poll,
            ) {
                Ok(Step::Progress(DeviceAutomationTakeProgress::Pending)) => {}
                Ok(Step::Progress(DeviceAutomationTakeProgress::Retained(path)))
                    if !active.ended =>
                {
                    active.sealing = true;
                    active.outcome = Some(Err(native_automation_recording::retained_error(
                        &path,
                        "vst3 take writer ended before its SDK terminal",
                    )));
                }
                Ok(Step::Commit(mut command, path)) => {
                    active.outcome = Some(
                        fit_recorded_curve(session.project(), &mut command, active.continuous_base)
                            .map_err(|reason| {
                                native_automation_recording::retained_error(&path, reason)
                            })
                            .map(|()| Step::Commit(command, path)),
                    );
                }
                outcome => active.outcome = Some(outcome),
            }
        }
        if active.outcome.is_none()
            && active
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            let _ = self.lane.receive(
                session,
                self.document_base,
                context,
                active.scope,
                &DeviceAutomationTakeAction::Interrupt,
            );
            active.outcome = Some(Err(
                "vst3 automation finish timed out; original take remains in recovery custody"
                    .into(),
            ));
        }
        self.retire_detached(context);
    }

    fn retire_detached(&mut self, context: hex_engine::AudioSourceContext) {
        if self.state.active.as_ref().is_some_and(|active| {
            self.state.terminal.is_none()
                && active.editor_request.is_none()
                && (active.source_lost
                    || context != active.scope.context()
                    || active.failed_editor.is_some())
                && active.ended
                && active.outcome.is_some()
        }) && let Some(active) = self.state.active.take()
        {
            self.state.retired = active.failed_editor.is_none().then_some(active.key);
            // The original terminal is still owed an exact acknowledgement.
            // Keep it until its synthetic attempt, even after source custody ends.
            if active.pending.is_some()
                || matches!(active.outcome, Some(Err(_)))
                || active.has_failed_tail()
                || self.lane.busy()
            {
                self.state.failed = Some(active);
            }
            // Otherwise all original receipts are in the sealed recovery file.
            // No SDK/controller custody or canonical edit survives this source.
        }
    }

    pub(super) fn retain_failed_observations(
        &mut self,
        _context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) {
        let Some(active) = self.state.active.as_mut() else {
            return;
        };
        if active.ended {
            return;
        }
        if active.failed_editor.is_some() || sink.cancel_plugin_editor_recording(active.key) {
            let tail = active.failed_editor.get_or_insert_with(Vec::new);
            // Account the pending Session action separately. Reserve before
            // popping, and let the adapter retain backpressure on refusal.
            let remaining = (MAX_FAILED_PLUGIN_EDITOR_OBSERVATIONS - 1).saturating_sub(tail.len());
            let credit = remaining.min(4);
            if tail.try_reserve_exact(remaining).is_err() {
                return;
            }
            for _ in 0..credit {
                let Some(observation) = sink.take_plugin_parameter_observation() else {
                    break;
                };
                Self::observe_failed(active, &observation);
                if let Some(tail) = active.failed_editor.as_mut() {
                    tail.push(observation);
                }
                if active.ended {
                    break;
                }
            }
            return;
        }
        for index in 0..active.failed_observations.len() {
            if active.failed_observations[index].is_some() {
                continue;
            }
            let Some(observation) = sink.take_plugin_parameter_observation() else {
                break;
            };
            Self::observe_failed(active, &observation);
            active.failed_observations[index] = Some(observation);
            if active.ended {
                break;
            }
        }
    }

    fn observe_failed(active: &mut Active, observation: &PluginParameterObservation) {
        let matches = |point: &PluginParameterDelivery| {
            DeviceAutomationTakeScope::from_plugin_ready(
                active.scope.context(),
                &PluginParameterObservation::Ready {
                    continuous_base: None,
                    key: point.key,
                    context: point.context,
                    target: point.target,
                    source: point.source,
                },
            )
            .is_ok_and(|scope| scope == active.scope)
                && point.source.section_loop == active.source.section_loop
                && point.application.binding == point.target.binding
                && point.application.parameter == point.target.parameter
                && point.delivery_performance_frame >= point.application.origin.performance_frame
                && point.application.value == automation_draft::Vst3ApplicationValue::Restored
        };
        match observation {
            PluginParameterObservation::Grouped(group)
                if group.matches(active.scope, active.source) =>
            {
                match group.receipt {
                    Vst3EditorGroupReceipt::Ready => {}
                    Vst3EditorGroupReceipt::Applied(_) => active.has_points = true,
                    Vst3EditorGroupReceipt::Finished(_) => {
                        active.released = true;
                        active.ended = true;
                    }
                    Vst3EditorGroupReceipt::Interrupted => {
                        active.interrupted = true;
                        active.source_lost = true;
                        active.ended = true;
                    }
                }
            }
            PluginParameterObservation::Restored(point) if matches(point) => {
                active.released = true;
                active.ended = true;
            }
            PluginParameterObservation::Unchanged { key }
                if *key == active.key && !active.has_points =>
            {
                active.ended = true;
            }
            PluginParameterObservation::Interrupted {
                key,
                context,
                target,
                source,
                ..
            } if DeviceAutomationTakeScope::from_plugin_ready(
                active.scope.context(),
                &PluginParameterObservation::Ready {
                    continuous_base: None,
                    key: *key,
                    context: *context,
                    target: *target,
                    source: *source,
                },
            )
            .is_ok_and(|scope| scope == active.scope) =>
            {
                active.interrupted = true;
                active.source_lost = true;
                active.ended = true;
            }
            PluginParameterObservation::Delivered(_) => {
                active.has_points = true;
            }
            _ => {}
        }
    }

    fn finish(
        &mut self,
        session: &mut Session,
        operation: PluginGesturePreparation,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        current: &mut Option<resident_audio::Snapshot>,
        admission: sampler_export::Admission<'_>,
    ) -> PreparedGesture {
        let Some(active) = self.state.active.as_mut() else {
            return Err(SessionError::Invalid("vst3 recording is no longer active"));
        };
        if active.outcome.is_none() {
            return self.pending_result();
        }
        let Some(mut active) = self.state.active.take() else {
            return Err(SessionError::Invalid("vst3 recording is no longer active"));
        };
        self.state.terminal = None;
        let terminal = snapshot(operation);
        let result = (|| {
            let outcome = active
                .outcome
                .take()
                .ok_or(SessionError::Invalid("vst3 take completion is unavailable"))?
                .map_err(SessionError::NativeAudio)?;
            if context != active.scope.context() {
                let path = match &outcome {
                    Step::Commit(_, path)
                    | Step::Progress(DeviceAutomationTakeProgress::Retained(path)) => Some(path),
                    _ => None,
                };
                return Err(SessionError::NativeAudio(path.map_or_else(
                    || "vst3 recording source changed".into(),
                    |path| {
                        native_automation_recording::retained_error(
                            path,
                            "vst3 recording source changed",
                        )
                    },
                )));
            }
            if let Step::Progress(DeviceAutomationTakeProgress::Retained(ref path)) = outcome
                && (active.interrupted || context != active.scope.context())
            {
                return Err(SessionError::NativeAudio(
                    native_automation_recording::retained_error(
                        path,
                        "vst3 recording was interrupted before canonical adoption",
                    ),
                ));
            }
            if let Step::Commit(command, path) = outcome
                && matches!(operation, PluginGesturePreparation::Commit(_))
            {
                let next = context
                    .editor_revision
                    .checked_add(1)
                    .ok_or(SessionError::Invalid("preview revision exhausted"))?;
                let (_, snapshot) = session
                    .device_take_resident_snapshot(
                        *command,
                        active.scope.target.into(),
                        hex_engine::AudioSourceContext {
                            editor_revision: next,
                            ..context
                        },
                        sink,
                        admission,
                        current.as_ref(),
                    )
                    .map_err(|error| {
                        let reason =
                            native_automation_recording::retained_error(&path, &error.to_string());
                        if matches!(error, SessionError::PluginSourceLost(_)) {
                            SessionError::PluginSourceLost(reason)
                        } else {
                            SessionError::NativeAudio(reason)
                        }
                    })?;
                *current = Some(snapshot);
            }
            let prepared = current.as_ref().ok_or(SessionError::Invalid(
                "canonical plugin playback is unavailable",
            ))?;
            Ok(Some((
                session.project_arc(),
                Arc::clone(&prepared.prepared),
            )))
        })();
        if matches!(operation, PluginGesturePreparation::Commit(_)) {
            sink.finish_plugin_parameter_commit(
                active.scope.context(),
                terminal.key,
                terminal.sequence,
                result.is_ok(),
            );
        }
        let result = result.map_err(|error| active.terminal_error(error));
        if active.pending.is_some() || self.lane.busy() || active.has_failed_tail() {
            self.state.failed = Some(active);
        }
        result
    }
}

/// Only a live, class-validated single take carries a known continuous base.
/// Do not flatten a pre-existing exact overlay or reinterpret recovery files.
fn fit_recorded_curve(
    project: &hex_project::Project,
    command: &mut hex_project::Command,
    base: Option<crate::device_gesture::PluginParameterValue>,
) -> Result<(), &'static str> {
    use hex_project::{AutomationCommand, AutomationValue};
    let (
        Some(base),
        Some(AutomationCommand::SpliceDeviceAutomationTouch {
            device,
            target,
            vst3_class: Some(class),
            spans,
        }),
    ) = (base, command.as_automation())
    else {
        return Ok(());
    };
    let owner = project.device(*device).ok_or("vst3 device changed")?;
    if owner.automation_target_class(*target).map_err(|e| e.0)? != Some(*class) {
        return Err("vst3 class changed");
    }
    let lane = owner.automation_target(*target);
    if lane.is_some_and(|lane| !lane.touch.is_empty()) {
        return Ok(());
    }
    let points = crate::capture_automation::recorded_curve(
        project.tempo_map(),
        lane.map_or(&[], |lane| lane.points.as_slice()),
        AutomationValue::new(base.normalized() as f32).map_err(|e| e.0)?,
        spans,
    )?;
    *command = AutomationCommand::ReplaceDeviceAutomationTarget {
        device: *device,
        target: *target,
        points,
    }
    .into();
    Ok(())
}

fn host_error(error: PluginParameterGestureError) -> SessionError {
    match error {
        PluginParameterGestureError::Refused(reason) => SessionError::NativeAudio(reason),
        PluginParameterGestureError::SourceLost(reason) => SessionError::PluginSourceLost(reason),
    }
}

fn observation_class(session: &Session, snapshot: GestureSnapshot) -> Option<[u8; 16]> {
    let crate::device_gesture::GestureTarget::PluginParameter { device, parameter } =
        snapshot.target
    else {
        return None;
    };
    session
        .project()
        .device(device)?
        .automation_target(hex_lattice_contract::DeviceAutomationTarget::Vst3 { parameter })?
        .vst3_class
}
