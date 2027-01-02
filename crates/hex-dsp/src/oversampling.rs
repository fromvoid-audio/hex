//! Shared 8x Kaiser-sinc polyphase oversampler with first-order antiderivative
//! anti-aliasing (ADAA), structured for block-oriented SoA LLVM auto-vectorization
//! with `unsafe_code = "forbid"` and zero callback allocations.
//!
//! One linear-phase Kaiser-windowed sinc kernel (96 taps at the 8x oversampled
//! rate, cutoff `20 / 48 / 8` of the oversampled rate, `beta = 10`) serves both
//! polyphase interpolation and symmetric decimation:
//! - Interpolation uses a lag-major `[12][8]` `f32` table so each base sample
//!   computes all 8 oversampled phases via 12 contiguous 8-wide vector FMAs with
//!   zero horizontal reductions and zero per-sample history shifts.
//! - Decimation exploits linear-phase symmetry (`taps[k] == taps[95 - k]`) over
//!   a contiguous 8x-rate chunk buffer using 4-wide vector FMAs (48 multiplies
//!   instead of 96).
//! - Single-sample and block paths execute the exact same accumulation order,
//!   guaranteeing bit-identical output across arbitrary block partitions.
//!
//! Round-trip latency: `(96 - 1) / 2` oversampled samples per filter plus 0.5
//! from ADAA minus 7 phase advance = `88.5` oversampled samples = `11.0625`
//! base frames, declared as [`OVERSAMPLE_8X_LATENCY_FRAMES`] (`11`).
use crate::denormal::{flush_quiet, flush_quiet_f32};
use crate::window::{bessel_i0, kaiser_window, sinc};
mod kernels;
#[cfg(test)]
mod tests;

pub use kernels::Oversample8xScratch;
use kernels::*;
use std::sync::OnceLock;

pub const OVERSAMPLE_8X_FACTOR: usize = 8;
pub const OVERSAMPLE_8X_TAPS: usize = 96;
pub const OVERSAMPLE_8X_PHASE_TAPS: usize = OVERSAMPLE_8X_TAPS / OVERSAMPLE_8X_FACTOR;
const PHASE_HIST: usize = OVERSAMPLE_8X_PHASE_TAPS - 1;
/// 1-float leading pad so `PHASE_PAD + PHASE_HIST == 12` (`0x30` bytes, a
/// multiple of 16) while `1 + 11 + 64 == 76` fits in the exact same row size.
/// Every forward (`+0x00`) and backward (`+0x30`) phase row offset inside
/// `decimate_8x_chunk` is then a 16-byte-aligned `ldp q, q` immediate.
const PHASE_PAD: usize = 1;
/// Phase-major row stride padded to a 4-`f32` (16-byte) boundary so every
/// phase row starts at an aligned 16-byte offset for ARM64 `ldp q`/`ldr q`.
const PHASE_ROWS: usize = (PHASE_PAD + PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK).next_multiple_of(4);
const HALF_TAPS: usize = OVERSAMPLE_8X_TAPS / 2;
/// Declared base-rate latency of the 8x oversampled stage (11.0625 rounded).
pub const OVERSAMPLE_8X_LATENCY_FRAMES: usize = 11;
/// Consecutive zero base-rate frames after which every history is exactly zero.
pub const OVERSAMPLE_8X_DRAIN_FRAMES: usize =
    OVERSAMPLE_8X_PHASE_TAPS + OVERSAMPLE_8X_TAPS / OVERSAMPLE_8X_FACTOR + 1;
/// Stack chunk size for zero-allocation SoA block processing.
pub const OVERSAMPLE_BLOCK_CHUNK: usize = 64;

const CUTOFF: f64 = 20.0 / 48.0 / OVERSAMPLE_8X_FACTOR as f64;
const BETA: f64 = 10.0;
/// Below this oversampled step, ADAA uses the midpoint value to avoid
/// cancellation in the antiderivative difference.
const ADAA_EPSILON: f64 = 1.0e-5;

