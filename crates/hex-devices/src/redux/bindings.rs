//! Redux parameter bindings, descriptor metadata, and versioned saved-state codec.

use super::{REDUX_STATE_VERSION, REDUX_TYPE_ID, parameter};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterModulation, ParameterNormalization, ParameterPresentation, ParameterSemantics,
    ParameterSmoothing, ParameterValue,
};

pub(super) const STATE_WORDS: usize = 7;
pub(super) const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) rate_hz: f32,
    pub(super) jitter: f32,
    pub(super) bits: f32,
    pub(super) shape: f32,
    pub(super) pre_filter: bool,
    pub(super) post_filter: bool,
    pub(super) dry_wet: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rate_hz: 40_000.0,
            jitter: 0.0,
            bits: 16.0,
            shape: 0.0,
            pre_filter: false,
            post_filter: false,
            dry_wet: 1.0,
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const RATE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const BOOL_SEMANTICS: ParameterSemantics = ParameterSemantics {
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
            parameter::RATE,
            "rate",
            20.0,
            40_000.0,
            40_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        RATE_SEMANTICS,
        |s| s.rate_hz,
        |s, v| s.rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::JITTER,
            "jitter",
            0.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.jitter,
        |s, v| s.jitter = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::BITS,
            "bits",
            1.0,
            16.0,
            16.0,
            Some("bit"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bits,
        |s, v| s.bits = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::SHAPE,
            "shape",
            0.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.shape,
        |s, v| s.shape = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::PRE_FILTER, "pre filter", false),
        BOOL_SEMANTICS,
        |s| s.pre_filter,
        |s, v| s.pre_filter = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::POST_FILTER, "post filter", false),
        BOOL_SEMANTICS,
        |s| s.post_filter,
        |s, v| s.post_filter = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DRY_WET,
            "dry/wet",
            0.0,
            1.0,
            1.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.dry_wet,
        |s, v| s.dry_wet = v,
    ),
];

pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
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
    if state.type_id() != REDUX_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != REDUX_STATE_VERSION {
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
        rate_hz: f32::from_bits(words[0]),
        jitter: f32::from_bits(words[1]),
        bits: f32::from_bits(words[2]),
        shape: f32::from_bits(words[3]),
        pre_filter: decode_bool_word(words[4])?,
        post_filter: decode_bool_word(words[5])?,
        dry_wet: f32::from_bits(words[6]),
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.rate_hz.to_bits(),
        settings.jitter.to_bits(),
        settings.bits.to_bits(),
        settings.shape.to_bits(),
        u32::from(settings.pre_filter),
        u32::from(settings.post_filter),
        settings.dry_wet.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(REDUX_TYPE_ID, REDUX_STATE_VERSION, bytes)
}

pub(super) fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}
