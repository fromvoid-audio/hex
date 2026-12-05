//! `CandidateRoot` forwarding API for native source capture and parameter operations.
use super::*;

impl CandidateRoot {
    pub(crate) fn drain_stopped_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .drain_stopped_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn reactivate_native_source(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.reactivate_native_source(binding);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }

    pub(crate) fn settle_native_latency(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.settle_native_latency(binding);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }
    pub(crate) fn native_source_parameter_edits(
        &self,
        binding: Binding,
    ) -> Result<
        Option<hex_plugin_host::protocol::ParameterEdits>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        // Admission owns the pending read or consumed receipt even if close races.
        self.0.eligible.native_parameter_edits(binding)
    }
    pub(crate) fn arm_native_editor_pcm(
        &self,
        binding: Binding,
        scope: std::num::NonZeroU64,
        touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
    ) -> Result<(hex_plugin_host::transport::EditorScope, u16), crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        let armed = self.0.eligible.arm_editor_pcm(binding, scope, touch)?;
        self.require_native_source_control_open()?;
        Ok(armed)
    }

    pub(crate) fn native_source_recovery_edits(
        &self,
        binding: Binding,
        flush_idle: bool,
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        self.0.eligible.native_recovery_edits(binding, flush_idle)
    }
    pub(crate) fn native_source_stopped_edits(
        &self,
        binding: Binding,
        recovery: bool,
    ) -> Result<crate::plugin_worker::StoppedEditProgress, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        self.0.eligible.native_stopped_edits(binding, recovery)
    }
    pub(crate) fn native_source_joined_idle_edits(
        &self,
        binding: Binding,
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.native_joined_idle_edits(binding)
    }
    pub(crate) fn native_source_parameter_values(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_worker::NativeParameterValues, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.native_parameter_values(binding)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn native_parameter_hold(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.native_parameter_hold(binding, command)
    }

    pub(crate) fn native_parameter_hold_with_before<T>(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .native_parameter_hold_with_before(binding, command, before_publish)
    }
    pub(crate) fn native_parameter_change_with_before<T>(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .native_parameter_change_with_before(binding, id, normalized, before_publish)
    }
    pub(crate) fn begin_native_parameter_change(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        idle: bool,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterChange,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_native_parameter_change(binding, id, normalized, idle)
    }
    pub(crate) fn withdraw_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .withdraw_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn poll_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_guarded_editor_write(
        &self,
        binding: Binding,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.begin_guarded_editor_write(
            binding,
            expected_editor_admission,
            points,
            after,
        )
    }
    pub(crate) fn poll_guarded_editor_write(
        &self,
        binding: Binding,
        token: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.poll_guarded_editor_write(binding, token)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_native_controller_query(
        &self,
        binding: Binding,
        query: impl Into<hex_plugin_host::protocol::ControllerRequest>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_native_controller_query(binding, query)
    }
    pub(crate) fn poll_native_controller_query(
        &self,
        binding: Binding,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerControllerProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_native_controller_query(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_live_native_capture(
        &self,
        binding: Binding,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.begin_live_native_capture(binding)
    }
    pub(crate) fn begin_capture_after_guarded_write(
        &self,
        binding: Binding,
        input: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_capture_after_guarded_write(input),
                Owner::Loaned(owner) => owner.begin_capture_after_guarded_write(input),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            },
            || {},
            "native guarded capture was not admitted",
        )
    }
    pub(crate) fn poll_capture_after_guarded_write(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerGuardedCaptureProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(owner) => owner.poll_capture_after_guarded_write(request),
                Owner::Loaned(owner) => owner.poll_capture_after_guarded_write(request),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn observe_guarded_capture_input(
        &self,
        binding: Binding,
        fact: &NativeWorkerStateAfterGuardedWrite,
    ) -> Result<
        Option<hex_plugin_host::transport::ParameterInputSource>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(owner) => Ok(owner.observe_guarded_capture_input(fact)),
                Owner::Loaned(owner) => Ok(owner.observe_guarded_capture_input(fact)),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn poll_live_native_capture(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerCaptureProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.poll_live_native_capture(binding, request)?;
        // Constructor close precedes eligible-bank close. Recheck this outer
        // gate too; copied result destruction occurs after its lock is gone.
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_capture_after_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_capture_after_parameter(binding, input)
    }
    pub(crate) fn begin_capture_after_idle_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_capture_after_idle_parameter(binding, input)
    }
    pub(crate) fn poll_capture_after_parameter(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<
        crate::plugin_worker::NativeWorkerSequencedCaptureProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_capture_after_parameter(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn sequenced_capture_is_current(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .sequenced_capture_is_current(binding, fact)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn observe_sequenced_capture_input(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<
        Option<hex_plugin_host::transport::ParameterInputSource>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .observe_sequenced_capture_input(binding, fact)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn flush_native_source_parameters(
        &self,
        binding: Binding,
        parameters: &hex_plugin_host::transport::Parameters,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<
        Option<hex_plugin_host::protocol::FlushedParameters>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .flush_native_parameters(binding, parameters, is_cancelled);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }
    pub(crate) fn capture_native_source_state(
        &self,
        binding: Binding,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<NativeDeviceState>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.capture_native_source(binding, is_cancelled);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }
}
