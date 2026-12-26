//! Original stereo 3-tap filtered feedback delay (`hex.filter_delay`) for the
//! registered native host (`#2684`).
//!
//! # Signal Path
//! Three independent filtered delay lines operate in parallel on distinct input
//! taps:
//! - Tap `L`: fed by the left channel (`in_l`).
//! - Tap `L+R`: fed by the mono sum (`0.5 * (in_l + in_r)`).
//! - Tap `R`: fed by the right channel (`in_r`).
//!
//! Each tap shapes its input through a 2nd-order band-pass filter (`freq`,
//! `width`), delays it through a fractional delay line (`1..=1000 ms`, linear
//! interpolation) with soft-saturated feedback (`0..=0.95`), scales by tap
//! volume (`-60..=+12 dB`, silent at `-60 dB` or when `on == false`), and pans
//! into stereo `L`/`R`, summed with the `dry` signal (`-60..=+12 dB`).
//!
//! # Architecture & Bounds
//! - Zero algorithmic latency (`0` frames) and bounded finite tail (`12 s`
//!   maximum tail ceiling with strict subnormal flushing to quiescence).
//! - Twin preallocated transaction rings (`committed` + `scratch` of
//!   `Vec<[f32; 3]>`, sized to `1.0 s + 8` guard frames at `sample_rate`)
//!   allocated once on control via `try_reserve_exact`. Callback paths perform
//!   zero allocations, zero locks, `O(dirty_len)` commit/rollback, and `O(1)`
//!   reset.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 22 little-endian 32-bit words (88 bytes) in
//!   descriptor order (`dry_db`, followed by 7 parameters each for taps `L`,
//!   `L+R`, `R`: `on`, `time_ms`, `feedback`, `freq_hz`, `width`, `volume_db`,
//!   `pan`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

mod definition;
mod dsp;
mod preview;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

use hex_lattice_contract::DeviceTypeId;

pub use definition::{FILTER_DELAY_DEFINITION, FilterDelayDefinition, PreparedFilterDelay};
pub use preview::{FilterDelayTap, preview};
pub use runtime::FilterDelayRuntime;

pub const FILTER_DELAY_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.filter_delay");
pub const FILTER_DELAY_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 22;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const SMOOTHING_MS: f64 = 5.0;
const MAX_DELAY_MS: f32 = 1_000.0;
const RING_GUARD_FRAMES: usize = 8;
const MAX_TAIL_SECONDS: u32 = 12;
const MIN_DB: f32 = -60.0;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const DRY_DB: ParameterId = ParameterId::from_static(1);

    pub const L_ON: ParameterId = ParameterId::from_static(2);
    pub const L_TIME_MS: ParameterId = ParameterId::from_static(3);
    pub const L_FEEDBACK: ParameterId = ParameterId::from_static(4);
    pub const L_FILTER_FREQ: ParameterId = ParameterId::from_static(5);
    pub const L_FILTER_WIDTH: ParameterId = ParameterId::from_static(6);
    pub const L_VOLUME_DB: ParameterId = ParameterId::from_static(7);
    pub const L_PAN: ParameterId = ParameterId::from_static(8);

    pub const C_ON: ParameterId = ParameterId::from_static(9);
    pub const C_TIME_MS: ParameterId = ParameterId::from_static(10);
    pub const C_FEEDBACK: ParameterId = ParameterId::from_static(11);
    pub const C_FILTER_FREQ: ParameterId = ParameterId::from_static(12);
    pub const C_FILTER_WIDTH: ParameterId = ParameterId::from_static(13);
    pub const C_VOLUME_DB: ParameterId = ParameterId::from_static(14);
    pub const C_PAN: ParameterId = ParameterId::from_static(15);

    pub const R_ON: ParameterId = ParameterId::from_static(16);
    pub const R_TIME_MS: ParameterId = ParameterId::from_static(17);
    pub const R_FEEDBACK: ParameterId = ParameterId::from_static(18);
    pub const R_FILTER_FREQ: ParameterId = ParameterId::from_static(19);
    pub const R_FILTER_WIDTH: ParameterId = ParameterId::from_static(20);
    pub const R_VOLUME_DB: ParameterId = ParameterId::from_static(21);
    pub const R_PAN: ParameterId = ParameterId::from_static(22);
}
