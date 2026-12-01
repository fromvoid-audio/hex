//! Stage 3 settled Reverb kernels: 4-stage allpass diffusion and stereo mix.
use super::*;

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

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_allpass_stage(
    buf: &mut [f32],
    cur: &mut usize,
    whole: usize,
    frac: f32,
    allpass_a: f32,
    signal: &mut [f32; CHUNK],
    scratch: &mut [f32; CHUNK],
    n: usize,
) {
    let n = n.min(CHUNK);
    let len = buf.len();
    if whole >= n && whole + n < len {
        read_fixed_span(buf, *cur, whole, frac, scratch, n);
        for k in 0..n {
            let d = signal[k];
            let out = scratch[k] - allpass_a * d;
            scratch[k] = d + allpass_a * out;
            signal[k] = out;
        }
        push_span_cleaned(buf, cur, scratch, n);
    } else {
        run_allpass_stage_fallback(buf, cur, whole, frac, allpass_a, signal, n);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn reverb_stage3_allpass_and_mix(
    chunk: &mut [StereoFrame],
    clamped_in0: &[f32; CHUNK],
    clamped_in1: &[f32; CHUNK],
    early0: &[f32; CHUNK],
    early1: &[f32; CHUNK],
    diff0: &mut [f32; CHUNK],
    diff1: &mut [f32; CHUNK],
    ap_scratch: &mut [f32; CHUNK],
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
        ap_scratch,
        n,
    );
    run_allpass_stage(
        ap_buf01,
        ap_cur01,
        allpass_whole[1],
        allpass_frac[1],
        allpass_a,
        diff0,
        ap_scratch,
        n,
    );
    run_allpass_stage(
        ap_buf10,
        ap_cur10,
        allpass_whole[0],
        allpass_frac[0],
        allpass_a,
        diff1,
        ap_scratch,
        n,
    );
    run_allpass_stage(
        ap_buf11,
        ap_cur11,
        allpass_whole[1],
        allpass_frac[1],
        allpass_a,
        diff1,
        ap_scratch,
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
