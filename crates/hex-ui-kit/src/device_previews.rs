//! Control-side device preview curves, frequency responses, and Operator FM
//! topology queries for GPUI device panels.
//!
//! Re-exported directly from `hex-devices` through `hex-ui-kit` so `hex-ui`
//! panels do not reach into `hex-engine` for pure device presentation math.

pub use hex_devices::auto_pan::{
    AutoPanWaveformPreview, waveform_preview as native_auto_pan_waveform_preview,
};
pub use hex_devices::compressor::{
    CompressorTransferCurve, transfer_curve as native_compressor_transfer_curve,
};
pub use hex_devices::filter::response as native_filter_response;
pub use hex_devices::operator_state::algorithms::CATALOG as native_operator_algorithms;
pub use hex_devices::operator_state::{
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
pub use hex_devices::operator_waveform::builtin_waveform_preview as native_operator_waveform_preview;
pub use hex_devices::overdrive::{
    OverdriveFilterResponse, filter_response as native_overdrive_filter_response,
};
pub use hex_devices::reverb::{ReverbPreview, preview as native_reverb_preview};
pub use hex_devices::saturator::{
    SaturatorTransferCurve, transfer_curve as native_saturator_transfer_curve,
};
pub use hex_devices::shifter::{ShifterLfoPreview, lfo_preview as native_shifter_lfo_preview};
