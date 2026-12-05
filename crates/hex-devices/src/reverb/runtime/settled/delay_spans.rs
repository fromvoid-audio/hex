//! Fixed and modulated delay-line span read/write helpers for settled Reverb.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct FixedScaledTap {
    pub(super) cur_start: usize,
    pub(super) whole: usize,
    pub(super) frac: f32,
    pub(super) weight: f32,
    pub(super) n: usize,
}

#[derive(Clone, Copy)]
struct ModulatedTapWrap {
    cur_start: usize,
    weight: f32,
    n: usize,
}

#[derive(Clone, Copy)]
struct ModulatedTapVaryingParams {
    cur_start: usize,
    in_max: f32,
    tap_cos: f32,
    tap_sin: f32,
    spin_scale: f32,
    predelay: f32,
    early_base: f32,
    weight: f32,
    n: usize,
}

#[derive(Clone, Copy)]
pub(super) struct ModulatedTapParams {
    pub(super) cur_start: usize,
    pub(super) in_max: f32,
    pub(super) sin_bounds: (f32, f32),
    pub(super) cos_bounds: (f32, f32),
    pub(super) tap_cos: f32,
    pub(super) tap_sin: f32,
    pub(super) spin_scale: f32,
    pub(super) predelay: f32,
    pub(super) early_base: f32,
    pub(super) weight: f32,
    pub(super) n: usize,
}

#[derive(Clone, Copy)]
struct ModulatedLineVaryingParams {
    cur_start: usize,
    line_max: f32,
    tap_cos: f32,
    tap_sin: f32,
    chorus_depth: f32,
    line_base: f32,
    n: usize,
}

#[derive(Clone, Copy)]
pub(super) struct ModulatedLineParams {
    pub(super) cur_start: usize,
    pub(super) line_max: f32,
    pub(super) sin_bounds: (f32, f32),
    pub(super) cos_bounds: (f32, f32),
    pub(super) tap_cos: f32,
    pub(super) tap_sin: f32,
    pub(super) chorus_depth: f32,
    pub(super) line_base: f32,
    pub(super) n: usize,
}

#[cold]
#[inline(never)]
fn read_fixed_span_wrap(
    buf: &[f32],
    cur_start: usize,
    whole: usize,
    frac: f32,
    out: &mut [f32; CHUNK],
    n: usize,
) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut cur = cur_start;
    for slot in &mut out[..n] {
        *slot = read_slice_mature_precomputed(buf, cur, whole, frac);
        let next = cur + 1;
        cur = if next == len { 0 } else { next };
    }
}

#[inline(always)]
pub(super) fn read_fixed_span(
    buf: &[f32],
    cur_start: usize,
    whole: usize,
    frac: f32,
    out: &mut [f32; CHUNK],
    n: usize,
) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let start_a = if cur_start >= whole {
        cur_start - whole
    } else {
        cur_start + len - whole
    };
    if start_a >= 1 && start_a + n <= len {
        let newer = &buf[start_a..start_a + n];
        let older = &buf[start_a - 1..start_a - 1 + n];
        for k in 0..n {
            out[k] = newer[k] + frac * (older[k] - newer[k]);
        }
    } else {
        read_fixed_span_wrap(buf, cur_start, whole, frac, out, n);
    }
}

#[cold]
#[inline(never)]
fn read_fixed_span_scaled_wrap<const INIT: bool>(
    buf: &[f32],
    tap: FixedScaledTap,
    acc: &mut [f32; CHUNK],
) {
    let len = buf.len();
    let n = tap.n.min(CHUNK);
    let mut cur = tap.cur_start;
    for slot in &mut acc[..n] {
        let term = read_slice_mature_precomputed(buf, cur, tap.whole, tap.frac) * tap.weight;
        if INIT {
            *slot = term;
        } else {
            *slot += term;
        }
        let next = cur + 1;
        cur = if next == len { 0 } else { next };
    }
}

#[inline(always)]
pub(super) fn read_fixed_span_scaled<const INIT: bool>(
    buf: &[f32],
    tap: FixedScaledTap,
    acc: &mut [f32; CHUNK],
) {
    let len = buf.len();
    let n = tap.n.min(CHUNK);
    let start_a = if tap.cur_start >= tap.whole {
        tap.cur_start - tap.whole
    } else {
        tap.cur_start + len - tap.whole
    };
    if start_a >= 1 && start_a + n <= len {
        let newer = &buf[start_a..start_a + n];
        let older = &buf[start_a - 1..start_a - 1 + n];
        if INIT {
            for k in 0..n {
                acc[k] = (newer[k] + tap.frac * (older[k] - newer[k])) * tap.weight;
            }
        } else {
            for k in 0..n {
                acc[k] += (newer[k] + tap.frac * (older[k] - newer[k])) * tap.weight;
            }
        }
    } else {
        read_fixed_span_scaled_wrap::<INIT>(buf, tap, acc);
    }
}

