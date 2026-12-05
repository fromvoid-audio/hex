//! Original stereo 3-band DJ isolator EQ (`hex.eq_three`) with phase-coherent
//! Linkwitz-Riley crossovers (`24 dB/oct` LR4 and `48 dB/oct` LR8) for the
//! registered native host (`#2683`).
//!
//! # Crossover & Flat-Sum Law
//! The input is split at `freq_low` into `low_raw` and `upper`, then `upper` is
//! split at `freq_high` into `mid` and `high`. `low_raw` passes through the
//! exact complementary phase-matching all-pass network at `freq_high` (one
//! 2nd-order all-pass for LR4; two cascaded 2nd-order Butterworth all-passes
//! for LR8). Because `H_lp(s)^2 + H_hp(s)^2 = B(-s) / B(s)` for both 2nd-order
//! and 4th-order Butterworth factors, `low + mid + high` sums to a flat-magnitude
//! all-pass response (`0.0 dB` across the audio band) when all three band gains
//! are `0 dB` and no band is killed.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 9 little-endian 32-bit words (36 bytes) in
//!   descriptor order (`gain_low`, `gain_mid`, `gain_high`, `kill_low`,
//!   `kill_mid`, `kill_high`, `freq_low`, `freq_high`, `slope`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_lattice_contract::DeviceTypeId;

mod automation;
mod crossover;
mod kernels;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub use runtime::{EqThreeRuntime, PreparedEqThree};
pub use settings::{EQ_THREE_DEFINITION, EqThreeDefinition};

pub const EQ_THREE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.eq_three");
pub const EQ_THREE_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 9;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const MIN_GAIN_DB: f32 = -60.0;
const MAX_GAIN_DB: f32 = 6.0;
const MIN_FREQ_LOW_HZ: f32 = 50.0;
const MAX_FREQ_LOW_HZ: f32 = 5_000.0;
const MIN_FREQ_HIGH_HZ: f32 = 500.0;
const MAX_FREQ_HIGH_HZ: f32 = 18_000.0;

pub const SLOPES: &[&str] = &["24 db/oct", "48 db/oct"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const GAIN_LOW: ParameterId = ParameterId::from_static(1);
    pub const GAIN_MID: ParameterId = ParameterId::from_static(2);
    pub const GAIN_HIGH: ParameterId = ParameterId::from_static(3);
    pub const KILL_LOW: ParameterId = ParameterId::from_static(4);
    pub const KILL_MID: ParameterId = ParameterId::from_static(5);
    pub const KILL_HIGH: ParameterId = ParameterId::from_static(6);
    pub const FREQ_LOW: ParameterId = ParameterId::from_static(7);
    pub const FREQ_HIGH: ParameterId = ParameterId::from_static(8);
    pub const SLOPE: ParameterId = ParameterId::from_static(9);
}
