//! EQ Three parameter descriptors, state codec, and static metadata.

use super::{
    EQ_THREE_STATE_VERSION, EQ_THREE_TYPE_ID, MAX_FREQ_HIGH_HZ, MAX_FREQ_LOW_HZ, MAX_GAIN_DB,
    MIN_FREQ_HIGH_HZ, MIN_FREQ_LOW_HZ, MIN_GAIN_DB, SLOPES, STATE_BYTES, STATE_WORDS, parameter,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) gain_low_db: f32,
    pub(super) gain_mid_db: f32,
    pub(super) gain_high_db: f32,
    pub(super) kill_low: bool,
    pub(super) kill_mid: bool,
    pub(super) kill_high: bool,
    pub(super) freq_low_hz: f32,
    pub(super) freq_high_hz: f32,
    pub(super) slope: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gain_low_db: 0.0,
            gain_mid_db: 0.0,
            gain_high_db: 0.0,
            kill_low: false,
            kill_mid: false,
            kill_high: false,
            freq_low_hz: 250.0,
            freq_high_hz: 2_500.0,
            slope: 0,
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

const KILL_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
};

const SLOPE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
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

const fn bool_desc(id: ParameterId, label: &'static str, default: bool) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(default),
        presentation: ParameterPresentation::Linear,
    }
}

pub(super) const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_LOW,
            "gain low",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_low_db,
        |s, v| s.gain_low_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_MID,
            "gain mid",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_mid_db,
        |s, v| s.gain_mid_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_HIGH,
            "gain high",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_high_db,
        |s, v| s.gain_high_db = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_LOW, "kill low", false),
        KILL_SEMANTICS,
        |s| s.kill_low,
        |s, v| s.kill_low = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_MID, "kill mid", false),
        KILL_SEMANTICS,
        |s| s.kill_mid,
        |s, v| s.kill_mid = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_HIGH, "kill high", false),
        KILL_SEMANTICS,
        |s| s.kill_high,
        |s, v| s.kill_high = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_LOW,
            "freq low",
            MIN_FREQ_LOW_HZ,
            MAX_FREQ_LOW_HZ,
            250.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.freq_low_hz,
        |s, v| s.freq_low_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_HIGH,
            "freq high",
            MIN_FREQ_HIGH_HZ,
            MAX_FREQ_HIGH_HZ,
            2_500.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.freq_high_hz,
        |s, v| s.freq_high_hz = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::SLOPE,
            label: hex_lattice_contract::ParameterLabel::from_static("slope"),
            kind: ParameterKind::Choice { labels: SLOPES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SLOPE_SEMANTICS,
        |s| s.slope,
        |s, v| {
            if (v as usize) < SLOPES.len() {
                s.slope = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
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

fn decode_bool_word(word: u32) -> Result<bool, DeviceContractError> {
    match word {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::MalformedState),
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != EQ_THREE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != EQ_THREE_STATE_VERSION {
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
    let settings = Settings {
        gain_low_db: f32::from_bits(words[0]),
        gain_mid_db: f32::from_bits(words[1]),
        gain_high_db: f32::from_bits(words[2]),
        kill_low: decode_bool_word(words[3])?,
        kill_mid: decode_bool_word(words[4])?,
        kill_high: decode_bool_word(words[5])?,
        freq_low_hz: f32::from_bits(words[6]),
        freq_high_hz: f32::from_bits(words[7]),
        slope: words[8],
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.gain_low_db.to_bits(),
        settings.gain_mid_db.to_bits(),
        settings.gain_high_db.to_bits(),
        u32::from(settings.kill_low),
        u32::from(settings.kill_mid),
        u32::from(settings.kill_high),
        settings.freq_low_hz.to_bits(),
        settings.freq_high_hz.to_bits(),
        settings.slope,
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(EQ_THREE_TYPE_ID, EQ_THREE_STATE_VERSION, bytes)
}

pub(super) fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct EqThreeDefinition;
pub static EQ_THREE_DEFINITION: EqThreeDefinition = EqThreeDefinition;

impl NativeDeviceMetadata for EqThreeDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EQ_THREE_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("eq three")
    }
    fn state_version(&self) -> u32 {
        EQ_THREE_STATE_VERSION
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
