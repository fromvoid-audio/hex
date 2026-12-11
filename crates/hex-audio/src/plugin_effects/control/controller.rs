//! `NativeEffectControl` editor, capture, parameter, and latency operations.
use super::*;

impl NativeEffectControl {
    pub(crate) fn reserve_program_revision_on_control(
        &mut self,
    ) -> Result<std::num::NonZeroU64, &'static str> {
        self.inner
            .configuration
            .reserve_program_revision_on_control()
    }

    pub(crate) fn parameter_hold(
        &mut self,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, NativeControlError> {
        self.inner.configuration.admit_parameter_hold(&command)?;
        self.inner.worker.parameter_hold_on_control(command)
    }
    pub(crate) fn parameter_hold_with_before<T>(
        &mut self,
        command: NativeParameterHold<'_>,
        before_publish: impl FnOnce(&NativeWorkerParameterChange) -> Result<T, NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), NativeControlError> {
        self.inner.configuration.admit_parameter_hold(&command)?;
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
        self.inner.configuration.admit_parameter_input(id)?;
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
        self.inner.configuration.admit_parameter_input(id)?;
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
    pub(crate) fn begin_guarded_editor_write(
        &mut self,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, NativeControlError> {
        for &(id, _) in points {
            self.inner.configuration.admit_parameter_input(id)?;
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
            &self.inner.configuration,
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
    pub(crate) fn transport_is_live_on_control(&self) -> bool {
        self.inner.worker.transport_is_live_on_control()
    }
    pub(crate) fn binding(&self) -> Binding {
        self.inner.configuration.binding
    }
    pub(crate) fn identity(&self) -> ProcessorInstanceIdentity {
        self.inner.configuration.identity
    }
    pub(crate) fn prepared(&self) -> PreparedForeignProcessor {
        self.inner.configuration.prepared
    }
    pub(crate) fn configuration(&self) -> &NativeDeviceState {
        &self.inner.configuration.state
    }
    pub(crate) fn storage(&self) -> NativeEffectStorage {
        self.inner.storage
    }
    pub(crate) fn constructor_storage_on_control(&self) -> Option<NativeEffectStorage> {
        // Only loan_on_control constructs this unique control, after inspecting
        // the original paired callback. Its backing cannot resize while loaned;
        // no worker extraction or source handoff is exposed from this owner.
        (self.inner.worker.retains_original_source_on_control()
            && self.inner.worker.binding() == self.binding()
            && self.inner.worker.quantum_frames() == self.prepared().quantum_frames())
        .then_some(self.inner.storage)
    }
    pub(crate) fn matches_callback(&self, callback: &NativeEffectCallback) -> bool {
        callback.matches_worker(&self.inner.worker)
            && callback.binding() == self.binding()
            && callback.identity() == self.identity()
            && callback.inner.configuration.state_verifier
                == self.inner.configuration.state_verifier
    }
    pub(crate) fn reunite(
        self,
        mut callback: NativeEffectCallback,
    ) -> Result<NativeEffect, (Self, NativeEffectCallback)> {
        if !self.matches_callback(&callback) {
            return Err((self, callback));
        }
        let NativeEffectControlInner {
            worker,
            configuration,
            storage,
            source_metadata,
            state_authority,
        } = *self.inner;
        callback.inner.configuration.program_revision = configuration.program_revision;
        callback.inner.configuration.authored = configuration.authored;
        callback.inner.configuration.manual_persistence = configuration.manual_persistence;
        Ok(NativeEffect {
            inner: Box::new(NativeEffectInner {
                worker,
                source_metadata,
                state_authority,
                canonical_state_data_bytes: storage.canonical_state_data_bytes,
            }),
            callback,
        })
    }
}

impl NativeEffectControl {
    pub(crate) fn matches_constructor_bases(&self, facts: &CapturedCanonicalBases) -> bool {
        super::parameter_extension::matches_constructor(&self.inner.configuration, facts)
    }

    pub(crate) fn begin_parameter_extension(
        &mut self,
        class: hex_plugin_state::ClassId,
        id: u32,
        steps: u32,
        query: hex_plugin_host::protocol::ParameterPageQuery,
    ) -> Result<NativeWorkerControllerQuery, NativeControlError> {
        self.inner
            .worker
            .begin_authored_parameter_extension_on_control(class, id, steps, query)
    }
    pub(crate) fn complete_parameter_extension(
        &mut self,
        token: &NativeWorkerControllerQuery,
        facts: Option<&CapturedCanonicalBases>,
    ) -> Result<crate::plugin_worker::NativeWorkerAuthoredParameterProgress, NativeControlError>
    {
        let progress = self
            .inner
            .worker
            .poll_authored_parameter_extension_on_control(token)?;
        if let (
            crate::plugin_worker::NativeWorkerAuthoredParameterProgress::Armed {
                id, steps, ..
            },
            Some(facts),
        ) = (progress, facts)
        {
            let next =
                super::parameter_extension::extended(&self.inner.configuration, facts, id, steps)
                    .map_err(NativeControlError::failed)?;
            self.inner
                .configuration
                .reserve_program_revision_on_control()
                .map_err(NativeControlError::failed)?;
            self.inner.source_metadata.authored_bases = super::parameter_extension::bases(&next);
            self.inner.configuration.authored = next;
        }
        Ok(progress)
    }
}

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    impl NativeEffect {
        pub(crate) fn pending_edit_result_nonempty_for_test(&self) -> Option<bool> {
            self.inner.worker.pending_edit_result_nonempty_for_test()
        }
    }

    #[cfg(test)]
    impl NativeEffectControl {
        pub(crate) fn pending_edit_result_nonempty_for_test(&self) -> Option<bool> {
            self.inner.worker.pending_edit_result_nonempty_for_test()
        }

        #[cfg(feature = "allocation-probe")]
        pub(crate) fn test_published_blocks(&self) -> u64 {
            self.inner.worker.published_blocks_on_control()
        }
    }
}
