//! `NativeEffectReference` and `NativeEffectDefinition` bindings.
use super::*;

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
        self.configuration().matches_prepared(node)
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
    pub(in super::super) fn configuration(&self) -> &Configuration {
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

impl Configuration {
    pub(in crate::plugin_effects) fn matches_prepared(
        &self,
        node: &hex_lattice::PreparedRuntimeInstance,
    ) -> bool {
        node.owner == self.identity.owner()
            && node.device_id == self.identity.device_id()
            && node.device_type == self.state.type_id()
            && node.sample_rate == self.sample_rate
            && matches!(&node.definition,
                Some(hex_lattice::PreparedProcessorFactory::Foreign(prepared)) if *prepared == self.prepared)
            && node
                .configuration
                .as_deref()
                .is_some_and(|state| self.matches_processing_state(state))
    }
}
