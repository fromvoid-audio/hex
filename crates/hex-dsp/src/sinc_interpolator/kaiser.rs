//! Multi-rate Kaiser-windowed sinc polyphase bank and SoA stereo block
//! interpolator for pitched-up sampler reconstruction.

use crate::window::{bessel_i0, kaiser_window, sinc};
use std::sync::OnceLock;

/// Sinc lobes per side at full span for the multi-rate Kaiser interpolator.
pub const KAISER_SINC_ZERO_CROSSINGS: usize = 8;
/// Kaiser transition width relative to cutoff (stopband begins at output Nyquist).
const KAISER_TRANSITION: f64 = 0.3;
/// Kaiser shape for roughly 65 dB stopband attenuation.
const KAISER_BETA: f64 = 6.2;
/// Largest half-span in source frames; bounds per-frame work.
pub const KAISER_SINC_MAX_HALF_TAPS: usize = 32;
/// Rate classes per octave; a voice uses the next class at or above its rate.
const CLASSES_PER_OCTAVE: f64 = 12.0;
/// Highest class: rate `2^(60 / 12) = 32` (+60 semitones).
const CLASSES: usize = 60;
/// Phase rows per class (plus one), linearly interpolated.
const KAISER_PHASES: usize = 32;

/// Precomputed multi-rate Kaiser-windowed sinc polyphase bank (~0.5 MB, built once
/// on control and shared immutably across all audio voices without locks).
pub struct KaiserSincBank {
    /// Rows of `taps` weights, `KAISER_PHASES + 1` rows per class, classes in order.
    weights: Box<[f32]>,
    /// Sum of each row, for exact unity DC normalization.
    sums: Box<[f32]>,
    /// Per class: offset of its first row in `weights` and its tap count.
    classes: [(usize, usize); CLASSES + 1],
}

static KAISER_BANK: OnceLock<KaiserSincBank> = OnceLock::new();

impl KaiserSincBank {
    /// Explicitly initialize (on first call) and borrow the static multi-rate
    /// Kaiser-sinc bank on the control thread. Allocates ~0.5 MB on first call;
    /// never invoke from an audio callback.
    pub fn warm() -> &'static Self {
        KAISER_BANK.get_or_init(Self::build)
    }

    /// Lock-free, allocation-free borrow of the pre-warmed static bank.
    /// Returns `None` if [`Self::warm`] has not been called on control yet.
    #[inline]
    pub fn try_shared() -> Option<&'static Self> {
        KAISER_BANK.get()
    }

    fn build() -> Self {
        let inv_i0 = 1.0 / bessel_i0(KAISER_BETA);
        let mut classes = [(0, 0); CLASSES + 1];
        let mut total = 0;
        for (class, entry) in classes.iter_mut().enumerate().skip(1) {
            let taps = 2 * half_taps(kaiser_shape(class_rate(class)).1);
            *entry = (total, taps);
            total += taps * (KAISER_PHASES + 1);
        }
        let mut weights = vec![0.0_f32; total].into_boxed_slice();
        let mut sums = vec![0.0_f32; CLASSES * (KAISER_PHASES + 1)].into_boxed_slice();
        for class in 1..=CLASSES {
            let (cutoff, half_span) = kaiser_shape(class_rate(class));
            let (offset, taps) = classes[class];
            let first = 1.0 - (taps / 2) as f64;
            for phase in 0..=KAISER_PHASES {
                let fraction = phase as f64 / KAISER_PHASES as f64;
                let row = &mut weights[offset + phase * taps..offset + (phase + 1) * taps];
                let mut sum = 0.0;
                for (tap, weight) in row.iter_mut().enumerate() {
                    let t = first + tap as f64 - fraction;
                    let w = sinc(cutoff * t) * kaiser_window(t / half_span, KAISER_BETA, inv_i0);
                    *weight = w as f32;
                    sum += w;
                }
                sums[(class - 1) * (KAISER_PHASES + 1) + phase] = sum as f32;
            }
        }
        Self {
            weights,
            sums,
            classes,
        }
    }
}

fn class_rate(class: usize) -> f64 {
    2_f64.powf(class as f64 / CLASSES_PER_OCTAVE)
}

