//! Oscillator, routing and carrier parameters: the first fields of Vector's
//! state. Their IDs and domains are part of saved projects.
use hex_lattice_contract::{
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};

pub const fn oscillator_ratio(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static((operator - 1) * 3 + 1)
}

pub const fn oscillator_level(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static((operator - 1) * 3 + 2)
}

pub const fn oscillator_phase(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static((operator - 1) * 3 + 3)
}

/// Returns a parameter ID for a directed connection; self-feedback is reserved.
/// The zero ID sentinel denotes an invalid or reserved endpoint pair.
pub const fn modulation(source: u32, target: u32) -> ParameterId {
    if source == 0 || source > 4 || target == 0 || target > 4 || source == target {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(12 + (source - 1) * 4 + target)
}

pub const fn carrier(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(28 + operator)
}

/// The largest f32 below one turn.
const PHASE_MAX: f32 = f32::from_bits(0x3f7f_ffff);

const fn float_parameter(
    id: u32,
    label: &'static str,
    min: f32,
    max: f32,
    unit: Option<&'static str>,
    default: f32,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(id),
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}

/// Self-feedback IDs (13, 18, 23 and 28) are reserved.
pub(super) static PARAMETERS: [ParameterDescriptor; 28] = [
    float_parameter(1, "op1 ratio", 1.0 / 128.0, 128.0, Some("x"), 1.0),
    float_parameter(2, "op1 level", 0.0, 8.0, Some("linear"), 1.0),
    float_parameter(3, "op1 phase", 0.0, PHASE_MAX, Some("turns"), 0.0),
    float_parameter(4, "op2 ratio", 1.0 / 128.0, 128.0, Some("x"), 2.0),
    float_parameter(5, "op2 level", 0.0, 8.0, Some("linear"), 1.0),
    float_parameter(6, "op2 phase", 0.0, PHASE_MAX, Some("turns"), 0.0),
    float_parameter(7, "op3 ratio", 1.0 / 128.0, 128.0, Some("x"), 3.0),
    float_parameter(8, "op3 level", 0.0, 8.0, Some("linear"), 1.0),
    float_parameter(9, "op3 phase", 0.0, PHASE_MAX, Some("turns"), 0.0),
    float_parameter(10, "op4 ratio", 1.0 / 128.0, 128.0, Some("x"), 4.0),
    float_parameter(11, "op4 level", 0.0, 8.0, Some("linear"), 1.0),
    float_parameter(12, "op4 phase", 0.0, PHASE_MAX, Some("turns"), 0.0),
    float_parameter(14, "op1 to op2", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(15, "op1 to op3", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(16, "op1 to op4", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(17, "op2 to op1", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(19, "op2 to op3", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(20, "op2 to op4", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(21, "op3 to op1", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(22, "op3 to op2", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(24, "op3 to op4", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(25, "op4 to op1", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(26, "op4 to op2", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(27, "op4 to op3", -8.0, 8.0, Some("turns"), 0.0),
    float_parameter(29, "op1 carrier", -1.0, 1.0, Some("linear"), 1.0),
    float_parameter(30, "op2 carrier", -1.0, 1.0, Some("linear"), 0.0),
    float_parameter(31, "op3 carrier", -1.0, 1.0, Some("linear"), 0.0),
    float_parameter(32, "op4 carrier", -1.0, 1.0, Some("linear"), 0.0),
];
