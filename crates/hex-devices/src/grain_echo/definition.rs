use super::{
    COUNT, TAIL_SECONDS, TYPE_ID, VERSION,
    runtime::GrainEchoRuntime,
    settings::{BINDINGS, DESCRIPTORS, Settings, decode, encode, initial, parameter},
};
use crate::parameter_binding::binding;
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

pub struct GrainEchoDefinition;
pub static DEFINITION: GrainEchoDefinition = GrainEchoDefinition;

impl GrainEchoDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedGrainEcho, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; COUNT];
        for &id in parameters {
            let slot = DESCRIPTORS
                .binary_search_by_key(&id, |d| d.id)
                .map_err(|_| DeviceContractError::UnknownParameter)?;
            admitted[slot] = true;
        }
        Ok(PreparedGrainEcho {
            settings,
            rate: sample_rate,
            admitted,
        })
    }
}

impl NativeDeviceMetadata for GrainEchoDefinition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("grain echo")
    }
    fn state_version(&self) -> u32 {
        VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        initial()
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
        Ok(binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        binding(&BINDINGS, id)?;
        let settings = decode(state)?;
        Ok(id != parameter::TIME || settings.grid == 0)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl NativeDeviceDefinition for GrainEchoDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedGrainEcho>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(binding(&BINDINGS, id).is_ok())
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
pub struct PreparedGrainEcho {
    settings: Settings,
    rate: u32,
    admitted: [bool; COUNT],
}

impl PreparedGrainEcho {
    // 3 s base + 400 ms scatter + at most 80 ms * (8x - 1) before
    // the center of a pitched grain, with interpolation guard frames.
    fn ring_len(&self) -> usize {
        self.rate as usize * 4 + 4
    }

    fn tail_limit(&self) -> u32 {
        self.rate.saturating_mul(TAIL_SECONDS)
    }

    fn admitted_index(&self, id: ParameterId) -> Option<usize> {
        DESCRIPTORS
            .binary_search_by_key(&id, |d| d.id)
            .ok()
            .filter(|&i| self.admitted[i])
    }
}

impl PreparedOwnedProcessorRuntime for PreparedGrainEcho {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        self.admitted_index(id).map(|i| DESCRIPTORS[i])
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.admitted_index(id).is_some()
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        self.admitted_index(id).map(|i| BINDINGS[i].semantics)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_pair_bytes(&self) -> usize {
        size_of::<GrainEchoRuntime>() + self.ring_len() * 2 * size_of::<hex_lattice::StereoFrame>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let runtime =
            GrainEchoRuntime::new(self.settings, self.rate, self.admitted, self.ring_len())?;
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
