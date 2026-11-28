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

    /// Coarse-to-fine peak search over the exact 32-phase, 32-tap Blackman-windowed
    /// sinc reconstruction for one `f64` lane (`x.len() >= 32`). Returns `0.0` if `x.len() < 32`.
    #[inline(always)]
    pub fn true_peak_lane_f64(&self, x: &[f64]) -> f64 {
        let Some(x) = x.get(..32).and_then(|s| <&[f64; 32]>::try_from(s).ok()) else {
            return 0.0;
        };
        let phases = &self.phases_f64;
        let v0 = x[15].abs();
        let (r8, r16, r24) = Self::dot3_f64(x, &phases[8], &phases[16], &phases[24]);
        let v8 = r8.abs();
        let v16 = r16.abs();
        let v24 = r24.abs();
        let v32 = x[16].abs();
        let mut best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let mut grid = [v0, 0.0, v8, 0.0, v16, 0.0, v24, 0.0, v32];
        let mut seen: u32 = (1 << 0) | (1 << 8) | (1 << 16) | (1 << 24);
        let coarse_threshold = best * 0.85;
        let need4 = v0.max(v8) >= coarse_threshold;
        let need12 = v8.max(v16) >= coarse_threshold;
        let need20 = v16.max(v24) >= coarse_threshold;
        let need28 = v24.max(v32) >= coarse_threshold;
        if need4 && need12 && need20 && need28 {
            let (r4, r12, r20, r28) =
                Self::dot4_f64(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            let v4 = r4.abs();
            let v12 = r12.abs();
            let v20 = r20.abs();
            let v28 = r28.abs();
            grid[1] = v4;
            grid[3] = v12;
            grid[5] = v20;
            grid[7] = v28;
            seen |= (1 << 4) | (1 << 12) | (1 << 20) | (1 << 28);
            best = best.max(v4).max(v12).max(v20).max(v28);
        } else {
            for (need, idx, phase) in [
                (need4, 1usize, 4usize),
                (need12, 3, 12),
                (need20, 5, 20),
                (need28, 7, 28),
            ] {
                if need {
                    let v = Self::dot1_f64(x, &phases[phase]).abs();
                    grid[idx] = v;
                    seen |= 1 << phase;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let fine_threshold = best * 0.95;
        for (idx, &val) in grid.iter().enumerate() {
            if val < fine_threshold
                || (idx > 0 && val < grid[idx - 1])
                || (idx < 8 && val < grid[idx + 1])
            {
                continue;
            }
            let mut center = idx * 4;
            for stride in [2usize, 1] {
                let mut next_center = center;
                let lo = center
                    .checked_sub(stride)
                    .filter(|&p| p > 0 && p < 32 && (seen & (1 << p)) == 0);
                let hi =
                    Some(center + stride).filter(|&p| p > 0 && p < 32 && (seen & (1 << p)) == 0);
                match (lo, hi) {
                    (Some(p_lo), Some(p_hi)) => {
                        seen |= (1 << p_lo) | (1 << p_hi);
                        let (rl, rh) = Self::dot2_f64(x, &phases[p_lo], &phases[p_hi]);
                        let vl = rl.abs();
                        if vl > best {
                            best = vl;
                            next_center = p_lo;
                        }
                        let vh = rh.abs();
                        if vh > best {
                            best = vh;
                            next_center = p_hi;
                        }
                    }
                    (Some(p), None) | (None, Some(p)) => {
                        seen |= 1 << p;
                        let v = Self::dot1_f64(x, &phases[p]).abs();
                        if v > best {
                            best = v;
                            next_center = p;
                        }
                    }
                    (None, None) => {}
                }
                center = next_center;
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
        let v0 = x[15].abs();
        let (r8, r16, r24) = Self::dot3_f32(x, &phases[8], &phases[16], &phases[24]);
        let v8 = r8.abs();
        let v16 = r16.abs();
        let v24 = r24.abs();
        let v32 = x[16].abs();
        let mut best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let mut grid = [v0, 0.0, v8, 0.0, v16, 0.0, v24, 0.0, v32];
        let mut seen: u32 = (1 << 0) | (1 << 8) | (1 << 16) | (1 << 24);
        let coarse_threshold = best * 0.85;
        let need4 = v0.max(v8) >= coarse_threshold;
        let need12 = v8.max(v16) >= coarse_threshold;
        let need20 = v16.max(v24) >= coarse_threshold;
        let need28 = v24.max(v32) >= coarse_threshold;
        if need4 && need12 && need20 && need28 {
            let (r4, r12, r20, r28) =
                Self::dot4_f32(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            let v4 = r4.abs();
            let v12 = r12.abs();
            let v20 = r20.abs();
            let v28 = r28.abs();
            grid[1] = v4;
            grid[3] = v12;
            grid[5] = v20;
            grid[7] = v28;
            seen |= (1 << 4) | (1 << 12) | (1 << 20) | (1 << 28);
            best = best.max(v4).max(v12).max(v20).max(v28);
        } else {
            for (need, idx, phase) in [
                (need4, 1usize, 4usize),
                (need12, 3, 12),
                (need20, 5, 20),
                (need28, 7, 28),
            ] {
                if need {
                    let v = Self::dot1_f32(x, &phases[phase]).abs();
                    grid[idx] = v;
                    seen |= 1 << phase;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let fine_threshold = best * 0.95;
        for (idx, &val) in grid.iter().enumerate() {
            if val < fine_threshold
                || (idx > 0 && val < grid[idx - 1])
                || (idx < 8 && val < grid[idx + 1])
            {
                continue;
            }
            let mut center = idx * 4;
            for stride in [2usize, 1] {
                let mut next_center = center;
                let lo = center
                    .checked_sub(stride)
                    .filter(|&p| p > 0 && p < 32 && (seen & (1 << p)) == 0);
                let hi =
                    Some(center + stride).filter(|&p| p > 0 && p < 32 && (seen & (1 << p)) == 0);
                match (lo, hi) {
                    (Some(p_lo), Some(p_hi)) => {
                        seen |= (1 << p_lo) | (1 << p_hi);
                        let (rl, rh) = Self::dot2_f32(x, &phases[p_lo], &phases[p_hi]);
                        let vl = rl.abs();
                        if vl > best {
                            best = vl;
                            next_center = p_lo;
                        }
                        let vh = rh.abs();
                        if vh > best {
                            best = vh;
                            next_center = p_hi;
                        }
                    }
                    (Some(p), None) | (None, Some(p)) => {
                        seen |= 1 << p;
                        let v = Self::dot1_f32(x, &phases[p]).abs();
                        if v > best {
                            best = v;
                            next_center = p;
                        }
                    }
                    (None, None) => {}
                }
                center = next_center;
            }
        }
        best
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
}
