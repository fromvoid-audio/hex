//! Post-shaper stereo settled and buffered overdrive kernels.

use super::*;

#[cold]
#[inline(never)]
fn run_overdrive_post_stereo_settled_exact<const MIX_MODE: u8>(
    chunk: &mut [StereoFrame],
    inputs: PostSettledInputs<'_>,
    coeffs: PostSettledCoeffs,
    state: &mut PostStereoState,
) {
    let band_l = inputs.band_l;
    let band_r = inputs.band_r;
    let dry_lr = inputs.dry_lr;
    let delayed_peak = inputs.delayed_peak;
    let dc_pole = coeffs.dc_pole;
    let tone = coeffs.tone;
    let attack = coeffs.attack;
    let release = coeffs.release;
    let dynamics = coeffs.dynamics;
    let mix = coeffs.mix;
    let dry_mix = coeffs.dry_mix;
    let mut dc_in = state.dc_in;
    let mut dc_out = state.dc_out;
    let mut tone_state = state.tone;
    let mut env = state.env;
    for i in 0..chunk.len() {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            quiet(inp[0] - dc_in[0] + dc_pole * dc_out[0]),
            quiet(inp[1] - dc_in[1] + dc_pole * dc_out[1]),
        ];
        dc_in = [quiet(inp[0]), quiet(inp[1])];
        tone_state = [
            quiet(dc_out[0] + tone * (tone_state[0] - dc_out[0])),
            quiet(dc_out[1] + tone * (tone_state[1] - dc_out[1])),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            quiet(peaks[0] + p[0] * (env[0] - peaks[0])),
            quiet(peaks[1] + p[1] * (env[1] - peaks[1])),
        ];
        if MIX_MODE == 1 {
            chunk[i] = dry_lr[i];
        } else if MIX_MODE == 2 {
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * mix) as f32,
            ];
        } else if MIX_MODE == 3 {
            let restore = if env[1] > hex_dsp::QUIET_FLOOR {
                (env[0] / env[1]).clamp(0.0, 4.0)
            } else {
                1.0
            };
            let gain = 1.0 + dynamics * (restore - 1.0);
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * gain * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * gain * mix) as f32,
            ];
        }
    }
    *state = PostStereoState {
        dc_in,
        dc_out,
        tone: tone_state,
        env,
    };
}

