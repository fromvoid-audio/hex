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

#[derive(Clone, Copy)]
pub(super) struct FdnShelfCoeffs {
    pub(super) lo_alpha: f32,
    pub(super) one_minus_lo_alpha: f32,
    pub(super) hi_alpha: f32,
    pub(super) one_minus_hi_alpha: f32,
    pub(super) fb_mid: [f32; 8],
    pub(super) fb_low_minus_mid: [f32; 8],
    pub(super) fb_high_ratio: [f32; 8],
    pub(super) fb_norm: [f32; 8],
}

#[derive(Clone, Copy)]
pub(super) struct FdnFeedbackState {
    pub(super) low: [f32; 8],
    pub(super) high: [f32; 8],
}

#[derive(Clone, Copy)]
struct FdnSplitShelfCoeffs {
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
}

#[derive(Clone, Copy)]
struct FdnSplitFeedbackState {
    lo0: [f32; 4],
    lo1: [f32; 4],
    hi0: [f32; 4],
    hi1: [f32; 4],
}

#[derive(Clone, Copy)]
pub(super) struct FdnTankParams {
    pub(super) chorus_depth: f32,
    pub(super) line_base: [f32; 8],
    pub(super) line_max: [f32; 8],
    pub(super) static_line: [(usize, f32); 8],
    pub(super) rotations: Rotations,
    pub(super) shelf: FdnShelfCoeffs,
}

#[derive(Clone, Copy)]
pub(super) struct FdnChunkWindow {
    pub(super) n: usize,
    pub(super) chorus_sin_bounds: (f32, f32),
    pub(super) chorus_cos_bounds: (f32, f32),
    pub(super) can_batch_lines: bool,
}

#[cold]
#[inline(never)]
fn reverb_fdn_shape_8lanes_replay(
    n: usize,
    coeffs: &FdnSplitShelfCoeffs,
    state: &mut FdnSplitFeedbackState,
    scratch: &mut ReverbSettledScratch,
) {
    let FdnSplitShelfCoeffs {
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
    } = *coeffs;
    let n = n.min(CHUNK);
    for k in 0..n {
        let s0 = [
            scratch.line_buf[0][k],
            scratch.line_buf[1][k],
            scratch.line_buf[2][k],
            scratch.line_buf[3][k],
        ];
        let s1 = [
            scratch.line_buf[4][k],
            scratch.line_buf[5][k],
            scratch.line_buf[6][k],
            scratch.line_buf[7][k],
        ];
        let l0 = scratch.late0[k];
        let l1 = scratch.late1[k];
        let ex = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
        let mut out0 = [0.0_f32; 4];
        let mut out1 = [0.0_f32; 4];
        for i in 0..4 {
            let low_state0 = clean(lo_alpha * state.lo0[i] + one_minus_lo_alpha * s0[i]);
            state.lo0[i] = low_state0;
            let low_shaped0 = s0[i] * mid0[i] + low_state0 * lmm0[i];
            let high_state0 = clean(hi_alpha * state.hi0[i] + one_minus_hi_alpha * low_shaped0);
            state.hi0[i] = high_state0;
            let shaped0 = (high_state0 + (low_shaped0 - high_state0) * hrat0[i]) * norm0[i];
            out0[i] = shaped0 + ex[i];

            let low_state1 = clean(lo_alpha * state.lo1[i] + one_minus_lo_alpha * s1[i]);
            state.lo1[i] = low_state1;
            let low_shaped1 = s1[i] * mid1[i] + low_state1 * lmm1[i];
            let high_state1 = clean(hi_alpha * state.hi1[i] + one_minus_hi_alpha * low_shaped1);
            state.hi1[i] = high_state1;
            let shaped1 = (high_state1 + (low_shaped1 - high_state1) * hrat1[i]) * norm1[i];
            out1[i] = shaped1 + ex[i];
        }
        scratch.fdn_lanes0[k] = out0;
        scratch.fdn_lanes1[k] = out1;
    }
}

