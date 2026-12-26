//! Original stereo 3-band upward/downward dynamics processor
//! (`hex.multiband_dynamics`) for the registered native host (`#2685`).
//!
//! # Signal Path
//! Splits stereo input through a phase-coherent 3-band Linkwitz-Riley LR4
//! (`24 dB/oct`) crossover (`freq_low`, `freq_high`) with complementary
//! phase-matching all-pass on the low band so `low + mid + high` sums to a
//! flat `0.0 dB` all-pass response when dynamics are transparent.
//!
//! Each band (`low`, `mid`, `high`) runs an independent stereo-linked Peak or
//! RMS envelope detector driving dual-zone dynamics:
//! - **Above threshold** (`above_thresh`, `above_ratio`): downward compression
//!   for levels above `above_thresh`.
//! - **Below threshold** (`below_thresh`, `below_ratio`): bounded upward
//!   compression (up to `+24 dB` above a `-96 dBFS` noise gate floor so
//!   silence never blows up) for levels below `below_thresh`.
//! - Per-band **Attack**, **Release** (scaled by global **Time**), and **Gain**,
//!   plus global **Amount** (`0..1` dynamics depth) and **Output Gain**.
//! - Solo auditions the union of soloed bands. Mute always silences its band.
//!   Disabling processing passes the crossover output without dynamics or trim.
//!
//! Zero algorithmic latency (`0` frames), fixed-inline `Copy` runtime with zero
//! callback heap allocations, full sample-rate parameter automation, smoothed
//! bypass, and finite quiescent tail.
//!
//! # Saved-State Compatibility
//! - **Version 1**: 27 little-endian 32-bit words (108 bytes) in
//!   descriptor order (`freq_low`, `freq_high`, `detector`, `amount`, `time`,
//!   `output_gain`, followed by 7 parameters each for `low`, `mid`, `high`).
//! - **Version 2 (current)**: retains those words, then appends enabled, solo
//!   and mute for low, mid and high as nine little-endian 0/1 words. Version 1
//!   migrates in memory with all bands enabled and no solos or mutes.
//! - Newer (`> 2`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

mod crossover;
mod definition;
mod dynamics;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

use hex_lattice_contract::DeviceTypeId;

pub use definition::{
    MULTIBAND_DYNAMICS_DEFINITION, MultibandDynamicsDefinition, PreparedMultibandDynamics,
};
pub use runtime::MultibandDynamicsRuntime;

pub const MULTIBAND_DYNAMICS_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.multiband_dynamics");
pub const MULTIBAND_DYNAMICS_STATE_VERSION: u32 = 2;
const V1_WORDS: usize = 27;
const STATE_WORDS: usize = V1_WORDS + 9;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const SMOOTHING_MS: f64 = 5.0;
const RMS_WINDOW_SECONDS: f64 = 0.010;
const SILENCE_FLOOR_DB: f64 = -96.0;
const MAX_UPWARD_BOOST_DB: f64 = 24.0;
const MAX_TAIL_SECONDS: u32 = 12;

pub const DETECTORS: &[&str] = &["peak", "rms"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const FREQ_LOW: ParameterId = ParameterId::from_static(1);
    pub const FREQ_HIGH: ParameterId = ParameterId::from_static(2);
    pub const DETECTOR: ParameterId = ParameterId::from_static(3);
    pub const AMOUNT: ParameterId = ParameterId::from_static(4);
    pub const TIME: ParameterId = ParameterId::from_static(5);
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(6);

    pub const LOW_ABOVE_THRESH: ParameterId = ParameterId::from_static(7);
    pub const LOW_ABOVE_RATIO: ParameterId = ParameterId::from_static(8);
    pub const LOW_BELOW_THRESH: ParameterId = ParameterId::from_static(9);
    pub const LOW_BELOW_RATIO: ParameterId = ParameterId::from_static(10);
    pub const LOW_ATTACK: ParameterId = ParameterId::from_static(11);
    pub const LOW_RELEASE: ParameterId = ParameterId::from_static(12);
    pub const LOW_GAIN: ParameterId = ParameterId::from_static(13);

    pub const MID_ABOVE_THRESH: ParameterId = ParameterId::from_static(14);
    pub const MID_ABOVE_RATIO: ParameterId = ParameterId::from_static(15);
    pub const MID_BELOW_THRESH: ParameterId = ParameterId::from_static(16);
    pub const MID_BELOW_RATIO: ParameterId = ParameterId::from_static(17);
    pub const MID_ATTACK: ParameterId = ParameterId::from_static(18);
    pub const MID_RELEASE: ParameterId = ParameterId::from_static(19);
    pub const MID_GAIN: ParameterId = ParameterId::from_static(20);

    pub const HIGH_ABOVE_THRESH: ParameterId = ParameterId::from_static(21);
    pub const HIGH_ABOVE_RATIO: ParameterId = ParameterId::from_static(22);
    pub const HIGH_BELOW_THRESH: ParameterId = ParameterId::from_static(23);
    pub const HIGH_BELOW_RATIO: ParameterId = ParameterId::from_static(24);
    pub const HIGH_ATTACK: ParameterId = ParameterId::from_static(25);
    pub const HIGH_RELEASE: ParameterId = ParameterId::from_static(26);
    pub const HIGH_GAIN: ParameterId = ParameterId::from_static(27);

    pub const LOW_ENABLED: ParameterId = ParameterId::from_static(28);
    pub const LOW_SOLO: ParameterId = ParameterId::from_static(29);
    pub const LOW_MUTE: ParameterId = ParameterId::from_static(30);
    pub const MID_ENABLED: ParameterId = ParameterId::from_static(31);
    pub const MID_SOLO: ParameterId = ParameterId::from_static(32);
    pub const MID_MUTE: ParameterId = ParameterId::from_static(33);
    pub const HIGH_ENABLED: ParameterId = ParameterId::from_static(34);
    pub const HIGH_SOLO: ParameterId = ParameterId::from_static(35);
    pub const HIGH_MUTE: ParameterId = ParameterId::from_static(36);
}
