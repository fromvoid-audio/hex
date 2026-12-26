//! Crush reduces sample rate and bit depth in stereo.
//! Its saved type ID is `hex.redux` (`#2685`).
//!
//! # Signal Path
//! 1. Optional pre-filter anti-aliasing 2nd-order Butterworth low-pass tracking
//!    `0.45 * min(rate, sample_rate)` (5 ms crossfade when toggled).
//! 2. Fractional sample-and-hold clock downsampler (`20..40000 Hz`) with
//!    deterministic seeded per-channel clock jitter (`0..1`).
//! 3. Continuous bit-depth quantizer (`1..16` bits) with adjustable companding
//!    `shape` (`0` = uniform mid-tread staircase, `1` = mu-law-style soft
//!    companding that preserves low-level detail).
//! 4. Optional post-filter reconstruction low-pass tracking
//!    `0.45 * min(rate, sample_rate)` to smooth staircase imaging.
//! 5. Smooth `dry/wet` mix.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 7 little-endian 32-bit words (28 bytes) in
//!   descriptor order (`rate`, `jitter`, `bits`, `shape`, `pre_filter`,
//!   `post_filter`, `dry_wet`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_lattice_contract::DeviceTypeId;

mod bindings;
mod definition;
mod dsp;
mod preview;
mod runtime;

#[cfg(test)]
mod tests;

pub use definition::{PreparedRedux, REDUX_DEFINITION, ReduxDefinition};
pub use preview::{CrushPreview, preview};
pub use runtime::ReduxRuntime;

pub const REDUX_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.redux");
pub const REDUX_STATE_VERSION: u32 = 1;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const RATE: ParameterId = ParameterId::from_static(1);
    pub const JITTER: ParameterId = ParameterId::from_static(2);
    pub const BITS: ParameterId = ParameterId::from_static(3);
    pub const SHAPE: ParameterId = ParameterId::from_static(4);
    pub const PRE_FILTER: ParameterId = ParameterId::from_static(5);
    pub const POST_FILTER: ParameterId = ParameterId::from_static(6);
    pub const DRY_WET: ParameterId = ParameterId::from_static(7);
}
