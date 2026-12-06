//! Outlined slice-level `ln(cosh(x))` and shifted `ln(cosh(x + bias))` kernels.

use super::{fast_exp_neg_f64, fast_ln_cosh_f64, fast_ln_cosh_small_f64};

/// Computes `(min_hi32, max_hi32)` over the top 32 bits of `|x|` (`bit 31 = 0`).
/// Using `u32` lets ARM64 lower the reduction to `uzp2.4s` + `umin.4s` /
/// `umax.4s` instead of `cmhi.2d` + `bit.16b` while staying exact for `Inf`/`NaN`
/// (`>= 0x7ff0_0000`) and sound at `0.25` (`0x3fd0_0000`) / `18.0` (`0x4032_0000`).
#[inline(always)]
fn abs_hi32_range_slice(xs: &[f64]) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = (x.abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn abs_hi32_range_32(xs: &[f64; 32]) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = (x.abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn fast_ln1p_cosh_finish_f64(a: f64, y: f64) -> f64 {
    let t = y / (2.0 + y);
    let t2 = t * t;
    let ln1p_y = 2.0
        * t
        * (1.0
            + t2 * (1.0 / 3.0
                + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0 + t2 * (1.0 / 11.0))))));
    a + ln1p_y - std::f64::consts::LN_2
}

#[inline(never)]
fn fast_exp_neg_abs_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * x.abs());
    }
}

#[inline(never)]
fn fast_exp_neg_clamped_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * x.abs().clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_finish_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln1p_cosh_finish_f64(x.abs(), *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_small_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_small_f64(x.abs());
    }
}

#[inline(never)]
fn fast_ln_cosh_blend_small_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = x.abs();
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_large_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = x.abs() - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_blend_large_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = x.abs();
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonfinite_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_f64(x);
    }
}

#[inline(never)]
fn fast_exp_neg_shifted_abs_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * (x + bias).abs());
    }
}

#[inline(never)]
fn fast_exp_neg_shifted_clamped_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * (x + bias).abs().clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_shifted_finish_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln1p_cosh_finish_f64((x + bias).abs(), *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_shifted_small_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_small_f64((x + bias).abs());
    }
}

#[inline(never)]
fn fast_ln_cosh_shifted_blend_small_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_large_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = (x + bias).abs() - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_blend_large_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_nonfinite_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_f64(x + bias);
    }
}

const EXP_MASK_HI: u32 = (0x7ff0_0000_0000_0000_u64 >> 32) as u32;
const SMALL_LIMIT_HI: u32 = (0.25_f64.to_bits() >> 32) as u32;
const LARGE_LIMIT_HI: u32 = (18.0_f64.to_bits() >> 32) as u32;

const CLASS_SMALL: u8 = 0;
const CLASS_LARGE: u8 = 1;
const CLASS_MID: u8 = 2;
const CLASS_MIXED_SMALL: u8 = 3;
const CLASS_MIXED_LARGE: u8 = 4;
const CLASS_MIXED_BOTH: u8 = 5;

#[inline(always)]
fn classify_hi32_range(min_hi: u32, max_hi: u32) -> u8 {
    if max_hi < SMALL_LIMIT_HI {
        CLASS_SMALL
    } else if min_hi >= LARGE_LIMIT_HI {
        CLASS_LARGE
    } else if min_hi > SMALL_LIMIT_HI && max_hi < LARGE_LIMIT_HI {
        CLASS_MID
    } else if min_hi <= SMALL_LIMIT_HI && max_hi >= LARGE_LIMIT_HI {
        CLASS_MIXED_BOTH
    } else if min_hi <= SMALL_LIMIT_HI {
        CLASS_MIXED_SMALL
    } else {
        CLASS_MIXED_LARGE
    }
}

