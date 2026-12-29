//! v1 stores one four-byte little-endian word per parameter in ID order.
//! Floats are IEEE 754. Switches are exactly 0 or 1. Choices use zero-based tags.
use super::{Settings, TYPE_ID};
use crate::parameter_binding::{self as binding, Binding};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceState, ParameterDescriptor, ParameterKind,
    ParameterLabel, ParameterModulation, ParameterNormalization, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterValue,
};
pub(super) const VERSION: u32 = 1;
pub(super) const COUNT: usize = 18;

pub mod parameter {
    use hex_lattice_contract::ParameterId;
    pub const THRESHOLD: ParameterId = ParameterId::from_static(1);
    pub const RATIO: ParameterId = ParameterId::from_static(2);
    pub const ATTACK: ParameterId = ParameterId::from_static(3);
    pub const RELEASE: ParameterId = ParameterId::from_static(4);
    pub const DIVISION: ParameterId = ParameterId::from_static(5);
    pub const RANGE: ParameterId = ParameterId::from_static(6);
    pub const MAKEUP: ParameterId = ParameterId::from_static(7);
    pub const MIX: ParameterId = ParameterId::from_static(8);
    pub const SOFT: ParameterId = ParameterId::from_static(9);
    pub const OVERSAMPLE: ParameterId = ParameterId::from_static(10);
    pub const EXTERNAL: ParameterId = ParameterId::from_static(11);
    pub const KEY_GAIN: ParameterId = ParameterId::from_static(12);
    pub const BLEND: ParameterId = ParameterId::from_static(13);
    pub const LISTEN: ParameterId = ParameterId::from_static(14);
    pub const EQ: ParameterId = ParameterId::from_static(15);
    pub const MODE: ParameterId = ParameterId::from_static(16);
    pub const FREQUENCY: ParameterId = ParameterId::from_static(17);
    pub const Q: ParameterId = ParameterId::from_static(18);
}

const LINEAR: ParameterSemantics = ParameterSemantics {
    modulation: ParameterModulation::SampleRate,
    smoothing: ParameterSmoothing::DeviceManaged,
    ..binding::SCALAR_ENVELOPE
};
const LOG: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    ..LINEAR
};

macro_rules! float {
    ($id:ident,$field:ident,$label:literal,$min:expr,$max:expr,$unit:expr,$default:expr,$scale:ident,$presentation:ident) => {
        Binding::float(
            ParameterDescriptor {
                id: parameter::$id,
                label: ParameterLabel::from_static($label),
                kind: ParameterKind::Float {
                    min: $min,
                    max: $max,
                    unit: $unit,
                },
                default: ParameterValue::Float($default),
                presentation: ParameterPresentation::$presentation,
            },
            $scale,
            |p| p.$field,
            |p, value| p.$field = value,
        )
    };
}
macro_rules! choice {
    ($id:ident,$field:ident,$label:literal,$labels:expr,$default:expr) => {
        Binding::choice(
            ParameterDescriptor {
                id: parameter::$id,
                label: ParameterLabel::from_static($label),
                kind: ParameterKind::Choice { labels: $labels },
                default: ParameterValue::Choice($default),
                presentation: ParameterPresentation::Linear,
            },
            binding::CHOICE_ENVELOPE,
            |p| p.$field,
            |p, value| {
                p.$field = value;
                Ok(())
            },
        )
    };
}
macro_rules! switch {
    ($id:ident,$field:ident,$label:literal,$default:expr, $semantics:expr) => {
        Binding::boolean(
            ParameterDescriptor {
                id: parameter::$id,
                label: ParameterLabel::from_static($label),
                kind: ParameterKind::Bool,
                default: ParameterValue::Bool($default),
                presentation: ParameterPresentation::Linear,
            },
            $semantics,
            |p| p.$field,
            |p, value| p.$field = value,
        )
    };
}

