//! Linear-region 8x oversampled shaping kernels for [`crate::oversampling::Oversampler8x`].

use super::{
    OVERSAMPLE_8X_FACTOR, OVERSAMPLE_BLOCK_CHUNK, PHASE_HIST, PHASE_PAD, PHASE_ROWS,
    write_phase_block4, write_phase_row,
};
use crate::denormal::flush_quiet;

/// Exact flushing fallback for [`shape_all_linear_to_phase_buf`] when any
/// oversampled sample or midpoint falls below [`crate::denormal::QUIET_FLOOR`].
#[cold]
#[inline(never)]
pub(in crate::oversampling) fn shape_all_linear_to_phase_buf_exact(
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
    const EXP_MASK_F32: u32 = 0x7f80_0000;

    let mut min_up_v = [u32::MAX; 4];
    let mut max_up_v = [0_u32; 4];
    let mut min_y_v = [u32::MAX; 4];
    let mut max_y_v = [0_u32; 4];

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
            let mut u_max = 0_u32;
            for j in 0..4 {
                let lo_b = up_lo[j].to_bits() & ABS_MASK_F32;
                let hi_b = up_hi[j].to_bits() & ABS_MASK_F32;
                u_min = u_min.min(lo_b.min(hi_b));
                u_max = u_max.max(lo_b.max(hi_b));
                h_lo[j] = up_lo[j] * half_scale;
                h_hi[j] = up_hi[j] * half_scale;
            }
            min_up_v[k] = min_up_v[k].min(u_min);
            max_up_v[k] = max_up_v[k].max(u_max);
            let prev_lo = [p_half, h_lo[0], h_lo[1], h_lo[2]];
            let prev_hi = [h_lo[3], h_hi[0], h_hi[1], h_hi[2]];
            p_half = h_hi[3];
            let mut o_lo = [0.0_f32; 4];
            let mut o_hi = [0.0_f32; 4];
            let mut y_min = u32::MAX;
            let mut y_max = 0_u32;
            for j in 0..4 {
                o_lo[j] = h_lo[j] + prev_lo[j];
                o_hi[j] = h_hi[j] + prev_hi[j];
                let lo_b = o_lo[j].to_bits() & ABS_MASK_F32;
                let hi_b = o_hi[j].to_bits() & ABS_MASK_F32;
                y_min = y_min.min(lo_b.min(hi_b));
                y_max = y_max.max(lo_b.max(hi_b));
            }
            min_y_v[k] = min_y_v[k].min(y_min);
            max_y_v[k] = max_y_v[k].max(y_max);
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
    let mut max_up = max_up_v[0]
        .max(max_up_v[1])
        .max(max_up_v[2].max(max_up_v[3]));
    let mut min_y = min_y_v[0].min(min_y_v[1]).min(min_y_v[2].min(min_y_v[3]));
    let mut max_y = max_y_v[0].max(max_y_v[1]).max(max_y_v[2].max(max_y_v[3]));
    while i < n {
        let up = up_buf[i];
        let mut h = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let ub = up[p].to_bits() & ABS_MASK_F32;
            min_up = min_up.min(ub);
            max_up = max_up.max(ub);
            h[p] = up[p] * half_scale;
        }
        let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
        let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let v = h[p] + prev_h[p];
            let yb = v.to_bits() & ABS_MASK_F32;
            min_y = min_y.min(yb);
            max_y = max_y.max(yb);
            out[p] = v;
        }
        write_phase_row(phase_buf, PHASE_PAD + PHASE_HIST + i, out);
        p_half = h[OVERSAMPLE_8X_FACTOR - 1];
        i += 1;
    }

    if min_up >= up_floor_bits
        && max_up < EXP_MASK_F32
        && min_y >= y_floor_bits
        && max_y < EXP_MASK_F32
    {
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
pub(in crate::oversampling) fn shape_all_linear_to_phase_buf(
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

    const EXP_MASK_F32: u32 = 0x7f80_0000;
    let mut min_up_bits = [u32::MAX; OVERSAMPLE_8X_FACTOR];
    let mut max_up_bits = [0_u32; OVERSAMPLE_8X_FACTOR];
    let mut min_y_bits = [u32::MAX; OVERSAMPLE_8X_FACTOR];
    let mut max_y_bits = [0_u32; OVERSAMPLE_8X_FACTOR];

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
                max_up_bits[p] = max_up_bits[p].max(ub);
                h[p] = f64::from(up[p]) * half_scale;
            }
            let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
            let dst = &mut y[k];
            for p in 0..OVERSAMPLE_8X_FACTOR {
                let out = (h[p] + prev_h[p]) as f32;
                let yb = out.to_bits() & ABS_MASK_F32;
                min_y_bits[p] = min_y_bits[p].min(yb);
                max_y_bits[p] = max_y_bits[p].max(yb);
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
            max_up_bits[p] = max_up_bits[p].max(ub);
            h[p] = f64::from(up[p]) * half_scale;
        }
        let prev_h = [p_half, h[0], h[1], h[2], h[3], h[4], h[5], h[6]];
        let mut out = [0.0_f32; OVERSAMPLE_8X_FACTOR];
        for p in 0..OVERSAMPLE_8X_FACTOR {
            let v = (h[p] + prev_h[p]) as f32;
            let yb = v.to_bits() & ABS_MASK_F32;
            min_y_bits[p] = min_y_bits[p].min(yb);
            max_y_bits[p] = max_y_bits[p].max(yb);
            out[p] = v;
        }
        write_phase_row(phase_buf, PHASE_PAD + PHASE_HIST + i, out);
        p_half = h[OVERSAMPLE_8X_FACTOR - 1];
        i += 1;
    }

    let min_up = min_up_bits.into_iter().reduce(u32::min).unwrap_or(0);
    let max_up = max_up_bits.into_iter().reduce(u32::max).unwrap_or(0);
    let min_y = min_y_bits.into_iter().reduce(u32::min).unwrap_or(0);
    let max_y = max_y_bits.into_iter().reduce(u32::max).unwrap_or(0);

    if min_up >= up_floor_bits
        && max_up < EXP_MASK_F32
        && min_y >= Y_FLOOR_BITS
        && max_y < EXP_MASK_F32
    {
        *prev = p_half * 2.0;
    } else {
        *prev = p_start;
        shape_all_linear_to_phase_buf_exact(up_buf, n, scale, prev, phase_buf);
    }
}