#[inline(never)]
pub(super) fn push_span_cleaned(buf: &mut [f32], cursor: &mut usize, src: &[f32; CHUNK], n: usize) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let c = *cursor;
    let first = n.min(len - c);
    for (dst, &val) in buf[c..c + first].iter_mut().zip(&src[..first]) {
        *dst = clean(val);
    }
    let rest = n - first;
    if rest > 0 {
        for (dst, &val) in buf[..rest].iter_mut().zip(&src[first..n]) {
            *dst = clean(val);
        }
        *cursor = rest;
    } else {
        let next = c + first;
        *cursor = if next == len { 0 } else { next };
    }
}

#[cold]
#[inline(never)]
fn read_modulated_tap_wrap<const INIT: bool>(
    buf: &[f32],
    wrap: ModulatedTapWrap,
    whole: &[u32; CHUNK],
    frac: &[f32; CHUNK],
    acc: &mut [f32; CHUNK],
) {
    let len = buf.len();
    let n = wrap.n.min(CHUNK);
    let mut cur = wrap.cur_start;
    for k in 0..n {
        let term =
            read_slice_mature_precomputed(buf, cur, whole[k] as usize, frac[k]) * wrap.weight;
        if INIT {
            acc[k] = term;
        } else {
            acc[k] += term;
        }
        let next = cur + 1;
        cur = if next == len { 0 } else { next };
    }
}

#[inline(never)]
fn read_modulated_tap_varying<const INIT: bool>(
    buf: &[f32],
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    params: &ModulatedTapVaryingParams,
    acc: &mut [f32; CHUNK],
) {
    let ModulatedTapVaryingParams {
        cur_start,
        in_max,
        tap_cos,
        tap_sin,
        spin_scale,
        predelay,
        early_base,
        weight,
        n,
    } = *params;
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut whole = [0_u32; CHUNK];
    let mut frac = [0.0_f32; CHUNK];
    let mut w_min = u32::MAX;
    let mut w_max = 0_u32;
    for k in 0..n {
        let spin = (sin_arr[k] * tap_cos + cos_arr[k] * tap_sin) * spin_scale;
        let d = (predelay + (early_base + spin).max(0.0) + 1.0).clamp(1.0, in_max);
        let wf = d.floor();
        let w = wf as u32;
        whole[k] = w;
        frac[k] = d - wf;
        w_min = w_min.min(w);
        w_max = w_max.max(w);
    }
    let w0 = w_min as usize;
    let start_a = if cur_start >= w0 {
        cur_start - w0
    } else {
        cur_start + len - w0
    };
    if w_min == w_max && start_a >= 1 && start_a + n <= len {
        let newer = &buf[start_a..start_a + n];
        let older = &buf[start_a - 1..start_a - 1 + n];
        if INIT {
            for k in 0..n {
                acc[k] = (newer[k] + frac[k] * (older[k] - newer[k])) * weight;
            }
        } else {
            for k in 0..n {
                acc[k] += (newer[k] + frac[k] * (older[k] - newer[k])) * weight;
            }
        }
    } else if w_max == w_min.saturating_add(1) && start_a >= 2 && start_a + n <= len {
        let s0 = &buf[start_a..start_a + n];
        let s1 = &buf[start_a - 1..start_a - 1 + n];
        let s2 = &buf[start_a - 2..start_a - 2 + n];
        if INIT {
            for k in 0..n {
                let plus1 = whole[k] != w_min;
                let newer = if plus1 { s1[k] } else { s0[k] };
                let older = if plus1 { s2[k] } else { s1[k] };
                acc[k] = (newer + frac[k] * (older - newer)) * weight;
            }
        } else {
            for k in 0..n {
                let plus1 = whole[k] != w_min;
                let newer = if plus1 { s1[k] } else { s0[k] };
                let older = if plus1 { s2[k] } else { s1[k] };
                acc[k] += (newer + frac[k] * (older - newer)) * weight;
            }
        }
    } else {
        read_modulated_tap_wrap::<INIT>(
            buf,
            ModulatedTapWrap {
                cur_start,
                weight,
                n,
            },
            &whole,
            &frac,
            acc,
        );
    }
}