/// A memoryless odd transfer with a closed-form antiderivative for first-order ADAA.
pub trait AdaaShaper {
    /// Distinct per transfer law, so a law change refreshes the cached
    /// antiderivative instead of mixing two laws in one ADAA difference.
    fn tag(&self) -> u8;
    fn value(&self, x: f64) -> f64;
    /// Must be continuous and satisfy `antiderivative(0) == 0`.
    fn antiderivative(&self, x: f64) -> f64;
    /// Vectorizable 8-lane batch antiderivative matching [`Self::antiderivative`]
    /// lane-for-lane. Override with branchless SIMD math (`fast_ln_f64_8`,
    /// `fast_ln_cosh_f64_8`) for hot nonlinear shapers.
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; OVERSAMPLE_8X_FACTOR]) -> [f64; OVERSAMPLE_8X_FACTOR] {
        [
            self.antiderivative(x[0]),
            self.antiderivative(x[1]),
            self.antiderivative(x[2]),
            self.antiderivative(x[3]),
            self.antiderivative(x[4]),
            self.antiderivative(x[5]),
            self.antiderivative(x[6]),
            self.antiderivative(x[7]),
        ]
    }
    /// Return `true` when [`Self::antiderivative_slice`] provides a dedicated
    /// chunk-level vectorized kernel (e.g. `fast_ln_f64_slice` or
    /// `fast_ln_cosh_f64_slice`) so [`Oversampler8x`] batches the entire chunk's
    /// antiderivative evaluation out of the inner ADAA loop.
    #[inline(always)]
    fn prefers_slice_antiderivative(&self) -> bool {
        false
    }
    /// Chunk-level batch antiderivative matching [`Self::antiderivative`]
    /// lane-for-lane across `xs.len().min(out.len())` oversampled inputs.
    #[inline]
    fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
        let n = xs.len().min(out.len());
        let mut i = 0;
        while i + OVERSAMPLE_8X_FACTOR <= n {
            let mut batch = [0.0_f64; OVERSAMPLE_8X_FACTOR];
            batch.copy_from_slice(&xs[i..i + OVERSAMPLE_8X_FACTOR]);
            let ad = self.antiderivative_8(&batch);
            out[i..i + OVERSAMPLE_8X_FACTOR].copy_from_slice(&ad);
            i += OVERSAMPLE_8X_FACTOR;
        }
        while i < n {
            out[i] = self.antiderivative(xs[i]);
            i += 1;
        }
    }
    /// Scratch-reusing variant of [`Self::antiderivative_slice`] receiving a
    /// reusable 128-element `f64` buffer for shifted-magnitude caching without
    /// per-tile stack zeroing.
    #[inline]
    fn antiderivative_slice_with_scratch(
        &self,
        xs: &[f64],
        out: &mut [f64],
        _abs_scratch: &mut [f64; 128],
    ) {
        self.antiderivative_slice(xs, out);
    }
    /// Optional exact identity-region threshold `L >= 0.0`.
    ///
    /// When `L > 0.0`, the shaper guarantees `value(x) == x` and
    /// `antiderivative(x) == 0.5 * x * x` for all `|x| <= L`.
    #[inline(always)]
    fn linear_limit(&self) -> f64 {
        0.0
    }
}

/// First-order ADAA between previous and current arguments, given both antiderivatives.
#[inline(always)]
pub fn adaa_step(
    shaper: &impl AdaaShaper,
    current: f64,
    current_antiderivative: f64,
    previous: f64,
    previous_antiderivative: f64,
) -> f64 {
    let delta = current - previous;
    if delta.abs() < ADAA_EPSILON {
        shaper.value((current + previous) * 0.5)
    } else {
        (current_antiderivative - previous_antiderivative) / delta
    }
}

/// Shared 96-tap 8x Kaiser-sinc kernel normalized to unity DC gain per polyphase
/// branch, with transposed `f32` lag-major interpolation and symmetric decimation tables.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KaiserOversample8xKernel {
    taps: [f64; OVERSAMPLE_8X_TAPS],
    phases: [[f64; OVERSAMPLE_8X_PHASE_TAPS]; OVERSAMPLE_8X_FACTOR],
    /// Unscaled lag-major interpolation table: `interp_by_lag[lag][phase]` multiplies
    /// `in_buf[i + lag]` (oldest at lag 0, newest at lag 11). Keeping it unscaled
    /// (column sum `1/8`) prevents `f32` overflow even at `f32::MAX` inputs.
    interp_by_lag_f32: [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_8X_PHASE_TAPS],
    /// First half of symmetric decimation taps (`taps[0..48]`) normalized in `f32`
    /// so `2.0 * sum(half_taps_f32) == 1.0_f32` for exact DC unity gain.
    half_taps_f32: [f32; HALF_TAPS],
}

