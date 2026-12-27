//! Control-side device preview curves, frequency responses, and Vector FM
//! topology queries for GPUI device panels.

pub use crate::auto_pan::{
    AutoPanWaveformPreview, waveform_preview as native_auto_pan_waveform_preview,
};
pub use crate::chorus::{ChorusPreview, preview as native_chorus_preview};
pub use crate::compressor::{
    BallisticsCurve as CompressorBallisticsCurve,
    BallisticsCurvePreview as CompressorBallisticsCurvePreview, CompressorTransferCurve,
    ballistics_curve_preview as native_compressor_ballistics_curve_preview,
    transfer_curve as native_compressor_transfer_curve,
};
pub use crate::filter::response as native_filter_response;
pub use crate::filter_delay::{FilterDelayTap, preview as native_filter_delay_preview};
pub use crate::operator_state::algorithms::CATALOG as native_operator_algorithms;
pub use crate::operator_state::{
    DEFAULT_FM_DEPTH_TURNS as NATIVE_OPERATOR_DEFAULT_FM_DEPTH_TURNS,
    MAX_MOD_MODE_FM_DEPTH_TURNS as NATIVE_OPERATOR_MAX_FM_DEPTH_TURNS, OperatorFmSummary,
    SUPPORTED_NON_PITCH_AUDIO_RATE_TARGETS as NATIVE_OPERATOR_NON_PITCH_AUDIO_RATE_TARGETS,
    VectorModError as NativeOperatorModError,
    fm_depth_turns_from_mod_depth as native_operator_fm_depth_turns,
    mod_depth_from_fm_depth_turns as native_operator_mod_depth_from_turns,
    operator_can_map_fm_edge as native_operator_can_map_fm_edge,
    operator_filter_frequency_response as native_operator_filter_frequency_response,
    operator_fm_summary as native_operator_fm_summary,
    operator_set_fm_edge_depth as native_operator_set_fm_edge_depth,
    operator_toggle_fm_edge as native_operator_toggle_fm_edge,
};
pub use crate::operator_waveform::builtin_waveform_preview as native_operator_waveform_preview;
pub use crate::overdrive::{
    OverdriveFilterResponse, filter_response as native_overdrive_filter_response,
};
pub use crate::redux::{CrushPreview, preview as native_crush_preview};
pub use crate::reverb::{ReverbPreview, preview as native_reverb_preview};
pub use crate::saturator::{
    SaturatorTransferCurve, transfer_curve as native_saturator_transfer_curve,
};
pub use crate::shifter::{ShifterLfoPreview, lfo_preview as native_shifter_lfo_preview};
pub use crate::wave_bank::preview as native_wave_bank_preview;

/// Adapt an edited control bank for the panel's preview math only. The actual
/// project, cache key, runtime and subsequent edits retain the package state.
pub fn effect_preview_state(
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<hex_lattice_contract::NativeDeviceState, hex_lattice_contract::DeviceContractError> {
    use hex_lattice_contract::DeviceContractError::InvalidDescriptor;
    let panel = crate::effect_panel_type(state.type_id());
    if panel == state.type_id() {
        return Ok(state.clone());
    }
    let package = crate::native_registry()?
        .definition(state.type_id())
        .ok_or(InvalidDescriptor)?;
    if package.editor_type() == panel {
        return package.editor_state(state);
    }
    let builtin = crate::builtin_effect_registry()?
        .definition(panel)
        .ok_or(InvalidDescriptor)?;
    let mut preview = builtin.default_state()?;
    // Apply link mode before the timing pair so unlinked values stay independent.
    if panel == crate::delay::TYPE_ID {
        let link = crate::delay::LINK;
        preview = builtin.patch_parameter(&preview, link, package.read_parameter(state, link)?)?;
    }
    // The published panel already validated the complete parameter bank.
    // Older signed compressors and Kilns leave newer controls at neutral values.
    let parameters =
        if panel == crate::compressor::COMPRESSOR_TYPE_ID || panel == crate::kiln::KILN_TYPE_ID {
            package.descriptors_for_state(state)?
        } else {
            builtin.descriptors_for_state(&preview)?
        };
    for parameter in parameters {
        let value = package.read_parameter(state, parameter.id)?;
        if value != builtin.read_parameter(&preview, parameter.id)? {
            preview = builtin.patch_parameter(&preview, parameter.id, value)?;
        }
    }
    Ok(preview)
}

/// Resolve only the presentation type of an installed instrument.
pub fn instrument_panel_type(
    id: hex_lattice_contract::DeviceTypeId,
) -> hex_lattice_contract::DeviceTypeId {
    if !id.as_str().is_ok_and(|s| s.starts_with("hex.pkg.")) {
        return id;
    }
    crate::native_instrument_registry()
        .ok()
        .and_then(|registry| registry.definition(id))
        .map_or(id, |definition| definition.editor_type())
}

pub fn is_sampler(id: hex_lattice_contract::DeviceTypeId) -> bool {
    instrument_panel_type(id) == crate::sampler::state::TYPE_ID
}

pub fn is_operator(id: hex_lattice_contract::DeviceTypeId) -> bool {
    instrument_panel_type(id) == crate::operator_state::OPERATOR_TYPE_ID
}

pub fn instrument_editor_state(
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<hex_lattice_contract::NativeDeviceState, hex_lattice_contract::DeviceContractError> {
    crate::native_instrument_registry()?
        .definition(state.type_id())
        .ok_or(hex_lattice_contract::DeviceContractError::WrongDeviceType)?
        .editor_state(state)
}