/// Reads a single spin-modulated early-reflection tap over `n <= CHUNK` frames.
///
/// Uses exact IEEE-754 monotone interval bounds `[d_lo, d_hi]` from the chunk's
/// `(sin, cos)` extrema. When `d_lo.floor() == d_hi.floor()` (~95% of chunks),
/// `d.floor()` is mathematically constant across all `n` frames, enabling a
/// single-pass 4-wide NEON loop with zero temporary `whole`/`frac` buffers and
/// zero per-sample `floor()`. Crossing/wrapping chunks delegate to the outlined
/// branchless 2-slice NEON / wrap fallback.
#[inline(always)]
pub(super) fn read_modulated_tap_span<const INIT: bool>(
    buf: &[f32],
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    params: ModulatedTapParams,
    acc: &mut [f32; CHUNK],
) {
    let ModulatedTapParams {
        cur_start,
        in_max,
        sin_bounds,
        cos_bounds,
        tap_cos,
        tap_sin,
        spin_scale,
        predelay,
        early_base,
        weight,
        n,
    } = params;
    let len = buf.len();
    let n = n.min(CHUNK);
    let (s_lo, s_hi) = if tap_cos >= 0.0 {
        (sin_bounds.0 * tap_cos, sin_bounds.1 * tap_cos)
    } else {
        (sin_bounds.1 * tap_cos, sin_bounds.0 * tap_cos)
    };
    let (c_lo, c_hi) = if tap_sin >= 0.0 {
        (cos_bounds.0 * tap_sin, cos_bounds.1 * tap_sin)
    } else {
        (cos_bounds.1 * tap_sin, cos_bounds.0 * tap_sin)
    };
    let raw_lo = early_base + (s_lo + c_lo) * spin_scale;
    let raw_hi = early_base + (s_hi + c_hi) * spin_scale;
    let d_lo = (predelay + raw_lo.max(0.0) + 1.0).clamp(1.0, in_max);
    let d_hi = (predelay + raw_hi.max(0.0) + 1.0).clamp(1.0, in_max);
    let wf_lo = d_lo.floor();
    let wf_hi = d_hi.floor();
    if wf_lo == wf_hi {
        let w0 = wf_lo as usize;
        let start_a = if cur_start >= w0 {
            cur_start - w0
        } else {
            cur_start + len - w0
        };
        if start_a >= 1 && start_a + n <= len {
            let newer = &buf[start_a..start_a + n];
            let older = &buf[start_a - 1..start_a - 1 + n];
            let unclamped = raw_lo >= 0.0
                && (predelay + raw_lo + 1.0) >= 1.0
                && (predelay + raw_hi + 1.0) <= in_max;
            if unclamped {
                if INIT {
                    for k in 0..n {
                        let spin = (sin_arr[k] * tap_cos + cos_arr[k] * tap_sin) * spin_scale;
                        let d = predelay + (early_base + spin) + 1.0;
                        let frac = d - wf_lo;
                        acc[k] = (newer[k] + frac * (older[k] - newer[k])) * weight;
                    }
                } else {
                    for k in 0..n {
                        let spin = (sin_arr[k] * tap_cos + cos_arr[k] * tap_sin) * spin_scale;
                        let d = predelay + (early_base + spin) + 1.0;
                        let frac = d - wf_lo;
                        acc[k] += (newer[k] + frac * (older[k] - newer[k])) * weight;
                    }
                }
            } else if INIT {
                for k in 0..n {
                    let spin = (sin_arr[k] * tap_cos + cos_arr[k] * tap_sin) * spin_scale;
                    let d = (predelay + (early_base + spin).max(0.0) + 1.0).clamp(1.0, in_max);
                    let frac = d - wf_lo;
                    acc[k] = (newer[k] + frac * (older[k] - newer[k])) * weight;
                }
            } else {
                for k in 0..n {
                    let spin = (sin_arr[k] * tap_cos + cos_arr[k] * tap_sin) * spin_scale;
                    let d = (predelay + (early_base + spin).max(0.0) + 1.0).clamp(1.0, in_max);
                    let frac = d - wf_lo;
                    acc[k] += (newer[k] + frac * (older[k] - newer[k])) * weight;
                }
            }
            return;
        }
    }
    read_modulated_tap_varying::<INIT>(
        buf,
        sin_arr,
        cos_arr,
        &ModulatedTapVaryingParams {
            cur_start,
            in_max,
            tap_cos,
            tap_sin,
            spin_scale,
            predelay,
            early_base,
            weight,
            n,
        },
        acc,
    );
}

#[cold]
#[inline(never)]
fn read_modulated_line_wrap(
    buf: &[f32],
    cur_start: usize,
    whole: &[u32; CHUNK],
    frac: &[f32; CHUNK],
    out: &mut [f32; CHUNK],
    n: usize,
) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut cur = cur_start;
    for k in 0..n {
        out[k] = read_slice_mature_precomputed(buf, cur, whole[k] as usize, frac[k]);
        let next = cur + 1;
        cur = if next == len { 0 } else { next };
    }
}

