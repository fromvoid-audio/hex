//! Auto Filter `NativeDeviceMetadata`, `NativeDeviceDefinition`, and response curve queries.

use super::{
    BINDINGS, COUNT, DESCRIPTORS, PreparedFilter, Settings, TYPE_ID, VERSION, parameter_index,
    runtime,
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, PreparedNativeProcessor,
    PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterSemantics, ParameterValue,
};

/// Built-in effect metadata and validated control-side construction.
pub struct FilterDefinition;

pub static DEFINITION: FilterDefinition = FilterDefinition;

impl FilterDefinition {
    /// Sealed inline preparation for track, source and bus effect chains.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedFilter, DeviceContractError> {
        state.require_asset_free_processing()?;
        if parameters.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut admitted = [false; COUNT];
        for &id in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, id)?;
            binding.semantics.validate(binding.descriptor)?;
            if !binding.declares_arrangement_automation() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            admitted[parameter_index(id)?] = true;
        }
        PreparedFilter::new(Settings::decode(state)?, rate, admitted)
    }
}

impl NativeDeviceMetadata for FilterDefinition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("filter")
    }
    fn state_version(&self) -> u32 {
        VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
        Ok(Some(self.descriptors()))
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(
            &BINDINGS,
            state,
            id,
            Settings::decode,
        )
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Settings::default_values()?.encode()
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Settings::decode(state)?.encode()
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(Settings::decode(state)?.read(parameter_index(id)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = Settings::decode(state)?;
        settings.write(parameter_index(id)?, value)?;
        settings.encode()
    }
}

impl NativeDeviceDefinition for FilterDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedFilter>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        Settings::decode(state)?;
        Ok(crate::parameter_binding::binding(&BINDINGS, parameter)
            .is_ok_and(|binding| binding.declares_arrangement_automation()))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        Settings::decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        Settings::decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

/// Static wet response before LFO and envelope modulation. Coordinates are
/// normalized across 20 Hz to the project rate's supported upper cutoff and
/// -48 to +48 dB. The provider's prepared kernel owns these response values.
pub fn response(
    state: &NativeDeviceState,
    rate: u32,
) -> Result<[[f32; 2]; 129], DeviceContractError> {
    modulated_response(state, rate, 0.0)
}

/// Live modulated wet response at `cutoff_octave_offset` octaves across all 10
/// Auto Filter modes (`#8951`). Coordinates match [`response`].
pub fn modulated_response(
    state: &NativeDeviceState,
    rate: u32,
    cutoff_octave_offset: f64,
) -> Result<[[f32; 2]; 129], DeviceContractError> {
    if !cutoff_octave_offset.is_finite() {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let prepared = FilterDefinition::prepare_owned(state, rate, &[])?;
    let upper = 20_000.0_f64.min(f64::from(rate) * 0.45);
    Ok(std::array::from_fn(|index| {
        let x = index as f64 / 128.0;
        let frequency = 20.0 * (upper / 20.0).powf(x);
        let magnitude = runtime::mode_magnitude_at_hz(&prepared, cutoff_octave_offset, frequency);
        let y = ((20.0 * magnitude.max(1e-6).log10() + 48.0) / 96.0).clamp(0.0, 1.0) as f32;
        [x as f32, y]
    }))
}
