//! Compressor parameter descriptors, settings/enums, v1-v6 state codec, and static transfer curve.
use super::*;

pub(super) const DESCRIPTORS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: parameter::THRESHOLD,
        label: hex_lattice_contract::ParameterLabel::from_static("threshold"),
        kind: ParameterKind::Float {
            min: -60.0,
            max: 0.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(-18.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RATIO,
        label: hex_lattice_contract::ParameterLabel::from_static("ratio"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: 20.0,
            unit: None,
        },
        default: ParameterValue::Float(4.0),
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
        default: ParameterValue::Float(10.0),
        presentation: ParameterPresentation::Logarithmic,
    },
    ParameterDescriptor {
        id: parameter::RELEASE,
        label: hex_lattice_contract::ParameterLabel::from_static("release"),
        kind: ParameterKind::Float {
            min: 5.0,
            max: 1_000.0,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(100.0),
        presentation: ParameterPresentation::Logarithmic,
    },
    ParameterDescriptor {
        id: parameter::KNEE,
        label: hex_lattice_contract::ParameterLabel::from_static("knee"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 12.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(6.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::MAKEUP,
        label: hex_lattice_contract::ParameterLabel::from_static("makeup"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 24.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::DRY_WET,
        label: hex_lattice_contract::ParameterLabel::from_static("dry/wet"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::DETECTOR,
        label: hex_lattice_contract::ParameterLabel::from_static("detector"),
        kind: ParameterKind::Choice {
            labels: &["peak", "rms"],
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::MODE,
        label: hex_lattice_contract::ParameterLabel::from_static("mode"),
        kind: ParameterKind::Choice {
            labels: &["compress", "expand"],
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::ENVELOPE,
        label: hex_lattice_contract::ParameterLabel::from_static("envelope"),
        kind: ParameterKind::Choice {
            labels: &["lin", "log"],
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::AUTO_RELEASE,
        label: hex_lattice_contract::ParameterLabel::from_static("auto rel"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::AUTO_MAKEUP,
        label: hex_lattice_contract::ParameterLabel::from_static("auto makeup"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::LOOKAHEAD,
        label: hex_lattice_contract::ParameterLabel::from_static("lookahead"),
        kind: ParameterKind::Choice {
            labels: &["0 ms", "1 ms", "10 ms"],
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
    ParameterDescriptor {
        id: parameter::ATTACK_CURVE,
        label: hex_lattice_contract::ParameterLabel::from_static("attack curve"),
        kind: ParameterKind::Choice {
            labels: BallisticsCurve::LABELS,
        },
        default: ParameterValue::Choice(BallisticsCurve::Exponential.to_choice()),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RELEASE_CURVE,
        label: hex_lattice_contract::ParameterLabel::from_static("release curve"),
        kind: ParameterKind::Choice {
            labels: BallisticsCurve::LABELS,
        },
        default: ParameterValue::Choice(BallisticsCurve::Exponential.to_choice()),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::HOLD,
        label: hex_lattice_contract::ParameterLabel::from_static("hold"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 250.0,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RANGE,
        label: hex_lattice_contract::ParameterLabel::from_static("range"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 60.0,
            unit: Some("db"),
        },
        default: ParameterValue::Float(60.0),
        presentation: ParameterPresentation::Linear,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Detector {
    Peak = 0,
    Rms = 1,
}
impl Detector {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Peak),
            1 => Ok(Self::Rms),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum CompressorMode {
    Compress = 0,
    Expand = 1,
}
impl CompressorMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Compress),
            1 => Ok(Self::Expand),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum EnvelopeMode {
    Linear = 0,
    Logarithmic = 1,
}
impl EnvelopeMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Linear),
            1 => Ok(Self::Logarithmic),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Lookahead {
    Off = 0,
    OneMs = 1,
    TenMs = 2,
}
impl Lookahead {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Off),
            1 => Ok(Self::OneMs),
            2 => Ok(Self::TenMs),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
    pub(super) fn frames(self, sample_rate: u32) -> u32 {
        let ms = match self {
            Self::Off => return 0,
            Self::OneMs => 1.0,
            Self::TenMs => 10.0,
        };
        let frames = (ms * f64::from(sample_rate) / 1_000.0).ceil() as u32;
        frames.min(MAX_LOOKAHEAD_FRAMES as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CompressorSettings {
    pub(super) threshold_db: f32,
    pub(super) ratio: f32,
    pub(super) attack_ms: f32,
    pub(super) release_ms: f32,
    pub(super) knee_db: f32,
    pub(super) makeup_db: f32,
    pub(super) dry_wet: f32,
    pub(super) detector: Detector,
    pub(super) mode: CompressorMode,
    pub(super) envelope: EnvelopeMode,
    pub(super) auto_release: bool,
    pub(super) auto_makeup: bool,
    pub(super) lookahead: Lookahead,
    pub(super) sidechain_gain_db: f32,
    pub(super) sidechain_mix: f32,
    pub(super) sidechain_eq_mode: SidechainEqMode,
    pub(super) sidechain_eq_freq_hz: f32,
    pub(super) sidechain_eq_q: f32,
    pub(super) attack_curve: BallisticsCurve,
    pub(super) release_curve: BallisticsCurve,
    pub(super) hold_ms: f32,
    pub(super) range_db: f32,
}

pub(super) const BINDINGS: [crate::parameter_binding::Binding<CompressorSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[0],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.threshold_db,
        |c, v| c.threshold_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[1],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.ratio,
        |c, v| c.ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[2],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.attack_ms,
        |c, v| c.attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[3],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.release_ms,
        |c, v| c.release_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[4],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.knee_db,
        |c, v| c.knee_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[5],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.makeup_db,
        |c, v| c.makeup_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[6],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.dry_wet,
        |c, v| c.dry_wet = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[7],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.detector as u32,
        |c, v| {
            c.detector = Detector::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[8],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.mode as u32,
        |c, v| {
            c.mode = CompressorMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[9],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.envelope as u32,
        |c, v| {
            c.envelope = EnvelopeMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::boolean(
        DESCRIPTORS[10],
        hex_lattice_contract::ParameterSemantics {
            stepping: hex_lattice_contract::ParameterStepping::Boolean,
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.auto_release,
        |c, v| c.auto_release = v,
    ),
    crate::parameter_binding::Binding::boolean(
        DESCRIPTORS[11],
        hex_lattice_contract::ParameterSemantics {
            stepping: hex_lattice_contract::ParameterStepping::Boolean,
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.auto_makeup,
        |c, v| c.auto_makeup = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[12],
        hex_lattice_contract::ParameterSemantics {
            automation: hex_lattice_contract::ParameterAutomation::Unsupported,
            modulation: hex_lattice_contract::ParameterModulation::Unsupported,
            change_impact: hex_lattice_contract::ParameterChangeImpact::Structural,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.lookahead as u32,
        |c, v| {
            c.lookahead = Lookahead::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[13],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.sidechain_gain_db,
        |c, v| c.sidechain_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[14],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.sidechain_mix,
        |c, v| c.sidechain_mix = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[15],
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
        DESCRIPTORS[16],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.sidechain_eq_freq_hz,
        |c, v| c.sidechain_eq_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[17],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.sidechain_eq_q,
        |c, v| c.sidechain_eq_q = v,
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[18],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.attack_curve.to_choice(),
        |c, v| {
            c.attack_curve = BallisticsCurve::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[19],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::CHOICE_ENVELOPE
        },
        |c| c.release_curve.to_choice(),
        |c, v| {
            c.release_curve = BallisticsCurve::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[20],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.hold_ms,
        |c, v| c.hold_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[21],
        hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::SCALAR_ENVELOPE
        },
        |c| c.range_db,
        |c, v| c.range_db = v,
    ),
];

impl Default for CompressorSettings {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            knee_db: 6.0,
            makeup_db: 0.0,
            dry_wet: 1.0,
            detector: Detector::Peak,
            mode: CompressorMode::Compress,
            envelope: EnvelopeMode::Linear,
            auto_release: false,
            auto_makeup: false,
            lookahead: Lookahead::Off,
            sidechain_gain_db: 0.0,
            sidechain_mix: 1.0,
            sidechain_eq_mode: SidechainEqMode::Off,
            sidechain_eq_freq_hz: 100.0,
            sidechain_eq_q: 0.707,
            attack_curve: BallisticsCurve::Exponential,
            release_curve: BallisticsCurve::Exponential,
            hold_ms: 0.0,
            range_db: 60.0,
        }
    }
}

fn decode_bool_u32(value: u32) -> Result<bool, DeviceContractError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::InvalidParameterValue),
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<CompressorSettings, DeviceContractError> {
    if state.type_id() != COMPRESSOR_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let expected = match state.state_version() {
        1 => 24,
        2 => 28,
        3 => 32,
        4 => 72,
        5 => 80,
        COMPRESSOR_STATE_VERSION => STATE_BYTES,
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
    let defaults = CompressorSettings::default();
    let settings = CompressorSettings {
        threshold_db: read_f32(0),
        ratio: read_f32(4),
        attack_ms: read_f32(8),
        release_ms: read_f32(12),
        knee_db: read_f32(16),
        makeup_db: read_f32(20),
        dry_wet: if expected >= 28 { read_f32(24) } else { 1.0 },
        detector: if expected >= 32 {
            Detector::from_choice(read_u32(28))?
        } else {
            Detector::Peak
        },
        mode: if expected >= 72 {
            CompressorMode::from_choice(read_u32(32))?
        } else {
            defaults.mode
        },
        envelope: if expected >= 72 {
            EnvelopeMode::from_choice(read_u32(36))?
        } else {
            defaults.envelope
        },
        auto_release: if expected >= 72 {
            decode_bool_u32(read_u32(40))?
        } else {
            defaults.auto_release
        },
        auto_makeup: if expected >= 72 {
            decode_bool_u32(read_u32(44))?
        } else {
            defaults.auto_makeup
        },
        lookahead: if expected >= 72 {
            Lookahead::from_choice(read_u32(48))?
        } else {
            defaults.lookahead
        },
        sidechain_gain_db: if expected >= 72 {
            read_f32(52)
        } else {
            defaults.sidechain_gain_db
        },
        sidechain_mix: if expected >= 72 {
            read_f32(56)
        } else {
            defaults.sidechain_mix
        },
        sidechain_eq_mode: if expected >= 72 {
            SidechainEqMode::from_choice(read_u32(60))?
        } else {
            defaults.sidechain_eq_mode
        },
        sidechain_eq_freq_hz: if expected >= 72 {
            read_f32(64)
        } else {
            defaults.sidechain_eq_freq_hz
        },
        sidechain_eq_q: if expected >= 72 {
            read_f32(68)
        } else {
            defaults.sidechain_eq_q
        },
        attack_curve: if expected >= 80 {
            BallisticsCurve::from_stable_id(read_u32(72))?
        } else {
            defaults.attack_curve
        },
        release_curve: if expected >= 80 {
            BallisticsCurve::from_stable_id(read_u32(76))?
        } else {
            defaults.release_curve
        },
        hold_ms: if expected == STATE_BYTES {
            read_f32(80)
        } else {
            defaults.hold_ms
        },
        range_db: if expected == STATE_BYTES {
            read_f32(84)
        } else {
            defaults.range_db
        },
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn validate(settings: CompressorSettings) -> Result<(), DeviceContractError> {
    for (id, value) in [
        (parameter::HOLD, settings.hold_ms),
        (parameter::RANGE, settings.range_db),
        (parameter::THRESHOLD, settings.threshold_db),
        (parameter::RATIO, settings.ratio),
        (parameter::ATTACK, settings.attack_ms),
        (parameter::RELEASE, settings.release_ms),
        (parameter::KNEE, settings.knee_db),
        (parameter::MAKEUP, settings.makeup_db),
        (parameter::DRY_WET, settings.dry_wet),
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
    Ok(())
}

pub(super) fn encode(
    settings: CompressorSettings,
) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for value in [
        settings.threshold_db,
        settings.ratio,
        settings.attack_ms,
        settings.release_ms,
        settings.knee_db,
        settings.makeup_db,
        settings.dry_wet,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    for value in [
        settings.detector as u32,
        settings.mode as u32,
        settings.envelope as u32,
        u32::from(settings.auto_release),
        u32::from(settings.auto_makeup),
        settings.lookahead as u32,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload.extend_from_slice(&settings.sidechain_gain_db.to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_mix.to_le_bytes());
    payload.extend_from_slice(&(settings.sidechain_eq_mode as u32).to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_eq_freq_hz.to_le_bytes());
    payload.extend_from_slice(&settings.sidechain_eq_q.to_le_bytes());
    payload.extend_from_slice(&settings.attack_curve.to_stable_id().to_le_bytes());
    payload.extend_from_slice(&settings.release_curve.to_stable_id().to_le_bytes());
    payload.extend_from_slice(&settings.hold_ms.to_le_bytes());
    payload.extend_from_slice(&settings.range_db.to_le_bytes());
    NativeDeviceState::new(COMPRESSOR_TYPE_ID, COMPRESSOR_STATE_VERSION, payload)
}

impl CompressorSettings {
    // At full travel retain the previous unrestricted law, including
    // above-unity input and expansion below the nominal display floor.
    pub(super) fn limit_reduction(self, reduction_db: f64) -> f64 {
        if self.range_db < 60.0 {
            reduction_db.max(-f64::from(self.range_db))
        } else {
            reduction_db
        }
    }
}

pub(super) fn auto_makeup_db(settings: CompressorSettings) -> f64 {
    if !settings.auto_makeup || settings.mode != CompressorMode::Compress {
        return 0.0;
    }
    (-0.5 * f64::from(settings.threshold_db) * (1.0 - 1.0 / f64::from(settings.ratio)))
        .clamp(0.0, 24.0)
        .min(f64::from(settings.range_db) * 0.5)
}

/// Bounded control-side static knee curve, independent of detector timing.
#[derive(Clone, Debug, PartialEq)]
pub struct CompressorTransferCurve {
    pub points: [[f32; 2]; 129],
}

/// Steady detector input is -60..0 dB; output is normalized to -66..24 dB.
/// Uses the same gain-reduction law as the runtime, including manual and auto makeup.
pub fn transfer_curve(
    state: &NativeDeviceState,
) -> Result<CompressorTransferCurve, DeviceContractError> {
    let settings = decode(state)?;
    let makeup = f64::from(settings.makeup_db) + auto_makeup_db(settings);
    let points = std::array::from_fn(|index| {
        let x = index as f64 / 128.0;
        let input_db = -60.0 + x * 60.0;
        let wet_gain_db = settings.limit_reduction(gain_reduction_db_for_mode(
            input_db,
            f64::from(settings.threshold_db),
            f64::from(settings.ratio),
            f64::from(settings.knee_db),
            settings.mode,
        )) + makeup;
        let mix = f64::from(settings.dry_wet);
        let output_db = if mix == 1.0 {
            input_db + wet_gain_db
        } else if mix == 0.0 {
            input_db
        } else {
            let wet_linear = hex_dsp::Decibels::new(wet_gain_db)
                .and_then(hex_dsp::Decibels::linear_amplitude)
                .map_or(0.0, hex_dsp::LinearAmplitude::value);
            let blended = (1.0 - mix) + mix * wet_linear;
            input_db
                + hex_dsp::LinearAmplitude::new(blended)
                    .ok()
                    .and_then(hex_dsp::LinearAmplitude::decibels)
                    .map_or(SILENCE_FLOOR_DB, hex_dsp::Decibels::value)
        };
        [x as f32, ((output_db + 66.0) / 90.0) as f32]
    });
    Ok(CompressorTransferCurve { points })
}