#[inline(always)]
fn eval_ln_cosh_class(xs: &[f64], out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_small_slice(xs, out),
        CLASS_LARGE => fast_ln_cosh_large_slice(xs, out),
        CLASS_MID => {
            fast_exp_neg_abs_slice(xs, out);
            fast_ln1p_cosh_finish_slice(xs, out);
        }
        _ => {
            fast_exp_neg_clamped_slice(xs, out);
            fast_ln1p_cosh_finish_slice(xs, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_blend_small_slice(xs, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_blend_large_slice(xs, out);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_f64_slice_general(xs: &[f64], out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    let n = xs.len();
    let (min_hi, max_hi) = abs_hi32_range_slice(xs);
    if max_hi >= EXP_MASK_HI {
        fast_ln_cosh_nonfinite_slice(xs, out);
        return;
    }
    let whole_cls = classify_hi32_range(min_hi, max_hi);
    if whole_cls <= CLASS_MID || n <= SUB_TILE {
        eval_ln_cosh_class(xs, out, whole_cls);
        return;
    }
    let mut off = 0;
    while off < n {
        let len = (n - off).min(SUB_TILE);
        let sub_x = &xs[off..off + len];
        let sub_out = &mut out[off..off + len];
        let (s_min, s_max) = abs_hi32_range_slice(sub_x);
        eval_ln_cosh_class(sub_x, sub_out, classify_hi32_range(s_min, s_max));
        off += len;
    }
}

/// Outlined slice-level [`fast_ln_cosh_f64`] that splits `exp(-2|x|)` and
/// `ln(1 + y)` into separate register-resident passes (zero NEON register
/// spills, single-pass `u32` sub-tile classification with adjacent same-class
/// coalescing) while preserving exact bitwise (`to_bits()`) parity with scalar
/// [`fast_ln_cosh_f64`] for all inputs.
#[inline(never)]
pub fn fast_ln_cosh_f64_slice(xs: &[f64], out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    const TRACKED_TILES: usize = 4;

    let n = xs.len().min(out.len());
    let xs = &xs[..n];
    let out = &mut out[..n];
    if n == 0 {
        return;
    }

    if let Ok(tile128) = <&[f64; SUB_TILE * TRACKED_TILES]>::try_from(xs) {
        let (chunks, _) = tile128.as_chunks::<SUB_TILE>();
        let mut classes = [0_u8; TRACKED_TILES];
        let mut any_max = 0_u32;
        for i in 0..TRACKED_TILES {
            let (s_min, s_max) = abs_hi32_range_32(&chunks[i]);
            any_max = any_max.max(s_max);
            classes[i] = classify_hi32_range(s_min, s_max);
        }
        if any_max >= EXP_MASK_HI {
            fast_ln_cosh_nonfinite_slice(xs, out);
            return;
        }
        if classes[0] == classes[1] && classes[1] == classes[2] && classes[2] == classes[3] {
            eval_ln_cosh_class(xs, out, classes[0]);
            return;
        }
        let mut t = 0;
        while t < TRACKED_TILES {
            let cls = classes[t];
            let mut end_t = t + 1;
            while end_t < TRACKED_TILES && classes[end_t] == cls {
                end_t += 1;
            }
            let start = t * SUB_TILE;
            let end = end_t * SUB_TILE;
            eval_ln_cosh_class(&xs[start..end], &mut out[start..end], cls);
            t = end_t;
        }
        return;
    }

    fast_ln_cosh_f64_slice_general(xs, out);
}

#[inline(never)]
fn fast_exp_neg_nonneg_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_exp_neg_f64(-2.0 * a);
    }
}

#[inline(never)]
fn fast_exp_neg_nonneg_clamped_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_exp_neg_f64(-2.0 * a.clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_nonneg_finish_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_ln1p_cosh_finish_f64(a, *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_nonneg_small_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_ln_cosh_small_f64(a);
    }
}

#[inline(never)]
fn fast_ln_cosh_nonneg_blend_small_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonneg_large_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = a - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonneg_blend_large_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[inline(always)]
fn eval_ln_cosh_nonneg_class(abs_xs: &[f64], out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_nonneg_small_slice(abs_xs, out),
        CLASS_LARGE => fast_ln_cosh_nonneg_large_slice(abs_xs, out),
        CLASS_MID => {
            fast_exp_neg_nonneg_slice(abs_xs, out);
            fast_ln1p_cosh_nonneg_finish_slice(abs_xs, out);
        }
        _ => {
            fast_exp_neg_nonneg_clamped_slice(abs_xs, out);
            fast_ln1p_cosh_nonneg_finish_slice(abs_xs, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_nonneg_blend_small_slice(abs_xs, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_nonneg_blend_large_slice(abs_xs, out);
            }
        }
    }
}

#[inline(always)]
fn fill_abs_and_hi32_range_shifted_32(
    xs: &[f64; 32],
    bias: f64,
    abs_dst: &mut [f64; 32],
) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for (dst, &x) in abs_dst.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        *dst = a;
        let hi = (a.to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn abs_hi32_range_shifted_slice(xs: &[f64], bias: f64) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = ((x + bias).abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn eval_ln_cosh_shifted_class(xs: &[f64], bias: f64, out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_shifted_small_slice(xs, bias, out),
        CLASS_LARGE => fast_ln_cosh_shifted_large_slice(xs, bias, out),
        CLASS_MID => {
            fast_exp_neg_shifted_abs_slice(xs, bias, out);
            fast_ln1p_cosh_shifted_finish_slice(xs, bias, out);
        }
        _ => {
            fast_exp_neg_shifted_clamped_slice(xs, bias, out);
            fast_ln1p_cosh_shifted_finish_slice(xs, bias, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_shifted_blend_small_slice(xs, bias, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_shifted_blend_large_slice(xs, bias, out);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_f64_shifted_slice_general(xs: &[f64], bias: f64, out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    let n = xs.len();
    let (min_hi, max_hi) = abs_hi32_range_shifted_slice(xs, bias);
    if max_hi >= EXP_MASK_HI {
        fast_ln_cosh_shifted_nonfinite_slice(xs, bias, out);
        return;
    }
    let whole_cls = classify_hi32_range(min_hi, max_hi);
    if whole_cls <= CLASS_MID || n <= SUB_TILE {
        eval_ln_cosh_shifted_class(xs, bias, out, whole_cls);
        return;
    }
    let mut off = 0;
    while off < n {
        let len = (n - off).min(SUB_TILE);
        let sub_x = &xs[off..off + len];
        let sub_out = &mut out[off..off + len];
        let (s_min, s_max) = abs_hi32_range_shifted_slice(sub_x, bias);
        eval_ln_cosh_shifted_class(sub_x, bias, sub_out, classify_hi32_range(s_min, s_max));
        off += len;
    }
}

/// Outlined slice-level [`fast_ln_cosh_f64`]`(x + bias)` using a caller-owned
/// 128-sample scratch buffer to avoid per-tile stack zero-initialization on
/// `n == 128` ADAA tiles (`Overdrive`, `BassShaper`).
#[inline(never)]
pub fn fast_ln_cosh_f64_shifted_slice_with_scratch(
    xs: &[f64],
    bias: f64,
    out: &mut [f64],
    abs_buf: &mut [f64; 128],
) {
    const SUB_TILE: usize = 32;
    const TRACKED_TILES: usize = 4;

    let n = xs.len().min(out.len());
    let xs = &xs[..n];
    let out = &mut out[..n];
    if n == 0 {
        return;
    }

    if let Ok(tile128) = <&[f64; SUB_TILE * TRACKED_TILES]>::try_from(xs) {
        let (chunks, _) = tile128.as_chunks::<SUB_TILE>();
        let (abs_chunks, _) = abs_buf.as_chunks_mut::<SUB_TILE>();
        let mut classes = [0_u8; TRACKED_TILES];
        let mut any_max = 0_u32;
        for i in 0..TRACKED_TILES {
            let (s_min, s_max) =
                fill_abs_and_hi32_range_shifted_32(&chunks[i], bias, &mut abs_chunks[i]);
            any_max = any_max.max(s_max);
            classes[i] = classify_hi32_range(s_min, s_max);
        }
        if any_max >= EXP_MASK_HI {
            fast_ln_cosh_shifted_nonfinite_slice(xs, bias, out);
            return;
        }
        if classes[0] == classes[1] && classes[1] == classes[2] && classes[2] == classes[3] {
            eval_ln_cosh_nonneg_class(abs_buf, out, classes[0]);
            return;
        }
        let mut t = 0;
        while t < TRACKED_TILES {
            let cls = classes[t];
            let mut end_t = t + 1;
            while end_t < TRACKED_TILES && classes[end_t] == cls {
                end_t += 1;
            }
            let start = t * SUB_TILE;
            let end = end_t * SUB_TILE;
            eval_ln_cosh_nonneg_class(&abs_buf[start..end], &mut out[start..end], cls);
            t = end_t;
        }
        return;
    }

    fast_ln_cosh_f64_shifted_slice_general(xs, bias, out);
}

/// Outlined slice-level [`fast_ln_cosh_f64`]`(x + bias)` avoiding temporary
/// shifted buffers for asymmetric shapers (`Overdrive`, `BassShaper`).
#[inline(never)]
pub fn fast_ln_cosh_f64_shifted_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    let mut abs_buf = [0.0_f64; 128];
    fast_ln_cosh_f64_shifted_slice_with_scratch(xs, bias, out, &mut abs_buf);
}
