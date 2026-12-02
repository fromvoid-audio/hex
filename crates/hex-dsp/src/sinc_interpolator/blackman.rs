//! Fixed-rate Blackman-windowed sinc polyphase bank construction, table access,
//! and generic `TAPS`-wide dot-product kernels.

use crate::window::{blackman_window_centered, sinc};
use std::sync::OnceLock;

/// Fixed-rate Blackman-windowed sinc polyphase bank for intersample true-peak
/// detection (`TAPS` even, `PHASES` power of two >= 8, e.g. `32, 32`).
pub struct BlackmanSincBank<const TAPS: usize, const PHASES: usize> {
    pub(super) phases_f64: [[f64; TAPS]; PHASES],
    pub(super) phases_f32: [[f32; TAPS]; PHASES],
}

impl<const TAPS: usize, const PHASES: usize> BlackmanSincBank<TAPS, PHASES> {
    /// Build the normalized Blackman-windowed sinc reconstruction bank on control.
    pub fn build() -> Self {
        const {
            assert!(
                TAPS >= 4 && TAPS.is_multiple_of(4),
                "BlackmanSincBank TAPS must be a multiple of 4"
            );
            assert!(PHASES >= 8, "BlackmanSincBank PHASES must be >= 8");
        }
        let half = (TAPS / 2) as f64;
        let phases_f64: [[f64; TAPS]; PHASES] = std::array::from_fn(|phase| {
            let position = (TAPS / 2 - 1) as f64 + phase as f64 / PHASES as f64;
            let mut coefficients = std::array::from_fn(|tap| {
                let distance = position - tap as f64;
                sinc(distance) * blackman_window_centered(distance / half)
            });
            let sum: f64 = coefficients.iter().sum();
            for c in &mut coefficients {
                *c /= sum;
            }
            coefficients
        });
        let phases_f32 = std::array::from_fn(|p| std::array::from_fn(|t| phases_f64[p][t] as f32));
        Self {
            phases_f64,
            phases_f32,
        }
    }

    /// Borrow the raw `f64` polyphase table.
    #[inline]
    pub fn phases_f64(&self) -> &[[f64; TAPS]; PHASES] {
        &self.phases_f64
    }

    /// Borrow the raw `f32` polyphase table.
    #[inline]
    pub fn phases_f32(&self) -> &[[f32; TAPS]; PHASES] {
        &self.phases_f32
    }

    /// Unrolled 4-accumulator `f64` dot product over `TAPS` contiguous samples.
    /// Returns `0.0` if `x.len() < TAPS`.
    #[inline(always)]
    pub fn dot_f64(x: &[f64], h: &[f64; TAPS]) -> f64 {
        const {
            assert!(
                TAPS >= 4 && TAPS.is_multiple_of(4),
                "BlackmanSincBank TAPS must be a multiple of 4"
            );
        }
        let Some(x) = x.get(..TAPS).and_then(|s| <&[f64; TAPS]>::try_from(s).ok()) else {
            return 0.0;
        };
        let mut a0 = 0.0;
        let mut a1 = 0.0;
        let mut a2 = 0.0;
        let mut a3 = 0.0;
        let mut i = 0;
        while i < TAPS {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }

    /// Unrolled 4-accumulator `f32` dot product over `TAPS` contiguous samples.
    /// Returns `0.0` if `x.len() < TAPS`.
    #[inline(always)]
    pub fn dot_f32(x: &[f32], h: &[f32; TAPS]) -> f32 {
        const {
            assert!(
                TAPS >= 4 && TAPS.is_multiple_of(4),
                "BlackmanSincBank TAPS must be a multiple of 4"
            );
        }
        let Some(x) = x.get(..TAPS).and_then(|s| <&[f32; TAPS]>::try_from(s).ok()) else {
            return 0.0;
        };
        let mut a0 = 0.0_f32;
        let mut a1 = 0.0_f32;
        let mut a2 = 0.0_f32;
        let mut a3 = 0.0_f32;
        let mut i = 0;
        while i < TAPS {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }
}

impl BlackmanSincBank<32, 32> {
    /// Warm and borrow the static 32-tap, 32-phase Blackman-sinc bank used by
    /// the true-peak limiter detector.
    pub fn shared_32x32() -> &'static Self {
        static BANK_32X32: OnceLock<BlackmanSincBank<32, 32>> = OnceLock::new();
        BANK_32X32.get_or_init(Self::build)
    }
}