#[inline(never)]
pub(in super::super) fn run_overdrive_post_stereo_settled<const MIX_MODE: u8>(
    chunk: &mut [StereoFrame],
    inputs: PostSettledInputs<'_>,
    coeffs: PostSettledCoeffs,
    state: &mut PostStereoState,
) {
    let n = chunk
        .len()
        .min(inputs.band_l.len())
        .min(inputs.band_r.len())
        .min(inputs.dry_lr.len())
        .min(inputs.delayed_peak.len())
        .min(SETTLED_BLOCK_CHUNK);
    let chunk = &mut chunk[..n];
    let band_l = &inputs.band_l[..n];
    let band_r = &inputs.band_r[..n];
    let dry_lr = &inputs.dry_lr[..n];
    let delayed_peak = &inputs.delayed_peak[..n];
    let dc_pole = coeffs.dc_pole;
    let tone = coeffs.tone;
    let attack = coeffs.attack;
    let release = coeffs.release;
    let dynamics = coeffs.dynamics;
    let mix = coeffs.mix;
    let dry_mix = coeffs.dry_mix;

    let orig = *state;
    let mut dc_in = orig.dc_in;
    let mut dc_out = orig.dc_out;
    let mut tone_state = orig.tone;
    let mut env = orig.env;
    let mut min_abs = [f64::INFINITY; 2];

    for i in 0..n {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            inp[0] - dc_in[0] + dc_pole * dc_out[0],
            inp[1] - dc_in[1] + dc_pole * dc_out[1],
        ];
        dc_in = inp;
        tone_state = [
            dc_out[0] + tone * (tone_state[0] - dc_out[0]),
            dc_out[1] + tone * (tone_state[1] - dc_out[1]),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            peaks[0] + p[0] * (env[0] - peaks[0]),
            peaks[1] + p[1] * (env[1] - peaks[1]),
        ];
        min_abs[0] = min_abs[0]
            .min(inp[0].abs())
            .min(dc_out[0].abs())
            .min(tone_state[0].abs())
            .min(env[0].abs());
        min_abs[1] = min_abs[1]
            .min(inp[1].abs())
            .min(dc_out[1].abs())
            .min(tone_state[1].abs())
            .min(env[1].abs());
        if MIX_MODE == 1 {
            chunk[i] = dry_lr[i];
        } else if MIX_MODE == 2 {
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * mix) as f32,
            ];
        } else if MIX_MODE == 3 {
            let restore = (env[0] / env[1]).clamp(0.0, 4.0);
            let gain = 1.0 + dynamics * (restore - 1.0);
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * gain * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * gain * mix) as f32,
            ];
        }
    }
    let quiet_ok = if MIX_MODE == 3 {
        min_abs[0].min(min_abs[1]) > hex_dsp::QUIET_FLOOR
    } else {
        min_abs[0].min(min_abs[1]) >= hex_dsp::QUIET_FLOOR
    };
    if quiet_ok
        && (dc_in[0]
            + dc_in[1]
            + dc_out[0]
            + dc_out[1]
            + tone_state[0]
            + tone_state[1]
            + env[0]
            + env[1])
            .is_finite()
    {
        *state = PostStereoState {
            dc_in,
            dc_out,
            tone: tone_state,
            env,
        };
        return;
    }

    *state = orig;
    run_overdrive_post_stereo_settled_exact::<MIX_MODE>(
        chunk,
        PostSettledInputs {
            band_l,
            band_r,
            dry_lr,
            delayed_peak,
        },
        coeffs,
        state,
    );
}

#[inline(never)]
pub(in super::super) fn run_overdrive_post_stereo_buffered(
    n: usize,
    inputs: PostBufferedInputs<'_>,
    coeffs: PostBufferedCoeffs,
    state: &mut PostStereoState,
    wet_l: &mut [f64; BLOCK_CHUNK],
    wet_r: &mut [f64; BLOCK_CHUNK],
    restore_out: &mut [f64; BLOCK_CHUNK],
) {
    let band_l = inputs.band_l;
    let band_r = inputs.band_r;
    let delayed_peak = inputs.delayed_peak;
    let dc_pole = coeffs.dc_pole;
    let tone = coeffs.tone;
    let attack = coeffs.attack;
    let release = coeffs.release;
    let compute_restore = coeffs.compute_restore;
    let mut dc_in = state.dc_in;
    let mut dc_out = state.dc_out;
    let mut tone_state = state.tone;
    let mut env = state.env;
    let n = n
        .min(BLOCK_CHUNK)
        .min(band_l.len())
        .min(band_r.len())
        .min(delayed_peak.len());
    for i in 0..n {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            quiet(inp[0] - dc_in[0] + dc_pole * dc_out[0]),
            quiet(inp[1] - dc_in[1] + dc_pole * dc_out[1]),
        ];
        dc_in = [quiet(inp[0]), quiet(inp[1])];
        tone_state = [
            quiet(dc_out[0] + tone * (tone_state[0] - dc_out[0])),
            quiet(dc_out[1] + tone * (tone_state[1] - dc_out[1])),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            quiet(peaks[0] + p[0] * (env[0] - peaks[0])),
            quiet(peaks[1] + p[1] * (env[1] - peaks[1])),
        ];
        wet_l[i] = tone_state[0];
        wet_r[i] = tone_state[1];
        if compute_restore {
            restore_out[i] = if env[1] > hex_dsp::QUIET_FLOOR {
                (env[0] / env[1]).clamp(0.0, 4.0)
            } else {
                1.0
            };
        }
    }
    *state = PostStereoState {
        dc_in,
        dc_out,
        tone: tone_state,
        env,
    };
}
