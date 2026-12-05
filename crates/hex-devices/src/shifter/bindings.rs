use super::*;

const SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };

const LOG_SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
        ..SMOOTHED_ENVELOPE
    };

const SMOOTHED_CHOICE_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::CHOICE_ENVELOPE
    };

const SMOOTHED_BOOL_ENVELOPE: hex_lattice_contract::ParameterSemantics =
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

pub(super) const BINDINGS: [crate::parameter_binding::Binding<ShifterSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("mode"),
            kind: ParameterKind::Choice {
                labels: &["pitch", "freq", "ring"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.mode as u32,
        |c, v| {
            c.mode = ShifterMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::COARSE_ST,
            label: hex_lattice_contract::ParameterLabel::from_static("coarse"),
            kind: ParameterKind::Float {
                min: -24.0,
                max: 24.0,
                unit: Some("st"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.coarse_st,
        |c, v| c.coarse_st = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::FINE_CT,
            label: hex_lattice_contract::ParameterLabel::from_static("fine"),
            kind: ParameterKind::Float {
                min: -50.0,
                max: 50.0,
                unit: Some("ct"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.fine_ct,
        |c, v| c.fine_ct = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::COARSE_HZ,
            label: hex_lattice_contract::ParameterLabel::from_static("coarse"),
            kind: ParameterKind::Float {
                min: -5_000.0,
                max: 5_000.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.coarse_hz,
        |c, v| c.coarse_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::FINE_HZ,
            label: hex_lattice_contract::ParameterLabel::from_static("fine"),
            kind: ParameterKind::Float {
                min: -500.0,
                max: 500.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.fine_hz,
        |c, v| c.fine_hz = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::WIDE,
            label: hex_lattice_contract::ParameterLabel::from_static("wide"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.wide,
        |c, v| c.wide = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WINDOW_MS,
            label: hex_lattice_contract::ParameterLabel::from_static("window"),
            kind: ParameterKind::Float {
                min: 1.0,
                max: 100.0,
                unit: Some("ms"),
            },
            default: ParameterValue::Float(10.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.window_ms,
        |c, v| c.window_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::TONE_HZ,
            label: hex_lattice_contract::ParameterLabel::from_static("tone"),
            kind: ParameterKind::Float {
                min: 100.0,
                max: 22_000.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(22_000.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.tone_hz,
        |c, v| c.tone_hz = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::DELAY_ENABLED,
            label: hex_lattice_contract::ParameterLabel::from_static("delay"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.delay_enabled,
        |c, v| c.delay_enabled = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::DELAY_SYNC,
            label: hex_lattice_contract::ParameterLabel::from_static("delay sync"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(true),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.delay_sync,
        |c, v| c.delay_sync = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::DELAY_TIME_MS,
            label: hex_lattice_contract::ParameterLabel::from_static("time"),
            kind: ParameterKind::Float {
                min: 1.0,
                max: 2_000.0,
                unit: Some("ms"),
            },
            default: ParameterValue::Float(250.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.delay_time_ms,
        |c, v| c.delay_time_ms = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::DELAY_DIVISION,
            label: hex_lattice_contract::ParameterLabel::from_static("div"),
            kind: ParameterKind::Choice {
                labels: SYNC_DIVISION_LABELS,
            },
            default: ParameterValue::Choice(9),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.delay_division.to_choice(),
        |c, v| {
            c.delay_division = SyncDivision::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::FEEDBACK,
            label: hex_lattice_contract::ParameterLabel::from_static("feedback"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 0.95,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.feedback,
        |c, v| c.feedback = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_WAVEFORM,
            label: hex_lattice_contract::ParameterLabel::from_static("lfo wave"),
            kind: ParameterKind::Choice {
                labels: &["sine", "tri", "saw up", "saw dn", "square", "s&h"],
            },
            default: ParameterValue::Choice(1),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.lfo_waveform as u32,
        |c, v| {
            c.lfo_waveform = LfoWaveform::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_RATE_MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("lfo sync"),
            kind: ParameterKind::Choice {
                labels: &["hz", "sync"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.lfo_rate_mode as u32,
        |c, v| {
            c.lfo_rate_mode = RateMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::LFO_RATE_HZ,
            label: hex_lattice_contract::ParameterLabel::from_static("rate"),
            kind: ParameterKind::Float {
                min: 0.05,
                max: 40.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.lfo_rate_hz,
        |c, v| c.lfo_rate_hz = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_SYNC_DIVISION,
            label: hex_lattice_contract::ParameterLabel::from_static("lfo div"),
            kind: ParameterKind::Choice {
                labels: SYNC_DIVISION_LABELS,
            },
            default: ParameterValue::Choice(9),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.lfo_sync_division.to_choice(),
        |c, v| {
            c.lfo_sync_division = SyncDivision::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::LFO_DUTY,
            label: hex_lattice_contract::ParameterLabel::from_static("duty c"),
            kind: ParameterKind::Float {
                min: -1.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.lfo_duty,
        |c, v| c.lfo_duty = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_STEREO_MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("stereo"),
            kind: ParameterKind::Choice {
                labels: &["phase", "spin"],
            },
            default: ParameterValue::Choice(1),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_CHOICE_ENVELOPE,
        |c| c.lfo_stereo_mode as u32,
        |c, v| {
            c.lfo_stereo_mode = StereoMode::from_choice(v)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::LFO_STEREO_AMOUNT,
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
        |c| c.lfo_stereo_amount,
        |c, v| c.lfo_stereo_amount = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::LFO_AMOUNT,
            label: hex_lattice_contract::ParameterLabel::from_static("amount"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.lfo_amount,
        |c, v| c.lfo_amount = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::ENV_ENABLED,
            label: hex_lattice_contract::ParameterLabel::from_static("env fol"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.env_enabled,
        |c, v| c.env_enabled = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::ENV_ATTACK_MS,
            label: hex_lattice_contract::ParameterLabel::from_static("attack"),
            kind: ParameterKind::Float {
                min: 0.5,
                max: 500.0,
                unit: Some("ms"),
            },
            default: ParameterValue::Float(6.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.env_attack_ms,
        |c, v| c.env_attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::ENV_RELEASE_MS,
            label: hex_lattice_contract::ParameterLabel::from_static("release"),
            kind: ParameterKind::Float {
                min: 5.0,
                max: 2_000.0,
                unit: Some("ms"),
            },
            default: ParameterValue::Float(200.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.env_release_ms,
        |c, v| c.env_release_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::ENV_AMOUNT,
            label: hex_lattice_contract::ParameterLabel::from_static("env amt"),
            kind: ParameterKind::Float {
                min: -1.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.env_amount,
        |c, v| c.env_amount = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::DRIVE_ENABLED,
            label: hex_lattice_contract::ParameterLabel::from_static("drive"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_BOOL_ENVELOPE,
        |c| c.drive_enabled,
        |c, v| c.drive_enabled = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::OUTPUT_GAIN_DB,
            label: hex_lattice_contract::ParameterLabel::from_static("output"),
            kind: ParameterKind::Float {
                min: -24.0,
                max: 24.0,
                unit: Some("db"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.output_gain_db,
        |c, v| c.output_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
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
        SMOOTHED_ENVELOPE,
        |c| c.dry_wet,
        |c, v| c.dry_wet = v,
    ),
];

pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);
