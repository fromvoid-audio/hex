//! Original stereo 3-band musical channel-strip EQ (`hex.channel_eq`) for the
//! registered native host (`#2683`).
//!
//! # Signal Path
//! 1. Switchable 80 Hz 2nd-order Butterworth high-pass filter with 5 ms de-click
//!    crossfade when toggled.
//! 2. 100 Hz low shelf (`-15..+15 dB`, slope `0.7`).
//! 3. Sweepable mid peaking bell (`120..7500 Hz`, `-12..+12 dB`) with musical
//!    proportional Q (broader ~0.7 Q for subtle shaping, tighter ~2.0 Q at full
//!    boost/cut).
//! 4. 3.5 kHz high shelf (`-15..+15 dB`, slope `0.7`).
//! 5. Output trim (`-12..+12 dB`).
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 6 little-endian 32-bit words (24 bytes) in
//!   descriptor order (`high_pass`, `low_gain`, `mid_gain`, `mid_freq`,
//!   `high_gain`, `output_gain`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_lattice_contract::DeviceTypeId;

mod automation;
mod filter_bank;
mod kernels;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub use runtime::{ChannelEqRuntime, PreparedChannelEq};
pub use settings::{CHANNEL_EQ_DEFINITION, ChannelEqDefinition};

pub const CHANNEL_EQ_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.channel_eq");
pub const CHANNEL_EQ_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 6;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const HPF_HZ: f64 = 80.0;
const LOW_SHELF_HZ: f64 = 100.0;
const HIGH_SHELF_HZ: f64 = 3_500.0;
const SHELF_SLOPE: f64 = 0.7;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const HIGH_PASS: ParameterId = ParameterId::from_static(1);
    pub const LOW_GAIN: ParameterId = ParameterId::from_static(2);
    pub const MID_GAIN: ParameterId = ParameterId::from_static(3);
    pub const MID_FREQ: ParameterId = ParameterId::from_static(4);
    pub const HIGH_GAIN: ParameterId = ParameterId::from_static(5);
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(6);
}
