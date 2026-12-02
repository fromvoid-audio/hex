//! Original stereo Auto Filter (`hex.filter`).
//!
//! # Saved-State Compatibility
//! - **Version 2 (current)**: 22 32-bit little-endian words (88 bytes) in
//!   descriptor order, adding DJ / Notch+LP / Comb / Resampling / Vowel modes,
//!   circuit saturation variants + drive, beat-synced LFO with stereo spin and
//!   deterministic S&H, envelope peak-hold, and envelope key routing (`#8951`).
//! - **Version 1 (supported historical format)**: 13 32-bit little-endian words
//!   (52 bytes). Migrated losslessly on control in [`Settings::decode`] by
//!   filling words `13..22` with transparent clean defaults so migrated v1
//!   projects render bit-for-bit identically to v1.
//! - Newer (`> 2`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

mod bindings;
mod definition;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

use bindings::{BINDINGS, DESCRIPTORS};
pub use definition::{DEFINITION, FilterDefinition, modulated_response, response};
use hex_lattice_contract::DeviceTypeId;
pub use runtime::{FilterBlockScratch, FilterRuntime, PreparedFilter};
use settings::{Settings, parameter_index};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.filter");
const V1_VERSION: u32 = 1;
const V1_COUNT: usize = 13;
const VERSION: u32 = 2;
const COUNT: usize = 22;
const WORD_BYTES: usize = size_of::<u32>();

pub const MODES: &[&str] = &[
    "low-pass",
    "high-pass",
    "band-pass",
    "notch",
    "morph",
    "dj",
    "notch + lp",
    "comb",
    "resampling",
    "vowel",
];
pub const LFO_SHAPES: &[&str] = &["sine", "triangle", "saw up", "saw down", "square", "s&h"];
pub const LFO_SYNC_RATES: &[&str] = &[
    "1/1", "1/2", "1/4", "1/8", "1/16", "1/32", "1/4t", "1/8t", "1/4d", "1/8d",
];
pub const ENV_KEY_ROUTINGS: &[&str] = &["stereo", "left", "right", "mid", "side"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const TYPE: ParameterId = ParameterId::from_static(1);
    pub const SLOPE: ParameterId = ParameterId::from_static(2);
    pub const CUTOFF: ParameterId = ParameterId::from_static(3);
    pub const RESONANCE: ParameterId = ParameterId::from_static(4);
    pub const MORPH: ParameterId = ParameterId::from_static(5);
    pub const MIX: ParameterId = ParameterId::from_static(6);
    pub const LFO_AMOUNT: ParameterId = ParameterId::from_static(7);
    pub const LFO_RATE: ParameterId = ParameterId::from_static(8);
    pub const LFO_SHAPE: ParameterId = ParameterId::from_static(9);
    pub const LFO_PHASE: ParameterId = ParameterId::from_static(10);
    pub const ENV_AMOUNT: ParameterId = ParameterId::from_static(11);
    pub const ENV_RELEASE: ParameterId = ParameterId::from_static(12);
    pub const ENV_ATTACK: ParameterId = ParameterId::from_static(13);
    pub const CIRCUIT: ParameterId = ParameterId::from_static(14);
    pub const DRIVE: ParameterId = ParameterId::from_static(15);
    pub const LFO_SYNC: ParameterId = ParameterId::from_static(16);
    pub const LFO_SYNC_RATE: ParameterId = ParameterId::from_static(17);
    pub const LFO_STEREO_MODE: ParameterId = ParameterId::from_static(18);
    pub const LFO_SPIN: ParameterId = ParameterId::from_static(19);
    pub const ENV_HOLD: ParameterId = ParameterId::from_static(20);
    pub const ENV_KEY_ROUTING: ParameterId = ParameterId::from_static(21);
    pub const LFO_OFFSET: ParameterId = ParameterId::from_static(22);
}

const TYPE: usize = 0;
const SLOPE: usize = 1;
const CUTOFF: usize = 2;
const RESONANCE: usize = 3;
const MORPH: usize = 4;
const MIX: usize = 5;
const LFO_AMOUNT: usize = 6;
const LFO_RATE: usize = 7;
const LFO_SHAPE: usize = 8;
const LFO_PHASE: usize = 9;
const ENV_AMOUNT: usize = 10;
const ENV_RELEASE: usize = 11;
const ENV_ATTACK: usize = 12;
const CIRCUIT: usize = 13;
const DRIVE: usize = 14;
const LFO_SYNC: usize = 15;
const LFO_SYNC_RATE: usize = 16;
const LFO_STEREO_MODE: usize = 17;
const LFO_SPIN: usize = 18;
const ENV_HOLD: usize = 19;
const ENV_KEY_ROUTING: usize = 20;
const LFO_OFFSET: usize = 21;