static SHARED_KERNEL: OnceLock<KaiserOversample8xKernel> = OnceLock::new();

impl Default for KaiserOversample8xKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl KaiserOversample8xKernel {
    /// Explicitly initialize (on first call) and borrow the process-global kernel
    /// on the control thread. Never invoke from an audio callback on a cold process.
    pub fn warm() -> &'static Self {
        SHARED_KERNEL.get_or_init(Self::new)
    }

    /// Lock-free, allocation-free borrow of the pre-warmed process-global kernel.
    /// Returns `None` if [`Self::warm`] has not been called on control yet.
    #[inline]
    pub fn try_shared() -> Option<&'static Self> {
        SHARED_KERNEL.get()
    }

    /// Warm and borrow the process-global kernel (control-side convenience alias for [`Self::warm`]).
    pub fn shared() -> &'static Self {
        Self::warm()
    }

    /// Control-side construction using the unified [`bessel_i0`] and [`sinc`].
    pub fn new() -> Self {
        let middle = (OVERSAMPLE_8X_TAPS - 1) as f64 * 0.5;
        let inv_i0 = 1.0 / bessel_i0(BETA);
        let mut taps: [f64; OVERSAMPLE_8X_TAPS] = std::array::from_fn(|n| {
            let t = n as f64 - middle;
            let ideal = 2.0 * CUTOFF * sinc(2.0 * CUTOFF * t);
            ideal * kaiser_window(t / middle, BETA, inv_i0)
        });
        for phase in 0..OVERSAMPLE_8X_FACTOR {
            let gain: f64 = taps.iter().skip(phase).step_by(OVERSAMPLE_8X_FACTOR).sum();
            for tap in taps.iter_mut().skip(phase).step_by(OVERSAMPLE_8X_FACTOR) {
                *tap /= gain * OVERSAMPLE_8X_FACTOR as f64;
            }
        }
        let phases =
            std::array::from_fn(|p| std::array::from_fn(|j| taps[p + OVERSAMPLE_8X_FACTOR * j]));
        // lag = 0 corresponds to oldest sample x[i - 11] (tap j = 11);
        // lag = 11 corresponds to newest sample x[i] (tap j = 0).
        let mut interp_by_lag_f32 = std::array::from_fn(|lag| {
            let j = PHASE_HIST - lag;
            std::array::from_fn(|p| phases[p][j] as f32)
        });
        // Eliminate f32 rounding drift on each polyphase branch DC gain (`1/8`).
        let mut phase_sums = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for row in &interp_by_lag_f32 {
            for (sum, &tap) in phase_sums.iter_mut().zip(row) {
                *sum += tap;
            }
        }
        let target = 1.0_f32 / OVERSAMPLE_8X_FACTOR as f32;
        for (center_tap, sum) in interp_by_lag_f32[PHASE_HIST / 2].iter_mut().zip(phase_sums) {
            *center_tap += target - sum;
        }
        let mut half_taps_f32: [f32; HALF_TAPS] = std::array::from_fn(|k| taps[k] as f32);
        let half_sum: f32 = half_taps_f32.iter().copied().sum();
        half_taps_f32[HALF_TAPS - 1] += 0.5_f32 - half_sum;
        Self {
            taps,
            phases,
            interp_by_lag_f32,
            half_taps_f32,
        }
    }

    /// Borrow the full 96-tap `f64` kernel.
    #[inline]
    pub fn taps(&self) -> &[f64; OVERSAMPLE_8X_TAPS] {
        &self.taps
    }

    /// Borrow the `f64` polyphase branches.
    #[inline]
    pub fn phases(&self) -> &[[f64; OVERSAMPLE_8X_PHASE_TAPS]; OVERSAMPLE_8X_FACTOR] {
        &self.phases
    }
}

