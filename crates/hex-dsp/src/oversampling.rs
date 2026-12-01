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

/// Outlined fallback for an individual linear-region base frame inside a
/// clipping chunk, keeping the hot clipping loop free of extra register
/// pressure while preserving bit-exact parity with `process_sample`.
#[cold]
#[inline(never)]
fn shape_linear_frame_8_cold(
    driven: &[f64; OVERSAMPLE_8X_FACTOR],
    prev: &mut f64,
    prev_ad: &mut f64,
) -> [f32; OVERSAMPLE_8X_FACTOR] {
    let p0 = *prev;
    let prev_d = [
        p0, driven[0], driven[1], driven[2], driven[3], driven[4], driven[5], driven[6],
    ];
    let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
    for p in 0..OVERSAMPLE_8X_FACTOR {
        out[p] = flush_quiet((driven[p] + prev_d[p]) * 0.5) as f32;
    }
    let last = driven[OVERSAMPLE_8X_FACTOR - 1];
    *prev = last;
    *prev_ad = 0.5 * last * last;
    out
}

/// Outlined fallback when any oversampled step in an 8-sample base frame falls
/// below `ADAA_EPSILON`, keeping `shaper.value()` (`tanh`/`sin` libm calls) out
/// of the hot vectorized ADAA loop so callee-saved NEON registers never spill.
#[cold]
#[inline(never)]
fn shape_adaa_fallback_8_cold<S: AdaaShaper>(
    shaper: &S,
    driven: &[f64; OVERSAMPLE_8X_FACTOR],
    ad: &[f64; OVERSAMPLE_8X_FACTOR],
    prev: f64,
    prev_ad: f64,
) -> [f32; OVERSAMPLE_8X_FACTOR] {
    let prev_d = [
        prev, driven[0], driven[1], driven[2], driven[3], driven[4], driven[5], driven[6],
    ];
    let prev_a = [prev_ad, ad[0], ad[1], ad[2], ad[3], ad[4], ad[5], ad[6]];
    let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
    for p in 0..OVERSAMPLE_8X_FACTOR {
        out[p] = flush_quiet(adaa_step(shaper, driven[p], ad[p], prev_d[p], prev_a[p])) as f32;
    }
    out
}

#[inline(always)]
fn max_abs_frame_8(prev: f64, driven: &[f64; OVERSAMPLE_8X_FACTOR]) -> f64 {
    let mut m = [driven[0].abs(), driven[1].abs()];
    for pair in driven[2..].chunks_exact(2) {
        m[0] = m[0].max(pair[0].abs());
        m[1] = m[1].max(pair[1].abs());
    }
    prev.abs().max(m[0].max(m[1]))
}

#[inline(always)]
fn min_abs_delta_8(deltas: &[f64; OVERSAMPLE_8X_FACTOR]) -> f64 {
    let mut m = [deltas[0].abs(), deltas[1].abs()];
    for pair in deltas[2..].chunks_exact(2) {
        m[0] = m[0].min(pair[0].abs());
        m[1] = m[1].min(pair[1].abs());
    }
    m[0].min(m[1])
}

const ADAA_TILE_FRAMES: usize = 16;
const ADAA_TILE_SAMPLES: usize = ADAA_TILE_FRAMES * OVERSAMPLE_8X_FACTOR;