#[inline(never)]
fn read_modulated_line_varying(
    buf: &[f32],
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    params: &ModulatedLineVaryingParams,
    out: &mut [f32; CHUNK],
) {
    let ModulatedLineVaryingParams {
        cur_start,
        line_max,
        tap_cos,
        tap_sin,
        chorus_depth,
        line_base,
        n,
    } = *params;
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut whole = [0_u32; CHUNK];
    let mut frac = [0.0_f32; CHUNK];
    let mut w_min = u32::MAX;
    let mut w_max = 0_u32;
    for k in 0..n {
        let modulation = (chorus_sin[k] * tap_cos + chorus_cos[k] * tap_sin) * chorus_depth;
        let d = (line_base + modulation).clamp(1.0, line_max);
        let wf = d.floor();
        let w = wf as u32;
        whole[k] = w;
        frac[k] = d - wf;
        w_min = w_min.min(w);
        w_max = w_max.max(w);
    }
    let w0 = w_min as usize;
    let start_a = if cur_start >= w0 {
        cur_start - w0
    } else {
        cur_start + len - w0
    };
    if w_min == w_max && start_a >= 1 && start_a + n <= len {
        let newer = &buf[start_a..start_a + n];
        let older = &buf[start_a - 1..start_a - 1 + n];
        for k in 0..n {
            out[k] = newer[k] + frac[k] * (older[k] - newer[k]);
        }
    } else if w_max == w_min.saturating_add(1) && start_a >= 2 && start_a + n <= len {
        let s0 = &buf[start_a..start_a + n];
        let s1 = &buf[start_a - 1..start_a - 1 + n];
        let s2 = &buf[start_a - 2..start_a - 2 + n];
        for k in 0..n {
            let plus1 = whole[k] != w_min;
            let newer = if plus1 { s1[k] } else { s0[k] };
            let older = if plus1 { s2[k] } else { s1[k] };
            out[k] = newer + frac[k] * (older - newer);
        }
    } else {
        read_modulated_line_wrap(buf, cur_start, &whole, &frac, out, n);
    }
}

#[inline(always)]
pub(super) fn read_modulated_line_span(
    buf: &[f32],
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    params: ModulatedLineParams,
    out: &mut [f32; CHUNK],
) {
    let ModulatedLineParams {
        cur_start,
        line_max,
        sin_bounds,
        cos_bounds,
        tap_cos,
        tap_sin,
        chorus_depth,
        line_base,
        n,
    } = params;
    let len = buf.len();
    let n = n.min(CHUNK);
    let (s_lo, s_hi) = if tap_cos >= 0.0 {
        (sin_bounds.0 * tap_cos, sin_bounds.1 * tap_cos)
    } else {
        (sin_bounds.1 * tap_cos, sin_bounds.0 * tap_cos)
    };
    let (c_lo, c_hi) = if tap_sin >= 0.0 {
        (cos_bounds.0 * tap_sin, cos_bounds.1 * tap_sin)
    } else {
        (cos_bounds.1 * tap_sin, cos_bounds.0 * tap_sin)
    };
    let raw_lo = line_base + (s_lo + c_lo) * chorus_depth;
    let raw_hi = line_base + (s_hi + c_hi) * chorus_depth;
    let d_lo = raw_lo.clamp(1.0, line_max);
    let d_hi = raw_hi.clamp(1.0, line_max);
    let wf_lo = d_lo.floor();
    let wf_hi = d_hi.floor();
    if wf_lo == wf_hi {
        let w0 = wf_lo as usize;
        let start_a = if cur_start >= w0 {
            cur_start - w0
        } else {
            cur_start + len - w0
        };
        if start_a >= 1 && start_a + n <= len {
            let newer = &buf[start_a..start_a + n];
            let older = &buf[start_a - 1..start_a - 1 + n];
            if raw_lo >= 1.0 && raw_hi <= line_max {
                for k in 0..n {
                    let modulation =
                        (chorus_sin[k] * tap_cos + chorus_cos[k] * tap_sin) * chorus_depth;
                    let frac = (line_base + modulation) - wf_lo;
                    out[k] = newer[k] + frac * (older[k] - newer[k]);
                }
            } else {
                for k in 0..n {
                    let modulation =
                        (chorus_sin[k] * tap_cos + chorus_cos[k] * tap_sin) * chorus_depth;
                    let d = (line_base + modulation).clamp(1.0, line_max);
                    let frac = d - wf_lo;
                    out[k] = newer[k] + frac * (older[k] - newer[k]);
                }
            }
            return;
        }
    }
    read_modulated_line_varying(
        buf,
        chorus_sin,
        chorus_cos,
        &ModulatedLineVaryingParams {
            cur_start,
            line_max,
            tap_cos,
            tap_sin,
            chorus_depth,
            line_base,
            n,
        },
        out,
    );
}
