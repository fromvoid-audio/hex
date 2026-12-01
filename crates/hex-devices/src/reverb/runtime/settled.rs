//! Outlined, register-resident chunked settled mature block kernels for Reverb.
//!
//! Splits the settled mature loop into three dataflow-independent 64-frame stages
//! (input SVF + early reflections, 8-line FDN tank, and 4-stage allpass diffuser +
//! stereo mix) with tap-outer / line-outer bulk contiguous ring I/O whenever the
//! delay bounds guarantee non-overlapping chunk reads and writes, preserving
//! 0-ULP bit-exact parity with `ReverbRuntime::frame`.
use super::ring::{clean, push_slice_mature, read_slice_mature_precomputed};
use super::*;

const CHUNK: usize = 64;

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
fn read_fixed_span(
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
#[allow(clippy::too_many_arguments)]
fn read_fixed_span_scaled_wrap<const INIT: bool>(
    buf: &[f32],
    cur_start: usize,
    whole: usize,
    frac: f32,
    weight: f32,
    acc: &mut [f32; CHUNK],
    n: usize,
) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut cur = cur_start;
    for slot in &mut acc[..n] {
        let term = read_slice_mature_precomputed(buf, cur, whole, frac) * weight;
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
fn read_fixed_span_scaled<const INIT: bool>(
    buf: &[f32],
    cur_start: usize,
    whole: usize,
    frac: f32,
    weight: f32,
    acc: &mut [f32; CHUNK],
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
        if INIT {
            for k in 0..n {
                acc[k] = (newer[k] + frac * (older[k] - newer[k])) * weight;
            }
        } else {
            for k in 0..n {
                acc[k] += (newer[k] + frac * (older[k] - newer[k])) * weight;
            }
        }
    } else {
        read_fixed_span_scaled_wrap::<INIT>(buf, cur_start, whole, frac, weight, acc, n);
    }
}

#[inline(always)]
fn push_span_cleaned(buf: &mut [f32], cursor: &mut usize, src: &[f32; CHUNK], n: usize) {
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
#[allow(clippy::too_many_arguments)]
fn read_modulated_tap_wrap<const INIT: bool>(
    buf: &[f32],
    cur_start: usize,
    whole: &[u32; CHUNK],
    frac: &[f32; CHUNK],
    weight: f32,
    acc: &mut [f32; CHUNK],
    n: usize,
) {
    let len = buf.len();
    let n = n.min(CHUNK);
    let mut cur = cur_start;
    for k in 0..n {
        let term = read_slice_mature_precomputed(buf, cur, whole[k] as usize, frac[k]) * weight;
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
#[allow(clippy::too_many_arguments)]
fn read_modulated_tap_varying<const INIT: bool>(
    buf: &[f32],
    cur_start: usize,
    in_max: f32,
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    tap_cos: f32,
    tap_sin: f32,
    spin_scale: f32,
    predelay: f32,
    early_base: f32,
    weight: f32,
    acc: &mut [f32; CHUNK],
    n: usize,
) {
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
        read_modulated_tap_wrap::<INIT>(buf, cur_start, &whole, &frac, weight, acc, n);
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
#[allow(clippy::too_many_arguments)]
fn read_modulated_tap_span<const INIT: bool>(
    buf: &[f32],
    cur_start: usize,
    in_max: f32,
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    sin_bounds: (f32, f32),
    cos_bounds: (f32, f32),
    tap_cos: f32,
    tap_sin: f32,
    spin_scale: f32,
    predelay: f32,
    early_base: f32,
    weight: f32,
    acc: &mut [f32; CHUNK],
    n: usize,
) {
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
    let d_lo =
        (predelay + (early_base + (s_lo + c_lo) * spin_scale).max(0.0) + 1.0).clamp(1.0, in_max);
    let d_hi =
        (predelay + (early_base + (s_hi + c_hi) * spin_scale).max(0.0) + 1.0).clamp(1.0, in_max);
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
            if INIT {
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
        buf, cur_start, in_max, sin_arr, cos_arr, tap_cos, tap_sin, spin_scale, predelay,
        early_base, weight, acc, n,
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
#[allow(clippy::too_many_arguments)]
fn read_modulated_line_varying(
    buf: &[f32],
    cur_start: usize,
    line_max: f32,
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    tap_cos: f32,
    tap_sin: f32,
    chorus_depth: f32,
    line_base: f32,
    out: &mut [f32; CHUNK],
    n: usize,
) {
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
#[allow(clippy::too_many_arguments)]
fn read_modulated_line_span(
    buf: &[f32],
    cur_start: usize,
    line_max: f32,
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    sin_bounds: (f32, f32),
    cos_bounds: (f32, f32),
    tap_cos: f32,
    tap_sin: f32,
    chorus_depth: f32,
    line_base: f32,
    out: &mut [f32; CHUNK],
    n: usize,
) {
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
    let d_lo = (line_base + (s_lo + c_lo) * chorus_depth).clamp(1.0, line_max);
    let d_hi = (line_base + (s_hi + c_hi) * chorus_depth).clamp(1.0, line_max);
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
            for k in 0..n {
                let modulation = (chorus_sin[k] * tap_cos + chorus_cos[k] * tap_sin) * chorus_depth;
                let d = (line_base + modulation).clamp(1.0, line_max);
                let frac = d - wf_lo;
                out[k] = newer[k] + frac * (older[k] - newer[k]);
            }
            return;
        }
    }
    read_modulated_line_varying(
        buf,
        cur_start,
        line_max,
        chorus_sin,
        chorus_cos,
        tap_cos,
        tap_sin,
        chorus_depth,
        line_base,
        out,
        n,
    );
}

/// Outlined lockstep stereo `[L, R]` `f32x2` input high-pass + low-pass SVF
/// cascade, preserving 0-ULP bit-exact parity with per-channel `InputFilter::apply`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage1_input_filters_stereo(
    chunk: &[StereoFrame],
    n: usize,
    excitation: f32,
    high_filter: InputFilter,
    low_filter: InputFilter,
    lo_cut: f32,
    hi_cut: f32,
    low_s0: &mut [f32; 2],
    low_s1: &mut [f32; 2],
    high_s0: &mut [f32; 2],
    high_s1: &mut [f32; 2],
    clamped_in0: &mut [f32; CHUNK],
    clamped_in1: &mut [f32; CHUNK],
    filtered0: &mut [f32; CHUNK],
    filtered1: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK).min(chunk.len());
    let mut ls0 = *low_s0;
    let mut ls1 = *low_s1;
    let mut hs0 = *high_s0;
    let mut hs1 = *high_s1;
    for k in 0..n {
        let inp0 = chunk[k][0].clamp(-16.0, 16.0);
        let inp1 = chunk[k][1].clamp(-16.0, 16.0);
        clamped_in0[k] = inp0;
        clamped_in1[k] = inp1;
        let x0 = inp0 * excitation;
        let x1 = inp1 * excitation;
        let high = high_filter.apply_stereo(&mut ls0, &mut ls1, [x0, x1], true);
        let m0 = x0 + (high[0] - x0) * lo_cut;
        let m1 = x1 + (high[1] - x1) * lo_cut;
        let low = low_filter.apply_stereo(&mut hs0, &mut hs1, [m0, m1], false);
        filtered0[k] = m0 + (low[0] - m0) * hi_cut;
        filtered1[k] = m1 + (low[1] - m1) * hi_cut;
    }
    *low_s0 = ls0;
    *low_s1 = ls1;
    *high_s0 = hs0;
    *high_s1 = hs1;
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage1_fallback<const HAS_SPIN: bool>(
    filtered: &[f32; CHUNK],
    n: usize,
    in_buf: &mut [f32],
    in_cur: &mut usize,
    in_max: f32,
    late_delay_whole: usize,
    late_delay_frac: f32,
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    spin_scale: f32,
    predelay: f32,
    early_base: &[f32; 8],
    early_weight_signed: &[f32; 8],
    static_early: &[(usize, f32); 8],
    early_out: &mut [f32; CHUNK],
    late_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        push_slice_mature(in_buf, in_cur, filtered[k]);
        let mut late =
            read_slice_mature_precomputed(in_buf, *in_cur, late_delay_whole, late_delay_frac);
        let early = if HAS_SPIN {
            let si = sin_arr[k];
            let co = cos_arr[k];
            let mut sum = 0.0_f32;
            for i in 0..8 {
                let spin = (si * SPIN_TAP_COS[i] + co * SPIN_TAP_SIN[i]) * spin_scale;
                let d = (predelay + (early_base[i] + spin).max(0.0) + 1.0).clamp(1.0, in_max);
                let wf = d.floor();
                let w = wf as usize;
                let f = d - wf;
                sum +=
                    read_slice_mature_precomputed(in_buf, *in_cur, w, f) * early_weight_signed[i];
            }
            sum
        } else {
            let mut sum = 0.0_f32;
            for i in 0..8 {
                let (w, f) = static_early[i];
                sum +=
                    read_slice_mature_precomputed(in_buf, *in_cur, w, f) * early_weight_signed[i];
            }
            sum
        };
        late += early * 0.25;
        early_out[k] = early;
        late_out[k] = late;
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage1_early_and_late<const HAS_SPIN: bool>(
    filtered: &[f32; CHUNK],
    n: usize,
    in_buf: &mut [f32],
    in_cur: &mut usize,
    in_max: f32,
    late_delay_whole: usize,
    late_delay_frac: f32,
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    sin_bounds: (f32, f32),
    cos_bounds: (f32, f32),
    spin_scale: f32,
    predelay: f32,
    early_base: &[f32; 8],
    early_weight_signed: &[f32; 8],
    static_early: &[(usize, f32); 8],
    max_in_delay: usize,
    early_out: &mut [f32; CHUNK],
    late_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    let len = in_buf.len();
    if max_in_delay + n < len {
        let cur_before = *in_cur;
        let cur_after_0 = if cur_before + 1 == len {
            0
        } else {
            cur_before + 1
        };
        push_span_cleaned(in_buf, in_cur, filtered, n);
        read_fixed_span(
            in_buf,
            cur_after_0,
            late_delay_whole,
            late_delay_frac,
            late_out,
            n,
        );
        if HAS_SPIN {
            read_modulated_tap_span::<true>(
                in_buf,
                cur_after_0,
                in_max,
                sin_arr,
                cos_arr,
                sin_bounds,
                cos_bounds,
                SPIN_TAP_COS[0],
                SPIN_TAP_SIN[0],
                spin_scale,
                predelay,
                early_base[0],
                early_weight_signed[0],
                early_out,
                n,
            );
            for i in 1..8 {
                read_modulated_tap_span::<false>(
                    in_buf,
                    cur_after_0,
                    in_max,
                    sin_arr,
                    cos_arr,
                    sin_bounds,
                    cos_bounds,
                    SPIN_TAP_COS[i],
                    SPIN_TAP_SIN[i],
                    spin_scale,
                    predelay,
                    early_base[i],
                    early_weight_signed[i],
                    early_out,
                    n,
                );
            }
        } else {
            let (w0, f0) = static_early[0];
            read_fixed_span_scaled::<true>(
                in_buf,
                cur_after_0,
                w0,
                f0,
                early_weight_signed[0],
                early_out,
                n,
            );
            for i in 1..8 {
                let (w, f) = static_early[i];
                read_fixed_span_scaled::<false>(
                    in_buf,
                    cur_after_0,
                    w,
                    f,
                    early_weight_signed[i],
                    early_out,
                    n,
                );
            }
        }
        for k in 0..n {
            late_out[k] += early_out[k] * 0.25;
        }
    } else {
        reverb_stage1_fallback::<HAS_SPIN>(
            filtered,
            n,
            in_buf,
            in_cur,
            in_max,
            late_delay_whole,
            late_delay_frac,
            sin_arr,
            cos_arr,
            spin_scale,
            predelay,
            early_base,
            early_weight_signed,
            static_early,
            early_out,
            late_out,
        );
    }
}

#[inline(always)]
fn scatter_pair_chunk(a: &mut [f32; CHUNK], b: &mut [f32; CHUNK], sin: f32, cos: f32, n: usize) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let av = a[k];
        let bv = b[k];
        a[k] = av * cos + bv * sin;
        b[k] = bv * cos - av * sin;
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_fdn_shape_4lanes(
    n: usize,
    src: [&[f32; CHUNK]; 4],
    exc: &[[f32; 4]; CHUNK],
    lo_alpha: f32,
    one_minus_lo_alpha: f32,
    hi_alpha: f32,
    one_minus_hi_alpha: f32,
    mid: [f32; 4],
    low_minus_mid: [f32; 4],
    high_ratio: [f32; 4],
    norm: [f32; 4],
    fb_low_io: &mut [f32; 4],
    fb_high_io: &mut [f32; 4],
    dst: [&mut [f32; CHUNK]; 4],
) {
    let n = n.min(CHUNK);
    let mut in4 = [[0.0_f32; 4]; CHUNK];
    for k in 0..n {
        in4[k] = [src[0][k], src[1][k], src[2][k], src[3][k]];
    }
    let mut out4 = [[0.0_f32; 4]; CHUNK];
    let mut fb_low = *fb_low_io;
    let mut fb_high = *fb_high_io;
    for k in 0..n {
        let sample = in4[k];
        let ex = exc[k];
        let mut out = [0.0_f32; 4];
        for i in 0..4 {
            let low_state = clean(lo_alpha * fb_low[i] + one_minus_lo_alpha * sample[i]);
            fb_low[i] = low_state;
            let low_shaped = sample[i] * mid[i] + low_state * low_minus_mid[i];
            let high_state = clean(hi_alpha * fb_high[i] + one_minus_hi_alpha * low_shaped);
            fb_high[i] = high_state;
            let shaped = (high_state + (low_shaped - high_state) * high_ratio[i]) * norm[i];
            out[i] = shaped + ex[i];
        }
        out4[k] = out;
    }
    *fb_low_io = fb_low;
    *fb_high_io = fb_high;
    for k in 0..n {
        let o = out4[k];
        dst[0][k] = o[0];
        dst[1][k] = o[1];
        dst[2][k] = o[2];
        dst[3][k] = o[3];
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_fdn_core_chunk(
    n: usize,
    line_delayed: &mut [[f32; CHUNK]; 8],
    late0: &[f32; CHUNK],
    late1: &[f32; CHUNK],
    rotations: Rotations,
    lo_alpha: f32,
    one_minus_lo_alpha: f32,
    hi_alpha: f32,
    one_minus_hi_alpha: f32,
    fb_mid: &[f32; 8],
    fb_low_minus_mid: &[f32; 8],
    fb_high_ratio: &[f32; 8],
    fb_norm: &[f32; 8],
    feedback_low_io: &mut [f32; 8],
    feedback_high_io: &mut [f32; 8],
    line_inputs: &mut [[f32; CHUNK]; 8],
    diff0_out: &mut [f32; CHUNK],
    diff1_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let d0 = line_delayed[0][k];
        let d1 = line_delayed[1][k];
        let d2 = line_delayed[2][k];
        let d3 = line_delayed[3][k];
        let d4 = line_delayed[4][k];
        let d5 = line_delayed[5][k];
        let d6 = line_delayed[6][k];
        let d7 = line_delayed[7][k];
        diff0_out[k] = (d0 + d1 - d2 - d3 + d4 + d5 - d6 - d7) * 0.25;
        diff1_out[k] = (d0 + d1 + d2 + d3 - d4 - d5 - d6 - d7) * 0.25;
    }

    if let Some((sin, cos)) = rotations[0] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_delayed;
        scatter_pair_chunk(x0, x1, sin, cos, n);
        scatter_pair_chunk(x2, x3, sin, cos, n);
        scatter_pair_chunk(x4, x5, sin, cos, n);
        scatter_pair_chunk(x6, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = rotations[1] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_delayed;
        scatter_pair_chunk(x0, x2, sin, cos, n);
        scatter_pair_chunk(x1, x3, sin, cos, n);
        scatter_pair_chunk(x4, x6, sin, cos, n);
        scatter_pair_chunk(x5, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = rotations[2] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_delayed;
        scatter_pair_chunk(x0, x4, sin, cos, n);
        scatter_pair_chunk(x1, x5, sin, cos, n);
        scatter_pair_chunk(x2, x6, sin, cos, n);
        scatter_pair_chunk(x3, x7, sin, cos, n);
    }

    let mut exc = [[0.0_f32; 4]; CHUNK];
    for k in 0..n {
        let l0 = late0[k];
        let l1 = late1[k];
        exc[k] = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
    }

    let [s0, s1, s2, s3, s4, s5, s6, s7] = line_delayed;
    let [d0, d1, d2, d3, d4, d5, d6, d7] = line_inputs;

    let mut lo0 = [
        feedback_low_io[0],
        feedback_low_io[1],
        feedback_low_io[2],
        feedback_low_io[3],
    ];
    let mut hi0 = [
        feedback_high_io[0],
        feedback_high_io[1],
        feedback_high_io[2],
        feedback_high_io[3],
    ];
    reverb_fdn_shape_4lanes(
        n,
        [s0, s1, s2, s3],
        &exc,
        lo_alpha,
        one_minus_lo_alpha,
        hi_alpha,
        one_minus_hi_alpha,
        [fb_mid[0], fb_mid[1], fb_mid[2], fb_mid[3]],
        [
            fb_low_minus_mid[0],
            fb_low_minus_mid[1],
            fb_low_minus_mid[2],
            fb_low_minus_mid[3],
        ],
        [
            fb_high_ratio[0],
            fb_high_ratio[1],
            fb_high_ratio[2],
            fb_high_ratio[3],
        ],
        [fb_norm[0], fb_norm[1], fb_norm[2], fb_norm[3]],
        &mut lo0,
        &mut hi0,
        [d0, d1, d2, d3],
    );
    feedback_low_io[0..4].copy_from_slice(&lo0);
    feedback_high_io[0..4].copy_from_slice(&hi0);

    let mut lo1 = [
        feedback_low_io[4],
        feedback_low_io[5],
        feedback_low_io[6],
        feedback_low_io[7],
    ];
    let mut hi1 = [
        feedback_high_io[4],
        feedback_high_io[5],
        feedback_high_io[6],
        feedback_high_io[7],
    ];
    reverb_fdn_shape_4lanes(
        n,
        [s4, s5, s6, s7],
        &exc,
        lo_alpha,
        one_minus_lo_alpha,
        hi_alpha,
        one_minus_hi_alpha,
        [fb_mid[4], fb_mid[5], fb_mid[6], fb_mid[7]],
        [
            fb_low_minus_mid[4],
            fb_low_minus_mid[5],
            fb_low_minus_mid[6],
            fb_low_minus_mid[7],
        ],
        [
            fb_high_ratio[4],
            fb_high_ratio[5],
            fb_high_ratio[6],
            fb_high_ratio[7],
        ],
        [fb_norm[4], fb_norm[5], fb_norm[6], fb_norm[7]],
        &mut lo1,
        &mut hi1,
        [d4, d5, d6, d7],
    );
    feedback_low_io[4..8].copy_from_slice(&lo1);
    feedback_high_io[4..8].copy_from_slice(&hi1);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage2_fallback<const HAS_CHORUS: bool>(
    n: usize,
    late0: &[f32; CHUNK],
    late1: &[f32; CHUNK],
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    chorus_depth: f32,
    line_base: &[f32; 8],
    line_max: &[f32; 8],
    static_line: &[(usize, f32); 8],
    line_bufs: &mut [&mut [f32]; 8],
    line_cur: &mut [usize; 8],
    rotations: Rotations,
    lo_alpha: f32,
    one_minus_lo_alpha: f32,
    hi_alpha: f32,
    one_minus_hi_alpha: f32,
    fb_mid: &[f32; 8],
    fb_low_minus_mid: &[f32; 8],
    fb_high_ratio: &[f32; 8],
    fb_norm: &[f32; 8],
    feedback_low: &mut [f32; 8],
    feedback_high: &mut [f32; 8],
    diff0_out: &mut [f32; CHUNK],
    diff1_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let delayed: [f32; 8] = if HAS_CHORUS {
            let si = chorus_sin[k];
            let co = chorus_cos[k];
            std::array::from_fn(|i| {
                let modulation = (si * CHORUS_TAP_COS[i] + co * CHORUS_TAP_SIN[i]) * chorus_depth;
                let d = (line_base[i] + modulation).clamp(1.0, line_max[i]);
                let wf = d.floor();
                read_slice_mature_precomputed(line_bufs[i], line_cur[i], wf as usize, d - wf)
            })
        } else {
            std::array::from_fn(|i| {
                let (w, f) = static_line[i];
                read_slice_mature_precomputed(line_bufs[i], line_cur[i], w, f)
            })
        };
        diff0_out[k] =
            (delayed[0] + delayed[1] - delayed[2] - delayed[3] + delayed[4] + delayed[5]
                - delayed[6]
                - delayed[7])
                * 0.25;
        diff1_out[k] = (delayed[0] + delayed[1] + delayed[2] + delayed[3]
            - delayed[4]
            - delayed[5]
            - delayed[6]
            - delayed[7])
            * 0.25;
        let feedback = scatter(delayed, rotations);
        let l0 = late0[k];
        let l1 = late1[k];
        let exc = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
        let mut inputs = [0.0_f32; 8];
        for i in 0..8 {
            let sample = feedback[i];
            let low_state = clean(lo_alpha * feedback_low[i] + one_minus_lo_alpha * sample);
            feedback_low[i] = low_state;
            let low_shaped = sample * fb_mid[i] + low_state * fb_low_minus_mid[i];
            let high_state = clean(hi_alpha * feedback_high[i] + one_minus_hi_alpha * low_shaped);
            feedback_high[i] = high_state;
            let shaped = (high_state + (low_shaped - high_state) * fb_high_ratio[i]) * fb_norm[i];
            inputs[i] = shaped + exc[i & 3];
        }
        for i in 0..8 {
            push_slice_mature(line_bufs[i], &mut line_cur[i], inputs[i]);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage2_fdn_tank<const HAS_CHORUS: bool>(
    n: usize,
    late0: &[f32; CHUNK],
    late1: &[f32; CHUNK],
    chorus_sin: &[f32; CHUNK],
    chorus_cos: &[f32; CHUNK],
    chorus_sin_bounds: (f32, f32),
    chorus_cos_bounds: (f32, f32),
    chorus_depth: f32,
    line_base: &[f32; 8],
    line_max: &[f32; 8],
    static_line: &[(usize, f32); 8],
    can_batch_lines: bool,
    line_bufs: &mut [&mut [f32]; 8],
    line_cur: &mut [usize; 8],
    rotations: Rotations,
    lo_alpha: f32,
    one_minus_lo_alpha: f32,
    hi_alpha: f32,
    one_minus_hi_alpha: f32,
    fb_mid: &[f32; 8],
    fb_low_minus_mid: &[f32; 8],
    fb_high_ratio: &[f32; 8],
    fb_norm: &[f32; 8],
    feedback_low: &mut [f32; 8],
    feedback_high: &mut [f32; 8],
    diff0_out: &mut [f32; CHUNK],
    diff1_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    if can_batch_lines {
        let mut line_delayed = [[0.0_f32; CHUNK]; 8];
        if HAS_CHORUS {
            for i in 0..8 {
                read_modulated_line_span(
                    line_bufs[i],
                    line_cur[i],
                    line_max[i],
                    chorus_sin,
                    chorus_cos,
                    chorus_sin_bounds,
                    chorus_cos_bounds,
                    CHORUS_TAP_COS[i],
                    CHORUS_TAP_SIN[i],
                    chorus_depth,
                    line_base[i],
                    &mut line_delayed[i],
                    n,
                );
            }
        } else {
            for i in 0..8 {
                let (w, f) = static_line[i];
                read_fixed_span(line_bufs[i], line_cur[i], w, f, &mut line_delayed[i], n);
            }
        }

        let mut line_inputs = [[0.0_f32; CHUNK]; 8];
        reverb_fdn_core_chunk(
            n,
            &mut line_delayed,
            late0,
            late1,
            rotations,
            lo_alpha,
            one_minus_lo_alpha,
            hi_alpha,
            one_minus_hi_alpha,
            fb_mid,
            fb_low_minus_mid,
            fb_high_ratio,
            fb_norm,
            feedback_low,
            feedback_high,
            &mut line_inputs,
            diff0_out,
            diff1_out,
        );

        for i in 0..8 {
            push_span_cleaned(line_bufs[i], &mut line_cur[i], &line_inputs[i], n);
        }
    } else {
        reverb_stage2_fallback::<HAS_CHORUS>(
            n,
            late0,
            late1,
            chorus_sin,
            chorus_cos,
            chorus_depth,
            line_base,
            line_max,
            static_line,
            line_bufs,
            line_cur,
            rotations,
            lo_alpha,
            one_minus_lo_alpha,
            hi_alpha,
            one_minus_hi_alpha,
            fb_mid,
            fb_low_minus_mid,
            fb_high_ratio,
            fb_norm,
            feedback_low,
            feedback_high,
            diff0_out,
            diff1_out,
        );
    }
}

#[cold]
#[inline(never)]
fn run_allpass_stage_fallback(
    buf: &mut [f32],
    cur: &mut usize,
    whole: usize,
    frac: f32,
    allpass_a: f32,
    signal: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
    for d in &mut signal[..n] {
        let old = read_slice_mature_precomputed(buf, *cur, whole, frac);
        let out = old - allpass_a * *d;
        push_slice_mature(buf, cur, *d + allpass_a * out);
        *d = out;
    }
}

#[inline(always)]
fn run_allpass_stage(
    buf: &mut [f32],
    cur: &mut usize,
    whole: usize,
    frac: f32,
    allpass_a: f32,
    signal: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
    let len = buf.len();
    if whole >= n && whole + n < len {
        let mut old = [0.0_f32; CHUNK];
        read_fixed_span(buf, *cur, whole, frac, &mut old, n);
        let mut push_vals = [0.0_f32; CHUNK];
        for k in 0..n {
            let d = signal[k];
            let out = old[k] - allpass_a * d;
            push_vals[k] = d + allpass_a * out;
            signal[k] = out;
        }
        push_span_cleaned(buf, cur, &push_vals, n);
    } else {
        run_allpass_stage_fallback(buf, cur, whole, frac, allpass_a, signal, n);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage3_allpass_and_mix(
    chunk: &mut [StereoFrame],
    clamped_in0: &[f32; CHUNK],
    clamped_in1: &[f32; CHUNK],
    early0: &[f32; CHUNK],
    early1: &[f32; CHUNK],
    diff0: &mut [f32; CHUNK],
    diff1: &mut [f32; CHUNK],
    ap_buf00: &mut [f32],
    ap_cur00: &mut usize,
    ap_buf01: &mut [f32],
    ap_cur01: &mut usize,
    ap_buf10: &mut [f32],
    ap_cur10: &mut usize,
    ap_buf11: &mut [f32],
    ap_cur11: &mut usize,
    allpass_a: f32,
    allpass_whole: [usize; 2],
    allpass_frac: [f32; 2],
    reflect: f32,
    diffuse_gain: f32,
    stereo_scale: f32,
    dry_gain: f32,
    wet: f32,
    previous_io: &mut [f32; 2],
    next_io: &mut [f32; 2],
) {
    let n = chunk.len().min(CHUNK);
    run_allpass_stage(
        ap_buf00,
        ap_cur00,
        allpass_whole[0],
        allpass_frac[0],
        allpass_a,
        diff0,
        n,
    );
    run_allpass_stage(
        ap_buf01,
        ap_cur01,
        allpass_whole[1],
        allpass_frac[1],
        allpass_a,
        diff0,
        n,
    );
    run_allpass_stage(
        ap_buf10,
        ap_cur10,
        allpass_whole[0],
        allpass_frac[0],
        allpass_a,
        diff1,
        n,
    );
    run_allpass_stage(
        ap_buf11,
        ap_cur11,
        allpass_whole[1],
        allpass_frac[1],
        allpass_a,
        diff1,
        n,
    );

    let mut previous = *previous_io;
    let mut next = *next_io;
    for k in 0..n {
        let ch0 = early0[k] * reflect + diff0[k] * diffuse_gain;
        let ch1 = early1[k] * reflect + diff1[k] * diffuse_gain;
        previous = next;
        let mid = (ch0 + ch1) * 0.5;
        let side = (ch0 - ch1) * 0.5 * stereo_scale * 0.01;
        next = [mid + side, mid - side];
        let room0 = previous[0] + (next[0] - previous[0]);
        let room1 = previous[1] + (next[1] - previous[1]);
        chunk[k] = [
            (dry_gain * clamped_in0[k] + wet * room0).clamp(-16.0, 16.0),
            (dry_gain * clamped_in1[k] + wet * room1).clamp(-16.0, 16.0),
        ];
    }
    *previous_io = previous;
    *next_io = next;
}

impl ReverbRuntime {
    #[inline(never)]
    pub(super) fn process_settled_mature_block(
        &mut self,
        frames: &mut [StereoFrame],
        dry_gain: f32,
        wet: f32,
    ) {
        let tank = &self.settled_tank;
        let [high_filter, low_filter] = tank.filters;
        let excitation = tank.excitation;
        let lo_cut = tank.lo_cut;
        let hi_cut = tank.hi_cut;
        let predelay = tank.predelay;
        let late_delay_whole = tank.late_delay_whole;
        let late_delay_frac = tank.late_delay_frac;
        let spin_scale = tank.spin_scale;
        let spin_step = tank.spin_step;
        let early_base = tank.early_base;
        let early_weight_signed = tank.early_weight_signed;
        let chorus_depth = tank.chorus_depth;
        let chorus_step = tank.chorus_step;
        let line_base = tank.line_base;
        let rotations = tank.rotations;
        let lo_alpha = tank.lo_alpha;
        let one_minus_lo_alpha = tank.one_minus_lo_alpha;
        let hi_alpha = tank.hi_alpha;
        let one_minus_hi_alpha = tank.one_minus_hi_alpha;
        let fb_mid = tank.fb_mid;
        let fb_low_minus_mid = tank.fb_low_minus_mid;
        let fb_high_ratio = tank.fb_high_ratio;
        let fb_norm = tank.fb_norm;
        let allpass_a = tank.allpass_a;
        let allpass_whole = tank.allpass_whole;
        let allpass_frac = tank.allpass_frac;
        let reflect = tank.reflect;
        let diffuse_gain = tank.diffuse;
        let stereo_scale = tank.stereo;

        let s = &mut self.speculative;
        s.silent_frames = 0;
        let input_low = s.input_low;
        let input_high = s.input_high;
        let mut feedback_low = s.feedback_low;
        let mut feedback_high = s.feedback_high;
        let mut spin_phase = s.spin_phase;
        let mut chorus_phase = s.chorus_phase;
        let mut previous = s.previous;
        let mut next = s.next;

        let [in0, in1] = &mut self.inputs;
        let (mut in_cur0, mut in_cur1) = (in0.cursor, in1.cursor);
        let in_buf0 = &mut in0.scratch[..];
        let in_buf1 = &mut in1.scratch[..];
        let in_max0 = (in_buf0.len() - 2) as f32;
        let in_max1 = (in_buf1.len() - 2) as f32;

        let [l0, l1, l2, l3, l4, l5, l6, l7] = &mut self.lines;
        let mut line_cur = [
            l0.cursor, l1.cursor, l2.cursor, l3.cursor, l4.cursor, l5.cursor, l6.cursor, l7.cursor,
        ];
        let mut line_bufs: [&mut [f32]; 8] = [
            &mut l0.scratch[..],
            &mut l1.scratch[..],
            &mut l2.scratch[..],
            &mut l3.scratch[..],
            &mut l4.scratch[..],
            &mut l5.scratch[..],
            &mut l6.scratch[..],
            &mut l7.scratch[..],
        ];
        let line_max: [f32; 8] = std::array::from_fn(|i| (line_bufs[i].len() - 2) as f32);

        let [[ap00, ap01], [ap10, ap11]] = &mut self.allpasses;
        let (mut ap_cur00, mut ap_cur01, mut ap_cur10, mut ap_cur11) =
            (ap00.cursor, ap01.cursor, ap10.cursor, ap11.cursor);
        let ap_buf00 = &mut ap00.scratch[..];
        let ap_buf01 = &mut ap01.scratch[..];
        let ap_buf10 = &mut ap10.scratch[..];
        let ap_buf11 = &mut ap11.scratch[..];

        let has_spin = spin_scale != 0.0;
        let has_chorus = chorus_depth != 0.0;
        let static_early0: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max0);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_early1: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max1);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_line: [(usize, f32); 8] = if has_chorus {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = line_base[i].clamp(1.0, line_max[i]);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };

        let max_in_delay0 = {
            let mut m = late_delay_whole;
            for &base in &early_base {
                let d = (predelay + (base + spin_scale.abs()).max(0.0) + 1.0).clamp(1.0, in_max0);
                m = m.max(d.floor() as usize);
            }
            m
        };
        let max_in_delay1 = {
            let mut m = late_delay_whole;
            for &base in &early_base {
                let d = (predelay + (base + spin_scale.abs()).max(0.0) + 1.0).clamp(1.0, in_max1);
                m = m.max(d.floor() as usize);
            }
            m
        };
        let line_max_delay: [usize; 8] = std::array::from_fn(|i| {
            let d = (line_base[i] + chorus_depth.abs()).clamp(1.0, line_max[i]);
            d.floor() as usize
        });
        let line_min_delay: [usize; 8] = std::array::from_fn(|i| {
            let d = (line_base[i] - chorus_depth.abs()).clamp(1.0, line_max[i]);
            d.floor() as usize
        });

        let mut spin_sin = [0.0_f32; CHUNK];
        let mut spin_cos = [0.0_f32; CHUNK];
        let mut neg_spin_sin = [0.0_f32; CHUNK];
        let mut chorus_sin = [0.0_f32; CHUNK];
        let mut chorus_cos = [0.0_f32; CHUNK];
        let mut clamped_in0 = [0.0_f32; CHUNK];
        let mut clamped_in1 = [0.0_f32; CHUNK];
        let mut filtered0 = [0.0_f32; CHUNK];
        let mut filtered1 = [0.0_f32; CHUNK];
        let mut early0 = [0.0_f32; CHUNK];
        let mut early1 = [0.0_f32; CHUNK];
        let mut late0 = [0.0_f32; CHUNK];
        let mut late1 = [0.0_f32; CHUNK];
        let mut diff0 = [0.0_f32; CHUNK];
        let mut diff1 = [0.0_f32; CHUNK];

        let mut low_s0 = [input_low[0][0], input_low[1][0]];
        let mut low_s1 = [input_low[0][1], input_low[1][1]];
        let mut high_s0 = [input_high[0][0], input_high[1][0]];
        let mut high_s1 = [input_high[0][1], input_high[1][1]];

        for chunk in frames.chunks_mut(CHUNK) {
            let n = chunk.len();
            let mut spin_sin_bounds = (f32::INFINITY, f32::NEG_INFINITY);
            let mut spin_cos_bounds = (f32::INFINITY, f32::NEG_INFINITY);
            if has_spin {
                for k in 0..n {
                    let (si, co) = (std::f32::consts::TAU * spin_phase).sin_cos();
                    spin_sin[k] = si;
                    spin_cos[k] = co;
                    neg_spin_sin[k] = -si;
                    spin_sin_bounds.0 = spin_sin_bounds.0.min(si);
                    spin_sin_bounds.1 = spin_sin_bounds.1.max(si);
                    spin_cos_bounds.0 = spin_cos_bounds.0.min(co);
                    spin_cos_bounds.1 = spin_cos_bounds.1.max(co);
                    let next_spin = spin_phase + spin_step;
                    spin_phase = if next_spin >= 1.0 {
                        next_spin - 1.0
                    } else {
                        next_spin
                    };
                }
            } else {
                for _ in 0..n {
                    let next_spin = spin_phase + spin_step;
                    spin_phase = if next_spin >= 1.0 {
                        next_spin - 1.0
                    } else {
                        next_spin
                    };
                }
            }
            let mut chorus_sin_bounds = (f32::INFINITY, f32::NEG_INFINITY);
            let mut chorus_cos_bounds = (f32::INFINITY, f32::NEG_INFINITY);
            if has_chorus {
                for k in 0..n {
                    let (si, co) = (std::f32::consts::TAU * chorus_phase).sin_cos();
                    chorus_sin[k] = si;
                    chorus_cos[k] = co;
                    chorus_sin_bounds.0 = chorus_sin_bounds.0.min(si);
                    chorus_sin_bounds.1 = chorus_sin_bounds.1.max(si);
                    chorus_cos_bounds.0 = chorus_cos_bounds.0.min(co);
                    chorus_cos_bounds.1 = chorus_cos_bounds.1.max(co);
                    let next_chorus = chorus_phase + chorus_step;
                    chorus_phase = if next_chorus >= 1.0 {
                        next_chorus - 1.0
                    } else {
                        next_chorus
                    };
                }
            } else {
                for _ in 0..n {
                    let next_chorus = chorus_phase + chorus_step;
                    chorus_phase = if next_chorus >= 1.0 {
                        next_chorus - 1.0
                    } else {
                        next_chorus
                    };
                }
            }

            reverb_stage1_input_filters_stereo(
                chunk,
                n,
                excitation,
                high_filter,
                low_filter,
                lo_cut,
                hi_cut,
                &mut low_s0,
                &mut low_s1,
                &mut high_s0,
                &mut high_s1,
                &mut clamped_in0,
                &mut clamped_in1,
                &mut filtered0,
                &mut filtered1,
            );

            let neg_spin_sin_bounds = (-spin_sin_bounds.1, -spin_sin_bounds.0);
            if has_spin {
                reverb_stage1_early_and_late::<true>(
                    &filtered0,
                    n,
                    in_buf0,
                    &mut in_cur0,
                    in_max0,
                    late_delay_whole,
                    late_delay_frac,
                    &spin_sin,
                    &spin_cos,
                    spin_sin_bounds,
                    spin_cos_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early0,
                    max_in_delay0,
                    &mut early0,
                    &mut late0,
                );
                reverb_stage1_early_and_late::<true>(
                    &filtered1,
                    n,
                    in_buf1,
                    &mut in_cur1,
                    in_max1,
                    late_delay_whole,
                    late_delay_frac,
                    &spin_cos,
                    &neg_spin_sin,
                    spin_cos_bounds,
                    neg_spin_sin_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early1,
                    max_in_delay1,
                    &mut early1,
                    &mut late1,
                );
            } else {
                reverb_stage1_early_and_late::<false>(
                    &filtered0,
                    n,
                    in_buf0,
                    &mut in_cur0,
                    in_max0,
                    late_delay_whole,
                    late_delay_frac,
                    &spin_sin,
                    &spin_cos,
                    spin_sin_bounds,
                    spin_cos_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early0,
                    max_in_delay0,
                    &mut early0,
                    &mut late0,
                );
                reverb_stage1_early_and_late::<false>(
                    &filtered1,
                    n,
                    in_buf1,
                    &mut in_cur1,
                    in_max1,
                    late_delay_whole,
                    late_delay_frac,
                    &spin_cos,
                    &neg_spin_sin,
                    spin_cos_bounds,
                    neg_spin_sin_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early1,
                    max_in_delay1,
                    &mut early1,
                    &mut late1,
                );
            }

            let can_batch_lines = (0..8)
                .all(|i| line_min_delay[i] >= n && line_max_delay[i] + n < line_bufs[i].len());
            if has_chorus {
                reverb_stage2_fdn_tank::<true>(
                    n,
                    &late0,
                    &late1,
                    &chorus_sin,
                    &chorus_cos,
                    chorus_sin_bounds,
                    chorus_cos_bounds,
                    chorus_depth,
                    &line_base,
                    &line_max,
                    &static_line,
                    can_batch_lines,
                    &mut line_bufs,
                    &mut line_cur,
                    rotations,
                    lo_alpha,
                    one_minus_lo_alpha,
                    hi_alpha,
                    one_minus_hi_alpha,
                    &fb_mid,
                    &fb_low_minus_mid,
                    &fb_high_ratio,
                    &fb_norm,
                    &mut feedback_low,
                    &mut feedback_high,
                    &mut diff0,
                    &mut diff1,
                );
            } else {
                reverb_stage2_fdn_tank::<false>(
                    n,
                    &late0,
                    &late1,
                    &chorus_sin,
                    &chorus_cos,
                    chorus_sin_bounds,
                    chorus_cos_bounds,
                    chorus_depth,
                    &line_base,
                    &line_max,
                    &static_line,
                    can_batch_lines,
                    &mut line_bufs,
                    &mut line_cur,
                    rotations,
                    lo_alpha,
                    one_minus_lo_alpha,
                    hi_alpha,
                    one_minus_hi_alpha,
                    &fb_mid,
                    &fb_low_minus_mid,
                    &fb_high_ratio,
                    &fb_norm,
                    &mut feedback_low,
                    &mut feedback_high,
                    &mut diff0,
                    &mut diff1,
                );
            }

            reverb_stage3_allpass_and_mix(
                chunk,
                &clamped_in0,
                &clamped_in1,
                &early0,
                &early1,
                &mut diff0,
                &mut diff1,
                ap_buf00,
                &mut ap_cur00,
                ap_buf01,
                &mut ap_cur01,
                ap_buf10,
                &mut ap_cur10,
                ap_buf11,
                &mut ap_cur11,
                allpass_a,
                allpass_whole,
                allpass_frac,
                reflect,
                diffuse_gain,
                stereo_scale,
                dry_gain,
                wet,
                &mut previous,
                &mut next,
            );
        }

        in0.cursor = in_cur0;
        in1.cursor = in_cur1;
        l0.cursor = line_cur[0];
        l1.cursor = line_cur[1];
        l2.cursor = line_cur[2];
        l3.cursor = line_cur[3];
        l4.cursor = line_cur[4];
        l5.cursor = line_cur[5];
        l6.cursor = line_cur[6];
        l7.cursor = line_cur[7];
        ap00.cursor = ap_cur00;
        ap01.cursor = ap_cur01;
        ap10.cursor = ap_cur10;
        ap11.cursor = ap_cur11;

        s.input_low = [[low_s0[0], low_s1[0]], [low_s0[1], low_s1[1]]];
        s.input_high = [[high_s0[0], high_s1[0]], [high_s0[1], high_s1[1]]];
        s.feedback_low = feedback_low;
        s.feedback_high = feedback_high;
        s.spin_phase = spin_phase;
        s.chorus_phase = chorus_phase;
        s.previous = previous;
        s.next = next;

        let count = frames.len();
        for ring in self.rings_mut() {
            ring.record_uncleared_writes(count);
        }
    }
}