/// Lockstep dual-4-lane (`[0..4]` and `[4..8]`) FDN feedback shelf shaping and
/// late excitation injection. Runs both independent 4-lane NEON recurrences in
/// parallel per frame using a speculative unflushed/unclamped pass verified via
/// off-critical-path IEEE-754 magnitude bit bounds, falling back to exact
/// `clean()` replay if any state exits `[QUIET_FLOOR_F32, 32.0]`.
#[inline(never)]
fn reverb_fdn_shape_8lanes(
    n: usize,
    coeffs: &FdnShelfCoeffs,
    feedback: &mut FdnFeedbackState,
    scratch: &mut ReverbSettledScratch,
) {
    const QUIET_BITS: u32 = hex_dsp::QUIET_FLOOR_F32.to_bits();
    const BOUND_BITS: u32 = 32.0_f32.to_bits();

    let n = n.min(CHUNK);
    for k in 0..n {
        scratch.fdn_lanes0[k] = [
            scratch.line_buf[0][k],
            scratch.line_buf[1][k],
            scratch.line_buf[2][k],
            scratch.line_buf[3][k],
        ];
    }
    for k in 0..n {
        scratch.fdn_lanes1[k] = [
            scratch.line_buf[4][k],
            scratch.line_buf[5][k],
            scratch.line_buf[6][k],
            scratch.line_buf[7][k],
        ];
    }

    let lo_alpha = coeffs.lo_alpha;
    let one_minus_lo_alpha = coeffs.one_minus_lo_alpha;
    let hi_alpha = coeffs.hi_alpha;
    let one_minus_hi_alpha = coeffs.one_minus_hi_alpha;
    let mid0 = [
        coeffs.fb_mid[0],
        coeffs.fb_mid[1],
        coeffs.fb_mid[2],
        coeffs.fb_mid[3],
    ];
    let mid1 = [
        coeffs.fb_mid[4],
        coeffs.fb_mid[5],
        coeffs.fb_mid[6],
        coeffs.fb_mid[7],
    ];
    let lmm0 = [
        coeffs.fb_low_minus_mid[0],
        coeffs.fb_low_minus_mid[1],
        coeffs.fb_low_minus_mid[2],
        coeffs.fb_low_minus_mid[3],
    ];
    let lmm1 = [
        coeffs.fb_low_minus_mid[4],
        coeffs.fb_low_minus_mid[5],
        coeffs.fb_low_minus_mid[6],
        coeffs.fb_low_minus_mid[7],
    ];
    let hrat0 = [
        coeffs.fb_high_ratio[0],
        coeffs.fb_high_ratio[1],
        coeffs.fb_high_ratio[2],
        coeffs.fb_high_ratio[3],
    ];
    let hrat1 = [
        coeffs.fb_high_ratio[4],
        coeffs.fb_high_ratio[5],
        coeffs.fb_high_ratio[6],
        coeffs.fb_high_ratio[7],
    ];
    let norm0 = [
        coeffs.fb_norm[0],
        coeffs.fb_norm[1],
        coeffs.fb_norm[2],
        coeffs.fb_norm[3],
    ];
    let norm1 = [
        coeffs.fb_norm[4],
        coeffs.fb_norm[5],
        coeffs.fb_norm[6],
        coeffs.fb_norm[7],
    ];

    let saved_lo0 = [
        feedback.low[0],
        feedback.low[1],
        feedback.low[2],
        feedback.low[3],
    ];
    let saved_lo1 = [
        feedback.low[4],
        feedback.low[5],
        feedback.low[6],
        feedback.low[7],
    ];
    let saved_hi0 = [
        feedback.high[0],
        feedback.high[1],
        feedback.high[2],
        feedback.high[3],
    ];
    let saved_hi1 = [
        feedback.high[4],
        feedback.high[5],
        feedback.high[6],
        feedback.high[7],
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
        let s0 = scratch.fdn_lanes0[k];
        let s1 = scratch.fdn_lanes1[k];
        let l0 = scratch.late0[k];
        let l1 = scratch.late1[k];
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
        scratch.fdn_lanes0[k] = out0;
        scratch.fdn_lanes1[k] = out1;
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
        let mut replay_state = FdnSplitFeedbackState {
            lo0: saved_lo0,
            lo1: saved_lo1,
            hi0: saved_hi0,
            hi1: saved_hi1,
        };
        let split_coeffs = FdnSplitShelfCoeffs {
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
        };
        reverb_fdn_shape_8lanes_replay(n, &split_coeffs, &mut replay_state, scratch);
        lo0 = replay_state.lo0;
        lo1 = replay_state.lo1;
        hi0 = replay_state.hi0;
        hi1 = replay_state.hi1;
    }

    feedback.low[0..4].copy_from_slice(&lo0);
    feedback.low[4..8].copy_from_slice(&lo1);
    feedback.high[0..4].copy_from_slice(&hi0);
    feedback.high[4..8].copy_from_slice(&hi1);

    for k in 0..n {
        let o = scratch.fdn_lanes0[k];
        scratch.line_buf[0][k] = o[0];
        scratch.line_buf[1][k] = o[1];
        scratch.line_buf[2][k] = o[2];
        scratch.line_buf[3][k] = o[3];
    }
    for k in 0..n {
        let o = scratch.fdn_lanes1[k];
        scratch.line_buf[4][k] = o[0];
        scratch.line_buf[5][k] = o[1];
        scratch.line_buf[6][k] = o[2];
        scratch.line_buf[7][k] = o[3];
    }
}

