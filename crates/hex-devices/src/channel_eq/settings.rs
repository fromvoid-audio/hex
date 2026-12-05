//! Channel EQ parameter descriptors, state codec, and static metadata.

use super::{CHANNEL_EQ_STATE_VERSION, CHANNEL_EQ_TYPE_ID, STATE_BYTES, STATE_WORDS, parameter};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) high_pass: bool,
    pub(super) low_gain_db: f32,
    pub(super) mid_gain_db: f32,
    pub(super) mid_freq_hz: f32,
    pub(super) high_gain_db: f32,
    pub(super) output_gain_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            high_pass: false,
            low_gain_db: 0.0,
            mid_gain_db: 0.0,
            mid_freq_hz: 1_000.0,
            high_gain_db: 0.0,
            output_gain_db: 0.0,
        }
    }
}

const GAIN_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const FREQ_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const HPF_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
};

const fn float_desc(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

pub(super) const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::HIGH_PASS,
            label: hex_lattice_contract::ParameterLabel::from_static("high pass"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        HPF_SEMANTICS,
        |s| s.high_pass,
        |s, v| s.high_pass = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_GAIN,
            "low",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.low_gain_db,
        |s, v| s.low_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_GAIN,
            "mid",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.mid_gain_db,
        |s, v| s.mid_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_FREQ,
            "mid freq",
            120.0,
            7_500.0,
            1_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.mid_freq_hz,
        |s, v| s.mid_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_GAIN,
            "high",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.high_gain_db,
        |s, v| s.high_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::OUTPUT_GAIN,
            "output",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.output_gain_db,
        |s, v| s.output_gain_db = v,
    ),
];

const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != CHANNEL_EQ_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != CHANNEL_EQ_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if state.payload().len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut words = [0u32; STATE_WORDS];
    for (slot, chunk) in words.iter_mut().zip(state.payload().chunks_exact(4)) {
        let bytes: [u8; 4] = chunk
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        *slot = u32::from_le_bytes(bytes);
    }
    let high_pass = match words[0] {
        0 => false,
        1 => true,
        _ => return Err(DeviceContractError::MalformedState),
    };
    let settings = Settings {
        high_pass,
        low_gain_db: f32::from_bits(words[1]),
        mid_gain_db: f32::from_bits(words[2]),
        mid_freq_hz: f32::from_bits(words[3]),
        high_gain_db: f32::from_bits(words[4]),
        output_gain_db: f32::from_bits(words[5]),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        u32::from(settings.high_pass),
        settings.low_gain_db.to_bits(),
        settings.mid_gain_db.to_bits(),
        settings.mid_freq_hz.to_bits(),
        settings.high_gain_db.to_bits(),
        settings.output_gain_db.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, CHANNEL_EQ_STATE_VERSION, bytes)
}

pub(super) fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct ChannelEqDefinition;
pub static CHANNEL_EQ_DEFINITION: ChannelEqDefinition = ChannelEqDefinition;

impl NativeDeviceMetadata for ChannelEqDefinition {
    fn type_id(&self) -> DeviceTypeId {
        CHANNEL_EQ_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("channel eq")
    }
    fn state_version(&self) -> u32 {
        CHANNEL_EQ_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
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