/// Reusable stack scratch shared across all chunks within a single
/// `process_block` or `process_stereo_block` call, amortizing stack zero-init
/// while keeping `Oversampler8x` itself compact for transaction copies.
struct ChunkScratch {
    in_buf: [f32; PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK],
    phase_buf: [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    up_buf: [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
}

impl ChunkScratch {
    #[inline]
    fn new() -> Self {
        Self {
            in_buf: [0.0; PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK],
            phase_buf: [[0.0; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
            up_buf: [[0.0; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
        }
    }
}

/// Reusable stack scratch for `prefers_slice_antiderivative()` shapers only,
/// elided at compile time for non-slice shapers (e.g. `all_linear` overdrive).
struct SliceTileScratch {
    /// Slot 0 holds `prev`; slots `1..=tile_samples` hold the scaled tile samples.
    driven_buf: [f64; 1 + ADAA_TILE_SAMPLES],
    /// Slot 0 holds `prev_ad`; slots `1..=tile_samples` hold `antiderivative_slice`.
    ad_buf: [f64; 1 + ADAA_TILE_SAMPLES],
}

impl SliceTileScratch {
    #[inline]
    fn new() -> Self {
        Self {
            driven_buf: [0.0; 1 + ADAA_TILE_SAMPLES],
            ad_buf: [0.0; 1 + ADAA_TILE_SAMPLES],
        }
    }
}

#[inline(never)]
fn scale_up_tile_to_driven(
    up_tile: &[[f32; OVERSAMPLE_8X_FACTOR]],
    driven_dst: &mut [f64],
    scale: f64,
) {
    for (dst, &up) in driven_dst.iter_mut().zip(up_tile.as_flattened().iter()) {
        *dst = flush_quiet(f64::from(up) * scale);
    }
}

/// Outlined sparse cold patcher for individual oversampled steps with
/// `|d_curr - d_prev| < ADAA_EPSILON`, patching `phase_buf` directly for any
/// 4-frame sub-block flagged in `small_mask` and keeping `shaper.value()`
/// (`tanh`/`sin`) out of the hot vectorized ADAA kernel.
#[cold]
#[inline(never)]
fn patch_adaa_small_deltas_to_phase_cold<S: AdaaShaper>(
    shaper: &S,
    driven_buf: &[f64; 1 + ADAA_TILE_SAMPLES],
    blocks4: usize,
    small_mask: u8,
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    row_start: usize,
) {
    let blocks4 = blocks4.min(ADAA_TILE_FRAMES / 4);
    for b in 0..blocks4 {
        if (small_mask & (1_u8 << b)) == 0 {
            continue;
        }
        let s0 = b * 32;
        let row = row_start + b * 4;
        for f in 0..4 {
            let base = s0 + f * OVERSAMPLE_8X_FACTOR;
            for p in 0..OVERSAMPLE_8X_FACTOR {
                let dp = driven_buf[base + p];
                let dc = driven_buf[base + p + 1];
                if (dc - dp).abs() < ADAA_EPSILON {
                    phase_buf[p][row + f] = flush_quiet(shaper.value((dc + dp) * 0.5)) as f32;
                }
            }
        }
    }
}

/// Monomorphic branchless NEON `fdiv.2d` ADAA pass over all `blocks4` 4-frame
/// (32-sample) sub-blocks of a tile, transposing each 4x8 block directly into
/// `phase_buf[0..8][row..row+4]` without an intermediate stack round-trip.
/// Returns a bitmask where bit `b` is set iff sub-block `b` contained any
/// step with `|delta| < ADAA_EPSILON`.
#[inline(never)]
fn adaa_tile_block4_to_phase_buf(
    driven_buf: &[f64; 1 + ADAA_TILE_SAMPLES],
    ad_buf: &[f64; 1 + ADAA_TILE_SAMPLES],
    blocks4: usize,
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    row_start: usize,
) -> u8 {
    let blocks4 = blocks4.min(ADAA_TILE_FRAMES / 4);
    let mut small_mask = 0_u8;
    let [p0, p1, p2, p3, p4, p5, p6, p7] = phase_buf;
    for b in 0..blocks4 {
        let s0 = b * 32;
        let row = row_start + b * 4;
        let d_prev = &driven_buf[s0..s0 + 32];
        let d_curr = &driven_buf[s0 + 1..s0 + 33];
        let a_prev = &ad_buf[s0..s0 + 32];
        let a_curr = &ad_buf[s0 + 1..s0 + 33];
        let mut block_small = 0_u64;
        let mut y = [0.0_f32; 32];
        for i in 0..32 {
            let delta = d_curr[i] - d_prev[i];
            let is_fast = delta.abs() >= ADAA_EPSILON;
            block_small |= u64::from(!is_fast);
            let safe_delta = if is_fast { delta } else { 1.0 };
            y[i] = flush_quiet((a_curr[i] - a_prev[i]) / safe_delta) as f32;
        }
        if block_small != 0 {
            small_mask |= 1_u8 << b;
        }
        p0[row..row + 4].copy_from_slice(&[y[0], y[8], y[16], y[24]]);
        p1[row..row + 4].copy_from_slice(&[y[1], y[9], y[17], y[25]]);
        p2[row..row + 4].copy_from_slice(&[y[2], y[10], y[18], y[26]]);
        p3[row..row + 4].copy_from_slice(&[y[3], y[11], y[19], y[27]]);
        p4[row..row + 4].copy_from_slice(&[y[4], y[12], y[20], y[28]]);
        p5[row..row + 4].copy_from_slice(&[y[5], y[13], y[21], y[29]]);
        p6[row..row + 4].copy_from_slice(&[y[6], y[14], y[22], y[30]]);
        p7[row..row + 4].copy_from_slice(&[y[7], y[15], y[23], y[31]]);
    }
    small_mask
}

#[inline(always)]
fn finish_adaa_frame_8<S: AdaaShaper>(
    shaper: &S,
    driven: &[f64; OVERSAMPLE_8X_FACTOR],
    ad: &[f64; OVERSAMPLE_8X_FACTOR],
    linear_limit: f64,
    prev: &mut f64,
    prev_ad: &mut f64,
) -> [f32; OVERSAMPLE_8X_FACTOR] {
    if linear_limit > 0.0 && max_abs_frame_8(*prev, driven) <= linear_limit {
        return shape_linear_frame_8_cold(driven, prev, prev_ad);
    }
    let p = *prev;
    let pad = *prev_ad;
    let deltas = [
        driven[0] - p,
        driven[1] - driven[0],
        driven[2] - driven[1],
        driven[3] - driven[2],
        driven[4] - driven[3],
        driven[5] - driven[4],
        driven[6] - driven[5],
        driven[7] - driven[6],
    ];
    let out = if min_abs_delta_8(&deltas) >= ADAA_EPSILON {
        let diffs = [
            ad[0] - pad,
            ad[1] - ad[0],
            ad[2] - ad[1],
            ad[3] - ad[2],
            ad[4] - ad[3],
            ad[5] - ad[4],
            ad[6] - ad[5],
            ad[7] - ad[6],
        ];
        let mut y = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for lane in 0..OVERSAMPLE_8X_FACTOR {
            y[lane] = flush_quiet(diffs[lane] / deltas[lane]) as f32;
        }
        y
    } else {
        shape_adaa_fallback_8_cold(shaper, driven, ad, p, pad)
    };
    *prev = driven[OVERSAMPLE_8X_FACTOR - 1];
    *prev_ad = ad[OVERSAMPLE_8X_FACTOR - 1];
    out
}

#[inline(always)]
fn write_phase_row(
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    row: usize,
    vals: [f32; OVERSAMPLE_8X_FACTOR],
) {
    phase_buf[0][row] = vals[0];
    phase_buf[1][row] = vals[1];
    phase_buf[2][row] = vals[2];
    phase_buf[3][row] = vals[3];
    phase_buf[4][row] = vals[4];
    phase_buf[5][row] = vals[5];
    phase_buf[6][row] = vals[6];
    phase_buf[7][row] = vals[7];
}

#[inline(always)]
fn write_phase_block4(
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    row: usize,
    y: &[[f32; OVERSAMPLE_8X_FACTOR]; 4],
) {
    let [p0, p1, p2, p3, p4, p5, p6, p7] = phase_buf;
    p0[row..row + 4].copy_from_slice(&[y[0][0], y[1][0], y[2][0], y[3][0]]);
    p1[row..row + 4].copy_from_slice(&[y[0][1], y[1][1], y[2][1], y[3][1]]);
    p2[row..row + 4].copy_from_slice(&[y[0][2], y[1][2], y[2][2], y[3][2]]);
    p3[row..row + 4].copy_from_slice(&[y[0][3], y[1][3], y[2][3], y[3][3]]);
    p4[row..row + 4].copy_from_slice(&[y[0][4], y[1][4], y[2][4], y[3][4]]);
    p5[row..row + 4].copy_from_slice(&[y[0][5], y[1][5], y[2][5], y[3][5]]);
    p6[row..row + 4].copy_from_slice(&[y[0][6], y[1][6], y[2][6], y[3][6]]);
    p7[row..row + 4].copy_from_slice(&[y[0][7], y[1][7], y[2][7], y[3][7]]);
}

/// Exact flushing fallback for [`shape_all_linear_to_phase_buf`] when any
/// oversampled sample or midpoint falls below [`crate::denormal::QUIET_FLOOR`].
#[cold]
#[inline(never)]
fn shape_all_linear_to_phase_buf_exact(
    up_buf: &[[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
    n: usize,
    scale: f64,
    prev: &mut f64,
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
) {
    let mut p_cur = *prev;
    let mut i = 0;
    while i + 4 <= n {
        let mut y = [[0.0_f32; OVERSAMPLE_8X_FACTOR]; 4];
        for k in 0..4 {
            let up = &up_buf[i + k];
            let d = [
                flush_quiet(f64::from(up[0]) * scale),
                flush_quiet(f64::from(up[1]) * scale),
                flush_quiet(f64::from(up[2]) * scale),
                flush_quiet(f64::from(up[3]) * scale),
                flush_quiet(f64::from(up[4]) * scale),
                flush_quiet(f64::from(up[5]) * scale),
                flush_quiet(f64::from(up[6]) * scale),
                flush_quiet(f64::from(up[7]) * scale),
            ];
            let prev_d = [p_cur, d[0], d[1], d[2], d[3], d[4], d[5], d[6]];
            let dst = &mut y[k];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                dst[p] = flush_quiet((d[p] + prev_d[p]) * 0.5) as f32;
            }
            p_cur = d[OVERSAMPLE_8X_FACTOR - 1];
        }
        write_phase_block4(phase_buf, PHASE_PAD + PHASE_HIST + i, &y);
        i += 4;
    }
    while i < n {
        let up = &up_buf[i];
        let d = [
            flush_quiet(f64::from(up[0]) * scale),
            flush_quiet(f64::from(up[1]) * scale),
            flush_quiet(f64::from(up[2]) * scale),
            flush_quiet(f64::from(up[3]) * scale),
            flush_quiet(f64::from(up[4]) * scale),
            flush_quiet(f64::from(up[5]) * scale),
            flush_quiet(f64::from(up[6]) * scale),
            flush_quiet(f64::from(up[7]) * scale),
        ];
        let prev_d = [p_cur, d[0], d[1], d[2], d[3], d[4], d[5], d[6]];
        let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            out[p] = flush_quiet((d[p] + prev_d[p]) * 0.5) as f32;
        }
        write_phase_row(phase_buf, PHASE_PAD + PHASE_HIST + i, out);
        p_cur = d[OVERSAMPLE_8X_FACTOR - 1];
        i += 1;
    }
    *prev = p_cur;
}

/// Monomorphic vectorized all-linear ADAA pass (`(d + prev) * 0.5`) writing
/// 4-frame blocks directly into `phase_buf[p][row..row+4]` via contiguous
/// 4-wide vector stores while preserving exact `process_sample` bit-parity.
///
/// Speculatively elides per-sample `flush_quiet` and `* 0.5` (folding `0.5`
/// into exact power-of-two `half_scale = 0.5 * scale`) while tracking
/// `u32` magnitude bounds on `up` and `y`; if any lane is zero, sub-quiet, or
/// non-finite, replays the exact flushing path.
#[inline(never)]
fn shape_all_linear_to_phase_buf(
    up_buf: &[[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
    n: usize,
    scale: f64,
    max_up: f32,
    prev: &mut f64,
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
) {
    const ABS_MASK_F32: u32 = 0x7fff_ffff;
    const Y_FLOOR_BITS: u32 = (crate::denormal::QUIET_FLOOR_F32 * 1.0001_f32).to_bits();

    let n = n.min(OVERSAMPLE_BLOCK_CHUNK);
    if n == 0 {
        return;
    }
    let p_start = *prev;
    let half_scale = 0.5 * scale;
    let can_speculate = scale > 0.0
        && scale.is_finite()
        && half_scale * 2.0 == scale
        && p_start.is_finite()
        && p_start.abs() >= crate::denormal::QUIET_FLOOR
        && (crate::denormal::QUIET_FLOOR / scale) < f64::from(f32::MAX) * 0.5
        && max_up.is_finite()
        && (f64::from(max_up) * scale) < f64::from(f32::MAX) * 0.25;
    if !can_speculate {
        shape_all_linear_to_phase_buf_exact(up_buf, n, scale, prev, phase_buf);
        return;
    }

    let up_floor_bits = (((crate::denormal::QUIET_FLOOR / scale) as f32) * 1.0001_f32).to_bits();
    let mut min_up_bits = [u32::MAX; OVERSAMPLE_8X_FACTOR];
    let mut min_y_bits = [u32::MAX; OVERSAMPLE_8X_FACTOR];

    let mut p_half = p_start * 0.5;
    let mut i = 0;
    while i + 4 <= n {
        let mut y = [[0.0_f32; OVERSAMPLE_8X_FACTOR]; 4];
        for k in 0..4 {
            let up = up_buf[i + k];
            let mut h = [0.0_f64; OVERSAMPLE_8X_FACTOR];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                let ub = up[p].to_bits() & ABS_MASK_F32;
                min_up_bits[p] = min_up_bits[p].min(ub);
                h[p] = f64::from(up[p]) * half_scale;
            }
            let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
            let dst = &mut y[k];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                let out = (h[p] + prev_h[p]) as f32;
                let yb = out.to_bits() & ABS_MASK_F32;
                min_y_bits[p] = min_y_bits[p].min(yb);
                dst[p] = out;
            }
            p_half = h[OVERSAMPLE_8X_FACTOR - 1];
        }
        write_phase_block4(phase_buf, PHASE_PAD + PHASE_HIST + i, &y);
        i += 4;
    }
    while i < n {
        let up = up_buf[i];
        let mut h = [0.0_f64; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let ub = up[p].to_bits() & ABS_MASK_F32;
            min_up_bits[p] = min_up_bits[p].min(ub);
            h[p] = f64::from(up[p]) * half_scale;
        }
        let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
        let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let v = (h[p] + prev_h[p]) as f32;
            let yb = v.to_bits() & ABS_MASK_F32;
            min_y_bits[p] = min_y_bits[p].min(yb);
            out[p] = v;
        }
        write_phase_row(phase_buf, PHASE_PAD + PHASE_HIST + i, out);
        p_half = h[OVERSAMPLE_8X_FACTOR - 1];
        i += 1;
    }

    let min_up = min_up_bits.into_iter().reduce(u32::min).unwrap_or(0);
    let min_y = min_y_bits.into_iter().reduce(u32::min).unwrap_or(0);

    if min_up >= up_floor_bits && min_y >= Y_FLOOR_BITS {
        *prev = p_half * 2.0;
    } else {
        *prev = p_start;
        shape_all_linear_to_phase_buf_exact(up_buf, n, scale, prev, phase_buf);
    }
}

/// Shared monomorphic 8x lag-major polyphase interpolator (2-frame lockstep).
/// Keeping 2 frames in flight uses 24 table vectors + 4 accumulator vectors +
/// 1 folded `max_v` vector (`<= 31` NEON registers on ARM64), eliminating table
/// stack spills while keeping 4 independent `f32x4` chains saturated every lag.
/// When `TRACK_MAX` is true, tracks the chunk's maximum `|up|` in registers
/// during interpolation so `all_linear` avoids a separate memory pass over `up_buf`.
#[inline(never)]
fn interpolate_8x_chunk<const TRACK_MAX: bool>(
    in_buf: &[f32; PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK],
    n: usize,
    interp_table: &[[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_8X_PHASE_TAPS],
    up_buf: &mut [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
) -> f32 {
    let n = n.min(OVERSAMPLE_BLOCK_CHUNK);
    let mut max_v = [0.0_f32; 4];
    let mut i = 0;
    while i + 2 <= n {
        let s0 = &in_buf[i..i + OVERSAMPLE_8X_PHASE_TAPS + 1];
        let r0 = &interp_table[0];
        let x0 = s0[0];
        let x1 = s0[1];
        let mut up0 = [
            x0 * r0[0],
            x0 * r0[1],
            x0 * r0[2],
            x0 * r0[3],
            x0 * r0[4],
            x0 * r0[5],
            x0 * r0[6],
            x0 * r0[7],
        ];
        let mut up1 = [
            x1 * r0[0],
            x1 * r0[1],
            x1 * r0[2],
            x1 * r0[3],
            x1 * r0[4],
            x1 * r0[5],
            x1 * r0[6],
            x1 * r0[7],
        ];
        for lag in 1..OVERSAMPLE_8X_PHASE_TAPS {
            let row = &interp_table[lag];
            let a0 = s0[lag];
            let a1 = s0[lag + 1];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                let t = row[p];
                up0[p] += a0 * t;
                up1[p] += a1 * t;
            }
        }
        up_buf[i] = up0;
        up_buf[i + 1] = up1;
        if TRACK_MAX {
            for p in 0..4 {
                let m0 = up0[p].abs().max(up0[p + 4].abs());
                let m1 = up1[p].abs().max(up1[p + 4].abs());
                max_v[p] = max_v[p].max(m0.max(m1));
            }
        }
        i += 2;
    }
    if i < n {
        let src = &in_buf[i..i + OVERSAMPLE_8X_PHASE_TAPS];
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
        up_buf[i] = up;
        if TRACK_MAX {
            for p in 0..4 {
                max_v[p] = max_v[p].max(up[p].abs().max(up[p + 4].abs()));
            }
        }
    }
    if TRACK_MAX {
        max_v[0].max(max_v[1]).max(max_v[2].max(max_v[3]))
    } else {
        0.0
    }
}

const DECIMATE_WIN: usize = PHASE_HIST + 8;

/// Shared monomorphic 8x symmetric linear-phase decimator (SoA phase layout,
/// 8-frame register-resident SIMD lockstep).
/// Outlined once for all shaper types to keep I-cache compact and registers free.
///
/// Consumes `phase[p][m]` directly (already written in phase-major order by
/// `Oversampler8x::process_chunk` with `PHASE_HIST` history prefix) so every
/// forward tap `8*lag + p` (`phase[p][i + lag ..]`) and symmetric backward tap
/// `95 - (8*lag + p)` (`phase[7 - p][i + 11 - lag ..]`) is a contiguous
/// unit-stride vector load with zero chunk `bzero`, zero deinterleave pass,
/// and zero inner-loop bounds checks across the 6 symmetric lags.
#[inline(never)]
fn decimate_8x_chunk(
    phase_lo: &[[f32; PHASE_ROWS]; 4],
    phase_hi: &[[f32; PHASE_ROWS]; 4],
    half_taps: &[f32; HALF_TAPS],
    samples: &mut [f32],
) {
    let n = samples.len();
    if n == 0 || n > OVERSAMPLE_BLOCK_CHUNK {
        return;
    }

    let mut i = 0;
    while i + 8 <= n && PHASE_PAD + i + DECIMATE_WIN <= PHASE_ROWS {
        let mut acc0 = [0.0_f32; 8];
        let mut acc1 = [0.0_f32; 8];
        let mut acc2 = [0.0_f32; 8];
        let mut acc3 = [0.0_f32; 8];
        let mut f_idx = PHASE_PAD + i;
        let mut b_idx = PHASE_PAD + i + PHASE_HIST;
        for taps in half_taps.chunks_exact(OVERSAMPLE_8X_FACTOR) {
            let (Some(fl0), Some(fl1), Some(fl2), Some(fl3)) = (
                phase_lo[0][f_idx..].first_chunk::<8>(),
                phase_lo[1][f_idx..].first_chunk::<8>(),
                phase_lo[2][f_idx..].first_chunk::<8>(),
                phase_lo[3][f_idx..].first_chunk::<8>(),
            ) else {
                break;
            };
            let (Some(bh0), Some(bh1), Some(bh2), Some(bh3)) = (
                phase_hi[0][b_idx..].first_chunk::<8>(),
                phase_hi[1][b_idx..].first_chunk::<8>(),
                phase_hi[2][b_idx..].first_chunk::<8>(),
                phase_hi[3][b_idx..].first_chunk::<8>(),
            ) else {
                break;
            };
            let t0 = taps[0];
            let t1 = taps[1];
            let t2 = taps[2];
            let t3 = taps[3];
            for m in 0..8 {
                acc0[m] += (fl0[m] + bh3[m]) * t0;
                acc1[m] += (fl1[m] + bh2[m]) * t1;
                acc2[m] += (fl2[m] + bh1[m]) * t2;
                acc3[m] += (fl3[m] + bh0[m]) * t3;
            }

            let (Some(fh0), Some(fh1), Some(fh2), Some(fh3)) = (
                phase_hi[0][f_idx..].first_chunk::<8>(),
                phase_hi[1][f_idx..].first_chunk::<8>(),
                phase_hi[2][f_idx..].first_chunk::<8>(),
                phase_hi[3][f_idx..].first_chunk::<8>(),
            ) else {
                break;
            };
            let (Some(bl0), Some(bl1), Some(bl2), Some(bl3)) = (
                phase_lo[0][b_idx..].first_chunk::<8>(),
                phase_lo[1][b_idx..].first_chunk::<8>(),
                phase_lo[2][b_idx..].first_chunk::<8>(),
                phase_lo[3][b_idx..].first_chunk::<8>(),
            ) else {
                break;
            };
            let t4 = taps[4];
            let t5 = taps[5];
            let t6 = taps[6];
            let t7 = taps[7];
            for m in 0..8 {
                acc0[m] += (fh0[m] + bl3[m]) * t4;
                acc1[m] += (fh1[m] + bl2[m]) * t5;
                acc2[m] += (fh2[m] + bl1[m]) * t6;
                acc3[m] += (fh3[m] + bl0[m]) * t7;
            }

            f_idx += 1;
            b_idx -= 1;
        }
        let dst = &mut samples[i..i + 8];
        for m in 0..8 {
            dst[m] = (acc0[m] + acc1[m]) + (acc2[m] + acc3[m]);
        }
        i += 8;
    }
    if i < n {
        decimate_8x_tail_cold(phase_lo, phase_hi, half_taps, samples, i);
    }
}

#[cold]
#[inline(never)]
fn decimate_8x_tail_cold(
    phase_lo: &[[f32; PHASE_ROWS]; 4],
    phase_hi: &[[f32; PHASE_ROWS]; 4],
    half_taps: &[f32; HALF_TAPS],
    samples: &mut [f32],
    start: usize,
) {
    const HALF_LAGS: usize = HALF_TAPS / OVERSAMPLE_8X_FACTOR;
    let n = samples.len();
    for (i, out) in samples.iter_mut().enumerate().take(n).skip(start) {
        let mut acc = [0.0_f32; 4];
        for lag in 0..HALF_LAGS {
            let f_off = PHASE_PAD + i + lag;
            let b_off = PHASE_PAD + i + (PHASE_HIST - lag);
            let k_base = lag * OVERSAMPLE_8X_FACTOR;
            acc[0] += (phase_lo[0][f_off] + phase_hi[3][b_off]) * half_taps[k_base];
            acc[1] += (phase_lo[1][f_off] + phase_hi[2][b_off]) * half_taps[k_base + 1];
            acc[2] += (phase_lo[2][f_off] + phase_hi[1][b_off]) * half_taps[k_base + 2];
            acc[3] += (phase_lo[3][f_off] + phase_hi[0][b_off]) * half_taps[k_base + 3];
            acc[0] += (phase_hi[0][f_off] + phase_lo[3][b_off]) * half_taps[k_base + 4];
            acc[1] += (phase_hi[1][f_off] + phase_lo[2][b_off]) * half_taps[k_base + 5];
            acc[2] += (phase_hi[2][f_off] + phase_lo[1][b_off]) * half_taps[k_base + 6];
            acc[3] += (phase_hi[3][f_off] + phase_lo[0][b_off]) * half_taps[k_base + 7];
        }
        *out = (acc[0] + acc[1]) + (acc[2] + acc[3]);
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
    /// Warm and borrow the process-global kernel (computed once on control).
    pub fn shared() -> &'static Self {
        SHARED_KERNEL.get_or_init(Self::new)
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
        let frame_linear = linear_limit > 0.0
            && prev
                .abs()
                .max(driven[0].abs())
                .max(driven[1].abs())
                .max(driven[2].abs())
                .max(driven[3].abs())
                .max(driven[4].abs())
                .max(driven[5].abs())
                .max(driven[6].abs())
                .max(driven[7].abs())
                <= linear_limit;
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
        let mut scratch = ChunkScratch::new();
        let mut tile_scratch = shaper
            .prefers_slice_antiderivative()
            .then(SliceTileScratch::new);
        if !left_silent {
            left_stage.process_block_with_scratch(
                left,
                drive,
                kernel,
                shaper,
                &mut scratch,
                tile_scratch.as_mut(),
            );
        }
        if !right_silent {
            right_stage.process_block_with_scratch(
                right,
                drive,
                kernel,
                shaper,
                &mut scratch,
                tile_scratch.as_mut(),
            );
        }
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
            && f64::from(max_up) * scale <= linear_limit;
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
                shaper.antiderivative_slice(
                    &tile.driven_buf[1..1 + tile_samples],
                    &mut tile.ad_buf[1..1 + tile_samples],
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::fast_ln_cosh_f64;

    struct TanhShaper;
    impl AdaaShaper for TanhShaper {
        fn tag(&self) -> u8 {
            1
        }
        fn value(&self, x: f64) -> f64 {
            x.tanh()
        }
        fn antiderivative(&self, x: f64) -> f64 {
            fast_ln_cosh_f64(x)
        }
    }

    #[test]
    fn kernel_is_symmetric_with_unity_dc_and_phase_gains() {
        let kernel = KaiserOversample8xKernel::new();
        for n in 0..OVERSAMPLE_8X_TAPS {
            assert!((kernel.taps[n] - kernel.taps[OVERSAMPLE_8X_TAPS - 1 - n]).abs() < 1e-15);
        }
        assert!((kernel.taps.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        for phase in 0..OVERSAMPLE_8X_FACTOR {
            let gain: f64 = (0..OVERSAMPLE_8X_PHASE_TAPS)
                .map(|j| kernel.taps[phase + OVERSAMPLE_8X_FACTOR * j])
                .sum();
            assert!((gain * OVERSAMPLE_8X_FACTOR as f64 - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn block_and_sample_paths_are_bit_identical_across_partitions() {
        let kernel = KaiserOversample8xKernel::shared();
        let input: [f32; 137] = std::array::from_fn(|i| 0.7 * ((i as f32) * 0.31).sin());

        let mut single = Oversampler8x::new();
        let mut expected = [0.0_f32; 137];
        for (dst, &src) in expected.iter_mut().zip(&input) {
            *dst = single.process_sample(f64::from(src), 12.0, kernel, &TanhShaper) as f32;
        }

        let mut blocked = Oversampler8x::new();
        let mut actual = input;
        for (start, len) in [(0, 13), (13, 64), (77, 1), (78, 59)] {
            blocked.process_block(&mut actual[start..start + len], 12.0, kernel, &TanhShaper);
        }

        assert_eq!(actual, expected);
        assert_eq!(blocked, single);
    }

    #[test]
    fn slice_antiderivative_path_matches_sample_path_bit_for_bit() {
        struct SliceTanhShaper;
        impl AdaaShaper for SliceTanhShaper {
            fn tag(&self) -> u8 {
                9
            }
            fn value(&self, x: f64) -> f64 {
                x.tanh()
            }
            fn antiderivative(&self, x: f64) -> f64 {
                fast_ln_cosh_f64(x)
            }
            fn prefers_slice_antiderivative(&self) -> bool {
                true
            }
            fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
                crate::window::fast_ln_cosh_f64_slice(xs, out);
            }
        }

        let kernel = KaiserOversample8xKernel::shared();
        let input: [f32; 163] = std::array::from_fn(|i| 0.85 * ((i as f32) * 0.29).sin());

        let mut single = Oversampler8x::new();
        let mut expected = [0.0_f32; 163];
        for (dst, &src) in expected.iter_mut().zip(&input) {
            *dst = single.process_sample(f64::from(src), 10.0, kernel, &SliceTanhShaper) as f32;
        }

        let mut blocked = Oversampler8x::new();
        let mut actual = input;
        for (start, len) in [(0, 17), (17, 64), (81, 1), (82, 33), (115, 48)] {
            blocked.process_block(
                &mut actual[start..start + len],
                10.0,
                kernel,
                &SliceTanhShaper,
            );
        }

        assert_eq!(actual, expected);
        assert_eq!(blocked, single);
    }

    #[test]
    fn small_signal_passes_with_unity_gain_and_declared_delay() {
        let kernel = KaiserOversample8xKernel::shared();
        let mut stage = Oversampler8x::new();
        let drive = 1.0e-3;
        let response: Vec<f64> = (0..64)
            .map(|n| {
                stage.process_sample(if n == 0 { 1.0 } else { 0.0 }, drive, kernel, &TanhShaper)
                    / drive
            })
            .collect();
        let sum: f64 = response.iter().sum();
        let centroid: f64 = response
            .iter()
            .enumerate()
            .map(|(n, y)| n as f64 * y)
            .sum::<f64>()
            / sum;
        assert!((sum - 1.0).abs() < 1e-5, "dc gain {sum}");
        assert!(
            (centroid - 88.5 / OVERSAMPLE_8X_FACTOR as f64).abs() < 1e-3,
            "delay {centroid}"
        );
        assert_eq!(centroid.round() as usize, OVERSAMPLE_8X_LATENCY_FRAMES);
    }

    #[test]
    fn extreme_f32_max_input_remains_finite() {
        let kernel = KaiserOversample8xKernel::shared();
        let mut stage = Oversampler8x::new();
        let mut buf = [f32::MAX; 32];
        stage.process_block(&mut buf, 1.0, kernel, &TanhShaper);
        assert!(buf[31].is_finite() && (buf[31] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn silence_drains_every_history_before_the_fast_path() {
        let kernel = KaiserOversample8xKernel::shared();
        let mut stage = Oversampler8x::new();
        let mut active: [f32; 128] = std::array::from_fn(|n| ((n as f32) * 0.7).sin());
        stage.process_block(&mut active, 30.0, kernel, &TanhShaper);
        let mut silence = [0.0_f32; OVERSAMPLE_8X_DRAIN_FRAMES];
        stage.process_block(&mut silence, 30.0, kernel, &TanhShaper);
        assert!(stage.is_drained());
        assert!(stage.is_quiescent());
        assert_eq!(stage.process_sample(0.0, 30.0, kernel, &TanhShaper), 0.0);
    }

    #[test]
    fn linear_limit_fast_path_matches_sample_path_and_general_adaa_across_partitions() {
        struct HalfClip {
            declare_linear: bool,
        }
        impl AdaaShaper for HalfClip {
            fn tag(&self) -> u8 {
                if self.declare_linear { 11 } else { 12 }
            }
            fn value(&self, x: f64) -> f64 {
                x.clamp(-0.5, 0.5)
            }
            fn antiderivative(&self, x: f64) -> f64 {
                let a = x.abs();
                if a <= 0.5 {
                    0.5 * x * x
                } else {
                    0.5 * a - 0.125
                }
            }
            fn linear_limit(&self) -> f64 {
                if self.declare_linear { 0.5 } else { 0.0 }
            }
        }

        let kernel = KaiserOversample8xKernel::shared();
        let input: [f32; 137] = std::array::from_fn(|i| 0.6 * ((i as f32) * 0.27).sin());
        let with_limit = HalfClip {
            declare_linear: true,
        };
        let without_limit = HalfClip {
            declare_linear: false,
        };

        for drive in [0.4, 1.2, 12.0] {
            let mut single = Oversampler8x::new();
            let mut expected = [0.0_f32; 137];
            for (dst, &src) in expected.iter_mut().zip(&input) {
                *dst = single.process_sample(f64::from(src), drive, kernel, &with_limit) as f32;
            }

            let mut blocked = Oversampler8x::new();
            let mut actual = input;
            for (start, len) in [(0, 13), (13, 64), (77, 1), (78, 59)] {
                blocked.process_block(&mut actual[start..start + len], drive, kernel, &with_limit);
            }
            assert_eq!(
                actual, expected,
                "partition parity failed for drive={drive}"
            );
            assert_eq!(blocked, single, "state parity failed for drive={drive}");

            let mut reference = Oversampler8x::new();
            let mut ref_buf = input;
            reference.process_block(&mut ref_buf, drive, kernel, &without_limit);
            for (idx, (&a, &b)) in actual.iter().zip(&ref_buf).enumerate() {
                assert!(
                    (a - b).abs() <= 1e-6,
                    "drive={drive} idx={idx}: fast={a} ref={b}"
                );
            }
        }
    }

    #[test]
    fn phase_major_chunk_tails_match_sample_path_across_all_remainders() {
        struct LinearClip;
        impl AdaaShaper for LinearClip {
            fn tag(&self) -> u8 {
                21
            }
            fn value(&self, x: f64) -> f64 {
                x.clamp(-0.5, 0.5)
            }
            fn antiderivative(&self, x: f64) -> f64 {
                let a = x.abs();
                if a <= 0.5 {
                    0.5 * x * x
                } else {
                    0.5 * a - 0.125
                }
            }
            fn linear_limit(&self) -> f64 {
                0.5
            }
        }

        let kernel = KaiserOversample8xKernel::shared();
        // Covers odd/even 2-frame interp remainders, 4-frame all-linear remainders,
        // and 8-frame decimate remainders plus full 64-frame chunks.
        let partitions = [1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 63, 64];
        let total: usize = partitions.iter().sum();
        let input: Vec<f32> = (0..total)
            .map(|i| 0.35 * ((i as f32) * 0.23).sin() + 0.05 * ((i as f32) * 1.13).cos())
            .collect();

        for drive in [0.25, 2.5] {
            let mut single = Oversampler8x::new();
            let expected: Vec<f32> = input
                .iter()
                .map(|&s| single.process_sample(f64::from(s), drive, kernel, &LinearClip) as f32)
                .collect();

            let mut blocked = Oversampler8x::new();
            let mut actual = input.clone();
            let mut offset = 0;
            for len in partitions {
                blocked.process_block(
                    &mut actual[offset..offset + len],
                    drive,
                    kernel,
                    &LinearClip,
                );
                offset += len;
            }
            assert_eq!(actual, expected, "output parity failed for drive={drive}");
            assert_eq!(blocked, single, "state parity failed for drive={drive}");
        }
    }

    #[test]
    fn stereo_and_block_slice_adaa_match_sample_bit_for_bit_across_plateaus_and_partitions() {
        struct SliceTanhShaper;
        impl AdaaShaper for SliceTanhShaper {
            fn tag(&self) -> u8 {
                31
            }
            fn value(&self, x: f64) -> f64 {
                x.tanh()
            }
            fn antiderivative(&self, x: f64) -> f64 {
                fast_ln_cosh_f64(x)
            }
            fn prefers_slice_antiderivative(&self) -> bool {
                true
            }
            fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
                crate::window::fast_ln_cosh_f64_slice(xs, out);
            }
        }

        let kernel = KaiserOversample8xKernel::shared();
        let partitions = [1, 3, 15, 16, 17, 63, 64, 65, 256, 257];
        let total: usize = partitions.iter().sum();
        // Mix active waveform, flat constant plateaus (triggering sparse `< ADAA_EPSILON`
        // fallback patching inside 4-frame blocks), and drained silence segments.
        let left_in: Vec<f32> = (0..total)
            .map(|i| {
                if (40..72).contains(&i) {
                    0.42
                } else if (200..260).contains(&i) {
                    0.0
                } else {
                    0.75 * ((i as f32) * 0.19).sin()
                }
            })
            .collect();
        let right_in: Vec<f32> = (0..total)
            .map(|i| {
                if i < 120 {
                    0.0
                } else if (180..215).contains(&i) {
                    -0.33
                } else {
                    -0.65 * ((i as f32) * 0.27).cos()
                }
            })
            .collect();

        let mut single_l = Oversampler8x::new();
        let mut single_r = Oversampler8x::new();
        let expected_l: Vec<f32> = left_in
            .iter()
            .map(|&s| single_l.process_sample(f64::from(s), 4.5, kernel, &SliceTanhShaper) as f32)
            .collect();
        let expected_r: Vec<f32> = right_in
            .iter()
            .map(|&s| single_r.process_sample(f64::from(s), 4.5, kernel, &SliceTanhShaper) as f32)
            .collect();

        let mut stereo_l = Oversampler8x::new();
        let mut stereo_r = Oversampler8x::new();
        let mut actual_l = left_in.clone();
        let mut actual_r = right_in.clone();
        let mut offset = 0;
        for len in partitions {
            Oversampler8x::process_stereo_block(
                &mut stereo_l,
                &mut stereo_r,
                &mut actual_l[offset..offset + len],
                &mut actual_r[offset..offset + len],
                4.5,
                kernel,
                &SliceTanhShaper,
            );
            offset += len;
        }

        assert_eq!(actual_l, expected_l, "stereo left output parity mismatch");
        assert_eq!(actual_r, expected_r, "stereo right output parity mismatch");
        assert_eq!(stereo_l, single_l, "stereo left state parity mismatch");
        assert_eq!(stereo_r, single_r, "stereo right state parity mismatch");
    }

    #[test]
    fn shape_all_linear_speculative_matches_exact_across_active_quiet_and_zero_crossings() {
        type UpChunk = [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK];
        let cases: &[(&str, f64, f64, usize, UpChunk)] = &[
            (
                "active_non_quiet_fast_path",
                8.0,
                0.125,
                19,
                std::array::from_fn(|i| {
                    std::array::from_fn(|p| {
                        let s = ((i * 8 + p) as f32 + 1.0) * 0.001;
                        if (i + p) % 2 == 0 { s } else { -s - 0.0003 }
                    })
                }),
            ),
            (
                "exact_zero_crossing_triggers_replay",
                8.0,
                0.25,
                11,
                std::array::from_fn(|i| {
                    std::array::from_fn(|p| {
                        if i == 3 && p == 4 {
                            0.03125
                        } else if i == 3 && p == 5 {
                            -0.03125
                        } else {
                            0.02 + (p as f32) * 0.001
                        }
                    })
                }),
            ),
            (
                "sub_quiet_and_signed_zero_triggers_replay",
                8.0,
                -0.0,
                9,
                std::array::from_fn(|i| {
                    std::array::from_fn(|p| match (i, p) {
                        (0, 0) => -0.0,
                        (1, 2) => 1.0e-22,
                        (2, 5) => -9.9e-22,
                        (4, 7) => crate::denormal::QUIET_FLOOR_F32 * 0.125,
                        _ => 0.01 * ((i + p + 1) as f32),
                    })
                }),
            ),
            (
                "zero_scale_guard_falls_back_cleanly",
                0.0,
                0.1,
                8,
                [[0.05; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
            ),
        ];

        for &(label, scale, prev_init, n, ref up_buf) in cases {
            let mut spec_prev = prev_init;
            let mut exact_prev = prev_init;
            let mut spec_phase = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];
            let mut exact_phase = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];

            let max_up = up_buf[..n]
                .as_flattened()
                .iter()
                .fold(0.0_f32, |acc, &v| acc.max(v.abs()));
            shape_all_linear_to_phase_buf(
                up_buf,
                n,
                scale,
                max_up,
                &mut spec_prev,
                &mut spec_phase,
            );
            shape_all_linear_to_phase_buf_exact(
                up_buf,
                n,
                scale,
                &mut exact_prev,
                &mut exact_phase,
            );

            assert_eq!(
                spec_prev.to_bits(),
                exact_prev.to_bits(),
                "{label}: prev mismatch"
            );
            for p in 0..OVERSAMPLE_8X_FACTOR {
                for r in 0..PHASE_ROWS {
                    assert_eq!(
                        spec_phase[p][r].to_bits(),
                        exact_phase[p][r].to_bits(),
                        "{label}: phase[{p}][{r}] mismatch"
                    );
                }
            }
        }
    }

    #[test]
    fn adaa_tile_block4_small_delta_mask_and_patching_match_scalar_bit_for_bit() {
        let shaper = TanhShaper;
        let row_start = PHASE_PAD + PHASE_HIST;
        for target_mask in 0_u8..16 {
            let mut driven = [0.0_f64; 1 + ADAA_TILE_SAMPLES];
            let mut ad = [0.0_f64; 1 + ADAA_TILE_SAMPLES];
            for (i, slot) in driven.iter_mut().enumerate() {
                *slot = 0.03 * (i as f64) * if i % 2 == 0 { 1.0 } else { -1.0 } + 0.17;
            }
            for b in 0..4 {
                if (target_mask & (1_u8 << b)) != 0 {
                    let idx = b * 32 + b * 7 + 3;
                    driven[idx + 1] = driven[idx] + 1.0e-7;
                }
            }
            for (dst, &d) in ad.iter_mut().zip(&driven) {
                *dst = shaper.antiderivative(d);
            }

            let mut phase_buf = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];
            let mask = adaa_tile_block4_to_phase_buf(&driven, &ad, 4, &mut phase_buf, row_start);
            assert_eq!(mask, target_mask, "small_mask mismatch");
            if mask != 0 {
                patch_adaa_small_deltas_to_phase_cold(
                    &shaper,
                    &driven,
                    4,
                    mask,
                    &mut phase_buf,
                    row_start,
                );
            }

            for f in 0..ADAA_TILE_FRAMES {
                for (p, row) in phase_buf.iter().enumerate() {
                    let idx = f * OVERSAMPLE_8X_FACTOR + p;
                    let expected = flush_quiet(adaa_step(
                        &shaper,
                        driven[idx + 1],
                        ad[idx + 1],
                        driven[idx],
                        ad[idx],
                    )) as f32;
                    assert_eq!(
                        row[row_start + f].to_bits(),
                        expected.to_bits(),
                        "mask={target_mask:#06b} f={f} p={p}"
                    );
                }
            }
        }
    }
}
