//! EditorView arming, VST3/native automation touch lifecycle, completion, and polling.
use super::*;

impl EditorView {
    pub(in crate::editor) fn retained_native_recovery_scope(
        &self,
    ) -> Option<DeviceAutomationTakeScope> {
        self.recording
            .native_automation
            .touch
            .as_ref()
            .filter(|touch| touch.phase == Phase::Retained)
            .map(|touch| touch.scope)
    }

    pub(in crate::editor) fn native_recovery_continuation(
        &self,
        scope: DeviceAutomationTakeScope,
    ) -> Option<NativeRecoveryContinuation> {
        let touch = self
            .recording
            .native_automation
            .touch
            .as_ref()
            .filter(|touch| touch.phase == Phase::Retained && touch.scope == scope)?;
        let terminal = match touch.terminal.as_ref() {
            Some(Action::Finish(application)) => NativeRecoveryTerminal::Restored(*application),
            Some(Action::Abort(reason)) => NativeRecoveryTerminal::Aborted(*reason),
            // No caller terminal means it was already admitted, or the
            // endpoint reported no terminal. Session preserves an admitted
            // original terminal when it combines the writer and caller tail.
            Some(Action::Interrupt) | None => NativeRecoveryTerminal::Interrupted,
            _ => return None,
        };
        Some(NativeRecoveryContinuation {
            applications: Arc::from(touch.batch.as_slice()),
            terminal,
        })
    }

    pub(in crate::editor) fn release_native_recovery(&mut self, scope: DeviceAutomationTakeScope) {
        if self.retained_native_recovery_scope() == Some(scope) {
            self.recording.native_automation.touch = None;
        }
    }

