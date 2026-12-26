use super::{
    DETECTORS, MULTIBAND_DYNAMICS_STATE_VERSION, MULTIBAND_DYNAMICS_TYPE_ID, STATE_BYTES,
    STATE_WORDS, parameter,
};
use crate::parameter_binding::Binding;
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterLabel, ParameterModulation, ParameterNormalization, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BandSettings {
    pub(super) above_thresh_db: f32,
    pub(super) above_ratio: f32,
    pub(super) below_thresh_db: f32,
    pub(super) below_ratio: f32,
    pub(super) attack_ms: f32,
    pub(super) release_ms: f32,
    pub(super) gain_db: f32,
    pub(super) enabled: bool,
    pub(super) solo: bool,
    pub(super) mute: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) freq_low_hz: f32,
    pub(super) freq_high_hz: f32,
    pub(super) detector: u32,
    pub(super) amount: f32,
    pub(super) time: f32,
    pub(super) output_gain_db: f32,
    pub(super) bands: [BandSettings; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            freq_low_hz: 120.0,
            freq_high_hz: 2_500.0,
            detector: 0,
            amount: 1.0,
            time: 1.0,
            output_gain_db: 0.0,
            bands: [
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 15.0,
                    release_ms: 200.0,
                    gain_db: 0.0,
                    enabled: true,
                    solo: false,
                    mute: false,
                },
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 10.0,
                    release_ms: 150.0,
                    gain_db: 0.0,
                    enabled: true,
                    solo: false,
                    mute: false,
                },
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 5.0,
                    release_ms: 100.0,
                    gain_db: 0.0,
                    enabled: true,
                    solo: false,
                    mute: false,
                },
            ],
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const LOG_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const CHOICE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};

const fn linear_float(
    id: ParameterId,
    label: &'static str,
    range: (f32, f32),
    default: f32,
    unit: Option<&'static str>,
    read: fn(&Settings) -> f32,
    write: fn(&mut Settings, f32),
) -> Binding<Settings> {
    Binding::float(
        ParameterDescriptor {
            id,
            label: ParameterLabel::from_static(label),
            kind: ParameterKind::Float {
                min: range.0,
                max: range.1,
                unit,
            },
            default: ParameterValue::Float(default),
            presentation: ParameterPresentation::Linear,
        },
        SCALAR_SEMANTICS,
        read,
        write,
    )
}

