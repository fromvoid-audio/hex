//! Saturator parameter identities, bindings, and descriptors.
use super::*;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const DRIVE: ParameterId = ParameterId::from_static(1);
    pub const OUTPUT: ParameterId = ParameterId::from_static(2);
    pub const DRY_WET: ParameterId = ParameterId::from_static(3);
    pub const CURVE: ParameterId = ParameterId::from_static(4);
    pub const BASE: ParameterId = ParameterId::from_static(5);
    pub const COLOR: ParameterId = ParameterId::from_static(6);
    pub const COLOR_FREQ: ParameterId = ParameterId::from_static(7);
    pub const COLOR_WIDTH: ParameterId = ParameterId::from_static(8);
    pub const COLOR_DEPTH: ParameterId = ParameterId::from_static(9);
    pub const SOFT_CLIP_OUT: ParameterId = ParameterId::from_static(10);
    pub const DC_FILTER: ParameterId = ParameterId::from_static(11);
    pub const WS_DRIVE: ParameterId = ParameterId::from_static(12);
    pub const WS_CURVE: ParameterId = ParameterId::from_static(13);
    pub const WS_DEPTH: ParameterId = ParameterId::from_static(14);
    pub const WS_LIN: ParameterId = ParameterId::from_static(15);
    pub const WS_DAMP: ParameterId = ParameterId::from_static(16);
    pub const WS_PERIOD: ParameterId = ParameterId::from_static(17);
}

const LOG_SCALAR_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };

pub(super) const BINDINGS: [crate::parameter_binding::Binding<SaturatorSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::DRIVE,
            label: hex_lattice_contract::ParameterLabel::from_static("drive"),
            kind: ParameterKind::Float {
                min: -36.0,
                max: 36.0,
                unit: Some("db"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.drive_db,
        |c, v| c.drive_db = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::OUTPUT,
            label: hex_lattice_contract::ParameterLabel::from_static("output"),
            kind: ParameterKind::Float {
                min: -36.0,
                max: 6.0,
                unit: Some("db"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.output_db,
        |c, v| c.output_db = v,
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
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.dry_wet,
        |c, v| c.dry_wet = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::CURVE,
            label: hex_lattice_contract::ParameterLabel::from_static("curve"),
            kind: ParameterKind::Choice {
                labels: CURVE_LABELS,
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::CHOICE_ENVELOPE,
        |c| c.curve.to_index(),
        |c, v| {
            c.curve =
                SaturationCurve::from_index(v).ok_or(DeviceContractError::InvalidParameterValue)?;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::BASE,
            label: hex_lattice_contract::ParameterLabel::from_static("base"),
            kind: ParameterKind::Float {
                min: -36.0,
                max: 36.0,
                unit: Some("db"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.base_db,
        |c, v| c.base_db = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::COLOR,
            label: hex_lattice_contract::ParameterLabel::from_static("color"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::BOOLEAN_ENVELOPE,
        |c| c.color,
        |c, v| c.color = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::COLOR_FREQ,
            label: hex_lattice_contract::ParameterLabel::from_static("freq"),
            kind: ParameterKind::Float {
                min: 30.0,
                max: 15_000.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(1_000.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SCALAR_ENVELOPE,
        |c| c.color_freq_hz,
        |c, v| c.color_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::COLOR_WIDTH,
            label: hex_lattice_contract::ParameterLabel::from_static("width"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.color_width,
        |c, v| c.color_width = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::COLOR_DEPTH,
            label: hex_lattice_contract::ParameterLabel::from_static("depth"),
            kind: ParameterKind::Float {
                min: -24.0,
                max: 24.0,
                unit: Some("db"),
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.color_depth_db,
        |c, v| c.color_depth_db = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::SOFT_CLIP_OUT,
            label: hex_lattice_contract::ParameterLabel::from_static("soft clip"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::BOOLEAN_ENVELOPE,
        |c| c.soft_clip_out,
        |c, v| c.soft_clip_out = v,
    ),
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::DC_FILTER,
            label: hex_lattice_contract::ParameterLabel::from_static("dc"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::BOOLEAN_ENVELOPE,
        |c| c.dc_filter,
        |c, v| c.dc_filter = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_DRIVE,
            label: hex_lattice_contract::ParameterLabel::from_static("ws drive"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_drive,
        |c, v| c.ws_drive = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_CURVE,
            label: hex_lattice_contract::ParameterLabel::from_static("ws curve"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_curve,
        |c, v| c.ws_curve = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_DEPTH,
            label: hex_lattice_contract::ParameterLabel::from_static("ws depth"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_depth,
        |c, v| c.ws_depth = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_LIN,
            label: hex_lattice_contract::ParameterLabel::from_static("ws lin"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_lin,
        |c, v| c.ws_lin = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_DAMP,
            label: hex_lattice_contract::ParameterLabel::from_static("ws damp"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_damp,
        |c, v| c.ws_damp = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WS_PERIOD,
            label: hex_lattice_contract::ParameterLabel::from_static("ws period"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        crate::parameter_binding::SCALAR_ENVELOPE,
        |c| c.ws_period,
        |c, v| c.ws_period = v,
    ),
];
pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);