fn kaiser_shape(rate: f64) -> (f64, f64) {
    let full = 1.0 / (rate * (1.0 + KAISER_TRANSITION));
    if KAISER_SINC_ZERO_CROSSINGS as f64 / full <= KAISER_SINC_MAX_HALF_TAPS as f64 {
        (full, KAISER_SINC_ZERO_CROSSINGS as f64 / full)
    } else {
        let transition = KAISER_TRANSITION * KAISER_SINC_ZERO_CROSSINGS as f64
            / KAISER_SINC_MAX_HALF_TAPS as f64;
        (
            (rate.recip() - transition).max(0.25 / rate),
            KAISER_SINC_MAX_HALF_TAPS as f64,
        )
    }
}

fn half_taps(half_span: f64) -> usize {
    (half_span.ceil() as usize).clamp(1, KAISER_SINC_MAX_HALF_TAPS)
}

/// One output frame's interpolated polyphase taps: two adjacent phase rows and
/// their linear blend factor.
#[derive(Clone, Copy)]
pub struct SincTaps {
    pub first: i64,
    pub lower: &'static [f32],
    pub upper: &'static [f32],
    pub blend: f32,
    /// Sum of all blended weights; output is normalized by this value.
    pub total: f32,
}

impl SincTaps {
    /// Evaluate the normalized dot product over a contiguous source slice of
    /// length `>= self.lower.len()`, structured in 4-wide chunks for LLVM vectorization.
    #[inline]
    pub fn convolve(&self, source: &[f32]) -> f32 {
        let taps = self.lower.len();
        if source.len() < taps || self.total == 0.0 {
            return 0.0;
        }
        let mut lo0 = 0.0_f32;
        let mut lo1 = 0.0_f32;
        let mut lo2 = 0.0_f32;
        let mut lo3 = 0.0_f32;
        let mut hi0 = 0.0_f32;
        let mut hi1 = 0.0_f32;
        let mut hi2 = 0.0_f32;
        let mut hi3 = 0.0_f32;
        let mut i = 0;
        while i + 4 <= taps {
            let s0 = source[i];
            let s1 = source[i + 1];
            let s2 = source[i + 2];
            let s3 = source[i + 3];
            lo0 += s0 * self.lower[i];
            lo1 += s1 * self.lower[i + 1];
            lo2 += s2 * self.lower[i + 2];
            lo3 += s3 * self.lower[i + 3];
            hi0 += s0 * self.upper[i];
            hi1 += s1 * self.upper[i + 1];
            hi2 += s2 * self.upper[i + 2];
            hi3 += s3 * self.upper[i + 3];
            i += 4;
        }
        let mut lo = (lo0 + lo1) + (lo2 + lo3);
        let mut hi = (hi0 + hi1) + (hi2 + hi3);
        while i < taps {
            let s = source[i];
            lo += s * self.lower[i];
            hi += s * self.upper[i];
            i += 1;
        }
        (lo + (hi - lo) * self.blend) / self.total
    }
}

/// Per-voice Kaiser-sinc rate class handle paired with the pre-warmed static bank.
#[derive(Clone, Copy)]
pub struct KaiserSincKernel {
    class: usize,
    bank: &'static KaiserSincBank,
}

impl std::fmt::Debug for KaiserSincKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KaiserSincKernel")
            .field("class", &self.class)
            .finish()
    }
}

impl PartialEq for KaiserSincKernel {
    fn eq(&self, other: &Self) -> bool {
        self.class == other.class && std::ptr::eq(self.bank, other.bank)
    }
}

impl Eq for KaiserSincKernel {}

impl KaiserSincKernel {
    /// Returns `None` for unity or slower playback (linear interpolation suffices).
    /// Otherwise picks the next semitone class at or above `rate`, capped at +60 st.
    pub fn for_rate_with_bank(rate: f64, bank: &'static KaiserSincBank) -> Option<Self> {
        if !rate.is_finite() || rate <= 1.0 {
            return None;
        }
        let class = (rate.log2() * CLASSES_PER_OCTAVE - 1e-9).ceil();
        Some(Self {
            class: (class.max(1.0) as usize).min(CLASSES),
            bank,
        })
    }