/// One channel's 8x polyphase oversampler history in compact contiguous layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oversampler8x {
    /// Base-rate input history, oldest first (`in_hist[0]` is 11 frames ago).
    in_hist: [f32; PHASE_HIST],
    /// Phase-major 8x shaped history, oldest first (`shaped_phase_hist[p][0]`
    /// is 11 base frames ago, `shaped_phase_hist[p][10]` is 1 base frame ago).
    /// Storing the 88 active history samples directly in phase-major order
    /// eliminates the per-chunk interleaved `shaped_buf` and deinterleave pass.
    shaped_phase_hist: [[f32; PHASE_HIST]; OVERSAMPLE_8X_FACTOR],
    /// Previous driven argument for ADAA, its antiderivative, and shaper tag.
    previous: f64,
    previous_antiderivative: f64,
    previous_tag: u8,
    /// Consecutive zero inputs, saturating at [`OVERSAMPLE_8X_DRAIN_FRAMES`].
    zero_run: usize,
}

fn same_samples(left: &[f32], right: &[f32]) -> bool {
    left.iter()
        .map(|x| x.to_bits())
        .eq(right.iter().map(|x| x.to_bits()))
}

impl Default for Oversampler8x {
    fn default() -> Self {
        Self::new()
    }
}

impl Oversampler8x {
    pub const fn new() -> Self {
        Self {
            in_hist: [0.0; PHASE_HIST],
            shaped_phase_hist: [[0.0; PHASE_HIST]; OVERSAMPLE_8X_FACTOR],
            previous: 0.0,
            previous_antiderivative: 0.0,
            previous_tag: 0,
            zero_run: OVERSAMPLE_8X_DRAIN_FRAMES,
        }
    }

    #[inline]
    pub fn is_drained(&self) -> bool {
        self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES
    }

    pub fn is_quiescent(&self) -> bool {
        self.previous == 0.0
            && self.in_hist.iter().all(|&v| v == 0.0)
            && self
                .shaped_phase_hist
                .iter()
                .all(|row| row.iter().all(|&v| v == 0.0))
    }

    /// Process one base-rate sample through 8x polyphase interpolation, `drive`,
    /// first-order ADAA shaping, and symmetric 8x decimation. Executes the exact
    /// same tap accumulation order as [`Self::process_block`], guaranteeing
    /// bit-identical output across arbitrary block partitions while avoiding the
    /// full 64-frame chunk stack buffers.
    #[inline(always)]
    pub fn process_sample(
        &mut self,
        input: f64,
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &impl AdaaShaper,
    ) -> f64 {
        let cleaned = flush_quiet_f32(input as f32);
        if cleaned == 0.0 && self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES {
            return 0.0;
        }
        if cleaned == 0.0 {
            self.zero_run = self
                .zero_run
                .saturating_add(1)
                .min(OVERSAMPLE_8X_DRAIN_FRAMES);
        } else {
            self.zero_run = 0;
        }

        if self.previous_tag != shaper.tag() {
            self.previous_tag = shaper.tag();
            self.previous_antiderivative = shaper.antiderivative(self.previous);
        }

        // Compact single-sample base-rate window: [11 history | 1 new sample] (48 bytes).
        let mut src = [0.0_f32; OVERSAMPLE_8X_PHASE_TAPS];
        src[..PHASE_HIST].copy_from_slice(&self.in_hist);
        src[PHASE_HIST] = cleaned;
        self.in_hist.copy_from_slice(&src[1..]);

        let interp_table = &kernel.interp_by_lag_f32;
        let s0 = src[0];
        let r0 = &interp_table[0];
        let mut up = [
            s0 * r0[0],
            s0 * r0[1],
            s0 * r0[2],
            s0 * r0[3],
            s0 * r0[4],
            s0 * r0[5],
            s0 * r0[6],
            s0 * r0[7],
        ];
        for lag in 1..OVERSAMPLE_8X_PHASE_TAPS {
            let s = src[lag];
            let row = &interp_table[lag];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                up[p] += s * row[p];
            }
        }

