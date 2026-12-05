//! Parameter descriptors, semantics, sync divisions, and typed bindings for Auto Pan.
use super::*;

pub(super) const SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };

pub(super) const SMOOTHED_CHOICE_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::CHOICE_ENVELOPE
    };

pub(super) const SMOOTHED_BOOL_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::BOOLEAN_ENVELOPE
    };

pub(super) const SYNC_DIVISION_LABELS: &[&str] = &[
    "1/64", "1/32", "1/16t", "1/16", "1/16d", "1/8t", "1/8", "1/8d", "1/4t", "1/4", "1/4d", "1/2",
    "1 bar", "2 bars", "4 bars", "8 bars",
];

pub(super) const SYNC_DIVISION_BEATS: [f64; 16] = [
    1.0 / 16.0,
    1.0 / 8.0,
    1.0 / 6.0,
    1.0 / 4.0,
    3.0 / 8.0,
    1.0 / 3.0,
    0.5,
    0.75,
    2.0 / 3.0,
    1.0,
    1.5,
    2.0,
    4.0,
    8.0,
    16.0,
    32.0,
];

pub(super) const BINDINGS: [crate::parameter_binding::Binding<AutoPanSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::AMOUNT,
            label: hex_lattice_contract::ParameterLabel::from_static("amount"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.amount,
        |c, v| c.amount = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::RATE,
            label: hex_lattice_contract::ParameterLabel::from_static("rate"),
            kind: ParameterKind::Float {
                min: 0.05,
                max: 20.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..SMOOTHED_ENVELOPE
        },
        |c| c.rate_hz,
        |c, v| c.rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::RIGHT_PHASE,
            label: hex_lattice_contract::ParameterLabel::from_static("right phase"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 360.0,
                unit: Some("deg"),
            },
            default: ParameterValue::Float(180.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.right_phase_degrees,
        |c, v| c.right_phase_degrees = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::WAVEFORM,
            label: hex_lattice_contract::ParameterLabel::from_static("waveform"),
            kind: ParameterKind::Choice {
                labels: &["sine", "triangle", "saw up", "saw down", "square", "random"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.waveform as u32,
        |c, v| {
            c.waveform = Waveform::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("mode"),
            kind: ParameterKind::Choice {
                labels: &["panning", "tremolo"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.mode as u32,
        |c, v| {
            c.mode = PanMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::RATE_MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("rate mode"),
            kind: ParameterKind::Choice {
                labels: &["hz", "sync"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.rate_mode as u32,
        |c, v| {
            c.rate_mode = RateMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::SYNC_DIVISION,
            label: hex_lattice_contract::ParameterLabel::from_static("sync"),
            kind: ParameterKind::Choice {
                labels: SYNC_DIVISION_LABELS,
            },
            default: ParameterValue::Choice(9),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.sync_division.to_choice(),
        |c, v| {
            c.sync_division = SyncDivision::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::OFFSET,
            label: hex_lattice_contract::ParameterLabel::from_static("offset"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 360.0,
                unit: Some("deg"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.offset_degrees,
        |c, v| c.offset_degrees = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::SHAPE,
            label: hex_lattice_contract::ParameterLabel::from_static("shape"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.shape,
        |c, v| c.shape = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::INVERT,
            label: hex_lattice_contract::ParameterLabel::from_static("invert"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.invert,
        |c, v| c.invert = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::STEREO_MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("stereo"),
            kind: ParameterKind::Choice {
                labels: &["phase", "spin"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.stereo_mode as u32,
        |c, v| {
            c.stereo_mode = StereoMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::SPIN,
            label: hex_lattice_contract::ParameterLabel::from_static("spin"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.spin,
        |c, v| c.spin = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MOD_MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("att/mod"),
            kind: ParameterKind::Choice {
                labels: &["attenuate", "modulate"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.mod_mode as u32,
        |c, v| {
            c.mod_mode = ModMode::from_choice(v)?;
            Ok(())
        },
    ),
];
pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);
