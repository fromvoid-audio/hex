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
pub(super) const COUNT: usize = 33;

pub mod parameter {
    use hex_lattice_contract::ParameterId;
    pub const BODY: ParameterId = ParameterId::from_static(1);
    pub const QUALITY: ParameterId = ParameterId::from_static(2);
    pub const FREQUENCY: ParameterId = ParameterId::from_static(3);
    pub const DECAY: ParameterId = ParameterId::from_static(4);
    pub const MATERIAL: ParameterId = ParameterId::from_static(5);
    pub const BRIGHTNESS: ParameterId = ParameterId::from_static(6);
    pub const DISPERSION: ParameterId = ParameterId::from_static(7);
    pub const GEOMETRY: ParameterId = ParameterId::from_static(8);
    pub const STRIKE: ParameterId = ParameterId::from_static(9);
    pub const PICKUP: ParameterId = ParameterId::from_static(10);
    pub const WIDTH: ParameterId = ParameterId::from_static(11);
    pub const DETUNE: ParameterId = ParameterId::from_static(12);
    pub const COUPLING: ParameterId = ParameterId::from_static(13);
    pub const INTERVAL: ParameterId = ParameterId::from_static(14);
    pub const LFO_DEPTH: ParameterId = ParameterId::from_static(15);
    pub const LFO_SHAPE: ParameterId = ParameterId::from_static(16);
    pub const LFO_SYNC: ParameterId = ParameterId::from_static(17);
    pub const LFO_RATE: ParameterId = ParameterId::from_static(18);
    pub const DIVISION: ParameterId = ParameterId::from_static(19);
    pub const PHASE: ParameterId = ParameterId::from_static(20);
    pub const OFFSET: ParameterId = ParameterId::from_static(21);
    pub const SPIN: ParameterId = ParameterId::from_static(22);
    pub const FILTER: ParameterId = ParameterId::from_static(23);
    pub const CUTOFF: ParameterId = ParameterId::from_static(24);
    pub const BANDWIDTH: ParameterId = ParameterId::from_static(25);
    pub const BLEED: ParameterId = ParameterId::from_static(26);
    pub const GAIN: ParameterId = ParameterId::from_static(27);
    pub const MIX: ParameterId = ParameterId::from_static(28);
    pub const TRACKING: ParameterId = ParameterId::from_static(29);
    pub const TRANSPOSE: ParameterId = ParameterId::from_static(30);
    pub const FINE: ParameterId = ParameterId::from_static(31);
    pub const BEND_RANGE: ParameterId = ParameterId::from_static(32);
    pub const DAMPING: ParameterId = ParameterId::from_static(33);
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
    ($id:ident,$field:ident,$label:literal,$default:expr) => {
        Binding::boolean(
            ParameterDescriptor {
                id: parameter::$id,
                label: ParameterLabel::from_static($label),
                kind: ParameterKind::Bool,
                default: ParameterValue::Bool($default),
                presentation: ParameterPresentation::Linear,
            },
            binding::BOOLEAN_ENVELOPE,
            |p| p.$field,
            |p, value| p.$field = value,
        )
    };
}

