//! Original worker custody while its unique callback is loaned through Root's
//! existing carrier. There is no public constructor, clone or worker extraction.
use super::*;
use crate::plugin_worker::{
    NativeParameterHold, NativeWorkerCapture, NativeWorkerCaptureProgress,
    NativeWorkerControllerProgress, NativeWorkerControllerQuery,
    NativeWorkerGuardedCaptureProgress, NativeWorkerGuardedEditorWriteProgress,
    NativeWorkerParameterChange, NativeWorkerStateAfterGuardedWrite,
};

use crate::prepared::NativeControlError;

fn arm_editor(
    worker: &mut NativeWorker,
    configuration: &Configuration,
    scope: std::num::NonZeroU64,
    touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
) -> Result<(hex_plugin_host::transport::EditorScope, u16), NativeControlError> {
    use crate::foreign_parameter_delivery::editor::TouchAdmission;
    use hex_plugin_host::protocol::{EditorTouchPlan, EditorTouchPlanSet};

    if touch.is_some() && configuration.dense_raw_id.is_some() {
        return Err(NativeControlError::failed(
            "vst3 editor touch needs a source without dense modulation",
        ));
    }
    let armed = match touch {
        None => worker.arm_editor_pcm_on_control(scope),
        Some(TouchAdmission::Single(touch)) => {
            worker.arm_editor_touch_on_control(EditorTouchPlan {
                scope,
                parameter: touch.parameter,
                reading: touch.reading,
                base: touch.base,
            })
        }
        Some(TouchAdmission::Group(targets)) => {
            // A reading target uses either its authored curve or the exact
            // prepared constant Base point. Neither adds a restore event.
            if targets.iter().any(|target| {
                !target.reading
                    || !configuration
                        .authored
                        .parameters()
                        .iter()
                        .any(|capability| {
                            capability.id == target.parameter
                                && capability.normalized_base_bits == target.base.to_bits()
                        })
            }) {
                return Err(NativeControlError::failed(
                    "vst3 editor group has no prepared restoration for every target",
                ));
            }
            let plan = EditorTouchPlanSet::new(scope, targets).map_err(|_| {
                NativeControlError::failed("vst3 editor group targets differ or exceed their bound")
            })?;
            worker.arm_editor_group_touch_on_control(plan)
        }
    };
    armed
        .map(|armed| (armed, worker.quantum_frames()))
        .map_err(|error| NativeControlError::failed(error.message()))
}

impl Configuration {
    fn admit_parameter_input(&self, id: u32) -> Result<(), NativeControlError> {
        if self.dense_raw_id == Some(id) {
            return Err(NativeControlError::failed(
                "vst3 parameter is owned by its dense modulation lane",
            ));
        }
        Ok(())
    }

    fn admit_parameter_hold(
        &self,
        command: &NativeParameterHold<'_>,
    ) -> Result<(), NativeControlError> {
        if let NativeParameterHold::Begin { id, .. } = command {
            self.admit_parameter_input(*id)?;
        }
        Ok(())
    }
}

pub(super) struct NativeEffectControlInner {
    worker: NativeWorker,
    pub(super) configuration: Configuration,
    storage: NativeEffectStorage,
    source_metadata: EffectSourceMetadata,
    pub(super) state_authority: hex_lattice_contract::Vst3StateAuthority,
}

pub(crate) struct NativeEffectControl {
    pub(super) inner: Box<NativeEffectControlInner>,
}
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
            source_metadata,
            state_authority,
            ..
        } = *self.inner;
        callback.inner.configuration.program_revision = configuration.program_revision;
        callback.inner.configuration.authored = configuration.authored;
        callback.inner.configuration.manual_persistence = configuration.manual_persistence;
        Ok(NativeEffect {
            inner: Box::new(NativeEffectInner {
                worker,
                source_metadata,
                state_authority,
            }),
            callback,
        })
    }
}