pub(super) const BINDINGS: [Binding<Settings>; COUNT] = [
    float!(
        THRESHOLD,
        threshold,
        "threshold",
        -60.0,
        0.0,
        Some("db"),
        -18.0,
        LINEAR,
        Linear
    ),
    choice!(RATIO, ratio, "ratio", &["2:1", "4:1", "10:1"], 1),
    choice!(
        ATTACK,
        attack,
        "attack",
        &[
            "0.01 ms", "0.1 ms", "0.3 ms", "1 ms", "3 ms", "10 ms", "30 ms"
        ],
        5
    ),
    choice!(
        RELEASE,
        release,
        "release",
        &[
            "0.1 s", "0.2 s", "0.4 s", "0.6 s", "0.8 s", "1.2 s", "auto", "sync"
        ],
        6
    ),
    choice!(
        DIVISION,
        division,
        "division",
        &[
            "1/32", "1/16t", "1/16", "1/8t", "1/8", "1/8d", "1/4t", "1/4", "1/4d", "1/2", "1 bar"
        ],
        4
    ),
    float!(
        RANGE,
        range,
        "range",
        0.0,
        70.0,
        Some("db"),
        70.0,
        LINEAR,
        Linear
    ),
    float!(
        MAKEUP,
        makeup,
        "makeup",
        -12.0,
        24.0,
        Some("db"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(MIX, mix, "mix", 0.0, 1.0, None, 1.0, LINEAR, Linear),
    switch!(SOFT, soft, "soft clip", false, binding::BOOLEAN_ENVELOPE),
    switch!(
        OVERSAMPLE,
        oversample,
        "2x",
        false,
        ParameterSemantics {
            automation: hex_lattice_contract::ParameterAutomation::Unsupported,
            change_impact: hex_lattice_contract::ParameterChangeImpact::Structural,
            ..binding::BOOLEAN_ENVELOPE
        }
    ),
    switch!(
        EXTERNAL,
        external,
        "external",
        false,
        binding::BOOLEAN_ENVELOPE
    ),
    float!(
        KEY_GAIN,
        key_gain,
        "key gain",
        -36.0,
        36.0,
        Some("db"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(BLEND, blend, "key mix", 0.0, 1.0, None, 1.0, LINEAR, Linear),
    switch!(LISTEN, listen, "listen", false, binding::BOOLEAN_ENVELOPE),
    switch!(EQ, eq, "key eq", false, binding::BOOLEAN_ENVELOPE),
    choice!(
        MODE,
        mode,
        "filter",
        &["low cut", "band", "high cut", "notch", "bell"],
        0
    ),
    float!(
        FREQUENCY,
        frequency,
        "frequency",
        20.0,
        20000.0,
        Some("hz"),
        120.0,
        LOG,
        Logarithmic
    ),
    float!(Q, q, "q", 0.1, 10.0, None, 0.707, LOG, Logarithmic),
];
pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

pub fn decode(state: &NativeDeviceState) -> Result<Settings, Error> {
    if state.type_id() != TYPE_ID {
        return Err(Error::WrongDeviceType);
    }
    if state.state_version() != VERSION {
        return Err(Error::UnsupportedStateVersion);
    }
    state.require_asset_free_processing()?;
    if state.payload().len() != COUNT * 4 {
        return Err(Error::MalformedState);
    }
    let mut result = Settings::default();
    for (binding, bytes) in BINDINGS.iter().zip(state.payload().chunks_exact(4)) {
        let word = u32::from_le_bytes(bytes.try_into().map_err(|_| Error::MalformedState)?);
        let value = match binding.descriptor.kind {
            ParameterKind::Float { .. } => ParameterValue::Float(f32::from_bits(word)),
            ParameterKind::Choice { .. } => ParameterValue::Choice(word),
            ParameterKind::Bool if word <= 1 => ParameterValue::Bool(word == 1),
            ParameterKind::Bool => return Err(Error::MalformedState),
        };
        binding.write(&mut result, value)?;
    }
    Ok(result)
}

pub(super) fn encode(settings: Settings) -> Result<NativeDeviceState, Error> {
    let mut bytes = Vec::with_capacity(COUNT * 4);
    for binding in &BINDINGS {
        let value = binding.read(&settings);
        binding.descriptor.validate(value)?;
        let word = match value {
            ParameterValue::Float(v) => v.to_bits(),
            ParameterValue::Choice(v) => v,
            ParameterValue::Bool(v) => u32::from(v),
        };
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(TYPE_ID, VERSION, bytes)
}
