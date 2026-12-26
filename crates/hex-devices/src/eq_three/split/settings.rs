//! Values and parameter bindings of this shape.

use super::{
    MAX_FREQ_HIGH_HZ, MAX_FREQ_LOW_HZ, MAX_GAIN_DB, MIN_FREQ_HIGH_HZ, MIN_FREQ_LOW_HZ, MIN_GAIN_DB,
    PARAMETERS, SLOPES, parameter,
};
use hex_lattice_contract::{
    DeviceContractError, ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation,
    ParameterNormalization, ParameterPresentation, ParameterSemantics, ParameterSmoothing,
    ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::eq_three) struct Settings {
    pub(in crate::eq_three) gain_low_db: f32,
    pub(in crate::eq_three) gain_mid_db: f32,
    pub(in crate::eq_three) gain_high_db: f32,
    pub(in crate::eq_three) kill_low: bool,
    pub(in crate::eq_three) kill_mid: bool,
    pub(in crate::eq_three) kill_high: bool,
    pub(in crate::eq_three) freq_low_hz: f32,
    pub(in crate::eq_three) freq_high_hz: f32,
    pub(in crate::eq_three) slope: u32,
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

pub(in crate::eq_three) const BINDINGS: [crate::parameter_binding::Binding<Settings>; PARAMETERS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW,
            "low",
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
            parameter::MID,
            "mid",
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
            parameter::HIGH,
            "high",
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
