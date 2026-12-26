//! Values and parameter bindings of this shape.

use super::{PARAMETERS, parameter};
use hex_lattice_contract::{
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::eq_three) struct Settings {
    pub(in crate::eq_three) high_pass: bool,
    pub(in crate::eq_three) low_gain_db: f32,
    pub(in crate::eq_three) mid_gain_db: f32,
    pub(in crate::eq_three) mid_freq_hz: f32,
    pub(in crate::eq_three) high_gain_db: f32,
    pub(in crate::eq_three) output_gain_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            high_pass: false,
            low_gain_db: 0.0,
            mid_gain_db: 0.0,
            mid_freq_hz: 1_000.0,
            high_gain_db: 0.0,
            output_gain_db: 0.0,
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

const HPF_SEMANTICS: ParameterSemantics = ParameterSemantics {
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

pub(in crate::eq_three) const BINDINGS: [crate::parameter_binding::Binding<Settings>; PARAMETERS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW,
            "low",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.low_gain_db,
        |s, v| s.low_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID,
            "mid",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.mid_gain_db,
        |s, v| s.mid_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH,
            "high",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.high_gain_db,
        |s, v| s.high_gain_db = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::HIGH_PASS,
            label: hex_lattice_contract::ParameterLabel::from_static("high pass"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        HPF_SEMANTICS,
        |s| s.high_pass,
        |s, v| s.high_pass = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_FREQ,
            "mid freq",
            120.0,
            7_500.0,
            1_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.mid_freq_hz,
        |s, v| s.mid_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::OUTPUT_GAIN,
            "output",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.output_gain_db,
        |s, v| s.output_gain_db = v,
    ),
];
