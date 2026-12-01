//! Stage 1 settled Reverb kernels: stereo input filters and early/late tap extraction.
use super::*;

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_stage1_input_filters_replay(
    clamped_in0: &[f32; CHUNK],
    clamped_in1: &[f32; CHUNK],
    n: usize,
    excitation: f32,
    high_filter: InputFilter,
    low_filter: InputFilter,
    lo_cut: f32,
    hi_cut: f32,
    s0: &mut [f32; 4],
    s1: &mut [f32; 4],
    m_prev: &mut [f32; 2],
    filtered0: &mut [f32; CHUNK],
    filtered1: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    let mix = [lo_cut, lo_cut, hi_cut, hi_cut];
    for k in 1..n {
        let inp4 = [
            clamped_in0[k] * excitation,
            clamped_in1[k] * excitation,
            m_prev[0],
            m_prev[1],
        ];
        let out4 = high_filter.apply_stereo_high_low(low_filter, s0, s1, inp4);
        let res4: [f32; 4] = std::array::from_fn(|i| inp4[i] + (out4[i] - inp4[i]) * mix[i]);
        *m_prev = [res4[0], res4[1]];
        filtered0[k - 1] = res4[2];
        filtered1[k - 1] = res4[3];
    }
}

/// Outlined 1-sample software-pipelined 4-lane `f32x4` input high-pass +
/// low-pass SVF cascade, running `high_filter` on frame `k` and `low_filter` on
/// frame `k - 1` simultaneously while preserving 0-ULP bit-exact parity with
/// per-channel `InputFilter::apply`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn reverb_stage1_input_filters_stereo(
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
    const QUIET_BITS: u32 = hex_dsp::QUIET_FLOOR_F32.to_bits();
    const BOUND_BITS: u32 = 32.0_f32.to_bits();

    let n = n.min(CHUNK).min(chunk.len());
    if n == 0 {
        return;
    }
    let mut ls0 = *low_s0;
    let mut ls1 = *low_s1;
    let mut hs0 = *high_s0;
    let mut hs1 = *high_s1;

    // Prologue (k = 0): advance high_filter so low_filter can execute in
    // lockstep 1 sample behind inside the 4-lane main loop.
    let inp0 = chunk[0][0].clamp(-16.0, 16.0);
    let inp1 = chunk[0][1].clamp(-16.0, 16.0);
    clamped_in0[0] = inp0;
    clamped_in1[0] = inp1;
    let x0 = inp0 * excitation;
    let x1 = inp1 * excitation;
    let high0 = high_filter.apply_stereo(&mut ls0, &mut ls1, [x0, x1], true);
    let mut m_prev = [x0 + (high0[0] - x0) * lo_cut, x1 + (high0[1] - x1) * lo_cut];

    if n > 1 {
        let saved_s0 = [ls0[0], ls0[1], hs0[0], hs0[1]];
        let saved_s1 = [ls1[0], ls1[1], hs1[0], hs1[1]];
        let saved_m_prev = m_prev;
        let mut s0 = saved_s0;
        let mut s1 = saved_s1;
        let mix = [lo_cut, lo_cut, hi_cut, hi_cut];
        let mut min_bits = [u32::MAX; 4];
        let mut max_bits = [0_u32; 4];
        for k in 1..n {
            let c0 = chunk[k][0].clamp(-16.0, 16.0);
            let c1 = chunk[k][1].clamp(-16.0, 16.0);
            clamped_in0[k] = c0;
            clamped_in1[k] = c1;
            let inp4 = [c0 * excitation, c1 * excitation, m_prev[0], m_prev[1]];
            let out4 =
                high_filter.apply_stereo_high_low_unbounded(low_filter, &mut s0, &mut s1, inp4);
            for i in 0..4 {
                let a0 = s0[i].to_bits() & 0x7FFF_FFFF;
                let a1 = s1[i].to_bits() & 0x7FFF_FFFF;
                let ao = out4[i].to_bits() & 0x7FFF_FFFF;
                min_bits[i] = min_bits[i].min(a0).min(a1).min(ao);
                max_bits[i] = max_bits[i].max(a0).max(a1).max(ao);
            }
            let res4: [f32; 4] = std::array::from_fn(|i| inp4[i] + (out4[i] - inp4[i]) * mix[i]);
            m_prev = [res4[0], res4[1]];
            filtered0[k - 1] = res4[2];
            filtered1[k - 1] = res4[3];
        }
        let min_all = min_bits[0]
            .min(min_bits[1])
            .min(min_bits[2])
            .min(min_bits[3]);
        let max_all = max_bits[0]
            .max(max_bits[1])
            .max(max_bits[2])
            .max(max_bits[3]);
        if min_all < QUIET_BITS || max_all > BOUND_BITS {
            s0 = saved_s0;
            s1 = saved_s1;
            m_prev = saved_m_prev;
            reverb_stage1_input_filters_replay(
                clamped_in0,
                clamped_in1,
                n,
                excitation,
                high_filter,
                low_filter,
                lo_cut,
                hi_cut,
                &mut s0,
                &mut s1,
                &mut m_prev,
                filtered0,
                filtered1,
            );
        }
        ls0 = [s0[0], s0[1]];
        ls1 = [s1[0], s1[1]];
        hs0 = [s0[2], s0[3]];
        hs1 = [s1[2], s1[3]];
    }

    // Epilogue (k = n - 1): complete low_filter on the final sample.
    let low_last = low_filter.apply_stereo(&mut hs0, &mut hs1, m_prev, false);
    filtered0[n - 1] = m_prev[0] + (low_last[0] - m_prev[0]) * hi_cut;
    filtered1[n - 1] = m_prev[1] + (low_last[1] - m_prev[1]) * hi_cut;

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

