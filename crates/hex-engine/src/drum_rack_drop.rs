//! Control-side Drum Rack pad drop adapter for `hex-session`.
//!
//! All device-state assembly and pad projection logic lives in
//! [`hex_devices::drum_rack_drop`]; this module converts `hex_project::AssetId`
//! and `crate::Invalid` at the engine boundary without widening `hex-session`'s
//! crate graph.

use crate::Invalid;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::AssetId;
use std::num::NonZeroU64;

pub use hex_devices::drum_rack_drop::{DrumRackPadSummary, is_supported_pad_instrument};

pub fn default_drum_rack_with_empty_pads(
    rack_id: NonZeroU64,
    base_note: u8,
    pad_count: usize,
) -> Result<NativeDeviceState, Invalid> {
    hex_devices::drum_rack_drop::default_drum_rack_with_empty_pads(rack_id, base_note, pad_count)
        .map_err(|error| Invalid(error.message()))
}

pub fn pad_summaries(rack_state: &NativeDeviceState) -> Result<Vec<DrumRackPadSummary>, Invalid> {
    hex_devices::drum_rack_drop::pad_summaries(rack_state).map_err(|error| Invalid(error.message()))
}

/// All assignable slots, including unmaterialized keys beyond a legacy kit.
pub fn full_grid(rack_state: &NativeDeviceState) -> Result<Vec<DrumRackPadSummary>, Invalid> {
    hex_devices::drum_rack_drop::full_grid(rack_state).map_err(|error| Invalid(error.message()))
}

pub fn build_pad_instrument_state(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    type_id: DeviceTypeId,
    pad_name: Option<&str>,
) -> Result<NativeDeviceState, Invalid> {
    hex_devices::drum_rack_drop::build_pad_instrument_state(rack_state, pad_id, type_id, pad_name)
        .map_err(|error| Invalid(error.message()))
}

pub fn build_pad_sampler_state(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    asset_id: AssetId,
    source_frames: u64,
    pad_name: Option<&str>,
) -> Result<NativeDeviceState, Invalid> {
    hex_devices::drum_rack_drop::build_pad_sampler_state(
        rack_state,
        pad_id,
        asset_id.value(),
        source_frames,
        pad_name,
    )
    .map_err(|error| Invalid(error.message()))
}
