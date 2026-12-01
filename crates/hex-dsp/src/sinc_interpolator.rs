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
use crate::window::{bessel_i0, blackman_window_centered, kaiser_window, sinc};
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
    /// Warm and borrow the static multi-rate Kaiser-sinc bank on control.
    pub fn shared() -> &'static Self {
        KAISER_BANK.get_or_init(Self::build)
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

/// Fixed-rate Blackman-windowed sinc polyphase bank for intersample true-peak
/// detection (`TAPS` even, `PHASES` power of two >= 8, e.g. `32, 32`).
pub struct BlackmanSincBank<const TAPS: usize, const PHASES: usize> {
    phases_f64: [[f64; TAPS]; PHASES],
    phases_f32: [[f32; TAPS]; PHASES],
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

    /// Single-phase 4-accumulator `f64` dot product over a validated 32-tap array.
    #[inline(always)]
    fn dot1_f64(x: &[f64; 32], h: &[f64; 32]) -> f64 {
        let mut a0 = 0.0;
        let mut a1 = 0.0;
        let mut a2 = 0.0;
        let mut a3 = 0.0;
        let mut i = 0;
        while i < 32 {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }

    /// Fused two-phase `f64` dot product loading `x` once; bit-exact with two `dot_f64` calls.
    #[inline(always)]
    fn dot2_f64(x: &[f64; 32], h0: &[f64; 32], h1: &[f64; 32]) -> (f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            i += 4;
        }
        ((a0 + a1) + (a2 + a3), (b0 + b1) + (b2 + b3))
    }

