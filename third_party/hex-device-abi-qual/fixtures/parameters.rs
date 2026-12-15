//! Encode stock metadata for standalone comparison modules.
use hex_lattice_contract::{
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
    package_abi::*,
};

pub fn describe(
    list: &[ParameterDescriptor],
    index: u32,
    out: &mut AbiParameterDescriptor,
    is_setup: impl FnOnce(ParameterId) -> bool,
) -> bool {
    let label_query = index & CHOICE_QUERY != 0;
    let slot = if label_query {
        (index & !CHOICE_QUERY) >> 8
    } else {
        index
    };
    let Some(d) = list.get(slot as usize) else {
        return false;
    };
    out.id = d.id.value();
    let mut label = d.label.as_str();
    match d.kind {
        ParameterKind::Bool => {
            out.flags = PARAM_BOOLEAN;
            out.max = 1.;
        }
        ParameterKind::Choice { labels } => {
            out.flags = PARAM_CHOICE;
            if is_setup(d.id) {
                out.flags |= PARAM_SETUP;
            }
            out.max = (labels.len() - 1) as f32;
            if label_query {
                let Some(text) = labels.get((index & 255) as usize) else {
                    return false;
                };
                label = text;
            }
        }
        ParameterKind::Float { min, max, unit } => {
            out.min = min;
            out.max = max;
            let Some(unit) = PARAM_UNITS.iter().position(|u| *u == unit.unwrap_or("")) else {
                return false;
            };
            out.flags = (unit as u32) << 8
                | match d.presentation {
                    ParameterPresentation::Linear => 0,
                    ParameterPresentation::Logarithmic => PARAM_LOG,
                    ParameterPresentation::LinearAmplitudeDecibels => PARAM_AMPLITUDE,
                };
        }
    }
    out.default_value = match d.default {
        ParameterValue::Bool(b) => u8::from(b) as f32,
        ParameterValue::Choice(c) => c as f32,
        ParameterValue::Float(f) => f,
    };
    let Some(dst) = out.name.get_mut(..label.len()) else {
        return false;
    };
    dst.copy_from_slice(label.as_bytes());
    out.name_len = label.len() as u32;
    true
}
