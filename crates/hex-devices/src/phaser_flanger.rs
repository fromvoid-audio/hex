//! Original stereo Phaser-Flanger-Doubler (`hex.phaser_flanger`) for the
//! registered native host (`#2684`).
//!
//! # Modes
//! - `phaser`: 2–12 cascaded 1st-order bilinear all-pass stages per channel
//!   with LFO-swept pole frequency and soft-clipped bipolar feedback. Blending
//!   with dry creates deep harmonic notches.
//! - `flanger`: Short cubic-Hermite interpolated delay line (`0.1..20 ms`) with
//!   LFO sweep and soft-clipped bipolar feedback for classic metallic comb
//!   filtering.
//! - `doubler`: Modulated stereo doubling delay (`delay + 10 ms`, bounded to
//!   inline ring capacity) with stereo LFO phase offset and feedback bypassed.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 10 little-endian 32-bit words (40 bytes) in
//!   descriptor order (`mode`, `notches`, `center_freq`, `delay_ms`,
//!   `feedback`, `lfo_rate`, `lfo_amount`, `lfo_shape`, `lfo_phase`,
//!   `dry_wet`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_lattice_contract::DeviceTypeId;

mod channel;
mod definition;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub use definition::{PHASER_FLANGER_DEFINITION, PhaserFlangerDefinition, PreparedPhaserFlanger};
pub use runtime::PhaserFlangerRuntime;

pub const PHASER_FLANGER_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.phaser_flanger");
pub const PHASER_FLANGER_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 10;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const MAX_ALLPASS_STAGES: usize = 12;
// Covers the 37 ms max flanger/doubler sweep at 192 kHz (7_104 frames <= 8_188).
const DELAY_RING_LEN: usize = 8_192;
const DELAY_RING_MASK: usize = DELAY_RING_LEN - 1;
const SH_SEEDS: [u32; 2] = [0x3c6e_f372, 0xa54f_f53a];

pub const MODES: &[&str] = &["phaser", "flanger", "doubler"];
pub const NOTCH_CHOICES: &[&str] = &["2", "4", "6", "8", "10", "12"];
pub const LFO_SHAPES: &[&str] = &["sine", "triangle", "saw up", "saw down", "s&h"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const MODE: ParameterId = ParameterId::from_static(1);
    pub const NOTCHES: ParameterId = ParameterId::from_static(2);
    pub const CENTER_FREQ: ParameterId = ParameterId::from_static(3);
    pub const DELAY_MS: ParameterId = ParameterId::from_static(4);
    pub const FEEDBACK: ParameterId = ParameterId::from_static(5);
    pub const LFO_RATE: ParameterId = ParameterId::from_static(6);
    pub const LFO_AMOUNT: ParameterId = ParameterId::from_static(7);
    pub const LFO_SHAPE: ParameterId = ParameterId::from_static(8);
    pub const LFO_PHASE: ParameterId = ParameterId::from_static(9);
    pub const DRY_WET: ParameterId = ParameterId::from_static(10);
}
