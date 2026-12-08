//! Persistent unit-circle quadrature oscillator (`sin`, `cos`) for smooth and
//! constant-rate LFOs/carriers with bit-exact block-partition invariance.
//!
//! Because the phasor state lives inside the owning device's runtime state
//! (rather than re-seeding from `sin_cos(phase)` at block boundaries), splitting
//! any audio stream into arbitrary chunk sizes produces bit-identical output.
//! Re-normalization runs every 64 steps using a single Newton-Raphson reciprocal
//! square-root step (`1.5 - 0.5 * (s^2 + c^2)`), keeping unit-circle drift below
//! `1e-15` without calling `sqrt` or `sin_cos` in the per-sample loop.

use std::f64::consts::TAU;

const RENORM_PERIOD: u8 = 64;

#[derive(Clone, Copy, Debug)]
pub(crate) struct UnitPhasor {
    sin: f64,
    cos: f64,
    cached_inc: f64,
    step_sin: f64,
    step_cos: f64,
    steps_since_norm: u8,
}

impl UnitPhasor {
    /// Phasor at phase `0.0` (`sin = 0.0`, `cos = 1.0`).
    #[inline]
    pub(crate) const fn zero() -> Self {
        Self {
            sin: 0.0,
            cos: 1.0,
            cached_inc: 0.0,
            step_sin: 0.0,
            step_cos: 1.0,
            steps_since_norm: 0,
        }
    }

    /// Reset phase to `0.0` while preserving any cached step trig values.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.sin = 0.0;
        self.cos = 1.0;
        self.steps_since_norm = 0;
    }

    /// Return the cached `(sin(2π * inc), cos(2π * inc))` step rotation.
    #[inline(always)]
    pub(crate) fn step_for(&mut self, inc_cycles: f64) -> (f64, f64) {
        if inc_cycles.to_bits() != self.cached_inc.to_bits() {
            self.cached_inc = inc_cycles;
            let (s, c) = (TAU * inc_cycles).sin_cos();
            self.step_sin = s;
            self.step_cos = c;
        }
        (self.step_sin, self.step_cos)
    }

    /// Return the current `(sin, cos)` sample and advance by a precomputed step.
    #[inline(always)]
    pub(crate) fn advance_by_step(&mut self, step_sin: f64, step_cos: f64) -> (f64, f64) {
        let out = (self.sin, self.cos);
        let mut next_sin = self.sin * step_cos + self.cos * step_sin;
        let mut next_cos = self.cos * step_cos - self.sin * step_sin;
        self.steps_since_norm = self.steps_since_norm.wrapping_add(1);
        if self.steps_since_norm >= RENORM_PERIOD {
            self.steps_since_norm = 0;
            let inv_r = 1.5 - 0.5 * (next_sin * next_sin + next_cos * next_cos);
            next_sin *= inv_r;
            next_cos *= inv_r;
        }
        self.sin = next_sin;
        self.cos = next_cos;
        out
    }

    /// Return the current `(sin, cos)` sample and advance by `inc_cycles`.
    #[inline(always)]
    pub(crate) fn advance(&mut self, inc_cycles: f64) -> (f64, f64) {
        let (step_sin, step_cos) = self.step_for(inc_cycles);
        self.advance_by_step(step_sin, step_cos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_phasor_stays_accurate_and_partition_invariant() {
        let inc = 3.7_f64 / 48_000.0;
        let mut whole = UnitPhasor::zero();
        let mut max_radius_err = 0.0_f64;
        let mut max_trig_err = 0.0_f64;
        let mut out_whole = Vec::with_capacity(48_000);
        for i in 0..48_000_usize {
            let (s, c) = whole.advance(inc);
            out_whole.push((s, c));
            max_radius_err = max_radius_err.max((s * s + c * c - 1.0).abs());
            let (rs, rc) = (TAU * (i as f64 * inc)).sin_cos();
            max_trig_err = max_trig_err.max((s - rs).abs()).max((c - rc).abs());
        }
        assert!(max_radius_err < 1e-13, "radius drift {max_radius_err}");
        assert!(max_trig_err < 1e-10, "trig drift {max_trig_err}");

        let mut chunked = UnitPhasor::zero();
        let mut out_chunked = Vec::with_capacity(48_000);
        let pattern = [1, 3, 7, 13, 29, 64, 183];
        let mut idx = 0;
        let mut produced = 0;
        while produced < 48_000 {
            let len = pattern[idx % pattern.len()].min(48_000 - produced);
            let (ss, sc) = chunked.step_for(inc);
            for _ in 0..len {
                out_chunked.push(chunked.advance_by_step(ss, sc));
            }
            produced += len;
            idx += 1;
        }
        assert_eq!(out_whole, out_chunked);
    }
}
