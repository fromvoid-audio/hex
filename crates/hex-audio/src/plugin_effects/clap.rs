//! A CLAP source owns its joining worker and one transferable callback. The
//! registry only borrows immutable configuration for exact graph preparation.
use super::*;
use crate::plugin_worker::ClapWorker;
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, PreparedProcessorFactory, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceTypeId, NativeDeviceMetadata, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_plugin_host::clap::InstalledClapEffect;
use hex_plugin_state::clap as codec;

pub struct ClapEffect {
    pub(super) configuration: Configuration,
    pub(crate) worker: ClapWorker,
    pub(crate) storage: NativeEffectStorage,
    callback: Option<NativeEffectCallback>,
}
impl ClapEffect {
    pub fn new(
        identity: ProcessorInstanceIdentity,
        effect: InstalledClapEffect,
    ) -> Result<Self, String> {
        let binding = effect.binding();
        if binding.instance != identity.device_id() {
            return Err("clap device identity differs".into());
        }
        let quantum = effect.quantum_frames();
        let bridge = u32::from(quantum) * 2;
        let reported = effect.tail_frames();
        let prepared = PreparedForeignProcessor::new(quantum, effect.latency_frames(), bridge)
            .and_then(|p| p.with_binding(binding))
            .map_err(|_| "invalid clap latency or binding")?
            .with_output_tail(hex_lattice::OutputTail::Finite {
                max_tail_frames: u64::from(reported) + u64::from(bridge),
            });
        let latency = prepared.total_latency_frames();
        if latency > hex_engine::compensation::MAX_COMPENSATION_FRAMES {
            return Err("clap latency exceeds graph limit".into());
        }
        let configuration = Configuration {
            identity,
            binding,
            sample_rate: effect.sample_rate(),
            state: effect.state().clone(),
            prepared,
            authored: Default::default(),
            dense_raw_id: None,
            manual_persistence: Default::default(),
            program_revision: std::num::NonZeroU64::new(binding.epoch)
                .ok_or("invalid clap source epoch")?,
            state_verifier: None,
        };
        let mut dry = Vec::new();
        dry.try_reserve_exact(latency as usize)
            .map_err(|_| "clap dry history unavailable")?;
        dry.resize(latency as usize, [0.0; 2]);
        let (worker, transport) = ClapWorker::start(effect)?;
        let storage = NativeEffectStorage {
            worker: worker
                .storage(&transport)
                .ok_or("clap worker inventory unavailable")?,
            dry_data_bytes: dry
                .capacity()
                .checked_mul(std::mem::size_of::<[f32; 2]>())
                .ok_or("clap dry storage overflow")?,
            source_metadata_data_bytes: std::mem::size_of::<Self>()
                + std::mem::size_of::<NativeEffectCallbackInner>(),
            canonical_state_data_bytes: 0,
            state_alias_handles: 2,
        };
        let callback = NativeEffectCallback::prepared_endpoint(
            configuration.clone(),
            EffectTransport::Ordinary(transport),
            crate::callback_clock::CallbackClock::prewarm_monotonic(),
            dry,
            tail::TailDrain::new(reported, latency),
        );
        Ok(Self {
            configuration,
            worker,
            storage,
            callback: Some(callback),
        })
    }
    pub(crate) fn loaned(&self) -> bool {
        self.callback.is_none()
    }
    pub(crate) fn matches_prepared(&self, node: &hex_lattice::PreparedRuntimeInstance) -> bool {
        self.configuration.matches_prepared(node)
    }
    pub fn prepared(&self) -> PreparedForeignProcessor {
        self.configuration.prepared
    }
    pub fn state(&self) -> &NativeDeviceState {
        &self.configuration.state
    }
    pub fn binding(&self) -> Binding {
        self.configuration.binding
    }
    pub fn identity(&self) -> ProcessorInstanceIdentity {
        self.configuration.identity
    }
    pub fn definition(&self) -> Result<ClapEffectDefinition<'_>, DeviceContractError> {
        ClapEffectDefinition::new([self])
    }
    pub fn matches_callback(&self, callback: &NativeEffectCallback) -> bool {
        matches!(&callback.inner.transport,EffectTransport::Ordinary(ordinary) if self.worker.owns_callback(ordinary))
    }
    pub fn loan(&mut self) -> Result<NativeEffectCallback, &'static str> {
        if self.worker.is_revoked() {
            return Err("clap worker revoked");
        }
        self.callback.take().ok_or("clap endpoint already loaned")
    }
    pub fn reunite(&mut self, callback: NativeEffectCallback) -> Result<(), NativeEffectCallback> {
        if self.callback.is_some() || !self.matches_callback(&callback) {
            return Err(callback);
        }
        self.callback = Some(callback);
        Ok(())
    }
    /// Release only after the actual callback returns. A premature request
    /// leaves the original owner available to accept the outstanding endpoint.
    pub fn into_worker(self) -> Result<ClapWorker, Box<Self>> {
        if self.callback.is_none() {
            return Err(Box::new(self));
        }
        Ok(self.worker)
    }
}

pub struct ClapEffectDefinition<'a>(pub(super) NativeEffectDefinition<'a>);
impl<'a> ClapEffectDefinition<'a> {
    pub fn new(
        effects: impl IntoIterator<Item = &'a ClapEffect>,
    ) -> Result<Self, DeviceContractError> {
        NativeEffectDefinition::new(&[])?
            .including_clap(effects)
            .map(Self)
    }
}
impl NativeDeviceMetadata for ClapEffectDefinition<'_> {
    fn type_id(&self) -> DeviceTypeId {
        codec::TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("clap")
    }
    fn state_version(&self) -> u32 {
        codec::STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        state.require_asset_free_processing()?;
        codec::decode(state).map_err(|_| DeviceContractError::MalformedState)?;
        Ok(state.clone())
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        _: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        self.migrate_state(state)?;
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.migrate_state(state)?;
        Err(DeviceContractError::UnknownParameter)
    }
}
impl NativeDeviceDefinition for ClapEffectDefinition<'_> {
    fn prepare_instance_state(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.migrate_state(state)?;
        match self
            .0
            .exact_configuration(identity, state, context.sample_rate)?
        {
            Some(effect) => effect.state.clone().with_host_metadata_from(state),
            None => Ok(state.clone()),
        }
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        self.migrate_state(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_runtime_factory(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Err(DeviceContractError::ForeignProcessingUnavailable)
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        self.0
            .prepare_instance_runtime_factory(identity, state, context)
    }
}