    pub(in crate::editor) fn native_automation_arm_selected(
        &self,
        device: DeviceId,
        kind: DeviceAutomationTarget,
    ) -> bool {
        self.recording.native_automation.arm.is_some_and(|arm| {
            arm.target == (ArmTarget::Native { device, kind })
                && arm.generation == self.project_generation
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == arm.revision)
        })
    }

    pub(in crate::editor) fn toggle_native_automation_arm(
        &mut self,
        device: DeviceId,
        kind: DeviceAutomationTarget,
    ) {
        if self.persistence.automation_close_preflight.frozen()
            || self.recording.take_recovery.unresolved()
            || self.any_recording_blocks_edits()
            || self.device_gesture_pending()
            || self.edit_pending()
        {
            self.error = Some("finish the current edit or take before arming automation".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if self.audio.is_none()
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
        {
            self.error = Some("automation recording requires ordinary native playback".into());
            return;
        }
        if hex_engine::native_parameter_input_target(&state.project, device, kind).is_err() {
            self.error = Some("this parameter cannot record automation".into());
            return;
        }
        let arm = Arm {
            generation: self.project_generation,
            revision: state.revision,
            target: ArmTarget::Native { device, kind },
        };
        let selected = self.recording.native_automation.arm != Some(arm);
        if self.enqueue(Request::ArmNativeParameterRecording {
            project_generation: arm.generation,
            revision: arm.revision,
            target: selected.then_some((device, kind)),
        }) {
            self.recording.native_automation.editor_arm = None;
            self.recording.native_automation.arm = selected.then_some(arm);
        }
    }

    pub(in crate::editor) fn vst3_automation_arm_selected(
        &self,
        device: DeviceId,
        class: [u8; 16],
        parameter: u32,
    ) -> bool {
        self.recording.native_automation.arm.is_some_and(|arm| {
            arm.target
                == (ArmTarget::Vst3 {
                    device,
                    class,
                    parameter,
                })
                && arm.generation == self.project_generation
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == arm.revision)
        })
    }

    pub(in crate::editor) fn toggle_vst3_automation_arm(
        &mut self,
        device: DeviceId,
        class: [u8; 16],
        parameter: u32,
    ) {
        if self.persistence.automation_close_preflight.frozen()
            || self.recording.take_recovery.unresolved()
            || self.any_recording_blocks_edits()
            || self.device_gesture_pending()
            || self.edit_pending()
        {
            self.error = Some("finish the current edit or take before arming automation".into());
            return;
        }
        if self.audio.is_none()
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
        {
            self.error = Some("automation recording requires ordinary playback".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let arm = Arm {
            generation: self.project_generation,
            revision: state.revision,
            target: ArmTarget::Vst3 {
                device,
                class,
                parameter,
            },
        };
        if self.recording.native_automation.arm.is_some_and(|current| {
            matches!(current.target, ArmTarget::Native { .. })
                && current.generation == arm.generation
                && current.revision == arm.revision
        }) && !self.enqueue(Request::ArmNativeParameterRecording {
            project_generation: arm.generation,
            revision: arm.revision,
            target: None,
        }) {
            return;
        }
        self.recording.native_automation.editor_arm = None;
        self.recording.native_automation.arm =
            (self.recording.native_automation.arm != Some(arm)).then_some(arm);
    }

    pub(in crate::editor) fn begin_vst3_parameter_gesture(
        &mut self,
        origin: PluginParameterOrigin,
    ) -> Result<GestureKey, &'static str> {
        if self.persistence.automation_close_preflight.frozen() {
            return Err("close is pending · automation recording is unavailable");
        }
        if self.recording.native_automation.busy() || self.recording.take_recovery.unresolved() {
            return Err("finish or recover the current automation take first");
        }
        if !self.automation_record_armed() {
            return self.device_panel.gesture.begin_plugin(origin);
        }
        let class = self
            .state
            .as_ref()
            .and_then(|state| state.project.device(origin.device))
            .and_then(|device| hex_session::service::vst3_automation_class(device.state()));
        let playing = self
            .audio
            .as_ref()
            .and_then(|audio| audio.status())
            .is_some_and(|status| status.playing.load(Acquire));
        let desired_playing = self.audio_pub.play_intent.desired_playing(playing);
        let global_record_enabled = self.device_writes_live_automation(origin.device).is_some();
        let key = self.recording.native_automation.begin_plugin_for_mode(
            &mut self.device_panel.gesture,
            origin,
            class,
            playing,
            desired_playing,
            global_record_enabled,
        )?;
        if self.owns_vst3_recording(key) {
            self.show_recording_automation();
        }
        Ok(key)
    }

    pub(in crate::editor) fn disarm_automation_record_idle_targets(&mut self) {
        if self.recording.native_automation.editor_take.is_none() {
            self.recording.native_automation.editor_arm = None;
        }
    }

    /// Keep a recorded host gesture open in latch until the transport flushes it.
    pub(in crate::editor) fn release_vst3_parameter(
        &mut self,
        value: hex_session::device_gesture::PluginParameterValue,
    ) -> Result<(), &'static str> {
        if self.automation_write_mode() == Some(hex_project::AutomationMode::Latch)
            && self
                .device_panel
                .gesture
                .snapshot()
                .is_some_and(|active| self.owns_vst3_recording(active.key))
        {
            self.device_panel.gesture.change_plugin(value).map(|_| ())
        } else {
            self.device_panel.gesture.finish_plugin(value)
        }
    }

    pub(in crate::editor) fn owns_vst3_recording(&self, key: GestureKey) -> bool {
        self.recording
            .native_automation
            .plugin_take
            .is_some_and(|(recording, _)| recording == key)
    }

    pub(in crate::editor) fn observe_vst3_automation_arm(
        &mut self,
        project_replaced: bool,
        ack: Option<&hex_session::device_gesture::GestureAck>,
        active: bool,
        revision: u64,
    ) {
        let Some((key, mut arm)) = self.recording.native_automation.plugin_take else {
            return;
        };
        if project_replaced {
            self.recording.native_automation.plugin_take = None;
            return;
        }
        let Some(ack) = ack.filter(|ack| ack.key == key) else {
            return;
        };
        if active {
            return;
        }
        self.recording.native_automation.plugin_take = None;
        if ack.accepted
            && ack.phase == GesturePhase::Commit
            && arm.revision.checked_add(1) == Some(revision)
            && self.recording.native_automation.arm == Some(arm)
        {
            arm.revision = revision;
            self.recording.native_automation.arm = Some(arm);
        }
    }

    pub(in crate::editor) fn begin_native_automation_touch(
        &mut self,
        gesture: GestureTarget,
        value: ParameterValue,
    ) -> Result<Option<GestureKey>, &'static str> {
        self.begin_native_automation(gesture, value, None, None)
    }

    /// A discrete widget owns one value and no ongoing pointer gesture. Mark
    /// release at admission; the recorder still waits for its actual Set receipt.
    pub(in crate::editor) fn begin_native_automation_step(
        &mut self,
        gesture: GestureTarget,
        value: ParameterValue,
    ) -> Result<bool, &'static str> {
        self.begin_native_automation(gesture, value, Some(End::Release), None)
            .map(|key| key.is_some())
    }

    pub(super) fn begin_native_automation(
        &mut self,
        gesture: GestureTarget,
        value: ParameterValue,
        end: Option<End>,
        reserved: Option<GestureKey>,
    ) -> Result<Option<GestureKey>, &'static str> {
        if self.persistence.automation_close_preflight.frozen() {
            return Err("close is pending · automation recording is unavailable");
        }
        let latch = self.automation_write_mode() == Some(hex_project::AutomationMode::Latch);
        if reserved.is_none()
            && (self.recording.native_automation.native_busy()
                || (!latch && self.recording.native_automation.busy()))
        {
            if latch && matches!(gesture, GestureTarget::DeviceParameter { .. }) {
                let key = self.resume_native_latch(gesture, value)?;
                // A switch has no later pointer event to deliver its new value or release.
                if end == Some(End::Release) {
                    self.update_native_automation_touch(NumericEventPhase::Commit, value)?;
                }
                return Ok(Some(key));
            }
            return Err("finish the current automation touch first");
        }
        let GestureTarget::DeviceParameter { device, parameter } = gesture else {
            return Ok(None);
        };
        if !self.automation_record_armed() {
            return Ok(None);
        }
        let kind = automation_target(parameter);
        let explicit_arm = self.recording.native_automation.arm.filter(|arm| {
            arm.target == (ArmTarget::Native { device, kind })
                && arm.generation == self.project_generation
        });
        let unarmed_eligible =
            explicit_arm.is_none() && self.device_writes_live_automation(device).is_some();
        if explicit_arm.is_none() && !unarmed_eligible {
            return Ok(None);
        }
        let audio = self
            .audio
            .as_ref()
            .ok_or("automation recording output is unavailable")?;
        let status = audio
            .status()
            .ok_or("automation recording output is unavailable")?;
        let playing = status.playing.load(Acquire);
        if self.audio_pub.play_intent.desired_playing(playing) != playing {
            return Err("wait for playback to settle before recording automation");
        }
        if !playing {
            return Ok(None);
        }
        if self.recording.take_recovery.unresolved() {
            return Err("finish or recover the current automation take first");
        }
        if self.device_gesture_pending() || self.recording.gain.blocks_edits() {
            return Err("another gesture owns the current source");
        }
        let state = self
            .state
            .as_ref()
            .ok_or("automation source is unavailable")?;
        if let Some(arm) = explicit_arm
            && state.revision != arm.revision
        {
            return Err("automation arm changed · arm this parameter again");
        }
        let input = hex_engine::native_parameter_input_target(&state.project, device, kind)
            .map_err(|error| error.0)?;
        let source = status
            .recording_source()
            .filter(|source| {
                source.context.project_generation == self.project_generation
                    && source.context.editor_revision == state.revision
            })
            .ok_or("automation arm is still applying")?;
        if explicit_arm.is_some() {
            let applied = self
                .audio_pub
                .audible_playback
                .as_ref()
                .filter(|candidate| {
                    candidate.audio_revision == source.audio_revision
                        && candidate.project_generation == self.project_generation
                })
                .and_then(|candidate| candidate.observation.as_ref());
            if applied.and_then(|observation| observation.native_parameter_input_target())
                != Some(input)
            {
                return Err("automation arm is still applying");
            }
        }
        let transport_epoch = status.transport_epoch.load(Acquire);
        if transport_epoch == 0 {
            return Err("automation transport is not ready");
        }
        let serial = match reserved {
            Some(key) => key.token,
            None => self
                .recording
                .native_automation
                .serial
                .checked_add(1)
                .ok_or("automation gesture limit reached")?,
        };
        let request = self
            .recording
            .native_automation
            .request
            .checked_add(1)
            .ok_or("automation request limit reached")?;
        let pending = input_value(kind, value)?;
        let scope = DeviceAutomationTakeScope {
            target: input.into(),
            stamp: DraftProvenance {
                sample_rate: audio.sample_rate,
                output_identity: source.output_identity,
                project_generation: self.project_generation,
                editor_revision: state.revision,
                audio_revision: source.audio_revision,
                transport_epoch,
                gesture_serial: serial,
            },
        };
        let touch = Touch {
            latch,
            switching: false,
            gesture,
            loop_source: None,
            pending_loop_revision: None,
            audio: Target {
                source,
                input,
                transport_epoch,
                gesture_serial: serial,
            },
            scope,
            phase: Phase::Starting,
            latest: value,
            pending: Some(pending),
            end,
            end_sent: None,
            issued_sequence: 0,
            delivered_sequence: 0,
            in_flight: Some((request, Submission::Begin)),
            batch: Vec::with_capacity(RETAINED_BATCH_CAPACITY),
            trace: Trace::new(&state.project, input),
            terminal: None,
            retired: None,
            retired_batch: None,
            retired_read: 0,
        };
        if !self.enqueue(Request::DeviceAutomationTake {
            request_id: request,
            scope,
            action: if latch {
                Action::BeginLatch
            } else {
                Action::Begin
            },
        }) {
            return Err("automation take could not start");
        }
        let key = touch.key();
        self.recording.native_automation.serial = serial;
        self.recording.native_automation.request = request;
        self.recording.native_automation.touch = Some(touch);
        Ok(Some(key))
    }

    pub(in crate::editor) fn update_native_automation_touch(
        &mut self,
        phase: NumericEventPhase,
        value: ParameterValue,
    ) -> Result<(), &'static str> {
        if let Some(next) = self.recording.native_automation.next.as_mut() {
            next.latest = value;
            match phase {
                NumericEventPhase::Commit => next.end = Some(End::Release),
                NumericEventPhase::Cancel => self.recording.native_automation.next = None,
                _ => {}
            }
            return Ok(());
        }
        let Some(touch) = self.recording.native_automation.touch.as_mut() else {
            return Ok(());
        };
        if phase == NumericEventPhase::Cancel {
            touch.end = Some(End::Cancel);
            return Ok(());
        }
        if touch.latest != value {
            touch.pending = Some(input_value(touch.audio.input.target(), value)?);
            touch.latest = value;
        }
        if phase == NumericEventPhase::Commit {
            touch.end = Some(End::Release);
        }
        Ok(())
    }

    pub(in crate::editor) fn cancel_native_automation_touch(&mut self) {
        if self.recording.native_automation.next.take().is_some() {
            return;
        }
        if let Some(touch) = self.recording.native_automation.touch.as_mut()
            && touch.phase != Phase::Sealing
        {
            touch.end = Some(End::Cancel);
        }
    }

    pub(in crate::editor) fn retire_native_automation_client(
        &mut self,
        client: &mut Client,
    ) -> bool {
        let held = &self.recording.native_automation.held;
        let Some(touch) = self
            .recording
            .native_automation
            .touch
            .as_mut()
            .filter(|touch| {
                matches!(touch.phase, Phase::Delivering | Phase::Orphaned)
                    && client.native_parameter_target().is_some_and(|target| {
                        target == touch.audio || held.iter().any(|t| t.audio == target)
                    })
            })
        else {
            return false;
        };
        touch.retired = client.close_retaining_native_parameter_receipts();
        true
    }

    pub(in crate::editor) fn native_automation_take_completion(&mut self, event: &Event) {
        let Some(completion) = event.device_automation_take_complete.as_ref() else {
            return;
        };
        if self
            .recording
            .native_automation
            .plugin_response(completion.request_id, Some(&completion.progress))
        {
            if let Progress::Retained(path) = &completion.progress {
                self.error = Some(
                    format!(
                        "automation take retained at {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
            }
            return;
        }
        if self.plugin_editor_take_completion(event, completion) {
            return;
        }
        if self.recording.native_automation.deferred_in_flight == Some(completion.request_id) {
            self.recording.native_automation.deferred_in_flight = None;
            if completion.progress != Progress::Pending {
                let rec = &mut self.recording.native_automation;
                if let Some(take) = rec.deferred_takes.pop_front()
                    && let Some(edit) = &mut rec.edit
                {
                    edit.committed_revision = edit
                        .committed_revision
                        .unwrap_or(edit.stamp.editor_revision)
                        .checked_add(1)
                        .filter(|&revision| {
                            completion.progress == Progress::Committed
                                && event.error.is_none()
                                && !event.project_replaced
                                && revision == event.state.revision
                                && take.scope.stamp
                                    == DraftProvenance {
                                        gesture_serial: take.scope.stamp.gesture_serial,
                                        ..edit.stamp
                                    }
                        });
                }
            }
            if let Progress::Retained(path) = &completion.progress
                && event.error.is_none()
            {
                self.error = Some(
                    format!(
                        "automation take retained at {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
            }
            return;
        }
        let Some(mut touch) = self.recording.native_automation.touch.take() else {
            return;
        };
        let Some((id, kind)) = touch.in_flight else {
            self.recording.native_automation.touch = Some(touch);
            return;
        };
        if id != completion.request_id {
            self.recording.native_automation.touch = Some(touch);
            return;
        }
        touch.in_flight = None;
        // A successor may start only after a successful writer terminal.
        // Retire it on refusal, including a failed Begin before the first receipt.
        if event.error.is_some() {
            self.recording.native_automation.next = None;
        }
        match (kind, &completion.progress) {
            (Submission::Begin, Progress::Started) => {
                touch.phase = Phase::Delivering;
                let release = self.automation_release();
                touch.latch = release == hex_engine::LiveOverrideRelease::HoldLatch;
                let accepted = touch.end != Some(End::Cancel)
                    && touch.pending.take().is_some_and(|value| {
                        self.audio.as_mut().is_some_and(|audio| {
                            audio
                                .control
                                .native_parameter_begin_with_release(touch.audio, value, release)
                                .is_ok()
                        })
                    });
                if accepted {
                    touch.issued_sequence = 1;
                    self.show_recording_automation();
                    self.remember_automation_parameter(
                        touch.audio.input.device(),
                        touch.audio.input.target(),
                    );
                } else {
                    if touch.end != Some(End::Cancel) {
                        self.error = Some("the armed audio source did not admit this touch".into());
                    }
                    touch.terminal = Some(Action::Interrupt);
                }
            }
            (Submission::Begin, _) => {
                self.recording.native_automation.next = None;
                return;
            }
            (Submission::Append, Progress::Appended) => touch.batch.clear(),
            (Submission::Append, Progress::Backpressured) => {}
            (Submission::Append, _) => touch.retain_after_refusal(),
            (Submission::Terminal, Progress::Sealing) => {
                if !matches!(touch.terminal, Some(Action::Finish(_))) {
                    touch.trace.discard();
                }
                touch.terminal = None;
                touch.phase = Phase::Sealing;
            }
            (Submission::Terminal, _) => touch.retain_after_refusal(),
            (Submission::Poll, Progress::Pending) => {}
            (Submission::Poll, Progress::Deferred) => {
                self.recording
                    .native_automation
                    .deferred_takes
                    .push_back(DeferredTake {
                        scope: touch.scope,
                        trace: preview::DeferredTrace::Native(Box::new(touch.trace)),
                    });
                self.status = "device automation captured · commits when recording ends".into();
                return;
            }
            (Submission::Poll, Progress::Committed) => {
                if let Some(edit) = &mut self.recording.native_automation.edit {
                    edit.committed_revision = (event.error.is_none()
                        && !event.project_replaced
                        && touch.live_stamp()
                            == DraftProvenance {
                                gesture_serial: touch.scope.stamp.gesture_serial,
                                ..edit.stamp
                            }
                        && edit.stamp.editor_revision.checked_add(1) == Some(event.state.revision))
                    .then_some(event.state.revision);
                }
                if let Some(next) = &mut self.recording.native_automation.next {
                    next.stamp.editor_revision = event.state.revision;
                }
                if let Some(arm) = self.recording.native_automation.arm.as_mut()
                    && arm.generation == touch.scope.stamp.project_generation
                    && arm.revision == touch.editor_revision()
                    && arm.target
                        == (ArmTarget::Native {
                            device: touch.audio.input.device(),
                            kind: touch.audio.input.target(),
                        })
                    && arm.revision.checked_add(1) == Some(event.state.revision)
                {
                    arm.revision = event.state.revision;
                }
                return;
            }
            (Submission::Poll, Progress::NativeWriterRetained { path, reason }) => {
                // Sealing already retired the endpoint. The writer owns the
                // admitted terminal; there are no more caller receipts.
                touch.phase = Phase::Retained;
                self.error = Some(
                    format!(
                        "{reason} · automation take retained at {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
            }
            (Submission::Poll, Progress::Retained(path)) => {
                self.recording.native_automation.next = None;
                if event.error.is_none() {
                    self.error = Some(
                        format!(
                            "automation take retained at {}",
                            hex_session::service::text::verbatim(path.display())
                        )
                        .into(),
                    );
                }
                return;
            }
            (Submission::Poll, _) => {
                self.recording.native_automation.next = None;
                return;
            }
        }
        if matches!(touch.phase, Phase::Orphaned | Phase::Retained) {
            self.recording.native_automation.next = None;
        }
        self.recording.native_automation.touch = Some(touch);
    }

    pub(in crate::editor) fn native_automation_request_not_submitted(
        &mut self,
        request: &Request,
        worker_closed: bool,
    ) {
        if self.plugin_editor_request_not_submitted(request, worker_closed) {
            return;
        }
        let Request::DeviceAutomationTake { request_id, .. } = request else {
            return;
        };
        if self
            .recording
            .native_automation
            .plugin_response(*request_id, None)
        {
            return;
        }
        if self.recording.native_automation.deferred_in_flight == Some(*request_id) {
            self.recording.native_automation.deferred_in_flight = None;
            if worker_closed {
                self.recording.native_automation.deferred_takes.clear();
            }
            return;
        }
        let Some(touch) = self
            .recording
            .native_automation
            .touch
            .as_mut()
            .filter(|touch| touch.in_flight.is_some_and(|(id, _)| id == *request_id))
        else {
            return;
        };
        if worker_closed || touch.phase == Phase::Starting {
            self.recording.native_automation.next = None;
        }
        if touch.phase == Phase::Starting {
            self.recording.native_automation.touch = None;
        } else if worker_closed {
            // Submission refusal is not a writer receipt. Retain originals
            // while releasing the actual endpoint and awaiting recovery.
            touch.retain_after_refusal();
        } else {
            // The request never reached the worker. Retry the exact batch or
            // terminal at normal poll cadence when queue pressure clears.
            touch.in_flight = None;
        }
    }

    pub(in crate::editor) fn monitor_latched_bypass(
        &mut self,
        device: DeviceId,
        bypassed: bool,
        provenance: hex_session::automation_pass::PassProvenance,
    ) -> Result<(), &'static str> {
        let Some(audio) = self.audio.as_mut() else {
            return Ok(());
        };
        let state = self
            .state
            .as_ref()
            .ok_or("automation source is unavailable")?;
        let input = hex_engine::native_parameter_input_target(
            &state.project,
            device,
            DeviceAutomationTarget::HostBypass,
        )
        .map_err(|error| error.0)?;
        let source = audio
            .status()
            .and_then(|status| status.recording_source())
            .filter(|s| {
                s.context.project_generation == provenance.project_generation
                    && s.context.editor_revision == provenance.canonical_revision
                    && s.audio_revision == provenance.audio_revision
            })
            .ok_or("bypass monitoring source changed")?;
        let rec = &mut self.recording.native_automation;
        let serial = rec
            .serial
            .checked_add(1)
            .ok_or("automation gesture limit reached")?;
        audio.control.monitor_latched_bypass(
            Target {
                source,
                input,
                transport_epoch: provenance.transport_epoch,
                gesture_serial: serial,
            },
            bypassed,
        )?;
        rec.serial = serial;
        Ok(())
    }

    pub(in crate::editor) fn tick_native_automation_recording(&mut self) -> bool {
        if let Some(audio) = self.audio.as_mut() {
            audio.control.retire_bypass_monitors();
        }
        self.observe_native_loop_source();
        let mut changed = self.tick_plugin_editor_recording();
        changed |= self.tick_plugin_preview();
        changed |= self.tick_plugin_latches();
        changed |= self.paint_plugin_latches();
        changed |= self.finish_editor_input(false);
        self.recording
            .native_automation
            .deferred_takes
            .retain(|take| take.scope.stamp.project_generation == self.project_generation);
        let rec = &mut self.recording.native_automation;
        if rec.touch.is_none() && rec.next.is_none() {
            rec.touch = rec.held.pop();
        }
        if self.recording.native_automation.edit.is_some()
            && self.recording.native_automation.plugins.is_empty()
            && !self.recording.native_automation.has_deferred()
            && self
                .recording
                .native_automation
                .touch
                .as_ref()
                .is_none_or(|t| matches!(t.phase, Phase::Retained | Phase::Orphaned))
        {
            return self.settle_latch_edit() || changed;
        }
        let defer_commit = !self.recording.native_automation.plugins.is_empty()
            || self.midi_editor.recorder.capture_active_on_audio()
            || self.recording.audio.capture_active_on_audio();
        let Some(mut touch) = self.recording.native_automation.touch.take() else {
            if self.recording.native_automation.next.is_some() {
                return self.start_next_latch() || changed;
            }
            if !defer_commit
                && self
                    .recording
                    .native_automation
                    .deferred_in_flight
                    .is_none()
                && self.worker_requests_pending == 0
                && self.pending_requests.is_empty()
                && self.audio_pub.stopped_playback_restore.is_none()
                && self.audio_pub.recovery.generation().is_none()
                && !self.persistence.opening_project
                && !self.persistence.close_prompt_open
                && self.device_panel.gesture.snapshot().is_none()
                && !self.recording.gain.blocks_edits()
                && let Some(scope) = self
                    .recording
                    .native_automation
                    .deferred_takes
                    .front()
                    .map(|take| take.scope)
                && let Some(id) = self.recording.native_automation.request.checked_add(1)
            {
                self.recording.native_automation.request = id;
                self.recording.native_automation.deferred_in_flight = Some(id);
                if self.enqueue(Request::DeviceAutomationTake {
                    request_id: id,
                    scope,
                    action: Action::CommitDeferred,
                }) {
                    changed = true;
                } else {
                    self.recording.native_automation.deferred_in_flight = None;
                }
            }
            return changed;
        };
        if matches!(touch.phase, Phase::Delivering | Phase::Orphaned) {
            let before = (touch.delivered_sequence, touch.terminal.is_some());
            let client = self
                .audio
                .as_mut()
                .map(|audio| &mut audio.control)
                .filter(|client| {
                    client.output_identity() == Some(touch.audio.source.output_identity)
                        && client.status().is_some()
                });
            if let Some(client) = client {
                touch.drain(Some(client), &mut self.recording.native_automation.held);
                if let Err(error) = touch.drive_audio(client) {
                    self.error = Some(error.into());
                    if client.native_parameter_target() == Some(touch.audio) {
                        touch.end = Some(End::Cancel);
                    } else {
                        touch.terminal = Some(Action::Interrupt);
                    }
                    changed = true;
                }
            } else {
                touch.drain(None, &mut self.recording.native_automation.held);
            }
            changed |= self.tick_latch_preview(&mut touch);
            // Park only a delivered, acknowledged lane. Its live audio slot
            // and disk writer keep the same identity until the pass ends.
            let rec = &mut self.recording.native_automation;
            if rec.next.is_some()
                && touch.end_sent == Some(End::Release)
                && touch.terminal.is_none()
                && !touch.switching
                && touch.batch.is_empty()
                && touch.in_flight.is_none()
                && touch.phase == Phase::Delivering
            {
                rec.held.push(touch);
                return self.start_next_latch() || changed;
            }
            changed |= before != (touch.delivered_sequence, touch.terminal.is_some());
        }
        if touch.phase == Phase::Orphaned && touch.terminal.is_some() {
            touch.phase = Phase::Retained;
            changed = true;
        }
        let proposal = touch.next_submission().map(|(kind, action)| {
            if kind == Submission::Poll
                && (defer_commit || !self.recording.native_automation.held.is_empty())
            {
                (kind, Action::PollDeferred)
            } else {
                (kind, action)
            }
        });
        let scope = touch.scope;
        self.recording.native_automation.touch = Some(touch);
        if let Some((kind, action)) = proposal
            && let Some(id) = self.recording.native_automation.request.checked_add(1)
        {
            if let Some(touch) = self.recording.native_automation.touch.as_mut() {
                touch.in_flight = Some((id, kind));
            }
            self.recording.native_automation.request = id;
            if self.enqueue(Request::DeviceAutomationTake {
                request_id: id,
                scope,
                action,
            }) {
                changed = true;
            } else if let Some(touch) = self.recording.native_automation.touch.as_mut() {
                touch.in_flight = None;
            }
        }
        changed
    }
}