/// Fused single-pass 8-tap spin-modulated early-reflection kernel used whenever
/// all 8 taps stay unclamped, non-wrapping, and at constant integer delay across
/// the chunk (~85-95% of chunks). Loads `sin_arr[k]`/`cos_arr[k]` once per frame,
/// accumulates all 8 taps in exact `0..8` order in registers, and fuses the
/// `late_out[k] += early * 0.25` injection in the same loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_early_8taps_modulated_fused(
    in_buf: &[f32],
    starts: &[usize; 8],
    wf: &[f32; 8],
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    spin_scale: f32,
    predelay: f32,
    early_base: &[f32; 8],
    early_weight_signed: &[f32; 8],
    early_out: &mut [f32; CHUNK],
    late_out: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
    if n == 0 {
        return;
    }
    let s0 = starts[0];
    let s1 = starts[1];
    let s2 = starts[2];
    let s3 = starts[3];
    let s4 = starts[4];
    let s5 = starts[5];
    let s6 = starts[6];
    let s7 = starts[7];
    // Each tap reads adjacent `[s - 1 + k]` (older) and `[s + k]` (newer), so
    // one `n + 1`-element slice per tap halves both bounds checks and pointer
    // registers (8 instead of 16) while preserving vectorization.
    let b0 = &in_buf[s0 - 1..s0 + n];
    let b1 = &in_buf[s1 - 1..s1 + n];
    let b2 = &in_buf[s2 - 1..s2 + n];
    let b3 = &in_buf[s3 - 1..s3 + n];
    let b4 = &in_buf[s4 - 1..s4 + n];
    let b5 = &in_buf[s5 - 1..s5 + n];
    let b6 = &in_buf[s6 - 1..s6 + n];
    let b7 = &in_buf[s7 - 1..s7 + n];
    let eb = *early_base;
    let w = *early_weight_signed;
    let wf = *wf;
    for k in 0..n {
        let si = sin_arr[k];
        let co = cos_arr[k];
        let mut acc = {
            let spin = (si * SPIN_TAP_COS[0] + co * SPIN_TAP_SIN[0]) * spin_scale;
            let frac = (predelay + (eb[0] + spin) + 1.0) - wf[0];
            let newer = b0[k + 1];
            (newer + frac * (b0[k] - newer)) * w[0]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[1] + co * SPIN_TAP_SIN[1]) * spin_scale;
            let frac = (predelay + (eb[1] + spin) + 1.0) - wf[1];
            let newer = b1[k + 1];
            (newer + frac * (b1[k] - newer)) * w[1]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[2] + co * SPIN_TAP_SIN[2]) * spin_scale;
            let frac = (predelay + (eb[2] + spin) + 1.0) - wf[2];
            let newer = b2[k + 1];
            (newer + frac * (b2[k] - newer)) * w[2]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[3] + co * SPIN_TAP_SIN[3]) * spin_scale;
            let frac = (predelay + (eb[3] + spin) + 1.0) - wf[3];
            let newer = b3[k + 1];
            (newer + frac * (b3[k] - newer)) * w[3]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[4] + co * SPIN_TAP_SIN[4]) * spin_scale;
            let frac = (predelay + (eb[4] + spin) + 1.0) - wf[4];
            let newer = b4[k + 1];
            (newer + frac * (b4[k] - newer)) * w[4]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[5] + co * SPIN_TAP_SIN[5]) * spin_scale;
            let frac = (predelay + (eb[5] + spin) + 1.0) - wf[5];
            let newer = b5[k + 1];
            (newer + frac * (b5[k] - newer)) * w[5]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[6] + co * SPIN_TAP_SIN[6]) * spin_scale;
            let frac = (predelay + (eb[6] + spin) + 1.0) - wf[6];
            let newer = b6[k + 1];
            (newer + frac * (b6[k] - newer)) * w[6]
        };
        acc += {
            let spin = (si * SPIN_TAP_COS[7] + co * SPIN_TAP_SIN[7]) * spin_scale;
            let frac = (predelay + (eb[7] + spin) + 1.0) - wf[7];
            let newer = b7[k + 1];
            (newer + frac * (b7[k] - newer)) * w[7]
        };
        early_out[k] = acc;
        late_out[k] += acc * 0.25;
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_early_8taps_static_fused(
    in_buf: &[f32],
    starts: &[usize; 8],
    fracs: &[f32; 8],
    early_weight_signed: &[f32; 8],
    early_out: &mut [f32; CHUNK],
    late_out: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
    if n == 0 {
        return;
    }
    let s0 = starts[0];
    let s1 = starts[1];
    let s2 = starts[2];
    let s3 = starts[3];
    let s4 = starts[4];
    let s5 = starts[5];
    let s6 = starts[6];
    let s7 = starts[7];
    let b0 = &in_buf[s0 - 1..s0 + n];
    let b1 = &in_buf[s1 - 1..s1 + n];
    let b2 = &in_buf[s2 - 1..s2 + n];
    let b3 = &in_buf[s3 - 1..s3 + n];
    let b4 = &in_buf[s4 - 1..s4 + n];
    let b5 = &in_buf[s5 - 1..s5 + n];
    let b6 = &in_buf[s6 - 1..s6 + n];
    let b7 = &in_buf[s7 - 1..s7 + n];
    let f = *fracs;
    let w = *early_weight_signed;
    for k in 0..n {
        let mut acc = {
            let newer = b0[k + 1];
            (newer + f[0] * (b0[k] - newer)) * w[0]
        };
        acc += {
            let newer = b1[k + 1];
            (newer + f[1] * (b1[k] - newer)) * w[1]
        };
        acc += {
            let newer = b2[k + 1];
            (newer + f[2] * (b2[k] - newer)) * w[2]
        };
        acc += {
            let newer = b3[k + 1];
            (newer + f[3] * (b3[k] - newer)) * w[3]
        };
        acc += {
            let newer = b4[k + 1];
            (newer + f[4] * (b4[k] - newer)) * w[4]
        };
        acc += {
            let newer = b5[k + 1];
            (newer + f[5] * (b5[k] - newer)) * w[5]
        };
        acc += {
            let newer = b6[k + 1];
            (newer + f[6] * (b6[k] - newer)) * w[6]
        };
        acc += {
            let newer = b7[k + 1];
            (newer + f[7] * (b7[k] - newer)) * w[7]
        };
        early_out[k] = acc;
        late_out[k] += acc * 0.25;
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_early_8taps_modulated_per_tap(
    in_buf: &[f32],
    cur_after_0: usize,
    in_max: f32,
    sin_arr: &[f32; CHUNK],
    cos_arr: &[f32; CHUNK],
    sin_bounds: (f32, f32),
    cos_bounds: (f32, f32),
    spin_scale: f32,
    predelay: f32,
    early_base: &[f32; 8],
    early_weight_signed: &[f32; 8],
    early_out: &mut [f32; CHUNK],
    late_out: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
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
    for k in 0..n {
        late_out[k] += early_out[k] * 0.25;
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn reverb_stage1_early_and_late<const HAS_SPIN: bool>(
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
            let mut starts = [0usize; 8];
            let mut wf = [0.0f32; 8];
            let mut all_fused = true;
            for i in 0..8 {
                let tc = SPIN_TAP_COS[i];
                let ts = SPIN_TAP_SIN[i];
                let (s_lo, s_hi) = if tc >= 0.0 {
                    (sin_bounds.0 * tc, sin_bounds.1 * tc)
                } else {
                    (sin_bounds.1 * tc, sin_bounds.0 * tc)
                };
                let (c_lo, c_hi) = if ts >= 0.0 {
                    (cos_bounds.0 * ts, cos_bounds.1 * ts)
                } else {
                    (cos_bounds.1 * ts, cos_bounds.0 * ts)
                };
                let raw_lo = early_base[i] + (s_lo + c_lo) * spin_scale;
                let raw_hi = early_base[i] + (s_hi + c_hi) * spin_scale;
                let d_lo = predelay + raw_lo + 1.0;
                let d_hi = predelay + raw_hi + 1.0;
                if !(raw_lo >= 0.0 && d_lo >= 1.0 && d_hi <= in_max) {
                    all_fused = false;
                    break;
                }
                let wf_lo = d_lo.floor();
                let wf_hi = d_hi.floor();
                if wf_lo != wf_hi {
                    all_fused = false;
                    break;
                }
                let w0 = wf_lo as usize;
                let start_a = if cur_after_0 >= w0 {
                    cur_after_0 - w0
                } else {
                    cur_after_0 + len - w0
                };
                if start_a < 1 || start_a + n > len {
                    all_fused = false;
                    break;
                }
                starts[i] = start_a;
                wf[i] = wf_lo;
            }
            if all_fused {
                reverb_early_8taps_modulated_fused(
                    in_buf,
                    &starts,
                    &wf,
                    sin_arr,
                    cos_arr,
                    spin_scale,
                    predelay,
                    early_base,
                    early_weight_signed,
                    early_out,
                    late_out,
                    n,
                );
            } else {
                reverb_early_8taps_modulated_per_tap(
                    in_buf,
                    cur_after_0,
                    in_max,
                    sin_arr,
                    cos_arr,
                    sin_bounds,
                    cos_bounds,
                    spin_scale,
                    predelay,
                    early_base,
                    early_weight_signed,
                    early_out,
                    late_out,
                    n,
                );
            }
            return;
        } else {
            let mut starts = [0usize; 8];
            let mut fracs = [0.0f32; 8];
            let mut all_fused = true;
            for i in 0..8 {
                let (w0, f0) = static_early[i];
                let start_a = if cur_after_0 >= w0 {
                    cur_after_0 - w0
                } else {
                    cur_after_0 + len - w0
                };
                if start_a < 1 || start_a + n > len {
                    all_fused = false;
                    break;
                }
                starts[i] = start_a;
                fracs[i] = f0;
            }
            if all_fused {
                reverb_early_8taps_static_fused(
                    in_buf,
                    &starts,
                    &fracs,
                    early_weight_signed,
                    early_out,
                    late_out,
                    n,
                );
                return;
            }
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
