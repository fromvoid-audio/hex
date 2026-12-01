//! Parameter semantics, binding table, and ID validation for Reverb automation.
use super::AutomatedSettings;
use crate::parameter_binding::{Binding, SCALAR_ENVELOPE};
use hex_lattice_contract::{
    DeviceContractError, ParameterId, ParameterModulation, ParameterSemantics,
};

const SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
    ..SCALAR_ENVELOPE
};
const LOG_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
    ..SEMANTICS
};
const BOOLEAN_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
};
const CHOICE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};
// These controls participate in output mixing or input/tail decisions on
// every host frame, including when the room tank advances less frequently.
const HOST_MIX: ParameterSemantics = ParameterSemantics {
    modulation: ParameterModulation::SampleRate,
    ..SEMANTICS
};
const HOST_DECAY: ParameterSemantics = ParameterSemantics {
    modulation: ParameterModulation::SampleRate,
    ..LOG_SEMANTICS
};
const HOST_SWITCH: ParameterSemantics = ParameterSemantics {
    modulation: ParameterModulation::SampleRate,
    ..BOOLEAN_SEMANTICS
};
pub(in crate::reverb::runtime) const SMOOTH_INDEX: usize = 23;
pub(in crate::reverb::runtime) const FREEZE_INDEX: usize = 25;
pub(super) const BINDINGS: [Binding<AutomatedSettings>; 33] = [
    Binding::float(
        crate::reverb::DESCRIPTORS[0],
        HOST_DECAY,
        |s| s.decay,
        |s, v| s.decay = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[1],
        HOST_MIX,
        |s| s.dry_wet,
        |s, v| s.dry_wet = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[2],
        BOOLEAN_SEMANTICS,
        |s| s.lo_cut,
        |s, v| s.lo_cut = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[3],
        LOG_SEMANTICS,
        |s| s.lo_freq,
        |s, v| s.lo_freq = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[4],
        BOOLEAN_SEMANTICS,
        |s| s.hi_cut,
        |s, v| s.hi_cut = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[5],
        LOG_SEMANTICS,
        |s| s.hi_freq,
        |s, v| s.hi_freq = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[6],
        SEMANTICS,
        |s| s.predelay,
        |s, v| s.predelay = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[7],
        BOOLEAN_SEMANTICS,
        |s| s.spin,
        |s, v| s.spin = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[8],
        SEMANTICS,
        |s| s.spin_amount,
        |s, v| s.spin_amount = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[9],
        LOG_SEMANTICS,
        |s| s.spin_rate,
        |s, v| s.spin_rate = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[10],
        SEMANTICS,
        |s| s.shape,
        |s, v| s.shape = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[11],
        BOOLEAN_SEMANTICS,
        |s| s.high,
        |s, v| s.high = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[12],
        LOG_SEMANTICS,
        |s| s.high_freq,
        |s, v| s.high_freq = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[13],
        LOG_SEMANTICS,
        |s| s.high_ratio,
        |s, v| s.high_ratio = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[14],
        BOOLEAN_SEMANTICS,
        |s| s.low,
        |s, v| s.low = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[15],
        LOG_SEMANTICS,
        |s| s.low_freq,
        |s, v| s.low_freq = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[16],
        LOG_SEMANTICS,
        |s| s.low_ratio,
        |s, v| s.low_ratio = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[17],
        SEMANTICS,
        |s| s.diffusion,
        |s, v| s.diffusion = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[18],
        SEMANTICS,
        |s| s.scale,
        |s, v| s.scale = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[19],
        LOG_SEMANTICS,
        |s| s.size,
        |s, v| s.size = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[20],
        BOOLEAN_SEMANTICS,
        |s| s.chorus,
        |s, v| s.chorus = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[21],
        SEMANTICS,
        |s| s.chorus_amount,
        |s, v| s.chorus_amount = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[22],
        LOG_SEMANTICS,
        |s| s.chorus_rate,
        |s, v| s.chorus_rate = v,
    ),
    Binding::choice(
        crate::reverb::DESCRIPTORS[23],
        CHOICE_SEMANTICS,
        |s| s.smooth,
        |s, v| {
            s.smooth = v;
            Ok(())
        },
    ),
    Binding::choice(
        crate::reverb::DESCRIPTORS[24],
        CHOICE_SEMANTICS,
        |s| s.density,
        |s, v| {
            s.density = v;
            Ok(())
        },
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[25],
        HOST_SWITCH,
        |s| s.freeze,
        |s, v| s.freeze = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[26],
        BOOLEAN_SEMANTICS,
        |s| s.flat,
        |s, v| s.flat = v,
    ),
    Binding::boolean(
        crate::reverb::DESCRIPTORS[27],
        HOST_SWITCH,
        |s| s.cut,
        |s, v| s.cut = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[28],
        SEMANTICS,
        |s| s.stereo,
        |s, v| s.stereo = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[29],
        SEMANTICS,
        |s| s.reflect,
        |s, v| s.reflect = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[30],
        SEMANTICS,
        |s| s.diffuse,
        |s, v| s.diffuse = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[31],
        LOG_SEMANTICS,
        |s| s.lo_q,
        |s, v| s.lo_q = v,
    ),
    Binding::float(
        crate::reverb::DESCRIPTORS[32],
        LOG_SEMANTICS,
        |s| s.hi_q,
        |s, v| s.hi_q = v,
    ),
];
pub(in crate::reverb) fn supports(id: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, id).is_ok()
}
pub(in crate::reverb) fn semantics(id: ParameterId) -> Option<ParameterSemantics> {
    crate::parameter_binding::binding(&BINDINGS, id)
        .ok()
        .map(|b| b.semantics)
}
pub(in crate::reverb) fn validate_ids(ids: &[ParameterId]) -> Result<(), DeviceContractError> {
    if ids.is_empty() || ids.windows(2).any(|p| p[0] >= p[1]) || ids.iter().any(|&id| !supports(id))
    {
        return Err(DeviceContractError::UnsupportedProcessingClass);
    }
    Ok(())
}
