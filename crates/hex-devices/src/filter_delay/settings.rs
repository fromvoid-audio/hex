use super::{
    FILTER_DELAY_STATE_VERSION, FILTER_DELAY_TYPE_ID, MAX_DELAY_MS, MIN_DB, STATE_BYTES,
    STATE_WORDS, parameter,
};
use crate::parameter_binding::Binding;
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterLabel, ParameterModulation, ParameterNormalization, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TapSettings {
    pub(super) on: bool,
    pub(super) time_ms: f32,
    pub(super) feedback: f32,
    pub(super) filter_freq_hz: f32,
    pub(super) filter_width: f32,
    pub(super) volume_db: f32,
    pub(super) pan: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) dry_db: f32,
    pub(super) taps: [TapSettings; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dry_db: 0.0,
            taps: [
                TapSettings {
                    on: true,
                    time_ms: 180.0,
                    feedback: 0.35,
                    filter_freq_hz: 1_200.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: -0.8,
                },
                TapSettings {
                    on: true,
                    time_ms: 360.0,
                    feedback: 0.35,
                    filter_freq_hz: 2_400.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: 0.0,
                },
                TapSettings {
                    on: true,
                    time_ms: 270.0,
                    feedback: 0.35,
                    filter_freq_hz: 3_600.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: 0.8,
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

const BOOL_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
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

const fn tap_bool(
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
        BOOL_SEMANTICS,
        read,
        write,
    )
}

macro_rules! build_bindings {
    (
        dry: $dry:expr,
        taps: [
            $(
                (
                    $idx:literal,
                    $prefix:literal,
                    $time_default:literal,
                    $freq_default:literal,
                    $pan_default:literal,
                    $on:path,
                    $time:path,
                    $feedback:path,
                    $freq:path,
                    $width:path,
                    $volume:path,
                    $pan:path
                )
            ),* $(,)?
        ]
    ) => {
        [
            $dry,
            $(
                tap_bool(
                    $on,
                    concat!($prefix, " on"),
                    true,
                    |s| s.taps[$idx].on,
                    |s, v| s.taps[$idx].on = v,
                ),
                log_float(
                    $time,
                    concat!($prefix, " time"),
                    (1.0, MAX_DELAY_MS),
                    $time_default,
                    Some("ms"),
                    |s| s.taps[$idx].time_ms,
                    |s, v| s.taps[$idx].time_ms = v,
                ),
                linear_float(
                    $feedback,
                    concat!($prefix, " feedback"),
                    (0.0, 0.95),
                    0.35,
                    None,
                    |s| s.taps[$idx].feedback,
                    |s, v| s.taps[$idx].feedback = v,
                ),
                log_float(
                    $freq,
                    concat!($prefix, " freq"),
                    (50.0, 18_000.0),
                    $freq_default,
                    Some("hz"),
                    |s| s.taps[$idx].filter_freq_hz,
                    |s, v| s.taps[$idx].filter_freq_hz = v,
                ),
                log_float(
                    $width,
                    concat!($prefix, " width"),
                    (0.2, 4.0),
                    0.707,
                    None,
                    |s| s.taps[$idx].filter_width,
                    |s, v| s.taps[$idx].filter_width = v,
                ),
                linear_float(
                    $volume,
                    concat!($prefix, " volume"),
                    (MIN_DB, 12.0),
                    -6.0,
                    Some("db"),
                    |s| s.taps[$idx].volume_db,
                    |s, v| s.taps[$idx].volume_db = v,
                ),
                linear_float(
                    $pan,
                    concat!($prefix, " pan"),
                    (-1.0, 1.0),
                    $pan_default,
                    None,
                    |s| s.taps[$idx].pan,
                    |s, v| s.taps[$idx].pan = v,
                ),
            )*
        ]
    };
}

pub(super) const BINDINGS: [Binding<Settings>; STATE_WORDS] = build_bindings!(
    dry: linear_float(
        parameter::DRY_DB,
        "dry",
        (MIN_DB, 12.0),
        0.0,
        Some("db"),
        |s| s.dry_db,
        |s, v| s.dry_db = v,
    ),
    taps: [
        (
            0,
            "l",
            180.0,
            1_200.0,
            -0.8,
            parameter::L_ON,
            parameter::L_TIME_MS,
            parameter::L_FEEDBACK,
            parameter::L_FILTER_FREQ,
            parameter::L_FILTER_WIDTH,
            parameter::L_VOLUME_DB,
            parameter::L_PAN
        ),
        (
            1,
            "l+r",
            360.0,
            2_400.0,
            0.0,
            parameter::C_ON,
            parameter::C_TIME_MS,
            parameter::C_FEEDBACK,
            parameter::C_FILTER_FREQ,
            parameter::C_FILTER_WIDTH,
            parameter::C_VOLUME_DB,
            parameter::C_PAN
        ),
        (
            2,
            "r",
            270.0,
            3_600.0,
            0.8,
            parameter::R_ON,
            parameter::R_TIME_MS,
            parameter::R_FEEDBACK,
            parameter::R_FILTER_FREQ,
            parameter::R_FILTER_WIDTH,
            parameter::R_VOLUME_DB,
            parameter::R_PAN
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
    NativeDeviceState::new(FILTER_DELAY_TYPE_ID, FILTER_DELAY_STATE_VERSION, payload)
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != FILTER_DELAY_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != FILTER_DELAY_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let payload = state.payload();
    if payload.len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut settings = Settings::default();
    for (index, binding) in BINDINGS.iter().enumerate() {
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
            ParameterKind::Bool => {
                if word > 1 {
                    return Err(DeviceContractError::MalformedState);
                }
                ParameterValue::Bool(word != 0)
            }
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
