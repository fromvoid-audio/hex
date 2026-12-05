//! Original stereo Auto Pan-Tremolo with bounded parameter transitions and
//! tempo-synced or free-running modulation.
//!
//! Supports Ableton Live 12 Auto Pan-Tremolo modes and controls:
//! - `mode`: `panning` (stereo offset between L/R) or `tremolo` (in-phase L/R)
//! - `amount`, `rate` (`0.05..=20.0 hz`), `rate_mode` (`hz` | `sync`),
//!   `sync_division` (16 musical divisions from `1/64` to `8 bars` driven by
//!   `NativeInstrumentClock` with 120 BPM fallback when clockless)
//! - `waveform`: `sine`, `triangle`, `saw up`, `saw down`, `square`, `random`
//! - `stereo_mode`: `phase` (`right_phase` 0..360 deg with shortest-arc ramp)
//!   or `spin` (continuous L/R frequency detune)
//! - `offset` (0..360 deg phase offset), `shape` (0..1 waveform steepening),
//!   `invert` (LFO polarity flip), and `mod_mode` (`attenuate` unipolar gain
//!   vs `modulate` bipolar ring-mod gain).
//!
//! Supported saved state versions:
//! - v1 (11 Oct 2026, 12 bytes): amount, rate, right_phase (`f32` LE); migrates
//!   losslessly to v3 with `waveform = sine` and transparent defaults.
//! - v2 (18 Oct 2026, 16 bytes): adds `waveform` (`u32` LE, `0..=4`); migrates
//!   losslessly to v3 with transparent defaults, rendering bit-identically.
//! - v3 (52 bytes): 6 `f32` LE scalars (`amount`, `rate_hz`,
//!   `right_phase_degrees`, `offset_degrees`, `shape`, `spin`) + 7 `u32` LE
//!   tags (`waveform`, `mode`, `rate_mode`, `sync_division`, `invert`,
//!   `stereo_mode`, `mod_mode`).

use hex_lattice::{
    NativeDeviceDefinition, NativeInstrumentClock, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

mod automation;
mod bindings;
mod definition;
mod fast_path;
mod runtime;
mod settings;
mod waveform;

pub use definition::{AUTO_PAN_DEFINITION, AutoPanDefinition, PreparedAutoPan};
pub use runtime::AutoPanRuntime;
pub(crate) use settings::Waveform;
pub use waveform::{AutoPanWaveformPreview, waveform_preview};

#[allow(unused_imports)]
use {bindings::*, fast_path::*, runtime::*, settings::*, waveform::*};

pub const AUTO_PAN_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.auto-pan");
pub const AUTO_PAN_STATE_VERSION: u32 = 3;
const STATE_BYTES_V1: usize = 12;
const STATE_BYTES_V2: usize = 16;
const STATE_BYTES: usize = 52;
const PARAM_COUNT: usize = 13;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const DEFAULT_RAMP_MS: f64 = 5.0;
const FALLBACK_TEMPO_BPM: f64 = 120.0;
const Q32_32_SCALE: f64 = 4_294_967_296.0;
/// Square, saw, and random step discontinuities become a linear transition of
/// this duration at any sample rate (Pulse #3959), so an edge never steps the
/// gain in one sample.
const EDGE_SECONDS: f64 = 0.001;
const RANDOM_STEPS_PER_CYCLE: usize = 8;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const AMOUNT: ParameterId = ParameterId::from_static(1);
    pub const RATE: ParameterId = ParameterId::from_static(2);
    pub const RIGHT_PHASE: ParameterId = ParameterId::from_static(3);
    pub const WAVEFORM: ParameterId = ParameterId::from_static(4);
    pub const MODE: ParameterId = ParameterId::from_static(5);
    pub const RATE_MODE: ParameterId = ParameterId::from_static(6);
    pub const SYNC_DIVISION: ParameterId = ParameterId::from_static(7);
    pub const OFFSET: ParameterId = ParameterId::from_static(8);
    pub const SHAPE: ParameterId = ParameterId::from_static(9);
    pub const INVERT: ParameterId = ParameterId::from_static(10);
    pub const STEREO_MODE: ParameterId = ParameterId::from_static(11);
    pub const SPIN: ParameterId = ParameterId::from_static(12);
    pub const MOD_MODE: ParameterId = ParameterId::from_static(13);
}

#[cfg(test)]
mod tests;