    /// Fused three-phase `f64` dot product loading `x` once; bit-exact with three `dot_f64` calls.
    #[inline(always)]
    fn dot3_f64(x: &[f64; 32], h0: &[f64; 32], h1: &[f64; 32], h2: &[f64; 32]) -> (f64, f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
        )
    }

    /// Fused four-phase `f64` dot product loading `x` once; bit-exact with four `dot_f64` calls.
    #[inline(always)]
    fn dot4_f64(
        x: &[f64; 32],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
        h3: &[f64; 32],
    ) -> (f64, f64, f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0, 0.0, 0.0, 0.0);
        let (mut d0, mut d1, mut d2, mut d3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            d0 += x0 * h3[i];
            d1 += x1 * h3[i + 1];
            d2 += x2 * h3[i + 2];
            d3 += x3 * h3[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
            (d0 + d1) + (d2 + d3),
        )
    }

    /// Single-phase 4-accumulator `f32` dot product over a validated 32-tap array.
    #[inline(always)]
    fn dot1_f32(x: &[f32; 32], h: &[f32; 32]) -> f32 {
        let mut a0 = 0.0_f32;
        let mut a1 = 0.0_f32;
        let mut a2 = 0.0_f32;
        let mut a3 = 0.0_f32;
        let mut i = 0;
        while i < 32 {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }

    /// Fused two-phase `f32` dot product loading `x` once; bit-exact with two `dot_f32` calls.
    #[inline(always)]
    fn dot2_f32(x: &[f32; 32], h0: &[f32; 32], h1: &[f32; 32]) -> (f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            i += 4;
        }
        ((a0 + a1) + (a2 + a3), (b0 + b1) + (b2 + b3))
    }

    /// Fused three-phase `f32` dot product loading `x` once; bit-exact with three `dot_f32` calls.
    #[inline(always)]
    fn dot3_f32(x: &[f32; 32], h0: &[f32; 32], h1: &[f32; 32], h2: &[f32; 32]) -> (f32, f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
        )
    }

    /// Fused four-phase `f32` dot product loading `x` once; bit-exact with four `dot_f32` calls.
    #[inline(always)]
    fn dot4_f32(
        x: &[f32; 32],
        h0: &[f32; 32],
        h1: &[f32; 32],
        h2: &[f32; 32],
        h3: &[f32; 32],
    ) -> (f32, f32, f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut d0, mut d1, mut d2, mut d3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            d0 += x0 * h3[i];
            d1 += x1 * h3[i + 1];
            d2 += x2 * h3[i + 2];
            d3 += x3 * h3[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
            (d0 + d1) + (d2 + d3),
        )
    }

    /// Division-free quadratic curvature upper-bound test for whether an interior
    /// point on `[a, b]` with curvature budget `c_bound > 0` can exceed `best`.
    #[inline(always)]
    fn interval_can_exceed_f64(a: f64, b: f64, c_bound: f64, best: f64) -> bool {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let diff = hi - lo;
        diff < c_bound && c_bound * (2.0 * (lo + hi) + c_bound - 4.0 * best) + diff * diff > 0.0
    }

    #[inline(never)]
    fn refine_true_peak_f64(
        &self,
        x: &[f64; 32],
        vs: [f64; 5],
        c_bound: f64,
        mut best: f64,
        mask: u8,
    ) -> f64 {
        let phases = &self.phases_f64;
        let mut mids = [0.0_f64; 4];
        if mask == 0b1111 {
            let (r4, r12, r20, r28) =
                Self::dot4_f64(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            mids = [r4.abs(), r12.abs(), r20.abs(), r28.abs()];
            best = best.max(mids[0]).max(mids[1]).max(mids[2]).max(mids[3]);
        } else {
            for (k, mid) in mids.iter_mut().enumerate() {
                if (mask & (1 << k)) != 0 {
                    let v = Self::dot1_f64(x, &phases[k * 8 + 4]).abs();
                    *mid = v;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let c_sub = 0.35 * c_bound;
        let c_sub1 = 0.35 * c_sub;
        for k in 0..4usize {
            if (mask & (1 << k)) == 0 {
                continue;
            }
            let p_mid = k * 8 + 4;
            let vl = vs[k];
            let vm = mids[k];
            let vr = vs[k + 1];
            let need_lo = Self::interval_can_exceed_f64(vl, vm, c_sub, best);
            let need_hi = Self::interval_can_exceed_f64(vm, vr, c_sub, best);
            let (v_lo, v_hi) = match (need_lo, need_hi) {
                (true, true) => {
                    let (rl, rh) = Self::dot2_f64(x, &phases[p_mid - 2], &phases[p_mid + 2]);
                    let al = rl.abs();
                    let ah = rh.abs();
                    best = best.max(al).max(ah);
                    (al, ah)
                }
                (true, false) => {
                    let al = Self::dot1_f64(x, &phases[p_mid - 2]).abs();
                    if al > best {
                        best = al;
                    }
                    (al, 0.0)
                }
                (false, true) => {
                    let ah = Self::dot1_f64(x, &phases[p_mid + 2]).abs();
                    if ah > best {
                        best = ah;
                    }
                    (0.0, ah)
                }
                (false, false) => continue,
            };
            if need_lo {
                let pc = p_mid - 2;
                let n1 = Self::interval_can_exceed_f64(vl, v_lo, c_sub1, best);
                let n2 = Self::interval_can_exceed_f64(v_lo, vm, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f64(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f64(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f64(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
            if need_hi {
                let pc = p_mid + 2;
                let n1 = Self::interval_can_exceed_f64(vm, v_hi, c_sub1, best);
                let n2 = Self::interval_can_exceed_f64(v_hi, vr, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f64(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f64(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f64(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
        }
        best
    }

    /// Coarse-to-fine peak search over the exact 32-phase, 32-tap Blackman-windowed
    /// sinc reconstruction for one `f64` lane (`x.len() >= 32`). Returns `0.0` if `x.len() < 32`.
    #[inline(always)]
    pub fn true_peak_lane_f64(&self, x: &[f64]) -> f64 {
        let Some(x) = x.get(..32).and_then(|s| <&[f64; 32]>::try_from(s).ok()) else {
            return 0.0;
        };
        let phases = &self.phases_f64;
        let y0 = x[15];
        let y32 = x[16];
        let (y8, y16, y24) = Self::dot3_f64(x, &phases[8], &phases[16], &phases[24]);
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x[14] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x[17]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-5 * best;
        let mask = u8::from(Self::interval_can_exceed_f64(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f64(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f64(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f64(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_f64(x, [v0, v8, v16, v24, v32], c_bound, best, mask)
    }

    /// Fused three-phase lockstep stereo `[L, R]` `f64` dot product loading each
    /// stereo frame and filter tap once; bit-exact with two `dot3_f64` calls.
    #[inline(always)]
    fn dot3_stereo_f64(
        x: &[[f64; 2]; 32],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
    ) -> ([f64; 2], [f64; 2], [f64; 2]) {
        let mut a0 = [0.0_f64; 2];
        let mut a1 = [0.0_f64; 2];
        let mut a2 = [0.0_f64; 2];
        let mut a3 = [0.0_f64; 2];
        let mut b0 = [0.0_f64; 2];
        let mut b1 = [0.0_f64; 2];
        let mut b2 = [0.0_f64; 2];
        let mut b3 = [0.0_f64; 2];
        let mut c0 = [0.0_f64; 2];
        let mut c1 = [0.0_f64; 2];
        let mut c2 = [0.0_f64; 2];
        let mut c3 = [0.0_f64; 2];
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];

            let h00 = h0[i];
            let h01 = h0[i + 1];
            let h02 = h0[i + 2];
            let h03 = h0[i + 3];
            a0[0] += x0[0] * h00;
            a0[1] += x0[1] * h00;
            a1[0] += x1[0] * h01;
            a1[1] += x1[1] * h01;
            a2[0] += x2[0] * h02;
            a2[1] += x2[1] * h02;
            a3[0] += x3[0] * h03;
            a3[1] += x3[1] * h03;

            let h10 = h1[i];
            let h11 = h1[i + 1];
            let h12 = h1[i + 2];
            let h13 = h1[i + 3];
            b0[0] += x0[0] * h10;
            b0[1] += x0[1] * h10;
            b1[0] += x1[0] * h11;
            b1[1] += x1[1] * h11;
            b2[0] += x2[0] * h12;
            b2[1] += x2[1] * h12;
            b3[0] += x3[0] * h13;
            b3[1] += x3[1] * h13;

            let h20 = h2[i];
            let h21 = h2[i + 1];
            let h22 = h2[i + 2];
            let h23 = h2[i + 3];
            c0[0] += x0[0] * h20;
            c0[1] += x0[1] * h20;
            c1[0] += x1[0] * h21;
            c1[1] += x1[1] * h21;
            c2[0] += x2[0] * h22;
            c2[1] += x2[1] * h22;
            c3[0] += x3[0] * h23;
            c3[1] += x3[1] * h23;

            i += 4;
        }
        (
            [
                (a0[0] + a1[0]) + (a2[0] + a3[0]),
                (a0[1] + a1[1]) + (a2[1] + a3[1]),
            ],
            [
                (b0[0] + b1[0]) + (b2[0] + b3[0]),
                (b0[1] + b1[1]) + (b2[1] + b3[1]),
            ],
            [
                (c0[0] + c1[0]) + (c2[0] + c3[0]),
                (c0[1] + c1[1]) + (c2[1] + c3[1]),
            ],
        )
    }

    #[cold]
    #[inline(never)]
    fn refine_true_peak_stereo_lane_f64(
        &self,
        x_stereo: &[[f64; 2]; 32],
        lane: usize,
        vs: [f64; 5],
        c_bound: f64,
        best: f64,
        mask: u8,
    ) -> f64 {
        let x_lane: [f64; 32] = std::array::from_fn(|t| x_stereo[t][lane]);
        self.refine_true_peak_f64(&x_lane, vs, c_bound, best, mask)
    }

    #[inline(always)]
    fn finish_true_peak_lane_from_coarse(
        &self,
        x_stereo: &[[f64; 2]; 32],
        lane: usize,
        y8: f64,
        y16: f64,
        y24: f64,
    ) -> f64 {
        let y0 = x_stereo[15][lane];
        let y32 = x_stereo[16][lane];
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x_stereo[14][lane] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x_stereo[17][lane]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-5 * best;
        let mask = u8::from(Self::interval_can_exceed_f64(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f64(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f64(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f64(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_stereo_lane_f64(
            x_stereo,
            lane,
            [v0, v8, v16, v24, v32],
            c_bound,
            best,
            mask,
        )
    }

    /// Lockstep stereo `[L, R]` coarse-to-fine peak search over the exact
    /// 32-phase, 32-tap Blackman-windowed sinc reconstruction. Bit-exact with
    /// two independent [`Self::true_peak_lane_f64`] calls.
    #[inline]
    pub fn true_peak_stereo_pair_f64(&self, x: &[[f64; 2]; 32]) -> [f64; 2] {
        let phases = &self.phases_f64;
        let (y8, y16, y24) = Self::dot3_stereo_f64(x, &phases[8], &phases[16], &phases[24]);
        [
            self.finish_true_peak_lane_from_coarse(x, 0, y8[0], y16[0], y24[0]),
            self.finish_true_peak_lane_from_coarse(x, 1, y8[1], y16[1], y24[1]),
        ]
    }

    /// Outlined lockstep stereo `[L, R]` 3-phase coarse FIR pass over a sliding
    /// chunk (`out_len <= 64`, `history.len() >= out_len + 32`). Writing each
    /// phase to its own contiguous `[[f64; 2]]` output seeds LLVM's SLP
    /// vectorizer cleanly on `[L, R]` pairs (`f64x2`) without cross-phase
    /// `zip`/`ld1`/`ld2` shuffles. Bit-exact with `dot3_f64` per lane.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn dot3_stereo_chunk_f64(
        history: &[[f64; 2]],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
        y0_out: &mut [[f64; 2]; 64],
        y1_out: &mut [[f64; 2]; 64],
        y2_out: &mut [[f64; 2]; 64],
        n: usize,
    ) {
        let n = n.min(64);
        if history.len() < n + 32 {
            return;
        }
        for k in 0..n {
            let win = &history[k + 1..k + 33];
            let mut a0 = [0.0_f64; 2];
            let mut a1 = [0.0_f64; 2];
            let mut a2 = [0.0_f64; 2];
            let mut a3 = [0.0_f64; 2];
            let mut b0 = [0.0_f64; 2];
            let mut b1 = [0.0_f64; 2];
            let mut b2 = [0.0_f64; 2];
            let mut b3 = [0.0_f64; 2];
            let mut c0 = [0.0_f64; 2];
            let mut c1 = [0.0_f64; 2];
            let mut c2 = [0.0_f64; 2];
            let mut c3 = [0.0_f64; 2];
            let mut i = 0;
            while i < 32 {
                let x0 = win[i];
                let x1 = win[i + 1];
                let x2 = win[i + 2];
                let x3 = win[i + 3];

                let w0 = h0[i];
                let w1 = h0[i + 1];
                let w2 = h0[i + 2];
                let w3 = h0[i + 3];
                a0 = [a0[0] + x0[0] * w0, a0[1] + x0[1] * w0];
                a1 = [a1[0] + x1[0] * w1, a1[1] + x1[1] * w1];
                a2 = [a2[0] + x2[0] * w2, a2[1] + x2[1] * w2];
                a3 = [a3[0] + x3[0] * w3, a3[1] + x3[1] * w3];

                let u0 = h1[i];
                let u1 = h1[i + 1];
                let u2 = h1[i + 2];
                let u3 = h1[i + 3];
                b0 = [b0[0] + x0[0] * u0, b0[1] + x0[1] * u0];
                b1 = [b1[0] + x1[0] * u1, b1[1] + x1[1] * u1];
                b2 = [b2[0] + x2[0] * u2, b2[1] + x2[1] * u2];
                b3 = [b3[0] + x3[0] * u3, b3[1] + x3[1] * u3];

                let v0 = h2[i];
                let v1 = h2[i + 1];
                let v2 = h2[i + 2];
                let v3 = h2[i + 3];
                c0 = [c0[0] + x0[0] * v0, c0[1] + x0[1] * v0];
                c1 = [c1[0] + x1[0] * v1, c1[1] + x1[1] * v1];
                c2 = [c2[0] + x2[0] * v2, c2[1] + x2[1] * v2];
                c3 = [c3[0] + x3[0] * v3, c3[1] + x3[1] * v3];

                i += 4;
            }
            y0_out[k] = [
                (a0[0] + a1[0]) + (a2[0] + a3[0]),
                (a0[1] + a1[1]) + (a2[1] + a3[1]),
            ];
            y1_out[k] = [
                (b0[0] + b1[0]) + (b2[0] + b3[0]),
                (b0[1] + b1[1]) + (b2[1] + b3[1]),
            ];
            y2_out[k] = [
                (c0[0] + c1[0]) + (c2[0] + c3[0]),
                (c0[1] + c1[1]) + (c2[1] + c3[1]),
            ];
        }
    }

    /// Evaluate stereo `[L, R]` true-peak detection across `out.len()` sliding
    /// 32-tap windows in `history` (where window `k` is `&history[k + 1..k + 33]`,
    /// requiring `history.len() >= out.len() + 32`). Bit-exact with calling
    /// [`Self::true_peak_lane_f64`] per lane and frame.
    #[inline(never)]
    pub fn true_peak_stereo_chunk_f64(&self, history: &[[f64; 2]], out: &mut [[f64; 2]]) {
        let total = out.len();
        if total == 0 || history.len() < total + 32 {
            out.fill([0.0; 2]);
            return;
        }
        let phases = &self.phases_f64;
        let h8 = &phases[8];
        let h16 = &phases[16];
        let h24 = &phases[24];
        let mut y8_buf = [[0.0_f64; 2]; 64];
        let mut y16_buf = [[0.0_f64; 2]; 64];
        let mut y24_buf = [[0.0_f64; 2]; 64];
        let mut base = 0;
        while base < total {
            let n = (total - base).min(64);
            Self::dot3_stereo_chunk_f64(
                &history[base..base + n + 32],
                h8,
                h16,
                h24,
                &mut y8_buf,
                &mut y16_buf,
                &mut y24_buf,
                n,
            );
            for k in 0..n {
                let Some(win) = history
                    .get(base + k + 1..base + k + 33)
                    .and_then(|s| <&[[f64; 2]; 32]>::try_from(s).ok())
                else {
                    out[base + k] = [0.0; 2];
                    continue;
                };
                let y8 = y8_buf[k];
                let y16 = y16_buf[k];
                let y24 = y24_buf[k];
                let p0 = self.finish_true_peak_lane_from_coarse(win, 0, y8[0], y16[0], y24[0]);
                let p1 = self.finish_true_peak_lane_from_coarse(win, 1, y8[1], y16[1], y24[1]);
                out[base + k] = [win[31][0].abs().max(p0), win[31][1].abs().max(p1)];
            }
            base += n;
        }
    }

    #[inline(always)]
    fn interval_can_exceed_f32(a: f32, b: f32, c_bound: f32, best: f32) -> bool {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let diff = hi - lo;
        diff < c_bound && c_bound * (2.0 * (lo + hi) + c_bound - 4.0 * best) + diff * diff > 0.0
    }

    #[inline(never)]
    fn refine_true_peak_f32(
        &self,
        x: &[f32; 32],
        vs: [f32; 5],
        c_bound: f32,
        mut best: f32,
        mask: u8,
    ) -> f32 {
        let phases = &self.phases_f32;
        let mut mids = [0.0_f32; 4];
        if mask == 0b1111 {
            let (r4, r12, r20, r28) =
                Self::dot4_f32(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            mids = [r4.abs(), r12.abs(), r20.abs(), r28.abs()];
            best = best.max(mids[0]).max(mids[1]).max(mids[2]).max(mids[3]);
        } else {
            for (k, mid) in mids.iter_mut().enumerate() {
                if (mask & (1 << k)) != 0 {
                    let v = Self::dot1_f32(x, &phases[k * 8 + 4]).abs();
                    *mid = v;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let c_sub = 0.35 * c_bound;
        let c_sub1 = 0.35 * c_sub;
        for k in 0..4usize {
            if (mask & (1 << k)) == 0 {
                continue;
            }
            let p_mid = k * 8 + 4;
            let vl = vs[k];
            let vm = mids[k];
            let vr = vs[k + 1];
            let need_lo = Self::interval_can_exceed_f32(vl, vm, c_sub, best);
            let need_hi = Self::interval_can_exceed_f32(vm, vr, c_sub, best);
            let (v_lo, v_hi) = match (need_lo, need_hi) {
                (true, true) => {
                    let (rl, rh) = Self::dot2_f32(x, &phases[p_mid - 2], &phases[p_mid + 2]);
                    let al = rl.abs();
                    let ah = rh.abs();
                    best = best.max(al).max(ah);
                    (al, ah)
                }
                (true, false) => {
                    let al = Self::dot1_f32(x, &phases[p_mid - 2]).abs();
                    if al > best {
                        best = al;
                    }
                    (al, 0.0)
                }
                (false, true) => {
                    let ah = Self::dot1_f32(x, &phases[p_mid + 2]).abs();
                    if ah > best {
                        best = ah;
                    }
                    (0.0, ah)
                }
                (false, false) => continue,
            };
            if need_lo {
                let pc = p_mid - 2;
                let n1 = Self::interval_can_exceed_f32(vl, v_lo, c_sub1, best);
                let n2 = Self::interval_can_exceed_f32(v_lo, vm, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f32(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f32(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f32(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
            if need_hi {
                let pc = p_mid + 2;
                let n1 = Self::interval_can_exceed_f32(vm, v_hi, c_sub1, best);
                let n2 = Self::interval_can_exceed_f32(v_hi, vr, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f32(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f32(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f32(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
        }
        best
    }

    /// Coarse-to-fine peak search for one `f32` lane (`x.len() >= 32`), returning
    /// the reconstructed intersample peak magnitude. Returns `0.0` if `x.len() < 32`.
    #[inline(always)]
    pub fn true_peak_lane_f32(&self, x: &[f32]) -> f32 {
        let Some(x) = x.get(..32).and_then(|s| <&[f32; 32]>::try_from(s).ok()) else {
            return 0.0;
        };
        let phases = &self.phases_f32;
        let y0 = x[15];
        let y32 = x[16];
        let (y8, y16, y24) = Self::dot3_f32(x, &phases[8], &phases[16], &phases[24]);
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x[14] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x[17]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-4 * best;
        let mask = u8::from(Self::interval_can_exceed_f32(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f32(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f32(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f32(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_f32(x, [v0, v8, v16, v24, v32], c_bound, best, mask)
    }

    /// Compute true peaks across deinterleaved SoA stereo input slices (`left`, `right`,
    /// each of length `>= n + 31`), writing `n` intersample peaks into `out_left` / `out_right`.
    pub fn true_peak_stereo_block(
        &self,
        left: &[f32],
        right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        let n = out_left
            .len()
            .min(out_right.len())
            .min(left.len().saturating_sub(31))
            .min(right.len().saturating_sub(31));
        for i in 0..n {
            out_left[i] = self.true_peak_lane_f32(&left[i..i + 32]);
            out_right[i] = self.true_peak_lane_f32(&right[i..i + 32]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kaiser_sinc_bank_dc_unity_and_stereo_block_interpolation() {
        let bank = KaiserSincBank::shared();
        assert!(KaiserSincKernel::for_rate_with_bank(1.0, bank).is_none());
        let kernel = KaiserSincKernel::for_rate_with_bank(2.0, bank).unwrap();
        let src_l = [1.0_f32; 128];
        let src_r = [-0.5_f32; 128];
        let mut out_l = [0.0_f32; 16];
        let mut out_r = [0.0_f32; 16];
        kernel.interpolate_stereo_block(&src_l, &src_r, 32.25, 2.0, &mut out_l, &mut out_r);
        for i in 0..16 {
            assert!((out_l[i] - 1.0).abs() < 1e-6, "out_l[{i}]={}", out_l[i]);
            assert!((out_r[i] + 0.5).abs() < 1e-6, "out_r[{i}]={}", out_r[i]);
        }
    }

    #[test]
    fn blackman_sinc_32x32_detects_intersample_peak_above_sample_peak() {
        let bank = BlackmanSincBank::shared_32x32();
        // Quarter-rate sine with equal-magnitude samples (+sqrt(2)/2) at taps 15 and 16
        // has its true intersample peak (+1.0) halfway between taps 15 and 16.
        let sig_f64: [f64; 32] = std::array::from_fn(|i| {
            (std::f64::consts::FRAC_PI_2 * (i as f64 - 15.0) + std::f64::consts::FRAC_PI_4).sin()
        });
        let sig_f32: [f32; 32] = std::array::from_fn(|i| sig_f64[i] as f32);
        assert!(sig_f64[15].abs() < 0.72 && sig_f64[16].abs() < 0.72);
        let peak_f64 = bank.true_peak_lane_f64(&sig_f64);
        let peak_f32 = bank.true_peak_lane_f32(&sig_f32);
        assert!(peak_f64 > 0.99 && peak_f64 < 1.01, "peak_f64={peak_f64}");
        assert!((peak_f64 as f32 - peak_f32).abs() < 1e-5);
    }

    #[test]
    fn blackman_and_kaiser_guards_handle_short_slices_and_invalid_positions() {
        let bank = BlackmanSincBank::shared_32x32();
        let short_f64 = [1.0_f64; 31];
        let short_f32 = [1.0_f32; 31];
        assert_eq!(
            BlackmanSincBank::<32, 32>::dot_f64(&short_f64, &bank.phases_f64()[0]),
            0.0
        );
        assert_eq!(
            BlackmanSincBank::<32, 32>::dot_f32(&short_f32, &bank.phases_f32()[0]),
            0.0
        );
        assert_eq!(bank.true_peak_lane_f64(&[]), 0.0);
        assert_eq!(bank.true_peak_lane_f64(&short_f64), 0.0);
        assert_eq!(bank.true_peak_lane_f32(&[]), 0.0);
        assert_eq!(bank.true_peak_lane_f32(&short_f32), 0.0);

        let kaiser = KaiserSincKernel::for_rate_with_bank(2.0, KaiserSincBank::shared()).unwrap();
        let src = [1.0_f32; 64];
        let mut out_l = [99.0_f32; 8];
        let mut out_r = [99.0_f32; 8];
        // Non-finite start_pos zeroes outputs instead of leaving stale caller data.
        kaiser.interpolate_stereo_block(&src, &src, f64::NAN, 1.0, &mut out_l, &mut out_r);
        assert_eq!(out_l, [0.0; 8]);
        assert_eq!(out_r, [0.0; 8]);

        // Extreme near-i64::MAX position must never overflow/panic and returns finite 0.0.
        out_l.fill(99.0);
        out_r.fill(99.0);
        kaiser.interpolate_stereo_block(&src, &src, i64::MAX as f64, 1.0, &mut out_l, &mut out_r);
        assert_eq!(out_l, [0.0; 8]);
        assert_eq!(out_r, [0.0; 8]);
    }

    #[test]
    fn blackman_sinc_32x32_true_peak_matches_exhaustive_32_phase_search() {
        let bank = BlackmanSincBank::shared_32x32();
        let phases_f64 = bank.phases_f64();
        let phases_f32 = bank.phases_f32();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next_unit = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bits = (seed >> 11) as f64 / ((1u64 << 53) as f64);
            bits * 2.0 - 1.0
        };

        for case in 0..512usize {
            let x64: [f64; 32] = match case % 4 {
                // Broadband uniform noise
                0 => std::array::from_fn(|_| next_unit()),
                // Alternating / binary +/- 1 steps (worst-case intersample peaks)
                1 => std::array::from_fn(|_| if next_unit() >= 0.0 { 1.0 } else { -1.0 }),
                // Smooth multi-tone signal
                2 => {
                    let phase = (case as f64) * 0.13;
                    std::array::from_fn(|k| {
                        let t = (k as f64) / 48_000.0;
                        0.6 * (std::f64::consts::TAU * 440.0 * t + phase).sin()
                            + 0.3 * (std::f64::consts::TAU * 1_760.0 * t + 2.0 * phase).sin()
                    })
                }
                // Near-Nyquist sweeps + sparse spikes
                _ => {
                    let freq = 10_000.0 + (case as f64) * 27.0;
                    let phase = (case as f64) * 0.37;
                    std::array::from_fn(|k| {
                        let t = (k as f64) / 48_000.0;
                        (std::f64::consts::TAU * freq * t + phase).sin()
                    })
                }
            };
            let x32: [f32; 32] = std::array::from_fn(|i| x64[i] as f32);

            let mut exact_f64 = x64[15].abs().max(x64[16].abs());
            let mut exact_f32 = x32[15].abs().max(x32[16].abs());
            for phase in 1..32 {
                exact_f64 = exact_f64
                    .max(BlackmanSincBank::<32, 32>::dot_f64(&x64, &phases_f64[phase]).abs());
                exact_f32 = exact_f32
                    .max(BlackmanSincBank::<32, 32>::dot_f32(&x32, &phases_f32[phase]).abs());
            }

            let fast_f64 = bank.true_peak_lane_f64(&x64);
            let fast_f32 = bank.true_peak_lane_f32(&x32);
            assert_eq!(
                fast_f64.to_bits(),
                exact_f64.to_bits(),
                "f64 mismatch on case {case}: fast={fast_f64} exact={exact_f64}"
            );
            assert_eq!(
                fast_f32.to_bits(),
                exact_f32.to_bits(),
                "f32 mismatch on case {case}: fast={fast_f32} exact={exact_f32}"
            );
        }
    }

    #[test]
    fn true_peak_curvature_pruning_matches_exhaustive_32_phases_on_adversarial_stress() {
        let bank = BlackmanSincBank::shared_32x32();
        let phases_f64 = bank.phases_f64();
        let phases_f32 = bank.phases_f32();
        let mut x64 = [0.0_f64; 32];
        let mut x32 = [0.0_f32; 32];
        let mut state = 0x1234_5678_9abc_def0_u64;
        for step in 0..8_192usize {
            let sample = match step / 2_048 {
                0 => {
                    let env = if step % 97 < 13 { 10.0 } else { 0.5 };
                    env * (step as f64 * 2.71 + 0.3).sin()
                }
                1 => {
                    let t = (step % 2_048) as f64 / 2_048.0;
                    (std::f64::consts::PI * t * (step % 2_048) as f64).sin()
                }
                2 => {
                    if step % 37 == 0 {
                        2.5
                    } else if step % 37 == 1 {
                        -2.5
                    } else if step % 5 < 2 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                _ => {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
                }
            };
            x64.rotate_left(1);
            x64[31] = sample;
            x32.rotate_left(1);
            x32[31] = sample as f32;

            let mut exact_f64 = x64[15].abs().max(x64[16].abs());
            let mut exact_f32 = x32[15].abs().max(x32[16].abs());
            for phase in 1..32 {
                exact_f64 = exact_f64
                    .max(BlackmanSincBank::<32, 32>::dot_f64(&x64, &phases_f64[phase]).abs());
                exact_f32 = exact_f32
                    .max(BlackmanSincBank::<32, 32>::dot_f32(&x32, &phases_f32[phase]).abs());
            }
            let fast_f64 = bank.true_peak_lane_f64(&x64);
            let fast_f32 = bank.true_peak_lane_f32(&x32);
            assert!(
                (exact_f64 - fast_f64).max(0.0) <= 1.0e-12 * exact_f64.max(1.0),
                "f64 under-read at step {step}: fast={fast_f64} exact={exact_f64}"
            );
            assert!(
                (exact_f32 - fast_f32).max(0.0) <= 1.0e-5 * exact_f32.max(1.0),
                "f32 under-read at step {step}: fast={fast_f32} exact={exact_f32}"
            );
        }
    }

    #[test]
    fn true_peak_stereo_chunk_matches_scalar_lane_bit_for_bit() {
        let bank = BlackmanSincBank::shared_32x32();
        let mut history = [[0.0_f64; 2]; 32 + 96];
        for (i, frame) in history.iter_mut().enumerate() {
            let t = i as f64;
            *frame = match i / 24 {
                0 => [0.0, 0.0],
                1 => [(t * 0.41).sin() * 0.9, (t * 2.87).cos() * 1.3],
                2 => [
                    if i % 2 == 0 { 1.1 } else { -1.1 },
                    (t * 1.17).sin() * 0.65 + (t * 2.93).cos() * 0.65,
                ],
                _ => [(t * 0.19 + 0.5).sin() * 0.4, (t * 2.31 - 0.2).sin() * 1.8],
            };
        }
        let mut chunk_out = [[0.0_f64; 2]; 96];
        bank.true_peak_stereo_chunk_f64(&history, &mut chunk_out);
        for (k, &got) in chunk_out.iter().enumerate() {
            let win: &[[f64; 2]; 32] = history[k + 1..k + 33].try_into().unwrap();
            let pair = bank.true_peak_stereo_pair_f64(win);
            let xl: [f64; 32] = std::array::from_fn(|t| win[t][0]);
            let xr: [f64; 32] = std::array::from_fn(|t| win[t][1]);
            let exp_l = bank.true_peak_lane_f64(&xl);
            let exp_r = bank.true_peak_lane_f64(&xr);
            assert_eq!(pair[0].to_bits(), exp_l.to_bits(), "pair L frame {k}");
            assert_eq!(pair[1].to_bits(), exp_r.to_bits(), "pair R frame {k}");
            assert_eq!(
                got[0].to_bits(),
                win[31][0].abs().max(exp_l).to_bits(),
                "chunk L frame {k}"
            );
            assert_eq!(
                got[1].to_bits(),
                win[31][1].abs().max(exp_r).to_bits(),
                "chunk R frame {k}"
            );
        }
        // Short history returns zeroed output safely without panicking.
        let mut short_out = [[1.0_f64; 2]; 4];
        bank.true_peak_stereo_chunk_f64(&history[..35], &mut short_out);
        assert_eq!(short_out, [[0.0; 2]; 4]);
    }
}
