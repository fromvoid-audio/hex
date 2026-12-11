//! `NativeEffect` runtime handle operations.
use super::*;

impl NativeEffect {
    pub(crate) fn parameter_hold(
        &mut self,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, NativeControlError> {
        self.callback
            .inner
            .configuration
            .admit_parameter_hold(&command)?;
        self.inner.worker.parameter_hold_on_control(command)
    }
    pub(crate) fn parameter_hold_with_before<T>(
        &mut self,
        command: NativeParameterHold<'_>,
        before_publish: impl FnOnce(&NativeWorkerParameterChange) -> Result<T, NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), NativeControlError> {
        self.callback
            .inner
            .configuration
            .admit_parameter_hold(&command)?;
        self.inner
            .worker
            .parameter_hold_with_before(command, true, before_publish)
    }
    pub(crate) fn parameter_change_with_before<T>(
        &mut self,
        id: u32,
        normalized: f64,
        before_publish: impl FnOnce(&NativeWorkerParameterChange) -> Result<T, NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), NativeControlError> {
        self.callback
            .inner
            .configuration
            .admit_parameter_input(id)?;
        self.inner
            .worker
            .parameter_change_with_before(id, normalized, true, before_publish)
    }
    pub(crate) fn begin_parameter_change(
        &mut self,
        id: u32,
        normalized: f64,
        idle: bool,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterChange, NativeControlError> {
        self.callback
            .inner
            .configuration
            .admit_parameter_input(id)?;
        self.inner
            .worker
            .begin_parameter_change(id, normalized, idle)
    }
    pub(crate) fn withdraw_parameter_change(
        &mut self,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<bool, NativeControlError> {
        self.inner
            .worker
            .withdraw_parameter_change_on_control(request)
    }
    pub(crate) fn poll_parameter_change(
        &mut self,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterProgress, NativeControlError> {
        self.inner.worker.poll_parameter_change_on_control(request)
    }
    pub(crate) fn drain_stopped_parameter_change(
        &mut self,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterProgress, NativeControlError> {
        self.inner
            .worker
            .drain_stopped_parameter_change_on_control(request)
    }
    pub(crate) fn parameter_change_pending(&self) -> Result<bool, NativeControlError> {
        self.inner.worker.parameter_change_pending_on_control()
    }
    pub(crate) fn begin_guarded_editor_write(
        &mut self,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, NativeControlError> {
        for &(id, _) in points {
            self.callback
                .inner
                .configuration
                .admit_parameter_input(id)?;
        }
        self.inner
            .worker
            .begin_guarded_editor_write_after(expected_editor_admission, points, after)
    }
    pub(crate) fn poll_guarded_editor_write(
        &mut self,
        token: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, NativeControlError> {
        self.inner
            .worker
            .poll_guarded_editor_write_on_control(token)
    }
    pub(crate) fn begin_capture_after_guarded_write(
        &mut self,
        input: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerCapture, NativeControlError> {
        self.inner
            .worker
            .begin_state_capture_after_guarded_write_on_control(input)
    }
    pub(crate) fn poll_capture_after_guarded_write(
        &mut self,
        input: &NativeWorkerCapture,
    ) -> Result<NativeWorkerGuardedCaptureProgress, NativeControlError> {
        self.inner
            .worker
            .poll_state_capture_after_guarded_write_on_control(input)
    }
    pub(crate) fn observe_guarded_capture_input(
        &self,
        fact: &NativeWorkerStateAfterGuardedWrite,
    ) -> Option<hex_plugin_host::transport::ParameterInputSource> {
        self.inner
            .worker
            .observe_guarded_capture_input_on_control(fact)
    }
    pub(crate) fn begin_controller_query(
        &mut self,
        query: hex_plugin_host::protocol::ControllerRequest,
    ) -> Result<NativeWorkerControllerQuery, NativeControlError> {
        self.inner.worker.begin_controller_query_on_control(query)
    }
    pub(crate) fn poll_controller_query(
        &mut self,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerControllerProgress, NativeControlError> {
        self.inner.worker.poll_controller_query_on_control(request)
    }
    pub(crate) fn parameter_values(
        &self,
    ) -> Result<crate::plugin_worker::NativeParameterValues, NativeControlError> {
        self.inner.worker.parameter_values_on_control()
    }
    pub(crate) fn arm_editor_pcm(
        &mut self,
        scope: std::num::NonZeroU64,
        touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
    ) -> Result<(hex_plugin_host::transport::EditorScope, u16), NativeControlError> {
        arm_editor(
            &mut self.inner.worker,
            &self.callback.inner.configuration,
            scope,
            touch,
        )
    }

    pub(crate) fn poll_parameter_edits(
        &mut self,
    ) -> Result<Option<hex_plugin_host::protocol::ParameterEdits>, NativeControlError> {
        self.inner.worker.poll_parameter_edits_on_control()
    }
    pub(crate) fn poll_recovery_edits(
        &mut self,
        flush_idle: bool,
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, NativeControlError> {
        self.inner.worker.poll_recovery_edits_on_control(flush_idle)
    }
    pub(crate) fn poll_stopped_edits(
        &mut self,
        recovery: bool,
    ) -> Result<crate::plugin_worker::StoppedEditProgress, NativeControlError> {
        self.inner.worker.poll_stopped_edits_on_control(recovery)
    }
    pub(crate) fn poll_joined_idle_edits(
        &mut self,
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, NativeControlError> {
        self.inner.worker.poll_joined_idle_edits_on_control()
    }
    pub(crate) fn edit_read_mode(&self) -> Result<Option<bool>, NativeControlError> {
        self.inner.worker.edit_read_mode_on_control()
    }
    pub(crate) fn transport_is_live_on_control(&self) -> bool {
        self.inner.worker.transport_is_live_on_control()
    }
    pub(crate) fn revoke_retiring_edits(&self) {
        self.inner.worker.revoke_on_control();
    }
    pub(crate) fn poll_sealed_edits(
        &mut self,
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, NativeControlError> {
        self.inner.worker.poll_sealed_edits_on_control()
    }
    pub(crate) fn begin_state_capture(
        &mut self,
    ) -> Result<NativeWorkerCapture, NativeControlError> {
        self.inner.worker.begin_state_capture_on_control()
    }
    pub(crate) fn poll_state_capture(
        &mut self,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerCaptureProgress, NativeControlError> {
        self.inner.worker.poll_state_capture_on_control(request)
    }
    pub(crate) fn begin_capture_after_parameter(
        &mut self,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, NativeControlError> {
        self.inner
            .worker
            .begin_state_capture_after_parameter_on_control(input)
    }
    pub(crate) fn begin_capture_after_idle_parameter(
        &mut self,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, NativeControlError> {
        self.inner
            .worker
            .begin_state_capture_after_idle_parameter_on_control(input)
    }
    pub(crate) fn poll_capture_after_parameter(
        &mut self,
        request: &NativeWorkerCapture,
    ) -> Result<crate::plugin_worker::NativeWorkerSequencedCaptureProgress, NativeControlError>
    {
        self.inner
            .worker
            .poll_state_capture_after_parameter_on_control(request)
    }
    pub(crate) fn sequenced_capture_is_current(
        &self,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<bool, NativeControlError> {
        self.inner
            .worker
            .sequenced_capture_is_current_on_control(fact)
    }
    pub(crate) fn observe_sequenced_capture_input(
        &self,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<Option<hex_plugin_host::transport::ParameterInputSource>, NativeControlError> {
        self.inner
            .worker
            .observe_sequenced_capture_input_on_control(fact)
    }
    pub(crate) fn loan_on_control(
        self,
    ) -> Result<(NativeEffectControl, NativeEffectCallback), Self> {
        // Physical return preserves custody, not processing eligibility. Stop
        // and rejected delivery revoke this exact transport permanently; only
        // retained native quiescence/resume can construct a fresh paired epoch.
        if self.callback.inner.transport.is_revoked() {
            return Err(self);
        }
        let Some(storage) = self.constructor_storage_on_control() else {
            return Err(self);
        };
        let NativeEffectInner {
            worker,
            source_metadata,
            state_authority,
            canonical_state_data_bytes: _,
        } = *self.inner;
        let control = NativeEffectControl {
            inner: Box::new(NativeEffectControlInner {
                configuration: self.callback.inner.configuration.clone(),
                worker,
                storage,
                source_metadata,
                state_authority,
            }),
        };
        Ok((control, self.callback))
    }
}
