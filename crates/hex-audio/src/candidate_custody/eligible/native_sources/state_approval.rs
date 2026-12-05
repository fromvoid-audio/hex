//! Captured-state provenance uses the original source's existing control custody.
use super::*;
use crate::plugin_effects::manual_base_capture::CompletedManualBase;

impl CandidateRoot {
    pub(crate) fn try_native_source_approves_captured_state(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.try_with_native_source_endpoint(binding, |_, source| {
            source.approves_captured_state_on_control(state)
        })
    }
    pub(crate) fn approve_native_sequenced_capture(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<NativeDeviceState, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_native_source_control_open()?;
        let state = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(effect) => effect.approve_sequenced_capture_on_control(fact),
                Owner::Loaned(control) => control.approve_sequenced_capture_on_control(fact),
                _ => Err(NativeControlError::failed(
                    "native captured state source is unavailable",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(state)
    }

    pub(crate) fn approve_native_guarded_capture(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterGuardedWrite,
    ) -> Result<NativeDeviceState, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_native_source_control_open()?;
        let state = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(owner) => owner
                    .approve_guarded_capture_on_control(fact)
                    .map_err(NativeControlError::failed),
                Owner::Loaned(owner) => owner
                    .approve_guarded_capture_on_control(fact)
                    .map_err(NativeControlError::failed),
                _ => Err(NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(state)
    }

    pub(crate) fn approve_native_canonical_processing(
        &self,
        facts: &crate::plugin_effects::CapturedCanonicalBases,
    ) -> Result<NativeDeviceState, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_native_source_control_open()?;
        let state = self
            .0
            .eligible
            .with_live_capture(facts.binding(), |owner| match owner {
                Owner::Effect(effect) => effect
                    .approve_canonical_processing_on_control(facts)
                    .map_err(NativeControlError::failed),
                Owner::Loaned(control) => control
                    .approve_canonical_processing_on_control(facts)
                    .map_err(NativeControlError::failed),
                _ => Err(NativeControlError::failed(
                    "native processing approval source is unavailable",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(state)
    }

    pub(crate) fn native_source_approves_processing_state(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Option<bool> {
        self.with_native_source_endpoint(binding, |_, source| {
            source.approves_processing_state_on_control(state)
        })
    }
    pub(crate) fn approve_native_manual_base(
        &self,
        captured: &CompletedManualBase,
    ) -> Result<NativeDeviceState, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_native_source_control_open()?;
        let state = self
            .0
            .eligible
            .with_live_capture(captured.binding(), |owner| match owner {
                Owner::Effect(effect) => effect
                    .approve_manual_base_on_control(captured)
                    .map_err(NativeControlError::failed),
                Owner::Loaned(control) => control
                    .approve_manual_base_on_control(captured)
                    .map_err(NativeControlError::failed),
                _ => Err(NativeControlError::failed(
                    "native captured state source is unavailable",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(state)
    }

    pub(crate) fn native_source_approves_captured_state(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Option<bool> {
        self.with_native_source_endpoint(binding, |_, source| {
            source.approves_captured_state_on_control(state)
        })
    }
}