    /// Look up the interpolated phase taps for a fractional position in `[0, 1)`.
    #[inline]
    pub fn taps(self, fraction: f64) -> Option<SincTaps> {
        if !fraction.is_finite() {
            return None;
        }
        let bank = self.bank;
        let &(offset, taps) = bank.classes.get(self.class)?;
        let scaled = (fraction * KAISER_PHASES as f64).clamp(0.0, KAISER_PHASES as f64);
        let phase = (scaled as usize).min(KAISER_PHASES - 1);
        let blend = (scaled - phase as f64) as f32;
        let lower_start = offset + phase * taps;
        let lower = bank.weights.get(lower_start..lower_start + taps)?;
        let upper = bank
            .weights
            .get(lower_start + taps..lower_start + 2 * taps)?;
        let sums = bank
            .sums
            .get((self.class - 1) * (KAISER_PHASES + 1) + phase..)?;
        let (Some(&low_sum), Some(&high_sum)) = (sums.first(), sums.get(1)) else {
            return None;
        };
        Some(SincTaps {
            first: 1 - (taps / 2) as i64,
            lower,
            upper,
            blend,
            total: low_sum + (high_sum - low_sum) * blend,
        })
    }

    /// Interpolate a block of stereo SoA source slices (`src_left`, `src_right`)
    /// at constant playback step `step` starting from `start_pos`, writing into
    /// deinterleaved `out_left` / `out_right` slices.
    pub fn interpolate_stereo_block(
        self,
        src_left: &[f32],
        src_right: &[f32],
        start_pos: f64,
        step: f64,
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        let n = out_left.len().min(out_right.len());
        let src_len = src_left.len().min(src_right.len());
        if n == 0 || src_len == 0 || !start_pos.is_finite() || !step.is_finite() {
            out_left[..n].fill(0.0);
            out_right[..n].fill(0.0);
            return;
        }
        let mut pos = start_pos;
        for i in 0..n {
            if !pos.is_finite() {
                out_left[i] = 0.0;
                out_right[i] = 0.0;
                pos += step;
                continue;
            }
            let base = pos.floor();
            let frac = pos - base;
            let idx = base as i64;
            if let Some(taps) = self.taps(frac)
                && let Some(first) = idx.checked_add(taps.first)
            {
                let count = taps.lower.len();
                if first >= 0
                    && let Ok(s) = usize::try_from(first)
                    && s.checked_add(count).is_some_and(|end| end <= src_len)
                {
                    out_left[i] = taps.convolve(&src_left[s..s + count]);
                    out_right[i] = taps.convolve(&src_right[s..s + count]);
                } else {
                    let mut lo_l = 0.0_f32;
                    let mut hi_l = 0.0_f32;
                    let mut lo_r = 0.0_f32;
                    let mut hi_r = 0.0_f32;
                    for k in 0..count {
                        if let Some(p) = first.checked_add(k as i64)
                            && p >= 0
                            && let Ok(u) = usize::try_from(p)
                            && u < src_len
                        {
                            let sl = src_left[u];
                            let sr = src_right[u];
                            let wl = taps.lower[k];
                            let wh = taps.upper[k];
                            lo_l += sl * wl;
                            hi_l += sl * wh;
                            lo_r += sr * wl;
                            hi_r += sr * wh;
                        }
                    }
                    let inv = if taps.total != 0.0 {
                        1.0 / taps.total
                    } else {
                        0.0
                    };
                    out_left[i] = (lo_l + (hi_l - lo_l) * taps.blend) * inv;
                    out_right[i] = (lo_r + (hi_r - lo_r) * taps.blend) * inv;
                }
            } else {
                out_left[i] = 0.0;
                out_right[i] = 0.0;
            }
            pos += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taps_rejects_non_finite_fractions() {
        let bank = KaiserSincBank::warm();
        let kernel = KaiserSincKernel::for_rate_with_bank(2.0, bank).expect("valid rate");
        assert!(kernel.taps(f64::NAN).is_none());
        assert!(kernel.taps(f64::INFINITY).is_none());
        assert!(kernel.taps(f64::NEG_INFINITY).is_none());
        let valid = kernel.taps(0.5).expect("finite fraction");
        assert!(valid.blend.is_finite());
        assert!(valid.total.is_finite());
    }
}