        let scale = OVERSAMPLE_8X_FACTOR as f64 * drive;
        let linear_limit = shaper.linear_limit();
        let mut prev = self.previous;
        let mut prev_ad = self.previous_antiderivative;
        let driven: [f64; OVERSAMPLE_8X_FACTOR] = [
            flush_quiet(f64::from(up[0]) * scale),
            flush_quiet(f64::from(up[1]) * scale),
            flush_quiet(f64::from(up[2]) * scale),
            flush_quiet(f64::from(up[3]) * scale),
            flush_quiet(f64::from(up[4]) * scale),
            flush_quiet(f64::from(up[5]) * scale),
            flush_quiet(f64::from(up[6]) * scale),
            flush_quiet(f64::from(up[7]) * scale),
        ];
        let frame_linear = linear_limit > 0.0 && max_abs_frame_8(prev, &driven) <= linear_limit;
        let mut shaped = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        if frame_linear {
            let prev_d = [
                prev, driven[0], driven[1], driven[2], driven[3], driven[4], driven[5], driven[6],
            ];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                shaped[p] = flush_quiet((driven[p] + prev_d[p]) * 0.5) as f32;
            }
            prev = driven[OVERSAMPLE_8X_FACTOR - 1];
            prev_ad = 0.5 * prev * prev;
        } else {
            for (slot, &d) in shaped.iter_mut().zip(&driven) {
                let ad = shaper.antiderivative(d);
                let out = flush_quiet(adaa_step(shaper, d, ad, prev, prev_ad));
                prev = d;
                prev_ad = ad;
                *slot = out as f32;
            }
        }
        self.previous = prev;
        self.previous_antiderivative = prev_ad;

        // Compact single-sample phase-major 8x window: [11 history | 1 new] per phase (384 bytes).
        let mut phase = [[0.0_f32; OVERSAMPLE_8X_PHASE_TAPS]; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            phase[p][..PHASE_HIST].copy_from_slice(&self.shaped_phase_hist[p]);
            phase[p][PHASE_HIST] = shaped[p];
            self.shaped_phase_hist[p].copy_from_slice(&phase[p][1..]);
        }

        // Exact same 4-wide symmetric decimation order as `decimate_8x_chunk`.
        const HALF_LAGS: usize = HALF_TAPS / OVERSAMPLE_8X_FACTOR;
        let half_taps = &kernel.half_taps_f32;
        let mut acc = [0.0_f32; 4];
        for lag in 0..HALF_LAGS {
            let b_lag = PHASE_HIST - lag;
            let k_base = lag * OVERSAMPLE_8X_FACTOR;
            acc[0] += (phase[0][lag] + phase[7][b_lag]) * half_taps[k_base];
            acc[1] += (phase[1][lag] + phase[6][b_lag]) * half_taps[k_base + 1];
            acc[2] += (phase[2][lag] + phase[5][b_lag]) * half_taps[k_base + 2];
            acc[3] += (phase[3][lag] + phase[4][b_lag]) * half_taps[k_base + 3];
            acc[0] += (phase[4][lag] + phase[3][b_lag]) * half_taps[k_base + 4];
            acc[1] += (phase[5][lag] + phase[2][b_lag]) * half_taps[k_base + 5];
            acc[2] += (phase[6][lag] + phase[1][b_lag]) * half_taps[k_base + 6];
            acc[3] += (phase[7][lag] + phase[0][b_lag]) * half_taps[k_base + 7];
        }
        let decimated = (acc[0] + acc[1]) + (acc[2] + acc[3]);

        if self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES {
            self.in_hist = [0.0; PHASE_HIST];
            self.shaped_phase_hist = [[0.0; PHASE_HIST]; OVERSAMPLE_8X_FACTOR];
            self.previous = 0.0;
            self.previous_antiderivative = 0.0;
        }
        f64::from(decimated)
    }

    /// Process a contiguous single-channel `f32` slice in place using stack chunks
    /// (`<= 64` frames) with zero heap allocations.
    #[inline]
    pub fn process_block(
        &mut self,
        samples: &mut [f32],
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &impl AdaaShaper,
    ) {
        if samples.is_empty() {
            return;
        }
        if self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES
            && samples.iter().all(|&s| flush_quiet_f32(s) == 0.0)
        {
            samples.fill(0.0);
            return;
        }
        let mut scratch = ChunkScratch::new();
        let mut tile_scratch = shaper
            .prefers_slice_antiderivative()
            .then(SliceTileScratch::new);
        self.process_block_with_scratch(
            samples,
            drive,
            kernel,
            shaper,
            &mut scratch,
            tile_scratch.as_mut(),
        );
    }

    // A mono source can share both the nonlinear work and the next history.
    // Compare representations so even a changed sign of zero stays independent.
    fn identical_history(&self, other: &Self) -> bool {
        self.zero_run == other.zero_run
            && self.previous_tag == other.previous_tag
            && self.previous.to_bits() == other.previous.to_bits()
            && self.previous_antiderivative.to_bits() == other.previous_antiderivative.to_bits()
            && same_samples(&self.in_hist, &other.in_hist)
            && same_samples(
                self.shaped_phase_hist.as_flattened(),
                other.shaped_phase_hist.as_flattened(),
            )
    }

    /// Process deinterleaved stereo SoA `&mut [f32]` L/R slices in place through
    /// two independent `Oversampler8x` channel states using a caller-owned
    /// reusable [`Oversample8xScratch`], eliminating per-block stack zeroing.
    #[inline]
    pub fn process_stereo_block_with_scratch(
        [left_stage, right_stage]: [&mut Self; 2],
        [left, right]: [&mut [f32]; 2],
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &impl AdaaShaper,
        scratch: &mut Oversample8xScratch,
    ) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        let left = &mut left[..n];
        let right = &mut right[..n];
        let left_silent = left_stage.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES
            && left.iter().all(|&s| flush_quiet_f32(s) == 0.0);
        let right_silent = right_stage.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES
            && right.iter().all(|&s| flush_quiet_f32(s) == 0.0);
        if left_silent {
            left.fill(0.0);
        }
        if right_silent {
            right.fill(0.0);
        }
        if left_silent && right_silent {
            return;
        }
        let shared = !left_silent
            && !right_silent
            && same_samples(left, right)
            && left_stage.identical_history(right_stage);
        let mut tile_scratch = shaper
            .prefers_slice_antiderivative()
            .then_some(&mut scratch.tile);
        if !left_silent {
            left_stage.process_block_with_scratch(
                left,
                drive,
                kernel,
                shaper,
                &mut scratch.chunk,
                tile_scratch.as_deref_mut(),
            );
        }
        if shared {
            right.copy_from_slice(left);
            *right_stage = *left_stage;
        } else if !right_silent {
            right_stage.process_block_with_scratch(
                right,
                drive,
                kernel,
                shaper,
                &mut scratch.chunk,
                tile_scratch,
            );
        }
    }

    /// Process deinterleaved stereo SoA `&mut [f32]` L/R slices in place through
    /// two independent `Oversampler8x` channel states, sharing one stack scratch
    /// across all chunks of both channels.
    #[inline]
    pub fn process_stereo_block(
        left_stage: &mut Self,
        right_stage: &mut Self,
        left: &mut [f32],
        right: &mut [f32],
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &impl AdaaShaper,
    ) {
        let mut scratch = Oversample8xScratch::new();
        Self::process_stereo_block_with_scratch(
            [left_stage, right_stage],
            [left, right],
            drive,
            kernel,
            shaper,
            &mut scratch,
        );
    }

    #[inline]
    fn process_block_with_scratch<S: AdaaShaper>(
        &mut self,
        samples: &mut [f32],
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &S,
        scratch: &mut ChunkScratch,
        mut tile_scratch: Option<&mut SliceTileScratch>,
    ) {
        for chunk in samples.chunks_mut(OVERSAMPLE_BLOCK_CHUNK) {
            self.process_chunk(
                chunk,
                drive,
                kernel,
                shaper,
                scratch,
                tile_scratch.as_deref_mut(),
            );
        }
    }

    #[inline(never)]
    fn process_chunk<S: AdaaShaper>(
        &mut self,
        samples: &mut [f32],
        drive: f64,
        kernel: &KaiserOversample8xKernel,
        shaper: &S,
        scratch: &mut ChunkScratch,
        tile_scratch: Option<&mut SliceTileScratch>,
    ) {
        let n = samples.len();
        debug_assert!(n <= OVERSAMPLE_BLOCK_CHUNK);
        if n == 0 || n > OVERSAMPLE_BLOCK_CHUNK {
            return;
        }

        for sample in samples.iter_mut() {
            *sample = flush_quiet_f32(*sample);
        }
        if let Some(last_nz) = samples.iter().rposition(|&s| s != 0.0) {
            self.zero_run = (n - 1 - last_nz).min(OVERSAMPLE_8X_DRAIN_FRAMES);
        } else if self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES {
            return;
        } else {
            self.zero_run = self
                .zero_run
                .saturating_add(n)
                .min(OVERSAMPLE_8X_DRAIN_FRAMES);
        }

        if self.previous_tag != shaper.tag() {
            self.previous_tag = shaper.tag();
            self.previous_antiderivative = shaper.antiderivative(self.previous);
        }

        // 1. Contiguous base-rate input buffer: [11 history | n new samples].
        scratch.in_buf[..PHASE_HIST].copy_from_slice(&self.in_hist);
        scratch.in_buf[PHASE_HIST..PHASE_HIST + n].copy_from_slice(samples);
        self.in_hist
            .copy_from_slice(&scratch.in_buf[n..n + PHASE_HIST]);

        // 2. Phase-major 8x shaped buffer: [1 pad | 11 history | n new samples] per phase.
        //    Written directly by ADAA and consumed directly by `decimate_8x_chunk`
        //    with zero intermediate interleaved buffer and zero deinterleave pass.
        for (dst_row, src_hist) in scratch.phase_buf.iter_mut().zip(&self.shaped_phase_hist) {
            dst_row[PHASE_PAD..PHASE_PAD + PHASE_HIST].copy_from_slice(src_hist);
        }

        let scale = OVERSAMPLE_8X_FACTOR as f64 * drive;
        let linear_limit = shaper.linear_limit();
        let mut prev = self.previous;
        let mut prev_ad = self.previous_antiderivative;

        // 2a. Outlined shared 8-wide lag-major interpolation (2-frame lockstep),
        //     tracking `max(|up|)` in registers only when `linear_limit > 0.0`.
        let max_up = if linear_limit > 0.0 {
            interpolate_8x_chunk::<true>(
                &scratch.in_buf,
                n,
                &kernel.interp_by_lag_f32,
                &mut scratch.up_buf,
            )
        } else {
            interpolate_8x_chunk::<false>(
                &scratch.in_buf,
                n,
                &kernel.interp_by_lag_f32,
                &mut scratch.up_buf,
            )
        };

        // 2b. Decoupled 8-wide ADAA shaping: if the entire chunk stays inside
        //     the shaper's exact linear region `|x| <= linear_limit`, evaluate
        //     the exact ADAA identity `(d + prev) * 0.5` without divisions or
        //     antiderivative calls. Otherwise evaluate `antiderivative_slice` /
        //     `antiderivative_8` and the 8 finite differences in a straight-line
        //     vectorizable pass.
        let all_linear = linear_limit > 0.0
            && prev.abs() <= linear_limit
            && f64::from(max_up) * scale.abs() <= linear_limit;
        if all_linear {
            shape_all_linear_to_phase_buf(
                &scratch.up_buf,
                n,
                scale,
                max_up,
                &mut prev,
                &mut scratch.phase_buf,
            );
            prev_ad = 0.5 * prev * prev;
        } else if shaper.prefers_slice_antiderivative()
            && let Some(tile) = tile_scratch
        {
            let mut frame_off = 0;
            while frame_off < n {
                let tile_frames = (n - frame_off).min(ADAA_TILE_FRAMES);
                let tile_samples = tile_frames * OVERSAMPLE_8X_FACTOR;
                tile.driven_buf[0] = prev;
                tile.ad_buf[0] = prev_ad;
                scale_up_tile_to_driven(
                    &scratch.up_buf[frame_off..frame_off + tile_frames],
                    &mut tile.driven_buf[1..1 + tile_samples],
                    scale,
                );
                shaper.antiderivative_slice_with_scratch(
                    &tile.driven_buf[1..1 + tile_samples],
                    &mut tile.ad_buf[1..1 + tile_samples],
                    &mut tile.abs_buf,
                );
                if linear_limit <= 0.0 {
                    let blocks4 = tile_frames / 4;
                    let mut local_i = blocks4 * 4;
                    if blocks4 > 0 {
                        let small_mask = adaa_tile_block4_to_phase_buf(
                            &tile.driven_buf,
                            &tile.ad_buf,
                            blocks4,
                            &mut scratch.phase_buf,
                            PHASE_PAD + PHASE_HIST + frame_off,
                        );
                        if small_mask != 0 {
                            patch_adaa_small_deltas_to_phase_cold(
                                shaper,
                                &tile.driven_buf,
                                blocks4,
                                small_mask,
                                &mut scratch.phase_buf,
                                PHASE_PAD + PHASE_HIST + frame_off,
                            );
                        }
                    }
                    prev = tile.driven_buf[local_i * OVERSAMPLE_8X_FACTOR];
                    prev_ad = tile.ad_buf[local_i * OVERSAMPLE_8X_FACTOR];
                    while local_i < tile_frames {
                        let s0 = local_i * OVERSAMPLE_8X_FACTOR;
                        let (d_fr, _) = tile.driven_buf[s0 + 1..s0 + 1 + OVERSAMPLE_8X_FACTOR]
                            .as_chunks::<OVERSAMPLE_8X_FACTOR>();
                        let (a_fr, _) = tile.ad_buf[s0 + 1..s0 + 1 + OVERSAMPLE_8X_FACTOR]
                            .as_chunks::<OVERSAMPLE_8X_FACTOR>();
                        let out = finish_adaa_frame_8(
                            shaper,
                            &d_fr[0],
                            &a_fr[0],
                            0.0,
                            &mut prev,
                            &mut prev_ad,
                        );
                        write_phase_row(
                            &mut scratch.phase_buf,
                            PHASE_PAD + PHASE_HIST + frame_off + local_i,
                            out,
                        );
                        local_i += 1;
                    }
                } else {
                    let (driven_frames, _) =
                        tile.driven_buf[1..1 + tile_samples].as_chunks::<OVERSAMPLE_8X_FACTOR>();
                    let (ad_frames, _) =
                        tile.ad_buf[1..1 + tile_samples].as_chunks::<OVERSAMPLE_8X_FACTOR>();
                    for (local_i, (driven, ad)) in
                        driven_frames.iter().zip(ad_frames.iter()).enumerate()
                    {
                        let out = finish_adaa_frame_8(
                            shaper,
                            driven,
                            ad,
                            linear_limit,
                            &mut prev,
                            &mut prev_ad,
                        );
                        write_phase_row(
                            &mut scratch.phase_buf,
                            PHASE_PAD + PHASE_HIST + frame_off + local_i,
                            out,
                        );
                    }
                }
                frame_off += tile_frames;
            }
        } else {
            for (i, up) in scratch.up_buf[..n].iter().enumerate() {
                let driven: [f64; OVERSAMPLE_8X_FACTOR] = [
                    flush_quiet(f64::from(up[0]) * scale),
                    flush_quiet(f64::from(up[1]) * scale),
                    flush_quiet(f64::from(up[2]) * scale),
                    flush_quiet(f64::from(up[3]) * scale),
                    flush_quiet(f64::from(up[4]) * scale),
                    flush_quiet(f64::from(up[5]) * scale),
                    flush_quiet(f64::from(up[6]) * scale),
                    flush_quiet(f64::from(up[7]) * scale),
                ];
                let row = PHASE_PAD + PHASE_HIST + i;
                if linear_limit > 0.0 && max_abs_frame_8(prev, &driven) <= linear_limit {
                    let out = shape_linear_frame_8_cold(&driven, &mut prev, &mut prev_ad);
                    write_phase_row(&mut scratch.phase_buf, row, out);
                    continue;
                }
                let ad = shaper.antiderivative_8(&driven);
                let out = finish_adaa_frame_8(shaper, &driven, &ad, 0.0, &mut prev, &mut prev_ad);
                write_phase_row(&mut scratch.phase_buf, row, out);
            }
        }
        self.previous = prev;
        self.previous_antiderivative = prev_ad;
        for (dst_hist, src_row) in self.shaped_phase_hist.iter_mut().zip(&scratch.phase_buf) {
            dst_hist.copy_from_slice(&src_row[PHASE_PAD + n..PHASE_PAD + n + PHASE_HIST]);
        }

        // 3. Outlined shared 8-frame symmetric decimation directly from `phase_buf`.
        let (phase_chunks, _) = scratch.phase_buf.as_chunks::<4>();
        decimate_8x_chunk(
            &phase_chunks[0],
            &phase_chunks[1],
            &kernel.half_taps_f32,
            samples,
        );

        if self.zero_run >= OVERSAMPLE_8X_DRAIN_FRAMES {
            self.in_hist = [0.0; PHASE_HIST];
            self.shaped_phase_hist = [[0.0; PHASE_HIST]; OVERSAMPLE_8X_FACTOR];
            self.previous = 0.0;
            self.previous_antiderivative = 0.0;
        }
    }
}