#[inline(never)]
fn reverb_fdn_core_chunk(
    n: usize,
    params: &FdnTankParams,
    feedback: &mut FdnFeedbackState,
    scratch: &mut ReverbSettledScratch,
) {
    let n = n.min(CHUNK);
    for k in 0..n {
        let d0 = scratch.line_buf[0][k];
        let d1 = scratch.line_buf[1][k];
        let d2 = scratch.line_buf[2][k];
        let d3 = scratch.line_buf[3][k];
        let d4 = scratch.line_buf[4][k];
        let d5 = scratch.line_buf[5][k];
        let d6 = scratch.line_buf[6][k];
        let d7 = scratch.line_buf[7][k];
        scratch.stage_buf0[k] = (d0 + d1 - d2 - d3 + d4 + d5 - d6 - d7) * 0.25;
        scratch.stage_buf1[k] = (d0 + d1 + d2 + d3 - d4 - d5 - d6 - d7) * 0.25;
    }

    if let Some((sin, cos)) = params.rotations[0] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = &mut scratch.line_buf;
        scatter_pair_chunk(x0, x1, sin, cos, n);
        scatter_pair_chunk(x2, x3, sin, cos, n);
        scatter_pair_chunk(x4, x5, sin, cos, n);
        scatter_pair_chunk(x6, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = params.rotations[1] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = &mut scratch.line_buf;
        scatter_pair_chunk(x0, x2, sin, cos, n);
        scatter_pair_chunk(x1, x3, sin, cos, n);
        scatter_pair_chunk(x4, x6, sin, cos, n);
        scatter_pair_chunk(x5, x7, sin, cos, n);
    }
    if let Some((sin, cos)) = params.rotations[2] {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = &mut scratch.line_buf;
        scatter_pair_chunk(x0, x4, sin, cos, n);
        scatter_pair_chunk(x1, x5, sin, cos, n);
        scatter_pair_chunk(x2, x6, sin, cos, n);
        scatter_pair_chunk(x3, x7, sin, cos, n);
    }

    reverb_fdn_shape_8lanes(n, &params.shelf, feedback, scratch);
}

