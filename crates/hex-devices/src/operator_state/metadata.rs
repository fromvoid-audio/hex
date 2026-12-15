//! Control metadata, state migration, and parameter read/patch dispatch for Operator.
use super::{
    MOD_MATRIX_STATE_VERSION, OPERATOR_STATE_VERSION, OPERATOR_TYPE_ID, OperatorSettings,
    algorithms, automation,
    descriptors::{OperatorRoutingPreset, PARAMETERS, parameter_index, waveform_index},
    mod_matrix, parameter,
};
use crate::{fm4::OPERATORS, operator_waveform::OperatorWaveform};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};

/// Generic Operator control metadata and shared analytic instrument definition.
#[derive(Clone, Copy, Debug, Default)]
pub struct OperatorMetadata;
pub static OPERATOR_METADATA: OperatorMetadata = OperatorMetadata;

impl hex_lattice::InstrumentControlModel for OperatorMetadata {
    fn control_values(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterValue>, DeviceContractError> {
        let settings = OperatorSettings::from_state(state)?;
        PARAMETERS
            .iter()
            .map(|d| read_parameter_from_settings(&settings, d.id))
            .collect()
    }
}

impl NativeDeviceMetadata for OperatorMetadata {
    fn type_id(&self) -> DeviceTypeId {
        OPERATOR_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("vector")
    }
    fn state_version(&self) -> u32 {
        OPERATOR_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &PARAMETERS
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
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        OperatorSettings::from_state(state)?;
        Ok(automation::parameter_semantics(parameter))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        OperatorSettings::defaults().to_state()
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        decode_migrated_settings(state)?.to_state()
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        read_parameter_from_settings(&OperatorSettings::from_state(state)?, parameter)
    }
    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let settings = OperatorSettings::from_state(state)?;
        if !settings.global.active
            && ((601..=607).contains(&parameter.value())
                || (620..=639).contains(&parameter.value()))
        {
            return Ok(false);
        }
        if let Some(index) = OperatorSettings::feedback_index(parameter) {
            return Ok(settings.feedback_enabled(index));
        }
        let descriptor = PARAMETERS
            .iter()
            .find(|descriptor| descriptor.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(read_parameter_from_settings(&settings, parameter)?)?;
        Ok(true)
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let descriptor = PARAMETERS
            .iter()
            .find(|descriptor| descriptor.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(value)?;
        let mut settings = OperatorSettings::from_state(state)?;
        apply_parameter_to_settings(&mut settings, parameter, value)?;
        settings.to_state()
    }
    fn patch_parameters(
        &self,
        state: &NativeDeviceState,
        snapshot: &hex_lattice_contract::DeviceParameterSnapshot,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = decode_migrated_settings(state)?;
        // Validate every entry and access rule before mutating settings so any
        // error rejects atomically without partially transforming state.
        for &(parameter, value) in snapshot.entries() {
            let descriptor = PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter)
                .ok_or(DeviceContractError::UnknownParameter)?;
            descriptor.validate(value)?;
            if automation::parameter_semantics(parameter).is_some_and(|semantics| {
                semantics.access == hex_lattice_contract::ParameterAccess::ReadOnly
            }) {
                return Err(DeviceContractError::InvalidParameterValue);
            }
        }
        for &(parameter, value) in snapshot.entries() {
            apply_parameter_to_settings(&mut settings, parameter, value)?;
        }
        settings.to_state()?.with_host_metadata_from(state)
    }
}

fn decode_migrated_settings(
    state: &NativeDeviceState,
) -> Result<OperatorSettings, DeviceContractError> {
    let mut settings = OperatorSettings::from_state(state)?;
    if state.state_version() < MOD_MATRIX_STATE_VERSION {
        let legacy_quality_disabled = !settings.global.interpolation || !settings.global.antialias;
        settings.global.interpolation = true;
        settings.global.antialias = true;
        settings.mod_matrix =
            mod_matrix::ModMatrix::migrate_from_settings(&settings, legacy_quality_disabled);
    }
    Ok(settings)
}

fn read_parameter_from_settings(
    settings: &OperatorSettings,
    parameter: ParameterId,
) -> Result<ParameterValue, DeviceContractError> {
    if let Some(value) = settings.lfo_ext.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.osc_env_shape.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter_shaper.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter_env.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_env.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_perf.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.performance.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_keytrack.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.fine.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.modulation.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.global.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.companion.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.harmonics.read(parameter, settings.waveforms)? {
        return Ok(value);
    }
    if let Some(value) = settings.enabled.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.lfo.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.tuning.read(parameter) {
        return Ok(value);
    }
    if parameter == parameter::ALGORITHM {
        return Ok(ParameterValue::Choice(algorithms::choice(
            &settings.fields[12..32],
        )));
    }
    if parameter == parameter::routing_preset() {
        return Ok(ParameterValue::Choice(settings.routing_preset().choice()));
    }
    if let Some(index) = OperatorSettings::amplitude_velocity_index(parameter) {
        return settings
            .amplitude_velocity
            .get(index)
            .copied()
            .map(ParameterValue::Float)
            .ok_or(DeviceContractError::UnknownParameter);
    }
    if let Some(index) = OperatorSettings::feedback_index(parameter) {
        return settings
            .feedback
            .get(index)
            .copied()
            .map(ParameterValue::Float)
            .ok_or(DeviceContractError::UnknownParameter);
    }
    if let Some(index) = waveform_index(parameter) {
        return settings
            .waveforms
            .get(index)
            .copied()
            .map(|waveform| {
                ParameterValue::Choice(if settings.harmonics.custom[index] {
                    4
                } else {
                    waveform.choice()
                })
            })
            .ok_or(DeviceContractError::UnknownParameter);
    }
    settings
        .fields
        .get(parameter_index(parameter)?)
        .copied()
        .map(ParameterValue::Float)
        .ok_or(DeviceContractError::UnknownParameter)
}

fn apply_parameter_to_settings(
    settings: &mut OperatorSettings,
    parameter: ParameterId,
    value: ParameterValue,
) -> Result<(), DeviceContractError> {
    if settings.lfo_ext.patch(parameter, value)? {
        if parameter == parameter::LFO_RANGE {
            settings.lfo.set_sync(settings.lfo_ext.is_sync());
        }
        settings.global.active = true;
        return Ok(());
    }
    if settings.osc_env_shape.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.filter_shaper.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.filter_env.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_env.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_perf.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.performance.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_keytrack.patch(parameter, value)? {
        settings
            .tuning
            .set_fixed_flags(settings.pitch_keytrack.fixed_flags());
        return Ok(());
    }
    if settings.fine.patch(parameter, value)? {
        return Ok(());
    }
    if settings.modulation.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.global.patch(parameter, value)? {
        return Ok(());
    }
    if settings.companion.patch(parameter, value) {
        return Ok(());
    }
    if settings.filter.patch(parameter, value)? {
        if settings.filter.circuit() != 0 {
            settings.global.active = true;
        }
        return Ok(());
    }
    if settings
        .harmonics
        .patch(parameter, value, settings.waveforms)?
    {
        return Ok(());
    }
    if settings.enabled.patch(parameter, value)? {
        return Ok(());
    }
    if settings.lfo.patch(parameter, value) {
        if parameter == parameter::LFO_SYNC {
            if settings.lfo.sync() {
                settings.lfo_ext.set_range(2);
            } else if settings.lfo_ext.is_sync() {
                settings.lfo_ext.set_range(0);
            }
        }
        if settings.lfo.uses_v25_waveform() {
            settings.global.active = true;
        }
        return Ok(());
    }
    if let Some(index) = OperatorSettings::feedback_index(parameter) {
        let ParameterValue::Float(amount) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let field = settings
            .feedback
            .get_mut(index)
            .ok_or(DeviceContractError::UnknownParameter)?;
        *field = amount;
        return Ok(());
    }
    if settings.tuning.patch(parameter, value)? {
        for operator in 1..=OPERATORS as u32 {
            if parameter == parameter::fixed(operator) {
                let fixed = settings.tuning.fixed_flags()[operator as usize - 1];
                settings.pitch_keytrack.patch(
                    parameter::pitch_keytrack(operator),
                    ParameterValue::Float(if fixed { 0.0 } else { 100.0 }),
                )?;
            }
        }
        return Ok(());
    }
    if parameter == parameter::ALGORITHM {
        let ParameterValue::Choice(choice) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        if let Some(algorithm) = algorithms::from_choice(choice)? {
            settings.global.active = true;
            settings.fields[12..32].copy_from_slice(&algorithm.routing_fields());
        }
        return Ok(());
    }
    if parameter == parameter::routing_preset() {
        let ParameterValue::Choice(choice) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let preset = OperatorRoutingPreset::from_choice(choice)
            .ok_or(DeviceContractError::InvalidParameterValue)?;
        settings.apply_routing_preset(preset);
        return Ok(());
    }
    if let Some(index) = OperatorSettings::amplitude_velocity_index(parameter) {
        let ParameterValue::Float(amount) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let field = settings
            .amplitude_velocity
            .get_mut(index)
            .ok_or(DeviceContractError::UnknownParameter)?;
        *field = amount;
        return Ok(());
    }
    if let Some(index) = waveform_index(parameter) {
        let ParameterValue::Choice(value) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        if value == 4 {
            if !settings.harmonics.authored[index] {
                settings.harmonics.seed(index, settings.waveforms[index])?;
            }
            settings.harmonics.custom[index] = true;
            settings.harmonics.authored[index] = true;
        } else {
            settings.waveforms[index] = OperatorWaveform::from_choice(value)
                .ok_or(DeviceContractError::InvalidParameterValue)?;
            settings.harmonics.custom[index] = false;
        }
        return Ok(());
    }
    let ParameterValue::Float(value) = value else {
        return Err(DeviceContractError::InvalidParameterValue);
    };
    let field = settings
        .fields
        .get_mut(parameter_index(parameter)?)
        .ok_or(DeviceContractError::UnknownParameter)?;
    *field = value;
    Ok(())
}
