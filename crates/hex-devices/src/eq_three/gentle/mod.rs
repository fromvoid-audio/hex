//! The gentle shape: shelves around a movable mid bell, with no crossover.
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
//! The split shape uses the high pass and output trim of this core with flat
//! bands.
use super::{SMOOTHING_MS, parameter};

mod automation;
mod filter_bank;
mod kernels;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub(super) use runtime::{GentleRuntime, PreparedGentle};
pub(super) use settings::{BINDINGS, Settings};

pub(super) const PARAMETERS: usize = 6;
const HPF_HZ: f64 = 80.0;
const LOW_SHELF_HZ: f64 = 100.0;
const HIGH_SHELF_HZ: f64 = 3_500.0;
const SHELF_SLOPE: f64 = 0.7;
