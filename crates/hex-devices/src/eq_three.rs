//! Three-band equalizer (`hex.eq_three`) with two shapes. It replaces the former
//! EQ Three and Channel EQ devices and keeps the identity of EQ Three.
//!
//! - **gentle**: shelves around a movable mid bell, for quick tone shaping.
//! - **split**: a crossover that can lower or silence each band on its own.
//!
//! Low, mid, high, the high pass and the output level work in both shapes. The
//! kill switches, crossover frequencies and slope belong to the split shape, and
//! the mid frequency to the gentle one. Those keep their values but do nothing
//! in the other shape.
//!
//! The band levels have one identity but a range per shape, so descriptors
//! depend on the state. Changing the shape limits each level to the new range.
//!
//! # Saved-State Compatibility
//! - **Version 2 (current)**: 13 little-endian 32-bit words (52 bytes) in
//!   parameter order.
//! - **Version 1**: the first 9 words, written by EQ Three. It opens as the split
//!   shape with the high pass off and the output at 0 dB, which sounds the same.
//! - Newer, zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_lattice_contract::DeviceTypeId;

mod gentle;
mod lanes;
mod runtime;
mod settings;
mod split;
#[cfg(test)]
mod tests;

pub use runtime::{EqThreeRuntime, PreparedEqThree};
pub use settings::{EQ_THREE_DEFINITION, EqThreeDefinition};

pub const EQ_THREE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.eq_three");
pub const EQ_THREE_STATE_VERSION: u32 = 2;
const SPLIT_ONLY_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 13;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const SPLIT_ONLY_STATE_BYTES: usize = split::PARAMETERS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;

pub const SHAPES: &[&str] = &["gentle", "split"];
pub const GENTLE: u32 = 0;
pub const SPLIT: u32 = 1;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const LOW: ParameterId = ParameterId::from_static(1);
    pub const MID: ParameterId = ParameterId::from_static(2);
    pub const HIGH: ParameterId = ParameterId::from_static(3);
    pub const KILL_LOW: ParameterId = ParameterId::from_static(4);
    pub const KILL_MID: ParameterId = ParameterId::from_static(5);
    pub const KILL_HIGH: ParameterId = ParameterId::from_static(6);
    pub const FREQ_LOW: ParameterId = ParameterId::from_static(7);
    pub const FREQ_HIGH: ParameterId = ParameterId::from_static(8);
    pub const SLOPE: ParameterId = ParameterId::from_static(9);
    pub const SHAPE: ParameterId = ParameterId::from_static(10);
    pub const HIGH_PASS: ParameterId = ParameterId::from_static(11);
    pub const MID_FREQ: ParameterId = ParameterId::from_static(12);
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(13);
}

/// Whether `parameter` changes the sound in `shape`. Panels show only those.
pub fn parameter_acts_in_shape(parameter: hex_lattice_contract::ParameterId, shape: u32) -> bool {
    match parameter {
        parameter::KILL_LOW
        | parameter::KILL_MID
        | parameter::KILL_HIGH
        | parameter::FREQ_LOW
        | parameter::FREQ_HIGH
        | parameter::SLOPE => shape == SPLIT,
        parameter::MID_FREQ => shape == GENTLE,
        _ => true,
    }
}
