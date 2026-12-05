use super::{
    FILTER_DELAY_STATE_VERSION, FILTER_DELAY_TYPE_ID, MAX_TAIL_SECONDS, RING_GUARD_FRAMES,
    STATE_WORDS,
    dsp::FilterDelayScalar,
    runtime::FilterDelayRuntime,
    settings::{BINDINGS, DESCRIPTORS, Settings, automation_supported, decode, encode},
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, OutputTail, OwnedProcessorRuntime,
    PreparedOwnedProcessorRuntime, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterSemantics, ParameterValue,
};
use std::sync::Arc;

pub struct FilterDelayDefinition;
pub static FILTER_DELAY_DEFINITION: FilterDelayDefinition = FilterDelayDefinition;

impl FilterDelayDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedFilterDelay, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = BINDINGS.iter().position(|b| b.descriptor.id == parameter) {
                admitted[index] = true;
            }
        }
        Ok(PreparedFilterDelay {
            settings,
            rate: sample_rate,
            admitted,
        })
    }
}

impl NativeDeviceMetadata for FilterDelayDefinition {
    fn type_id(&self) -> DeviceTypeId {
        FILTER_DELAY_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("filter delay")
    }
    fn state_version(&self) -> u32 {
        FILTER_DELAY_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl NativeDeviceDefinition for FilterDelayDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedFilterDelay>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(automation_supported(id))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        let factory = Self::prepare_owned(state, context.sample_rate, parameters)?;
        Ok(PreparedRuntimeDevice {
            matrix: StereoMatrix::identity(),
            processor: Some(PreparedProcessorFactory::Owned(Arc::new(factory))),
        })
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(PreparedProcessorFactory::Owned(Arc::new(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        ))))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedFilterDelay {
    settings: Settings,
    rate: u32,
    admitted: [bool; STATE_WORDS],
}

impl PreparedFilterDelay {
    fn ring_len(&self) -> usize {
        self.rate as usize + RING_GUARD_FRAMES
    }

    fn tail_limit(&self) -> u32 {
        self.rate.saturating_mul(MAX_TAIL_SECONDS)
    }

    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedOwnedProcessorRuntime for PreparedFilterDelay {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        self.supports(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.supports(id)
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        self.supports(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_pair_bytes(&self) -> usize {
        size_of::<FilterDelayRuntime>() + self.ring_len() * 2 * size_of::<[f32; 3]>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let length = self.ring_len();
        let alloc_ring = || -> Result<Vec<[f32; 3]>, DeviceContractError> {
            let mut ring = Vec::new();
            ring.try_reserve_exact(length)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            ring.resize(length, [0.0; 3]);
            Ok(ring)
        };
        let scalar = FilterDelayScalar::new(self.settings, self.rate, self.admitted)?;
        let runtime = FilterDelayRuntime::new(
            self.settings,
            self.rate,
            self.tail_limit(),
            alloc_ring()?,
            alloc_ring()?,
            scalar,
        );
        if runtime.fixed_storage_pair_bytes() != Some(self.declared_pair_bytes()) {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.tail_limit()),
        }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
}