const fn log_float(
    id: ParameterId,
    label: &'static str,
    range: (f32, f32),
    default: f32,
    unit: Option<&'static str>,
    read: fn(&Settings) -> f32,
    write: fn(&mut Settings, f32),
) -> Binding<Settings> {
    Binding::float(
        ParameterDescriptor {
            id,
            label: ParameterLabel::from_static(label),
            kind: ParameterKind::Float {
                min: range.0,
                max: range.1,
                unit,
            },
            default: ParameterValue::Float(default),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SEMANTICS,
        read,
        write,
    )
}

const fn band_switch(
    id: ParameterId,
    label: &'static str,
    default: bool,
    read: fn(&Settings) -> bool,
    write: fn(&mut Settings, bool),
) -> Binding<Settings> {
    Binding::boolean(
        ParameterDescriptor {
            id,
            label: ParameterLabel::from_static(label),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(default),
            presentation: ParameterPresentation::Linear,
        },
        ParameterSemantics {
            smoothing: ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::BOOLEAN_ENVELOPE
        },
        read,
        write,
    )
}

macro_rules! build_bindings {
    (
        global: [$($global:expr),* $(,)?],
        bands: [
            $(
                (
                    $idx:literal,
                    $prefix:literal,
                    $attack_default:literal,
                    $release_default:literal,
                    $above_thresh:path,
                    $above_ratio:path,
                    $below_thresh:path,
                    $below_ratio:path,
                    $attack:path,
                    $release:path,
                    $gain:path,
                    $enabled:path,
                    $solo:path,
                    $mute:path
                )
            ),* $(,)?
        ]
    ) => {
        [
            $($global,)*
            $(
                linear_float(
                    $above_thresh,
                    concat!($prefix, " above thresh"),
                    (-60.0, 0.0),
                    -12.0,
                    Some("db"),
                    |s| s.bands[$idx].above_thresh_db,
                    |s, v| s.bands[$idx].above_thresh_db = v,
                ),
                log_float(
                    $above_ratio,
                    concat!($prefix, " above ratio"),
                    (1.0, 20.0),
                    1.0,
                    None,
                    |s| s.bands[$idx].above_ratio,
                    |s, v| s.bands[$idx].above_ratio = v,
                ),
                linear_float(
                    $below_thresh,
                    concat!($prefix, " below thresh"),
                    (-80.0, -6.0),
                    -40.0,
                    Some("db"),
                    |s| s.bands[$idx].below_thresh_db,
                    |s, v| s.bands[$idx].below_thresh_db = v,
                ),
                log_float(
                    $below_ratio,
                    concat!($prefix, " below ratio"),
                    (1.0, 10.0),
                    1.0,
                    None,
                    |s| s.bands[$idx].below_ratio,
                    |s, v| s.bands[$idx].below_ratio = v,
                ),
                log_float(
                    $attack,
                    concat!($prefix, " attack"),
                    (0.1, 200.0),
                    $attack_default,
                    Some("ms"),
                    |s| s.bands[$idx].attack_ms,
                    |s, v| s.bands[$idx].attack_ms = v,
                ),
                log_float(
                    $release,
                    concat!($prefix, " release"),
                    (10.0, 2_000.0),
                    $release_default,
                    Some("ms"),
                    |s| s.bands[$idx].release_ms,
                    |s, v| s.bands[$idx].release_ms = v,
                ),
                linear_float(
                    $gain,
                    concat!($prefix, " gain"),
                    (-24.0, 24.0),
                    0.0,
                    Some("db"),
                    |s| s.bands[$idx].gain_db,
                    |s, v| s.bands[$idx].gain_db = v,
                ),
            )*
            // Appended after the complete v1 descriptor table.
            $(
                band_switch($enabled, concat!($prefix, " enabled"), true,
                    |s| s.bands[$idx].enabled, |s,v| s.bands[$idx].enabled = v),
                band_switch($solo, concat!($prefix, " solo"), false,
                    |s| s.bands[$idx].solo, |s,v| s.bands[$idx].solo = v),
                band_switch($mute, concat!($prefix, " mute"), false,
                    |s| s.bands[$idx].mute, |s,v| s.bands[$idx].mute = v),
            )*
        ]
    };
}

pub(super) const BINDINGS: [Binding<Settings>; STATE_WORDS] = build_bindings!(
    global: [
        log_float(
            parameter::FREQ_LOW,
            "freq low",
            (50.0, 5_000.0),
            120.0,
            Some("hz"),
            |s| s.freq_low_hz,
            |s, v| s.freq_low_hz = v,
        ),
        log_float(
            parameter::FREQ_HIGH,
            "freq high",
            (500.0, 18_000.0),
            2_500.0,
            Some("hz"),
            |s| s.freq_high_hz,
            |s, v| s.freq_high_hz = v,
        ),
        Binding::choice(
            ParameterDescriptor {
                id: parameter::DETECTOR,
                label: ParameterLabel::from_static("detector"),
                kind: ParameterKind::Choice { labels: DETECTORS },
                default: ParameterValue::Choice(0),
                presentation: ParameterPresentation::Linear,
            },
            CHOICE_SEMANTICS,
            |s| s.detector,
            |s, v| {
                if (v as usize) < DETECTORS.len() {
                    s.detector = v;
                    Ok(())
                } else {
                    Err(DeviceContractError::InvalidParameterValue)
                }
            },
        ),
        linear_float(
            parameter::AMOUNT,
            "amount",
            (0.0, 1.0),
            1.0,
            None,
            |s| s.amount,
            |s, v| s.amount = v,
        ),
        log_float(
            parameter::TIME,
            "time",
            (0.1, 10.0),
            1.0,
            None,
            |s| s.time,
            |s, v| s.time = v,
        ),
        linear_float(
            parameter::OUTPUT_GAIN,
            "output",
            (-24.0, 24.0),
            0.0,
            Some("db"),
            |s| s.output_gain_db,
            |s, v| s.output_gain_db = v,
        ),
    ],
    bands: [
        (
            0,
            "low",
            15.0,
            200.0,
            parameter::LOW_ABOVE_THRESH,
            parameter::LOW_ABOVE_RATIO,
            parameter::LOW_BELOW_THRESH,
            parameter::LOW_BELOW_RATIO,
            parameter::LOW_ATTACK,
            parameter::LOW_RELEASE,
            parameter::LOW_GAIN,
            parameter::LOW_ENABLED,
            parameter::LOW_SOLO,
            parameter::LOW_MUTE
        ),
        (
            1,
            "mid",
            10.0,
            150.0,
            parameter::MID_ABOVE_THRESH,
            parameter::MID_ABOVE_RATIO,
            parameter::MID_BELOW_THRESH,
            parameter::MID_BELOW_RATIO,
            parameter::MID_ATTACK,
            parameter::MID_RELEASE,
            parameter::MID_GAIN,
            parameter::MID_ENABLED,
            parameter::MID_SOLO,
            parameter::MID_MUTE
        ),
        (
            2,
            "high",
            5.0,
            100.0,
            parameter::HIGH_ABOVE_THRESH,
            parameter::HIGH_ABOVE_RATIO,
            parameter::HIGH_BELOW_THRESH,
            parameter::HIGH_BELOW_RATIO,
            parameter::HIGH_ATTACK,
            parameter::HIGH_RELEASE,
            parameter::HIGH_GAIN,
            parameter::HIGH_ENABLED,
            parameter::HIGH_SOLO,
            parameter::HIGH_MUTE
        ),
    ]
);

const DESCRIPTOR_ARRAY: [ParameterDescriptor; STATE_WORDS] = {
    let mut out = [BINDINGS[0].descriptor; STATE_WORDS];
    let mut i = 0;
    while i < STATE_WORDS {
        out[i] = BINDINGS[i].descriptor;
        i += 1;
    }
    out
};

pub(super) const DESCRIPTORS: &[ParameterDescriptor] = &DESCRIPTOR_ARRAY;

pub(super) fn validate(settings: Settings) -> Result<Settings, DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(settings)
}

