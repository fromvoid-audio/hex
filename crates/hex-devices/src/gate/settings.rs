use super::*;

pub(super) const DESCRIPTORS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: parameter::THRESHOLD,
        label: hex_lattice_contract::ParameterLabel::from_static("threshold"),
        kind: ParameterKind::Float {
            min: -72.0,
            max: 0.0,
            unit: Some("dbfs"),
        },
        default: ParameterValue::Float(-40.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RETURN,
        label: hex_lattice_contract::ParameterLabel::from_static("return"),
        kind: ParameterKind::Float {
            min: -84.0,
            max: 0.0,
            unit: Some("dbfs"),
        },
        default: ParameterValue::Float(-45.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::FLOOR,
        label: hex_lattice_contract::ParameterLabel::from_static("floor"),
        kind: ParameterKind::Float {
            min: -80.0,
            max: 0.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(-60.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::ATTACK,
        label: hex_lattice_contract::ParameterLabel::from_static("attack"),
        kind: ParameterKind::Float {
            min: 0.1,
            max: 100.0,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Logarithmic,
    },
    ParameterDescriptor {
        id: parameter::HOLD,
        label: hex_lattice_contract::ParameterLabel::from_static("hold"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 2_000.0,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(50.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RELEASE,
        label: hex_lattice_contract::ParameterLabel::from_static("release"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: 2_000.0,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(100.0),
        presentation: ParameterPresentation::Logarithmic,
    },
    ParameterDescriptor {
        id: parameter::FLIP,
        label: hex_lattice_contract::ParameterLabel::from_static("flip"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::LOOKAHEAD,
        label: hex_lattice_contract::ParameterLabel::from_static("lookahead"),
        kind: ParameterKind::Choice {
            labels: &["0 ms", "1.5 ms", "10 ms"],
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::SIDECHAIN_GAIN,
        label: hex_lattice_contract::ParameterLabel::from_static("sc gain"),
        kind: ParameterKind::Float {
            min: -24.0,
            max: 24.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::SIDECHAIN_MIX,
        label: hex_lattice_contract::ParameterLabel::from_static("sc mix"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::SIDECHAIN_EQ_MODE,
        label: hex_lattice_contract::ParameterLabel::from_static("sc eq"),
        kind: ParameterKind::Choice {
            labels: &["off", "hp", "bp", "lp", "notch", "bell"],
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::SIDECHAIN_EQ_FREQ,
        label: hex_lattice_contract::ParameterLabel::from_static("sc freq"),
        kind: ParameterKind::Float {
            min: 30.0,
            max: 15_000.0,
            unit: Some("hz"),
        },
        default: ParameterValue::Float(100.0),
        presentation: ParameterPresentation::Logarithmic,
    },
    ParameterDescriptor {
        id: parameter::SIDECHAIN_EQ_Q,
        label: hex_lattice_contract::ParameterLabel::from_static("sc q"),
        kind: ParameterKind::Float {
            min: 0.1,
            max: 10.0,
            unit: None,
        },
        default: ParameterValue::Float(0.707),
        presentation: ParameterPresentation::Logarithmic,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum GateLookahead {
    Off = 0,
    OnePointFiveMs = 1,
    TenMs = 2,
}
impl GateLookahead {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Off),
            1 => Ok(Self::OnePointFiveMs),
            2 => Ok(Self::TenMs),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
    pub(super) fn frames(self, sample_rate: u32) -> u32 {
        let ms = match self {
            Self::Off => return 0,
            Self::OnePointFiveMs => 1.5,
            Self::TenMs => 10.0,
        };
        let frames = (ms * f64::from(sample_rate) / 1_000.0).ceil() as u32;
        frames.min(MAX_LOOKAHEAD_FRAMES as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GateSettings {
    pub(super) threshold_db: f32,
    pub(super) return_db: f32,
    pub(super) floor_db: f32,
    pub(super) attack_ms: f32,
    pub(super) hold_ms: f32,
    pub(super) release_ms: f32,
    pub(super) flip: bool,
    pub(super) lookahead: GateLookahead,
    pub(super) sidechain_gain_db: f32,
    pub(super) sidechain_mix: f32,
    pub(super) sidechain_eq_mode: SidechainEqMode,
    pub(super) sidechain_eq_freq_hz: f32,
    pub(super) sidechain_eq_q: f32,
}

pub(super) const MODULATED_SCALAR: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };
pub(super) const BINDINGS: [crate::parameter_binding::Binding<GateSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[0],
        MODULATED_SCALAR,
        |c| c.threshold_db,
        |c, v| c.threshold_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[1],
        MODULATED_SCALAR,
        |c| c.return_db,
        |c, v| c.return_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[2],
        MODULATED_SCALAR,
        |c| c.floor_db,
        |c, v| c.floor_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[3],
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..MODULATED_SCALAR
        },
        |c| c.attack_ms,
        |c, v| c.attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[4],
        MODULATED_SCALAR,
        |c| c.hold_ms,
        |c, v| c.hold_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[5],
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..MODULATED_SCALAR
        },
        |c| c.release_ms,
        |c, v| c.release_ms = v,
    ),
    crate::parameter_binding::Binding::boolean(
        DESCRIPTORS[6],
        hex_lattice_contract::ParameterSemantics {
            stepping: hex_lattice_contract::ParameterStepping::Boolean,
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.flip,
        |c, v| c.flip = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[7],
        hex_lattice_contract::ParameterSemantics {
            automation: hex_lattice_contract::ParameterAutomation::Unsupported,
            modulation: hex_lattice_contract::ParameterModulation::Unsupported,
            change_impact: hex_lattice_contract::ParameterChangeImpact::Structural,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.lookahead as u32,
        |c, v| {
            c.lookahead = GateLookahead::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[8],
        MODULATED_SCALAR,
        |c| c.sidechain_gain_db,
        |c, v| c.sidechain_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[9],
        MODULATED_SCALAR,
        |c| c.sidechain_mix,
        |c, v| c.sidechain_mix = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[10],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.sidechain_eq_mode as u32,
        |c, v| {
            c.sidechain_eq_mode = SidechainEqMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[11],
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..MODULATED_SCALAR
        },
        |c| c.sidechain_eq_freq_hz,
        |c, v| c.sidechain_eq_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[12],
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..MODULATED_SCALAR
        },
        |c| c.sidechain_eq_q,
        |c, v| c.sidechain_eq_q = v,
    ),
];

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            threshold_db: -40.0,
            return_db: -45.0,
            floor_db: -60.0,
            attack_ms: 1.0,
            hold_ms: 50.0,
            release_ms: 100.0,
            flip: false,
            lookahead: GateLookahead::Off,
            sidechain_gain_db: 0.0,
            sidechain_mix: 1.0,
            sidechain_eq_mode: SidechainEqMode::Off,
            sidechain_eq_freq_hz: 100.0,
            sidechain_eq_q: 0.707,
        }
    }
}

pub(super) fn decode_bool_u32(value: u32) -> Result<bool, DeviceContractError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::InvalidParameterValue),
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<GateSettings, DeviceContractError> {
    if state.type_id() != GATE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let expected = match state.state_version() {
        1 => 24,
        GATE_STATE_VERSION => STATE_BYTES,
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    let bytes = state.payload();
    if bytes.len() != expected {
        return Err(DeviceContractError::MalformedState);
    }
    let read_f32 = |offset| {
        f32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    let read_u32 = |offset| {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    let defaults = GateSettings::default();
    let settings = GateSettings {
        threshold_db: read_f32(0),
        return_db: read_f32(4),
        floor_db: read_f32(8),
        attack_ms: read_f32(12),
        hold_ms: read_f32(16),
        release_ms: read_f32(20),
        flip: if expected == STATE_BYTES {
            decode_bool_u32(read_u32(24))?
        } else {
            defaults.flip
        },
        lookahead: if expected == STATE_BYTES {
            GateLookahead::from_choice(read_u32(28))?
        } else {
            defaults.lookahead
        },
        sidechain_gain_db: if expected == STATE_BYTES {
            read_f32(32)
        } else {
            defaults.sidechain_gain_db
        },
        sidechain_mix: if expected == STATE_BYTES {
            read_f32(36)
        } else {
            defaults.sidechain_mix
        },
        sidechain_eq_mode: if expected == STATE_BYTES {
            SidechainEqMode::from_choice(read_u32(40))?
        } else {
            defaults.sidechain_eq_mode
        },
        sidechain_eq_freq_hz: if expected == STATE_BYTES {
            read_f32(44)
        } else {
            defaults.sidechain_eq_freq_hz
        },
        sidechain_eq_q: if expected == STATE_BYTES {
            read_f32(48)
        } else {
            defaults.sidechain_eq_q
        },
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn validate(settings: GateSettings) -> Result<(), DeviceContractError> {
    for (id, value) in [
        (parameter::THRESHOLD, settings.threshold_db),
        (parameter::RETURN, settings.return_db),
        (parameter::FLOOR, settings.floor_db),
        (parameter::ATTACK, settings.attack_ms),
        (parameter::HOLD, settings.hold_ms),
        (parameter::RELEASE, settings.release_ms),
        (parameter::SIDECHAIN_GAIN, settings.sidechain_gain_db),
        (parameter::SIDECHAIN_MIX, settings.sidechain_mix),
        (parameter::SIDECHAIN_EQ_FREQ, settings.sidechain_eq_freq_hz),
        (parameter::SIDECHAIN_EQ_Q, settings.sidechain_eq_q),
    ] {
        let descriptor = DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.id == id)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(ParameterValue::Float(value))?;
    }
    if settings.return_db > settings.threshold_db {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(())
}

pub(super) fn encode(settings: GateSettings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for value in [
        settings.threshold_db,
        settings.return_db,
        settings.floor_db,
        settings.attack_ms,
        settings.hold_ms,
        settings.release_ms,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload.extend_from_slice(&u32::from(settings.flip).to_le_bytes());
    payload.extend_from_slice(&(settings.lookahead as u32).to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_gain_db.to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_mix.to_le_bytes());
    payload.extend_from_slice(&(settings.sidechain_eq_mode as u32).to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_eq_freq_hz.to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_eq_q.to_le_bytes());
    NativeDeviceState::new(GATE_TYPE_ID, GATE_STATE_VERSION, payload)
}
