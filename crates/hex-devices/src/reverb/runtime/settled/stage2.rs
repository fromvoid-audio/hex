//! Stage 2 settled Reverb kernels: 8-lane FDN tank shaping and delay-line updates.
use super::*;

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

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_fdn_shape_8lanes_replay(
    n: usize,
    line_buf: &[[f32; CHUNK]; 8],
    lanes0: &mut [[f32; 4]; CHUNK],
    lanes1: &mut [[f32; 4]; CHUNK],
    late0: &[f32; CHUNK],
    late1: &[f32; CHUNK],
    lo_alpha: f32,
    one_minus_lo_alpha: f32,
    hi_alpha: f32,
    one_minus_hi_alpha: f32,
    mid0: [f32; 4],
    mid1: [f32; 4],
    lmm0: [f32; 4],
    lmm1: [f32; 4],
    hrat0: [f32; 4],
    hrat1: [f32; 4],
    norm0: [f32; 4],
    norm1: [f32; 4],
    lo0: &mut [f32; 4],
    lo1: &mut [f32; 4],
    hi0: &mut [f32; 4],
    hi1: &mut [f32; 4],
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let s0 = [
            line_buf[0][k],
            line_buf[1][k],
            line_buf[2][k],
            line_buf[3][k],
        ];
        let s1 = [
            line_buf[4][k],
            line_buf[5][k],
            line_buf[6][k],
            line_buf[7][k],
        ];
        let l0 = late0[k];
        let l1 = late1[k];
        let ex = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
        let mut out0 = [0.0_f32; 4];
        let mut out1 = [0.0_f32; 4];
        for i in 0..4 {
            let low_state0 = clean(lo_alpha * lo0[i] + one_minus_lo_alpha * s0[i]);
            lo0[i] = low_state0;
            let low_shaped0 = s0[i] * mid0[i] + low_state0 * lmm0[i];
            let high_state0 = clean(hi_alpha * hi0[i] + one_minus_hi_alpha * low_shaped0);
            hi0[i] = high_state0;
            let shaped0 = (high_state0 + (low_shaped0 - high_state0) * hrat0[i]) * norm0[i];
            out0[i] = shaped0 + ex[i];

            let low_state1 = clean(lo_alpha * lo1[i] + one_minus_lo_alpha * s1[i]);
            lo1[i] = low_state1;
            let low_shaped1 = s1[i] * mid1[i] + low_state1 * lmm1[i];
            let high_state1 = clean(hi_alpha * hi1[i] + one_minus_hi_alpha * low_shaped1);
            hi1[i] = high_state1;
            let shaped1 = (high_state1 + (low_shaped1 - high_state1) * hrat1[i]) * norm1[i];
            out1[i] = shaped1 + ex[i];
        }
        lanes0[k] = out0;
        lanes1[k] = out1;
    }
}