pub(super) fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    let settings = validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for binding in &BINDINGS {
        let bits = match binding.read(&settings) {
            ParameterValue::Float(v) => v.to_bits(),
            ParameterValue::Choice(v) => v,
            ParameterValue::Bool(v) => u32::from(v),
        };
        payload.extend_from_slice(&bits.to_le_bytes());
    }
    NativeDeviceState::new(
        MULTIBAND_DYNAMICS_TYPE_ID,
        MULTIBAND_DYNAMICS_STATE_VERSION,
        payload,
    )
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != MULTIBAND_DYNAMICS_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let words = match state.state_version() {
        1 => super::V1_WORDS,
        MULTIBAND_DYNAMICS_STATE_VERSION => STATE_WORDS,
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    let payload = state.payload();
    if payload.len() != words * size_of::<u32>() {
        return Err(DeviceContractError::MalformedState);
    }
    let mut settings = Settings::default();
    for (index, binding) in BINDINGS[..words].iter().enumerate() {
        let offset = index * 4;
        let word = u32::from_le_bytes([
            payload[offset],
            payload[offset + 1],
            payload[offset + 2],
            payload[offset + 3],
        ]);
        let value = match binding.descriptor.kind {
            ParameterKind::Float { .. } => ParameterValue::Float(f32::from_bits(word)),
            ParameterKind::Choice { .. } => ParameterValue::Choice(word),
            ParameterKind::Bool if word <= 1 => ParameterValue::Bool(word == 1),
            ParameterKind::Bool => return Err(DeviceContractError::MalformedState),
        };
        binding
            .descriptor
            .validate(value)
            .map_err(|_| DeviceContractError::MalformedState)?;
        binding
            .write(&mut settings, value)
            .map_err(|_| DeviceContractError::MalformedState)?;
    }
    validate(settings).map_err(|_| DeviceContractError::MalformedState)
}

pub(super) fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(Binding::declares_arrangement_automation)
}