#[cold]
#[inline(never)]
fn reverb_stage2_fallback<const HAS_CHORUS: bool>(
    n: usize,
    params: &FdnTankParams,
    line_bufs: &mut [&mut [f32]; 8],
    line_cur: &mut [usize; 8],
    feedback: &mut FdnFeedbackState,
    scratch: &mut ReverbSettledScratch,
) {
    let n = n.min(CHUNK);
    let shelf = &params.shelf;
    for k in 0..n {
        let delayed: [f32; 8] = if HAS_CHORUS {
            let si = scratch.lfo_sin[k];
            let co = scratch.lfo_cos[k];
            std::array::from_fn(|i| {
                let modulation =
                    (si * CHORUS_TAP_COS[i] + co * CHORUS_TAP_SIN[i]) * params.chorus_depth;
                let d = (params.line_base[i] + modulation).clamp(1.0, params.line_max[i]);
                let wf = d.floor();
                read_slice_mature_precomputed(line_bufs[i], line_cur[i], wf as usize, d - wf)
            })
        } else {
            std::array::from_fn(|i| {
                let (w, f) = params.static_line[i];
                read_slice_mature_precomputed(line_bufs[i], line_cur[i], w, f)
            })
        };
        scratch.stage_buf0[k] =
            (delayed[0] + delayed[1] - delayed[2] - delayed[3] + delayed[4] + delayed[5]
                - delayed[6]
                - delayed[7])
                * 0.25;
        scratch.stage_buf1[k] = (delayed[0] + delayed[1] + delayed[2] + delayed[3]
            - delayed[4]
            - delayed[5]
            - delayed[6]
            - delayed[7])
            * 0.25;
        let scattered = scatter(delayed, params.rotations);
        let l0 = scratch.late0[k];
        let l1 = scratch.late1[k];
        let exc = [
            (l0 + l1) * 0.25,
            (-l0 + l1) * 0.25,
            (l0 - l1) * 0.25,
            (-l0 - l1) * 0.25,
        ];
        let mut inputs = [0.0_f32; 8];
        for i in 0..8 {
            let sample = scattered[i];
            let low_state =
                clean(shelf.lo_alpha * feedback.low[i] + shelf.one_minus_lo_alpha * sample);
            feedback.low[i] = low_state;
            let low_shaped = sample * shelf.fb_mid[i] + low_state * shelf.fb_low_minus_mid[i];
            let high_state =
                clean(shelf.hi_alpha * feedback.high[i] + shelf.one_minus_hi_alpha * low_shaped);
            feedback.high[i] = high_state;
            let shaped = (high_state + (low_shaped - high_state) * shelf.fb_high_ratio[i])
                * shelf.fb_norm[i];
            inputs[i] = shaped + exc[i & 3];
        }
        for i in 0..8 {
            push_slice_mature(line_bufs[i], &mut line_cur[i], inputs[i]);
        }
    }
}

#[inline(never)]
pub(super) fn reverb_stage2_fdn_tank<const HAS_CHORUS: bool>(
    window: FdnChunkWindow,
    params: &FdnTankParams,
    line_bufs: &mut [&mut [f32]; 8],
    line_cur: &mut [usize; 8],
    feedback: &mut FdnFeedbackState,
    scratch: &mut ReverbSettledScratch,
) {
    let n = window.n.min(CHUNK);
    if window.can_batch_lines {
        if HAS_CHORUS {
            for i in 0..8 {
                read_modulated_line_span(
                    line_bufs[i],
                    &scratch.lfo_sin,
                    &scratch.lfo_cos,
                    ModulatedLineParams {
                        cur_start: line_cur[i],
                        line_max: params.line_max[i],
                        sin_bounds: window.chorus_sin_bounds,
                        cos_bounds: window.chorus_cos_bounds,
                        tap_cos: CHORUS_TAP_COS[i],
                        tap_sin: CHORUS_TAP_SIN[i],
                        chorus_depth: params.chorus_depth,
                        line_base: params.line_base[i],
                        n,
                    },
                    &mut scratch.line_buf[i],
                );
            }
        } else {
            for i in 0..8 {
                let (w, f) = params.static_line[i];
                read_fixed_span(line_bufs[i], line_cur[i], w, f, &mut scratch.line_buf[i], n);
            }
        }

        reverb_fdn_core_chunk(n, params, feedback, scratch);

        for i in 0..8 {
            push_span_cleaned(line_bufs[i], &mut line_cur[i], &scratch.line_buf[i], n);
        }
    } else {
        reverb_stage2_fallback::<HAS_CHORUS>(n, params, line_bufs, line_cur, feedback, scratch);
    }
}
