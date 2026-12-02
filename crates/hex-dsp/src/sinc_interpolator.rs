//! Shared windowed-sinc polyphase interpolators and true-peak reconstruction
//! banks with `unsafe_code = "forbid"` and zero callback allocations.
//!
//! Unifies:
//! 1. Multi-rate Kaiser-windowed sinc polyphase bank ([`KaiserSincBank`],
//!    [`KaiserSincKernel`], [`SincTaps`]) for pitched-up sampler reconstruction
//!    and SoA stereo block interpolation (`&[f32]` L/R).
//! 2. Fixed-rate Blackman-windowed sinc polyphase bank ([`BlackmanSincBank`])
//!    with coarse-to-fine intersample true-peak detection for the limiter and
//!    SoA stereo block scanning (`&[f32]` L/R).

mod blackman;
mod blackman_dot;
mod blackman_true_peak;
mod kaiser;
#[cfg(test)]
mod tests;

pub use self::blackman::BlackmanSincBank;
pub use self::kaiser::{
    KAISER_SINC_MAX_HALF_TAPS, KAISER_SINC_ZERO_CROSSINGS, KaiserSincBank, KaiserSincKernel,
    SincTaps,
};
