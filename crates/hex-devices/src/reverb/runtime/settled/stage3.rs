//! Stage 3 settled Reverb kernels: 4-stage allpass diffusion and stereo mix.
use super::*;

#[derive(Clone, Copy)]
struct AllpassStageParams {
    whole: usize,
    frac: f32,
    allpass_a: f32,
    n: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Stage3Params {
    pub(super) allpass_a: f32,
    pub(super) allpass_whole: [usize; 2],
    pub(super) allpass_frac: [f32; 2],
    pub(super) reflect: f32,
    pub(super) diffuse_gain: f32,
    pub(super) stereo_scale: f32,
    pub(super) dry_gain: f32,
    pub(super) wet: f32,
}

#[derive(Clone, Copy)]
pub(super) struct Stage3MixState {
    pub(super) previous: [f32; 2],
    pub(super) next: [f32; 2],
}

#[cold]
#[inline(never)]
fn run_allpass_stage_fallback(
    buf: &mut [f32],
    cur: &mut usize,
    params: AllpassStageParams,
    signal: &mut [f32; CHUNK],
) {
    let n = params.n.min(CHUNK);
    for d in &mut signal[..n] {
        let old = read_slice_mature_precomputed(buf, *cur, params.whole, params.frac);
        let out = old - params.allpass_a * *d;
        push_slice_mature(buf, cur, *d + params.allpass_a * out);
        *d = out;
    }
}

#[inline(never)]
fn run_allpass_stage(
    buf: &mut [f32],
    cur: &mut usize,
    params: AllpassStageParams,
    signal: &mut [f32; CHUNK],
    scratch: &mut [f32; CHUNK],
) {
    let n = params.n.min(CHUNK);
    let len = buf.len();
    if params.whole >= n && params.whole + n < len {
        read_fixed_span(buf, *cur, params.whole, params.frac, scratch, n);
        for k in 0..n {
            let d = signal[k];
            let out = scratch[k] - params.allpass_a * d;
            scratch[k] = d + params.allpass_a * out;
            signal[k] = out;
        }
        push_span_cleaned(buf, cur, scratch, n);
    } else {
        run_allpass_stage_fallback(buf, cur, params, signal);
    }
}

#[inline(never)]
pub(super) fn reverb_stage3_allpass_and_mix(
    chunk: &mut [StereoFrame],
    scratch: &mut ReverbSettledScratch,
    ap_bufs: &mut [&mut [f32]; 4],
    ap_cur: &mut [usize; 4],
    params: Stage3Params,
    state: &mut Stage3MixState,
) {
    let n = chunk.len().min(CHUNK);
    run_allpass_stage(
        ap_bufs[0],
        &mut ap_cur[0],
        AllpassStageParams {
            whole: params.allpass_whole[0],
            frac: params.allpass_frac[0],
            allpass_a: params.allpass_a,
            n,
        },
        &mut scratch.stage_buf0,
        &mut scratch.late0,
    );
    run_allpass_stage(
        ap_bufs[1],
        &mut ap_cur[1],
        AllpassStageParams {
            whole: params.allpass_whole[1],
            frac: params.allpass_frac[1],
            allpass_a: params.allpass_a,
            n,
        },
        &mut scratch.stage_buf0,
        &mut scratch.late0,
    );
    run_allpass_stage(
        ap_bufs[2],
        &mut ap_cur[2],
        AllpassStageParams {
            whole: params.allpass_whole[0],
            frac: params.allpass_frac[0],
            allpass_a: params.allpass_a,
            n,
        },
        &mut scratch.stage_buf1,
        &mut scratch.late0,
    );
    run_allpass_stage(
        ap_bufs[3],
        &mut ap_cur[3],
        AllpassStageParams {
            whole: params.allpass_whole[1],
            frac: params.allpass_frac[1],
            allpass_a: params.allpass_a,
            n,
        },
        &mut scratch.stage_buf1,
        &mut scratch.late0,
    );

    let mut previous = state.previous;
    let mut next = state.next;
    for (k, out_frame) in chunk.iter_mut().enumerate().take(n) {
        let ch0 = scratch.early0[k] * params.reflect + scratch.stage_buf0[k] * params.diffuse_gain;
        let ch1 = scratch.early1[k] * params.reflect + scratch.stage_buf1[k] * params.diffuse_gain;
        previous = next;
        let mid = (ch0 + ch1) * 0.5;
        let side = (ch0 - ch1) * 0.5 * params.stereo_scale * 0.01;
        next = [mid + side, mid - side];
        let room0 = previous[0] + (next[0] - previous[0]);
        let room1 = previous[1] + (next[1] - previous[1]);
        *out_frame = [
            (params.dry_gain * scratch.clamped_in0[k] + params.wet * room0).clamp(-16.0, 16.0),
            (params.dry_gain * scratch.clamped_in1[k] + params.wet * room1).clamp(-16.0, 16.0),
        ];
    }
    state.previous = previous;
    state.next = next;
}