pub(super) const BINDINGS: [Binding<Settings>; COUNT] = [
    choice!(
        BODY,
        body,
        "body",
        &[
            "bar", "mallet", "string", "membrane", "plate", "pipe", "tube"
        ],
        0
    ),
    choice!(
        QUALITY,
        quality,
        "quality",
        &["light", "standard", "fine"],
        1
    ),
    float!(
        FREQUENCY,
        frequency,
        "tune",
        20.0,
        6000.0,
        Some("hz"),
        220.0,
        LOG,
        Logarithmic
    ),
    float!(
        DECAY,
        decay,
        "decay",
        0.02,
        10.0,
        Some("s"),
        1.3,
        LOG,
        Logarithmic
    ),
    float!(
        MATERIAL, material, "material", 0.0, 1.0, None, 0.35, LINEAR, Linear
    ),
    float!(
        BRIGHTNESS, brightness, "bright", 0.0, 1.0, None, 0.55, LINEAR, Linear
    ),
    float!(
        DISPERSION,
        dispersion,
        "inharmonic",
        -1.0,
        1.0,
        None,
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        GEOMETRY, geometry, "shape", 0.0, 1.0, None, 0.48, LINEAR, Linear
    ),
    float!(
        STRIKE, strike, "hit", 0.01, 0.99, None, 0.34, LINEAR, Linear
    ),
    float!(
        PICKUP, pickup, "listen", 0.01, 0.99, None, 0.46, LINEAR, Linear
    ),
    float!(WIDTH, width, "width", 0.0, 2.0, None, 1.0, LINEAR, Linear),
    float!(
        DETUNE,
        detune,
        "detune",
        0.0,
        100.0,
        Some("ct"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        COUPLING, coupling, "couple", 0.0, 1.0, None, 0.0, LINEAR, Linear
    ),
    float!(
        INTERVAL,
        interval,
        "interval",
        -24.0,
        24.0,
        Some("st"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        LFO_DEPTH,
        lfo_depth,
        "motion",
        0.0,
        24.0,
        Some("st"),
        0.0,
        LINEAR,
        Linear
    ),
    choice!(
        LFO_SHAPE,
        lfo_shape,
        "wave",
        &[
            "sine", "triangle", "rise", "fall", "square", "hold", "wander"
        ],
        0
    ),
    switch!(LFO_SYNC, lfo_sync, "sync", false),
    float!(
        LFO_RATE,
        lfo_rate,
        "rate",
        0.01,
        40.0,
        Some("hz"),
        1.0,
        LOG,
        Logarithmic
    ),
    choice!(
        DIVISION,
        division,
        "division",
        &[
            "1/32", "1/16t", "1/16", "1/8t", "1/8", "1/8d", "1/4t", "1/4", "1/4d", "1/2", "1 bar",
            "2 bars", "4 bars", "8 bars"
        ],
        7
    ),
    float!(
        PHASE,
        phase,
        "phase",
        0.0,
        360.0,
        Some("deg"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        OFFSET,
        offset,
        "offset",
        0.0,
        360.0,
        Some("deg"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        SPIN,
        spin,
        "spin",
        -5.0,
        5.0,
        Some("hz"),
        0.0,
        LINEAR,
        Linear
    ),
    switch!(FILTER, filter, "filter", false),
    float!(
        CUTOFF,
        cutoff,
        "center",
        20.0,
        20000.0,
        Some("hz"),
        1000.0,
        LOG,
        Logarithmic
    ),
    float!(
        BANDWIDTH,
        bandwidth,
        "bandwidth",
        0.05,
        3.0,
        None,
        1.0,
        LOG,
        Logarithmic
    ),
    float!(BLEED, bleed, "bleed", 0.0, 1.0, None, 0.0, LINEAR, Linear),
    float!(
        GAIN,
        gain,
        "wet gain",
        -36.0,
        24.0,
        Some("db"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(MIX, mix, "mix", 0.0, 1.0, None, 0.45, LINEAR, Linear),
    choice!(TRACKING, tracking, "pitch", &["manual", "last", "low"], 0),
    float!(
        TRANSPOSE,
        transpose,
        "transpose",
        -48.0,
        48.0,
        Some("st"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        FINE,
        fine,
        "fine",
        -100.0,
        100.0,
        Some("ct"),
        0.0,
        LINEAR,
        Linear
    ),
    float!(
        BEND_RANGE,
        bend_range,
        "bend",
        0.0,
        48.0,
        Some("st"),
        2.0,
        LINEAR,
        Linear
    ),
    float!(
        DAMPING,
        damping,
        "key damping",
        0.0,
        1.0,
        None,
        0.0,
        LINEAR,
        Linear
    ),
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
