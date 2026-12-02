//! Block/tile SIMD interpolation, ADAA shaping, and symmetric decimation
//! kernels for [`super::Oversampler8x`].

use super::{
    ADAA_EPSILON, AdaaShaper, HALF_TAPS, OVERSAMPLE_8X_FACTOR, OVERSAMPLE_8X_PHASE_TAPS,
    OVERSAMPLE_BLOCK_CHUNK, PHASE_HIST, PHASE_PAD, PHASE_ROWS, adaa_step,
};
use crate::denormal::flush_quiet;

/// Outlined fallback for an individual linear-region base frame inside a
/// clipping chunk, keeping the hot clipping loop free of extra register
/// pressure while preserving bit-exact parity with `process_sample`.
#[cold]
#[inline(never)]
pub(super) fn shape_linear_frame_8_cold(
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
pub(super) fn shape_adaa_fallback_8_cold<S: AdaaShaper>(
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
pub(super) fn max_abs_frame_8(prev: f64, driven: &[f64; OVERSAMPLE_8X_FACTOR]) -> f64 {
    let mut m = [driven[0].abs(), driven[1].abs()];
    for pair in driven[2..].chunks_exact(2) {
        m[0] = m[0].max(pair[0].abs());
        m[1] = m[1].max(pair[1].abs());
    }
    prev.abs().max(m[0].max(m[1]))
}

#[inline(always)]
pub(super) fn min_abs_delta_8(deltas: &[f64; OVERSAMPLE_8X_FACTOR]) -> f64 {
    let mut m = [deltas[0].abs(), deltas[1].abs()];
    for pair in deltas[2..].chunks_exact(2) {
        m[0] = m[0].min(pair[0].abs());
        m[1] = m[1].min(pair[1].abs());
    }
    m[0].min(m[1])
}

pub(super) const ADAA_TILE_FRAMES: usize = 16;
pub(super) const ADAA_TILE_SAMPLES: usize = ADAA_TILE_FRAMES * OVERSAMPLE_8X_FACTOR;

/// Reusable stack scratch shared across all chunks within a single
/// `process_block` or `process_stereo_block` call, amortizing stack zero-init
/// while keeping `Oversampler8x` itself compact for transaction copies.
pub(super) struct ChunkScratch {
    pub(super) in_buf: [f32; PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK],
    pub(super) phase_buf: [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
    pub(super) up_buf: [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
}

impl ChunkScratch {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            in_buf: [0.0; PHASE_HIST + OVERSAMPLE_BLOCK_CHUNK],
            phase_buf: [[0.0; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
            up_buf: [[0.0; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
        }
    }
}

/// Reusable stack scratch for `prefers_slice_antiderivative()` shapers only,
/// elided at compile time for non-slice shapers (e.g. `all_linear` overdrive).
pub(super) struct SliceTileScratch {
    /// Slot 0 holds `prev`; slots `1..=tile_samples` hold the scaled tile samples.
    pub(super) driven_buf: [f64; 1 + ADAA_TILE_SAMPLES],
    /// Slot 0 holds `prev_ad`; slots `1..=tile_samples` hold `antiderivative_slice`.
    pub(super) ad_buf: [f64; 1 + ADAA_TILE_SAMPLES],
    /// Reusable shifted-magnitude scratch for `fast_ln_cosh_f64_shifted_slice_with_scratch`.
    pub(super) abs_buf: [f64; ADAA_TILE_SAMPLES],
}

impl SliceTileScratch {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            driven_buf: [0.0; 1 + ADAA_TILE_SAMPLES],
            ad_buf: [0.0; 1 + ADAA_TILE_SAMPLES],
            abs_buf: [0.0; ADAA_TILE_SAMPLES],
        }
    }
}

/// Caller-owned reusable scratch workspace for [`super::Oversampler8x`] block
/// processing. Allocating once on control (outside transactional DSP history)
/// eliminates per-block stack zero-initialization (`bzero`) across every
/// oversampled audio block and ADAA tile.
pub struct Oversample8xScratch {
    pub(super) chunk: ChunkScratch,
    pub(super) tile: SliceTileScratch,
}

impl Default for Oversample8xScratch {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Oversample8xScratch {
    #[inline]
    pub fn new() -> Self {
        Self {
            chunk: ChunkScratch::new(),
            tile: SliceTileScratch::new(),
        }
    }
}

#[inline(never)]
pub(super) fn scale_up_tile_to_driven(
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
pub(super) fn patch_adaa_small_deltas_to_phase_cold<S: AdaaShaper>(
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
pub(super) fn adaa_tile_block4_to_phase_buf(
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
pub(super) fn finish_adaa_frame_8<S: AdaaShaper>(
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
pub(super) fn write_phase_row(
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
pub(super) fn write_phase_block4(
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
pub(super) fn shape_all_linear_to_phase_buf_exact(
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

/// Pure `f32x4` NEON speculative kernel for [`shape_all_linear_to_phase_buf`]
/// when `half_scale` is an exact power of two (`drive = 1.0`, `2.0`, `0.5`, ...).
///
/// Multiplication by an exact power of two adds only to the IEEE-754 exponent
/// without rounding, and by the Boldo-Melquiond theorem (`53 >= 2 * 24 + 2`)
/// adding two normal `f32` values in `f64` and narrowing once to `f32` is
/// bit-identical (`to_bits()`) to native `f32` addition. Returns `Some(p_half)`
/// when every `|up|` and `|y|` stayed above the quiet floor, or `None` to
/// trigger exact replay.
#[inline(always)]
fn transpose_4x4_f32(r0: [f32; 4], r1: [f32; 4], r2: [f32; 4], r3: [f32; 4]) -> [[f32; 4]; 4] {
    let a0 = [r0[0], r1[0], r0[2], r1[2]];
    let a1 = [r0[1], r1[1], r0[3], r1[3]];
    let a2 = [r2[0], r3[0], r2[2], r3[2]];
    let a3 = [r2[1], r3[1], r2[3], r3[3]];
    [
        [a0[0], a0[1], a2[0], a2[1]],
        [a1[0], a1[1], a3[0], a3[1]],
        [a0[2], a0[3], a2[2], a2[3]],
        [a1[2], a1[3], a3[2], a3[3]],
    ]
}

#[inline(never)]
fn shape_all_linear_to_phase_buf_pow2_f32(
    up_buf: &[[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
    n: usize,
    half_scale: f32,
    up_floor_bits: u32,
    y_floor_bits: u32,
    mut p_half: f32,
    phase_buf: &mut [[f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR],
) -> Option<f64> {
    const ABS_MASK_F32: u32 = 0x7fff_ffff;

    let mut min_up_v = [u32::MAX; 4];
    let mut min_y_v = [u32::MAX; 4];

    let mut i = 0;
    while i + 4 <= n {
        let mut y_lo = [[0.0_f32; 4]; 4];
        let mut y_hi = [[0.0_f32; 4]; 4];
        for k in 0..4 {
            let up = up_buf[i + k];
            let up_lo = [up[0], up[1], up[2], up[3]];
            let up_hi = [up[4], up[5], up[6], up[7]];
            let mut h_lo = [0.0_f32; 4];
            let mut h_hi = [0.0_f32; 4];
            let mut u_min = u32::MAX;
            for j in 0..4 {
                u_min = u_min.min(
                    (up_lo[j].to_bits() & ABS_MASK_F32).min(up_hi[j].to_bits() & ABS_MASK_F32),
                );
                h_lo[j] = up_lo[j] * half_scale;
                h_hi[j] = up_hi[j] * half_scale;
            }
            min_up_v[k] = min_up_v[k].min(u_min);
            let prev_lo = [p_half, h_lo[0], h_lo[1], h_lo[2]];
            let prev_hi = [h_lo[3], h_hi[0], h_hi[1], h_hi[2]];
            p_half = h_hi[3];
            let mut o_lo = [0.0_f32; 4];
            let mut o_hi = [0.0_f32; 4];
            let mut y_min = u32::MAX;
            for j in 0..4 {
                o_lo[j] = h_lo[j] + prev_lo[j];
                o_hi[j] = h_hi[j] + prev_hi[j];
                y_min = y_min
                    .min((o_lo[j].to_bits() & ABS_MASK_F32).min(o_hi[j].to_bits() & ABS_MASK_F32));
            }
            min_y_v[k] = min_y_v[k].min(y_min);
            y_lo[k] = o_lo;
            y_hi[k] = o_hi;
        }

        let t_lo = transpose_4x4_f32(y_lo[0], y_lo[1], y_lo[2], y_lo[3]);
        let t_hi = transpose_4x4_f32(y_hi[0], y_hi[1], y_hi[2], y_hi[3]);
        let row = PHASE_PAD + PHASE_HIST + i;
        let [p0, p1, p2, p3, p4, p5, p6, p7] = phase_buf;
        p0[row..row + 4].copy_from_slice(&t_lo[0]);
        p1[row..row + 4].copy_from_slice(&t_lo[1]);
        p2[row..row + 4].copy_from_slice(&t_lo[2]);
        p3[row..row + 4].copy_from_slice(&t_lo[3]);
        p4[row..row + 4].copy_from_slice(&t_hi[0]);
        p5[row..row + 4].copy_from_slice(&t_hi[1]);
        p6[row..row + 4].copy_from_slice(&t_hi[2]);
        p7[row..row + 4].copy_from_slice(&t_hi[3]);
        i += 4;
    }

    let mut min_up = min_up_v[0]
        .min(min_up_v[1])
        .min(min_up_v[2].min(min_up_v[3]));
    let mut min_y = min_y_v[0].min(min_y_v[1]).min(min_y_v[2].min(min_y_v[3]));
    while i < n {
        let up = up_buf[i];
        let mut h = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            min_up = min_up.min(up[p].to_bits() & ABS_MASK_F32);
            h[p] = up[p] * half_scale;
        }
        let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
        let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let v = h[p] + prev_h[p];
            min_y = min_y.min(v.to_bits() & ABS_MASK_F32);
            out[p] = v;
        }
        write_phase_row(phase_buf, PHASE_PAD + PHASE_HIST + i, out);
        p_half = h[OVERSAMPLE_8X_FACTOR - 1];
        i += 1;
    }

    if min_up >= up_floor_bits && min_y >= y_floor_bits {
        Some(f64::from(p_half) * 2.0)
    } else {
        None
    }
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
pub(super) fn shape_all_linear_to_phase_buf(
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

    let half_scale_f32 = half_scale as f32;
    let p_half_f32 = (p_start * 0.5) as f32;
    let is_pow2_f32 = (half_scale.to_bits() & 0x000f_ffff_ffff_ffff) == 0
        && f64::from(half_scale_f32) == half_scale
        && (1e-12..=1e12).contains(&half_scale)
        && max_up < f32::MAX * 0.25
        && f64::from(p_half_f32) == p_start * 0.5;
    if is_pow2_f32 {
        if let Some(next_prev) = shape_all_linear_to_phase_buf_pow2_f32(
            up_buf,
            n,
            half_scale_f32,
            up_floor_bits,
            Y_FLOOR_BITS,
            p_half_f32,
            phase_buf,
        ) {
            *prev = next_prev;
        } else {
            *prev = p_start;
            shape_all_linear_to_phase_buf_exact(up_buf, n, scale, prev, phase_buf);
        }
        return;
    }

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
pub(super) fn interpolate_8x_chunk<const TRACK_MAX: bool>(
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
pub(super) fn decimate_8x_chunk(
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
