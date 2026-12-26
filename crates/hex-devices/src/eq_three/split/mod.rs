//! The split shape: a stereo 3-band isolator with phase-coherent Linkwitz-Riley
//! crossovers (`24 dB/oct` LR4 and `48 dB/oct` LR8).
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
use super::{SMOOTHING_MS, parameter};

mod automation;
mod crossover;
mod kernels;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub(super) use runtime::{PreparedSplit, SplitRuntime};
pub(super) use settings::{BINDINGS, Settings};

pub(super) const PARAMETERS: usize = 9;
const MIN_GAIN_DB: f32 = -60.0;
const MAX_GAIN_DB: f32 = 6.0;
const MIN_FREQ_LOW_HZ: f32 = 50.0;
const MAX_FREQ_LOW_HZ: f32 = 5_000.0;
const MIN_FREQ_HIGH_HZ: f32 = 500.0;
const MAX_FREQ_HIGH_HZ: f32 = 18_000.0;
const SLOPES: &[&str] = &["24 db/oct", "48 db/oct"];
