//! `SubtractiveDefinition` metadata and control-side prepared instrument contract.

use super::*;

pub static SUBTRACTIVE_DEFINITION: SubtractiveDefinition = SubtractiveDefinition;

pub struct SubtractiveDefinition;

pub(super) fn parameter_semantics(
    parameter: ParameterId,
) -> Option<hex_lattice_contract::ParameterSemantics> {
    use hex_lattice_contract::{
        ParameterModulation, ParameterNormalization, ParameterSemantics, ParameterSmoothing,
    };
    let semantics = match parameter {
        parameter::OSC1_WAVE | parameter::OSC2_WAVE => ParameterSemantics {
            modulation: ParameterModulation::SampleRate,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        parameter::FILTER_CUTOFF => ParameterSemantics {
            normalization: ParameterNormalization::PositiveLogarithmic,
            modulation: ParameterModulation::SampleRate,
            smoothing: ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        parameter::OSC1_LEVEL | parameter::OSC2_LEVEL | parameter::FILTER_RESONANCE => {
            ParameterSemantics {
                modulation: ParameterModulation::SampleRate,
                smoothing: ParameterSmoothing::DeviceManaged,
                ..crate::parameter_binding::SCALAR_ENVELOPE
            }
        }
        parameter::OSC1_SEMITONES
        | parameter::OSC1_DETUNE
        | parameter::OSC2_SEMITONES
        | parameter::OSC2_DETUNE
        | parameter::ATTACK
        | parameter::DECAY
        | parameter::SUSTAIN
        | parameter::RELEASE => ParameterSemantics {
            modulation: ParameterModulation::SampleRate,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        _ => return None,
    };
    Some(semantics)
}

impl NativeDeviceMetadata for SubtractiveDefinition {
    fn type_id(&self) -> DeviceTypeId {
        SUBTRACTIVE_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("subtractive")
    }

    fn state_version(&self) -> u32 {
        SUBTRACTIVE_STATE_VERSION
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

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        SubtractiveSettings::from_state(state)?;
        parameter_semantics(parameter)
            .map(Some)
            .ok_or(DeviceContractError::UnknownParameter)
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(
            SUBTRACTIVE_TYPE_ID,
            SUBTRACTIVE_STATE_VERSION,
            SubtractiveSettings::defaults().encode(),
        )
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        SubtractiveSettings::from_state(state)?;
        Ok(state.clone())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        SubtractiveSettings::from_state(state)?.read_parameter(parameter)
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        SubtractiveSettings::from_state(state)?.patch_parameter(state, parameter, value)
    }
}

impl NativeInstrumentDefinition for SubtractiveDefinition {
    fn supports_modulation_bank(&self, state: &NativeDeviceState) -> bool {
        state.type_id() == NativeDeviceMetadata::type_id(self)
    }

    fn supports_per_note_pitch(&self) -> bool {
        true
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<Factory>())
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let factory = Factory::prepare(state, context)?;
        Ok(Box::new(PreparedSubtractiveInstrument { factory }))
    }
}

pub(super) struct PreparedSubtractiveInstrument {
    factory: Factory,
}

impl PreparedNativeInstrument for PreparedSubtractiveInstrument {
    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        self.factory.validate_note_on(pitch, velocity)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(self.factory)))
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
}