pub(crate) enum NativeEffectReference<'a> {
    Unsplit(&'a NativeEffect),
    Loaned(&'a NativeEffectControl),
}
impl NativeEffectReference<'_> {
    pub(crate) fn prepared(&self) -> PreparedForeignProcessor {
        self.configuration().prepared
    }
    pub(crate) fn received_program_on_control(
        &self,
    ) -> Option<crate::plugin_worker::ReceivedProgram> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.received_program_on_control(),
            Self::Loaned(control) => control.inner.worker.received_program_on_control(),
        }
    }
    pub(crate) fn program_frontier_on_control(&self) -> hex_engine::ForeignProgramFrontier {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.program_frontier_on_control(),
            Self::Loaned(control) => control.inner.worker.program_frontier_on_control(),
        }
    }
    pub(crate) fn quantum_observation_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::QuantumObservation> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.quantum_observation_on_control(),
            Self::Loaned(control) => control.inner.worker.quantum_observation_on_control(),
        }
    }
    pub(crate) fn committed_quantum_on_control(
        &self,
    ) -> Option<crate::plugin_worker::CommittedQuantum> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.committed_quantum_on_control(),
            Self::Loaned(control) => control.inner.worker.committed_quantum_on_control(),
        }
    }
    pub(crate) fn processed_program_on_control(
        &self,
    ) -> Option<crate::plugin_worker::ReceivedProgram> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.processed_program_on_control(),
            Self::Loaned(control) => control.inner.worker.processed_program_on_control(),
        }
    }
    pub(crate) fn source_metadata(&self) -> &EffectSourceMetadata {
        match self {
            Self::Unsplit(effect) => &effect.inner.source_metadata,
            Self::Loaned(control) => &control.inner.source_metadata,
        }
    }
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn completed_blocks_on_control(&self) -> u64 {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.published_blocks_on_control(),
            Self::Loaned(control) => control.inner.worker.published_blocks_on_control(),
        }
    }
    pub(crate) fn transport_is_live_on_control(&self) -> bool {
        match self {
            Self::Unsplit(effect) => !effect.callback.inner.transport.is_revoked(),
            Self::Loaned(control) => control.transport_is_live_on_control(),
        }
    }
    pub(crate) fn revoked_for_stop_on_control(&self) -> bool {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.revoked_for_stop_on_control(),
            Self::Loaned(control) => control.inner.worker.revoked_for_stop_on_control(),
        }
    }
    pub(crate) fn take_failure_diagnostic_on_control(&self) -> Option<String> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.take_failure_diagnostic_on_control(),
            Self::Loaned(control) => control.inner.worker.take_failure_diagnostic_on_control(),
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn take_slow_exchange_on_control(
        &self,
    ) -> Option<crate::plugin_worker::SlowPluginExchange> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.take_slow_exchange_on_control(),
            Self::Loaned(control) => control.inner.worker.take_slow_exchange_on_control(),
        }
    }
    pub(crate) fn take_concealed_output_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::ConcealedOutput> {
        match self {
            Self::Unsplit(effect) => effect.inner.worker.take_concealed_output_on_control(),
            Self::Loaned(control) => control.inner.worker.take_concealed_output_on_control(),
        }
    }
    pub(crate) fn matches_prepared(&self, node: &hex_lattice::PreparedRuntimeInstance) -> bool {
        let config = self.configuration();
        node.owner == config.identity.owner()
            && node.device_id == config.identity.device_id()
            && node.device_type == config.state.type_id()
            && node.sample_rate == config.sample_rate
            && matches!(&node.definition,
                Some(hex_lattice::PreparedProcessorFactory::Foreign(prepared)) if *prepared == config.prepared)
            && node
                .configuration
                .as_deref()
                .is_some_and(|state| config.matches_processing_state(state))
    }
    pub(crate) fn binding(&self) -> Binding {
        self.configuration().binding
    }
    pub(crate) fn matches_canonical_state(&self, state: &NativeDeviceState) -> bool {
        self.configuration().state.processing_eq(state)
    }
    pub(crate) fn profile(&self) -> PluginProfile {
        if self.configuration().prepared.is_instrument_profile() {
            PluginProfile::Instrument
        } else {
            PluginProfile::Effect
        }
    }
    pub(crate) fn identity(&self) -> ProcessorInstanceIdentity {
        self.configuration().identity
    }
    pub(super) fn configuration(&self) -> &Configuration {
        match self {
            Self::Unsplit(effect) => &effect.callback.inner.configuration,
            Self::Loaned(control) => &control.inner.configuration,
        }
    }
}
impl<'a> NativeEffectDefinition<'a> {
    pub(crate) fn from_root_sources(
        sources: impl IntoIterator<Item = NativeEffectReference<'a>>,
    ) -> Result<Self, DeviceContractError> {
        Self::from_selected(sources.into_iter().map(|source| match source {
            NativeEffectReference::Unsplit(effect) => (
                &effect.callback.inner.configuration,
                effect.callback.matches_worker(&effect.inner.worker),
            ),
            NativeEffectReference::Loaned(control) => (
                &control.inner.configuration,
                control.inner.worker.binding() == control.binding(),
            ),
        }))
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