/// Lockstep dual-4-lane (`[0..4]` and `[4..8]`) FDN feedback shelf shaping and
/// late excitation injection. Runs both independent 4-lane NEON recurrences in
/// parallel per frame using a speculative unflushed/unclamped pass verified via
/// off-critical-path IEEE-754 magnitude bit bounds, falling back to exact
/// `clean()` replay if any state exits `[QUIET_FLOOR_F32, 32.0]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_fdn_shape_8lanes(
    n: usize,
    line_buf: &mut [[f32; CHUNK]; 8],
    lanes0: &mut [[f32; 4]; CHUNK],
    lanes1: &mut [[f32; 4]; CHUNK],
    late0: &[f32; CHUNK],
    late1: &[f32; CHUNK],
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
) {
    const QUIET_BITS: u32 = hex_dsp::QUIET_FLOOR_F32.to_bits();
    const BOUND_BITS: u32 = 32.0_f32.to_bits();

    let n = n.min(CHUNK);
    for k in 0..n {
        lanes0[k] = [
            line_buf[0][k],
            line_buf[1][k],
            line_buf[2][k],
            line_buf[3][k],
        ];
    }
    for k in 0..n {
        lanes1[k] = [
            line_buf[4][k],
            line_buf[5][k],
            line_buf[6][k],
            line_buf[7][k],
        ];
    }

    let mid0 = [fb_mid[0], fb_mid[1], fb_mid[2], fb_mid[3]];
    let mid1 = [fb_mid[4], fb_mid[5], fb_mid[6], fb_mid[7]];
    let lmm0 = [
        fb_low_minus_mid[0],
        fb_low_minus_mid[1],
        fb_low_minus_mid[2],
        fb_low_minus_mid[3],
    ];
    let lmm1 = [
        fb_low_minus_mid[4],
        fb_low_minus_mid[5],
        fb_low_minus_mid[6],
        fb_low_minus_mid[7],
    ];
    let hrat0 = [
        fb_high_ratio[0],
        fb_high_ratio[1],
        fb_high_ratio[2],
        fb_high_ratio[3],
    ];
    let hrat1 = [
        fb_high_ratio[4],
        fb_high_ratio[5],
        fb_high_ratio[6],
        fb_high_ratio[7],
    ];
    let norm0 = [fb_norm[0], fb_norm[1], fb_norm[2], fb_norm[3]];
    let norm1 = [fb_norm[4], fb_norm[5], fb_norm[6], fb_norm[7]];

    let saved_lo0 = [
        feedback_low_io[0],
        feedback_low_io[1],
        feedback_low_io[2],
        feedback_low_io[3],
    ];
    let saved_lo1 = [
        feedback_low_io[4],
        feedback_low_io[5],
        feedback_low_io[6],
        feedback_low_io[7],
    ];
    let saved_hi0 = [
        feedback_high_io[0],
        feedback_high_io[1],
        feedback_high_io[2],
        feedback_high_io[3],
    ];
    let saved_hi1 = [
        feedback_high_io[4],
        feedback_high_io[5],
        feedback_high_io[6],
        feedback_high_io[7],
    ];

    let mut lo0 = saved_lo0;
    let mut lo1 = saved_lo1;
    let mut hi0 = saved_hi0;
    let mut hi1 = saved_hi1;
    let mut min_bits0 = [u32::MAX; 4];
    let mut max_bits0 = [0_u32; 4];
    let mut min_bits1 = [u32::MAX; 4];
    let mut max_bits1 = [0_u32; 4];

    for k in 0..n {
        let s0 = lanes0[k];
        let s1 = lanes1[k];
        let l0 = late0[k];
        let l1 = late1[k];
        let ex = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
        let mut out0 = [0.0_f32; 4];
        let mut out1 = [0.0_f32; 4];
        for i in 0..4 {
            let low_state0 = lo_alpha * lo0[i] + one_minus_lo_alpha * s0[i];
            lo0[i] = low_state0;
            let low_shaped0 = s0[i] * mid0[i] + low_state0 * lmm0[i];
            let high_state0 = hi_alpha * hi0[i] + one_minus_hi_alpha * low_shaped0;
            hi0[i] = high_state0;
            let shaped0 = (high_state0 + (low_shaped0 - high_state0) * hrat0[i]) * norm0[i];
            out0[i] = shaped0 + ex[i];
            let a_lo0 = low_state0.to_bits() & 0x7FFF_FFFF;
            let a_hi0 = high_state0.to_bits() & 0x7FFF_FFFF;
            min_bits0[i] = min_bits0[i].min(a_lo0).min(a_hi0);
            max_bits0[i] = max_bits0[i].max(a_lo0).max(a_hi0);

            let low_state1 = lo_alpha * lo1[i] + one_minus_lo_alpha * s1[i];
            lo1[i] = low_state1;
            let low_shaped1 = s1[i] * mid1[i] + low_state1 * lmm1[i];
            let high_state1 = hi_alpha * hi1[i] + one_minus_hi_alpha * low_shaped1;
            hi1[i] = high_state1;
            let shaped1 = (high_state1 + (low_shaped1 - high_state1) * hrat1[i]) * norm1[i];
            out1[i] = shaped1 + ex[i];
            let a_lo1 = low_state1.to_bits() & 0x7FFF_FFFF;
            let a_hi1 = high_state1.to_bits() & 0x7FFF_FFFF;
            min_bits1[i] = min_bits1[i].min(a_lo1).min(a_hi1);
            max_bits1[i] = max_bits1[i].max(a_lo1).max(a_hi1);
        }
        lanes0[k] = out0;
        lanes1[k] = out1;
    }

    let min_all = min_bits0[0]
        .min(min_bits0[1])
        .min(min_bits0[2])
        .min(min_bits0[3])
        .min(min_bits1[0])
        .min(min_bits1[1])
        .min(min_bits1[2])
        .min(min_bits1[3]);
    let max_all = max_bits0[0]
        .max(max_bits0[1])
        .max(max_bits0[2])
        .max(max_bits0[3])
        .max(max_bits1[0])
        .max(max_bits1[1])
        .max(max_bits1[2])
        .max(max_bits1[3]);
    if n > 0 && (min_all < QUIET_BITS || max_all > BOUND_BITS) {
        lo0 = saved_lo0;
        lo1 = saved_lo1;
        hi0 = saved_hi0;
        hi1 = saved_hi1;
        reverb_fdn_shape_8lanes_replay(
            n,
            line_buf,
            lanes0,
            lanes1,
            late0,
            late1,
            lo_alpha,
            one_minus_lo_alpha,
            hi_alpha,
            one_minus_hi_alpha,
            mid0,
            mid1,
            lmm0,
            lmm1,
            hrat0,
            hrat1,
            norm0,
            norm1,
            &mut lo0,
            &mut lo1,
            &mut hi0,
            &mut hi1,
        );
    }

    feedback_low_io[0..4].copy_from_slice(&lo0);
    feedback_low_io[4..8].copy_from_slice(&lo1);
    feedback_high_io[0..4].copy_from_slice(&hi0);
    feedback_high_io[4..8].copy_from_slice(&hi1);

    for k in 0..n {
        let o = lanes0[k];
        line_buf[0][k] = o[0];
        line_buf[1][k] = o[1];
        line_buf[2][k] = o[2];
        line_buf[3][k] = o[3];
    }
    for k in 0..n {
        let o = lanes1[k];
        line_buf[4][k] = o[0];
        line_buf[5][k] = o[1];
        line_buf[6][k] = o[2];
        line_buf[7][k] = o[3];
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reverb_fdn_core_chunk(
    n: usize,
    line_buf: &mut [[f32; CHUNK]; 8],
    lanes0: &mut [[f32; 4]; CHUNK],
    lanes1: &mut [[f32; 4]; CHUNK],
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
    diff0_out: &mut [f32; CHUNK],
    diff1_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let d0 = line_buf[0][k];
        let d1 = line_buf[1][k];
        let d2 = line_buf[2][k];
        let d3 = line_buf[3][k];
        let d4 = line_buf[4][k];
        let d5 = line_buf[5][k];
        let d6 = line_buf[6][k];
        let d7 = line_buf[7][k];
        diff0_out[k] = (d0 + d1 - d2 - d3 + d4 + d5 - d6 - d7) * 0.25;
        diff1_out[k] = (d0 + d1 + d2 + d3 - d4 - d5 - d6 - d7) * 0.25;
    }

    if let Some((sin, cos)) = rotations[0] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_buf;
        scatter_pair_chunk(x0, x1, sin, cos, n);
        scatter_pair_chunk(x2, x3, sin, cos, n);
        scatter_pair_chunk(x4, x5, sin, cos, n);
        scatter_pair_chunk(x6, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = rotations[1] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_buf;
        scatter_pair_chunk(x0, x2, sin, cos, n);
        scatter_pair_chunk(x1, x3, sin, cos, n);
        scatter_pair_chunk(x4, x6, sin, cos, n);
        scatter_pair_chunk(x5, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = rotations[2] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = line_buf;
        scatter_pair_chunk(x0, x4, sin, cos, n);
        scatter_pair_chunk(x1, x5, sin, cos, n);
        scatter_pair_chunk(x2, x6, sin, cos, n);
        scatter_pair_chunk(x3, x7, sin, cos, n);
    }

    reverb_fdn_shape_8lanes(
        n,
        line_buf,
        lanes0,
        lanes1,
        late0,
        late1,
        lo_alpha,
        one_minus_lo_alpha,
        hi_alpha,
        one_minus_hi_alpha,
        fb_mid,
        fb_low_minus_mid,
        fb_high_ratio,
        fb_norm,
        feedback_low_io,
        feedback_high_io,
    );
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
pub(super) fn reverb_stage2_fdn_tank<const HAS_CHORUS: bool>(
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
    line_scratch: &mut [[f32; CHUNK]; 8],
    fdn_lanes0: &mut [[f32; 4]; CHUNK],
    fdn_lanes1: &mut [[f32; 4]; CHUNK],
    diff0_out: &mut [f32; CHUNK],
    diff1_out: &mut [f32; CHUNK],
) {
    let n = n.min(CHUNK);
    if can_batch_lines {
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
                    &mut line_scratch[i],
                    n,
                );
            }
        } else {
            for i in 0..8 {
                let (w, f) = static_line[i];
                read_fixed_span(line_bufs[i], line_cur[i], w, f, &mut line_scratch[i], n);
            }
        }

        reverb_fdn_core_chunk(
            n,
            line_scratch,
            fdn_lanes0,
            fdn_lanes1,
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
            diff0_out,
            diff1_out,
        );

        for i in 0..8 {
            push_span_cleaned(line_bufs[i], &mut line_cur[i], &line_scratch[i], n);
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
