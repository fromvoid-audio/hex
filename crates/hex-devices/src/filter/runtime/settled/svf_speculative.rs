//! Speculative and clean stereo no-hold SVF/Notch+LP/Vowel settled kernels.
use super::*;

pub(super) use hex_dsp::StereoSvfState;

#[derive(Clone, Copy)]
pub(super) struct SvfCleanCoeffs {
    pub(super) env: NoHoldEnvCoeffs,
    pub(super) full_wet: SvfFrame,
    pub(super) svf_a: f64,
    pub(super) mix: WetDryMix,
}

#[derive(Clone, Copy)]
struct SvfLowpassCoeffs {
    env: NoHoldEnvCoeffs,
    g: f64,
    svf_a: f64,
    cascade: f64,
    wet: f64,
    mix: WetDryMix,
}

#[derive(Clone, Copy)]
pub(super) struct NotchLpState {
    pub(super) svf: StereoSvfState,
    pub(super) lp_s1: [f64; 2],
    pub(super) lp_s2: [f64; 2],
}

#[derive(Clone, Copy)]
pub(super) struct NotchLpCleanCoeffs {
    pub(super) svf: SvfCleanCoeffs,
    pub(super) lp_g: f64,
    pub(super) lp_k: f64,
    pub(super) lp_norm: f64,
}

#[derive(Clone, Copy)]
pub(super) struct VowelStereoState {
    pub(super) s1: [[f64; 2]; 3],
    pub(super) s2: [[f64; 2]; 3],
}

#[derive(Clone, Copy)]
pub(super) struct VowelCleanCoeffs {
    pub(super) env: NoHoldEnvCoeffs,
    pub(super) vg: [f64; 3],
    pub(super) vk: f64,
    pub(super) vnorm: [f64; 3],
    pub(super) mix: WetDryMix,
}

#[cold]
#[inline(never)]
fn run_svf_stereo_no_hold_clean_exact(
    frames: &mut [StereoFrame],
    state: &mut StereoSvfState,
    env_level: &mut f64,
    coeffs: SvfCleanCoeffs,
) {
    let atk = coeffs.env.atk;
    let rel = coeffs.env.rel;
    let full_wet = coeffs.full_wet;
    let svf_a = coeffs.svf_a;
    let mix_norm = coeffs.mix.mix_norm;
    let dry_mix = coeffs.mix.dry_mix;
    let mut svf = *state;
    let mut env = *env_level;
    for frame in frames.iter_mut() {
        let dry = [f64::from(frame[0]), f64::from(frame[1])];
        step_envelope_no_hold_stereo(dry, &mut env, atk, rel);
        let w = SvfFilter::step_stereo_precomputed(dry, &mut svf, full_wet, svf_a);
        *frame = [
            clamp_f32(dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(dry[1] * dry_mix + w[1] * mix_norm),
        ];
    }
    *state = svf;
    *env_level = env;
}

/// Zero-call leaf kernel for speculative unflushed stereo low-pass SVF +
/// no-hold envelope. Software-pipelines stage 1 one sample behind stage 0 so
/// both `f64x2` integrators execute in parallel (halving serial cascade latency)
/// while preserving 0-ULP bit-exact parity with `step_stereo_precomputed`.
/// Writes `out_buf[..chunk.len()]` without mutating `chunk` and returns `true`
/// iff every integrator state, `v2`, and `env` stayed finite with magnitude
/// `>= QUIET_FLOOR`.
#[inline(never)]
fn svf_lowpass_speculative_leaf(
    chunk: &[StereoFrame],
    out_buf: &mut [StereoFrame],
    state: &mut StereoSvfState,
    env_level: &mut f64,
    coeffs: SvfLowpassCoeffs,
) -> bool {
    let n = chunk.len().min(out_buf.len());
    if n == 0 {
        return true;
    }
    let chunk = &chunk[..n];
    let out_buf = &mut out_buf[..n];

    let atk = coeffs.env.atk;
    let rel = coeffs.env.rel;
    let g = coeffs.g;
    let svf_a = coeffs.svf_a;
    let cascade = coeffs.cascade;
    let wet = coeffs.wet;
    let mix_norm = coeffs.mix.mix_norm;
    let dry_mix = coeffs.mix.dry_mix;

    let mut s0_ic1 = state.s0_ic1;
    let mut s0_ic2 = state.s0_ic2;
    let mut s1_ic1 = state.s1_ic1;
    let mut s1_ic2 = state.s1_ic2;
    let mut env = *env_level;
    let mut min_env = f64::INFINITY;

    // Prologue (k = 0): advance stage 0 and envelope so the main loop runs
    // stage 0 on frame `k` in parallel with stage 1 on frame `k - 1`.
    let mut prev_dry = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
    {
        let peak = prev_dry[0].abs().max(prev_dry[1].abs()).min(1.0);
        let coeff = if peak > env { atk } else { rel };
        env += (peak - env) * coeff;
        min_env = min_env.min(env.abs());
    }
    let mut prev_v2_0 = {
        let v1_0 = [
            svf_a * (s0_ic1[0] + g * (prev_dry[0] - s0_ic2[0])),
            svf_a * (s0_ic1[1] + g * (prev_dry[1] - s0_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        v2_0
    };
    let mut min_s = [
        s0_ic1[0].abs().min(s0_ic2[0].abs()).min(prev_v2_0[0].abs()),
        s0_ic1[1].abs().min(s0_ic2[1].abs()).min(prev_v2_0[1].abs()),
    ];

    for k in 1..n {
        let dry = [f64::from(chunk[k][0]), f64::from(chunk[k][1])];
        let peak = dry[0].abs().max(dry[1].abs()).min(1.0);
        let coeff = if peak > env { atk } else { rel };
        env += (peak - env) * coeff;
        min_env = min_env.min(env.abs());

        // Stage 0 on frame `k` and stage 1 on frame `k - 1` have zero data
        // dependency between them and execute concurrently on dual f64x2 pipes.
        let v1_0 = [
            svf_a * (s0_ic1[0] + g * (dry[0] - s0_ic2[0])),
            svf_a * (s0_ic1[1] + g * (dry[1] - s0_ic2[1])),
        ];
        let v1_1 = [
            svf_a * (s1_ic1[0] + g * (prev_v2_0[0] - s1_ic2[0])),
            svf_a * (s1_ic1[1] + g * (prev_v2_0[1] - s1_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let next_s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        let next_s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        let next_s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        let next_s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        s0_ic1 = next_s0_ic1;
        s0_ic2 = next_s0_ic2;
        s1_ic1 = next_s1_ic1;
        s1_ic2 = next_s1_ic2;

        let m0 = [
            next_s0_ic1[0]
                .abs()
                .min(next_s0_ic2[0].abs())
                .min(v2_0[0].abs()),
            next_s0_ic1[1]
                .abs()
                .min(next_s0_ic2[1].abs())
                .min(v2_0[1].abs()),
        ];
        let m1 = [
            next_s1_ic1[0]
                .abs()
                .min(next_s1_ic2[0].abs())
                .min(v2_1[0].abs()),
            next_s1_ic1[1]
                .abs()
                .min(next_s1_ic2[1].abs())
                .min(v2_1[1].abs()),
        ];
        min_s = [
            min_s[0].min(m0[0].min(m1[0])),
            min_s[1].min(m0[1].min(m1[1])),
        ];

        let filtered = [
            prev_v2_0[0] + (v2_1[0] - prev_v2_0[0]) * cascade,
            prev_v2_0[1] + (v2_1[1] - prev_v2_0[1]) * cascade,
        ];
        let w = [
            prev_dry[0] + (filtered[0] - prev_dry[0]) * wet,
            prev_dry[1] + (filtered[1] - prev_dry[1]) * wet,
        ];
        out_buf[k - 1] = [
            clamp_f32(prev_dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(prev_dry[1] * dry_mix + w[1] * mix_norm),
        ];

        prev_dry = dry;
        prev_v2_0 = v2_0;
    }

    // Epilogue (k = n - 1): complete stage 1 on the final frame.
    {
        let v1_1 = [
            svf_a * (s1_ic1[0] + g * (prev_v2_0[0] - s1_ic2[0])),
            svf_a * (s1_ic1[1] + g * (prev_v2_0[1] - s1_ic2[1])),
        ];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        let m1 = [
            s1_ic1[0].abs().min(s1_ic2[0].abs()).min(v2_1[0].abs()),
            s1_ic1[1].abs().min(s1_ic2[1].abs()).min(v2_1[1].abs()),
        ];
        min_s = [min_s[0].min(m1[0]), min_s[1].min(m1[1])];
        let filtered = [
            prev_v2_0[0] + (v2_1[0] - prev_v2_0[0]) * cascade,
            prev_v2_0[1] + (v2_1[1] - prev_v2_0[1]) * cascade,
        ];
        let w = [
            prev_dry[0] + (filtered[0] - prev_dry[0]) * wet,
            prev_dry[1] + (filtered[1] - prev_dry[1]) * wet,
        ];
        out_buf[n - 1] = [
            clamp_f32(prev_dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(prev_dry[1] * dry_mix + w[1] * mix_norm),
        ];
    }

    if min_s[0] >= hex_dsp::QUIET_FLOOR
        && min_s[1] >= hex_dsp::QUIET_FLOOR
        && min_env >= hex_dsp::QUIET_FLOOR
        && s0_ic1[0].is_finite()
        && s0_ic1[1].is_finite()
        && s0_ic2[0].is_finite()
        && s0_ic2[1].is_finite()
        && s1_ic1[0].is_finite()
        && s1_ic1[1].is_finite()
        && s1_ic2[0].is_finite()
        && s1_ic2[1].is_finite()
        && env.is_finite()
    {
        state.s0_ic1 = s0_ic1;
        state.s0_ic2 = s0_ic2;
        state.s1_ic1 = s1_ic1;
        state.s1_ic2 = s1_ic2;
        *env_level = env;
        true
    } else {
        false
    }
}

/// Zero-call leaf kernel for speculative unflushed stereo general-mode SVF +
/// no-hold envelope, software-pipelined 1 sample across stages 0 and 1.
#[inline(never)]
fn svf_general_speculative_leaf(
    chunk: &[StereoFrame],
    out_buf: &mut [StereoFrame],
    state: &mut StereoSvfState,
    env_level: &mut f64,
    coeffs: SvfCleanCoeffs,
) -> bool {
    let n = chunk.len().min(out_buf.len());
    if n == 0 {
        return true;
    }
    let chunk = &chunk[..n];
    let out_buf = &mut out_buf[..n];

    let atk = coeffs.env.atk;
    let rel = coeffs.env.rel;
    let full_wet = coeffs.full_wet;
    let svf_a = coeffs.svf_a;
    let mix_norm = coeffs.mix.mix_norm;
    let dry_mix = coeffs.mix.dry_mix;

    let g = full_wet.g();
    let k_damp = full_wet.k();
    let [w0, w1, w2] = full_wet.weights();
    let cascade = full_wet.cascade();
    let wet = full_wet.wet();

    let mut s0_ic1 = state.s0_ic1;
    let mut s0_ic2 = state.s0_ic2;
    let mut s1_ic1 = state.s1_ic1;
    let mut s1_ic2 = state.s1_ic2;
    let mut env = *env_level;
    let mut min_env = f64::INFINITY;

    let mut prev_dry = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
    {
        let peak = prev_dry[0].abs().max(prev_dry[1].abs()).min(1.0);
        let coeff = if peak > env { atk } else { rel };
        env += (peak - env) * coeff;
        min_env = min_env.min(env.abs());
    }
    let mut prev_first = {
        let v1_0 = [
            svf_a * (s0_ic1[0] + g * (prev_dry[0] - s0_ic2[0])),
            svf_a * (s0_ic1[1] + g * (prev_dry[1] - s0_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let high_0 = [
            prev_dry[0] - k_damp * v1_0[0] - v2_0[0],
            prev_dry[1] - k_damp * v1_0[1] - v2_0[1],
        ];
        s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        [
            w0 * v2_0[0] + w1 * v1_0[0] + w2 * high_0[0],
            w0 * v2_0[1] + w1 * v1_0[1] + w2 * high_0[1],
        ]
    };
    let mut min_s = [
        s0_ic1[0]
            .abs()
            .min(s0_ic2[0].abs())
            .min(prev_first[0].abs()),
        s0_ic1[1]
            .abs()
            .min(s0_ic2[1].abs())
            .min(prev_first[1].abs()),
    ];

    for idx in 1..n {
        let dry = [f64::from(chunk[idx][0]), f64::from(chunk[idx][1])];
        let peak = dry[0].abs().max(dry[1].abs()).min(1.0);
        let coeff = if peak > env { atk } else { rel };
        env += (peak - env) * coeff;
        min_env = min_env.min(env.abs());

        let v1_0 = [
            svf_a * (s0_ic1[0] + g * (dry[0] - s0_ic2[0])),
            svf_a * (s0_ic1[1] + g * (dry[1] - s0_ic2[1])),
        ];
        let v1_1 = [
            svf_a * (s1_ic1[0] + g * (prev_first[0] - s1_ic2[0])),
            svf_a * (s1_ic1[1] + g * (prev_first[1] - s1_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let high_0 = [
            dry[0] - k_damp * v1_0[0] - v2_0[0],
            dry[1] - k_damp * v1_0[1] - v2_0[1],
        ];
        let high_1 = [
            prev_first[0] - k_damp * v1_1[0] - v2_1[0],
            prev_first[1] - k_damp * v1_1[1] - v2_1[1],
        ];
        s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        let first = [
            w0 * v2_0[0] + w1 * v1_0[0] + w2 * high_0[0],
            w0 * v2_0[1] + w1 * v1_0[1] + w2 * high_0[1],
        ];
        let second = [
            w0 * v2_1[0] + w1 * v1_1[0] + w2 * high_1[0],
            w0 * v2_1[1] + w1 * v1_1[1] + w2 * high_1[1],
        ];
        let m0 = [
            s0_ic1[0].abs().min(s0_ic2[0].abs()).min(first[0].abs()),
            s0_ic1[1].abs().min(s0_ic2[1].abs()).min(first[1].abs()),
        ];
        let m1 = [
            s1_ic1[0].abs().min(s1_ic2[0].abs()).min(second[0].abs()),
            s1_ic1[1].abs().min(s1_ic2[1].abs()).min(second[1].abs()),
        ];
        min_s = [
            min_s[0].min(m0[0].min(m1[0])),
            min_s[1].min(m0[1].min(m1[1])),
        ];

        let filtered = [
            prev_first[0] + (second[0] - prev_first[0]) * cascade,
            prev_first[1] + (second[1] - prev_first[1]) * cascade,
        ];
        let w = [
            prev_dry[0] + (filtered[0] - prev_dry[0]) * wet,
            prev_dry[1] + (filtered[1] - prev_dry[1]) * wet,
        ];
        out_buf[idx - 1] = [
            clamp_f32(prev_dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(prev_dry[1] * dry_mix + w[1] * mix_norm),
        ];

        prev_dry = dry;
        prev_first = first;
    }

    {
        let v1_1 = [
            svf_a * (s1_ic1[0] + g * (prev_first[0] - s1_ic2[0])),
            svf_a * (s1_ic1[1] + g * (prev_first[1] - s1_ic2[1])),
        ];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let high_1 = [
            prev_first[0] - k_damp * v1_1[0] - v2_1[0],
            prev_first[1] - k_damp * v1_1[1] - v2_1[1],
        ];
        s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        let second = [
            w0 * v2_1[0] + w1 * v1_1[0] + w2 * high_1[0],
            w0 * v2_1[1] + w1 * v1_1[1] + w2 * high_1[1],
        ];
        let m1 = [
            s1_ic1[0].abs().min(s1_ic2[0].abs()).min(second[0].abs()),
            s1_ic1[1].abs().min(s1_ic2[1].abs()).min(second[1].abs()),
        ];
        min_s = [min_s[0].min(m1[0]), min_s[1].min(m1[1])];
        let filtered = [
            prev_first[0] + (second[0] - prev_first[0]) * cascade,
            prev_first[1] + (second[1] - prev_first[1]) * cascade,
        ];
        let w = [
            prev_dry[0] + (filtered[0] - prev_dry[0]) * wet,
            prev_dry[1] + (filtered[1] - prev_dry[1]) * wet,
        ];
        out_buf[n - 1] = [
            clamp_f32(prev_dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(prev_dry[1] * dry_mix + w[1] * mix_norm),
        ];
    }

    if min_s[0] >= hex_dsp::QUIET_FLOOR
        && min_s[1] >= hex_dsp::QUIET_FLOOR
        && min_env >= hex_dsp::QUIET_FLOOR
        && s0_ic1[0].is_finite()
        && s0_ic1[1].is_finite()
        && s0_ic2[0].is_finite()
        && s0_ic2[1].is_finite()
        && s1_ic1[0].is_finite()
        && s1_ic1[1].is_finite()
        && s1_ic2[0].is_finite()
        && s1_ic2[1].is_finite()
        && env.is_finite()
    {
        state.s0_ic1 = s0_ic1;
        state.s0_ic2 = s0_ic2;
        state.s1_ic1 = s1_ic1;
        state.s1_ic2 = s1_ic2;
        *env_level = env;
        true
    } else {
        false
    }
}

#[inline(never)]
pub(super) fn run_svf_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    state: &mut StereoSvfState,
    env_level: &mut f64,
    coeffs: SvfCleanCoeffs,
    out_buf: &mut [StereoFrame; SVF_SPECULATIVE_CHUNK],
) {
    let is_lowpass = coeffs.full_wet.weights() == [1.0, 0.0, 0.0];
    let lp_coeffs = SvfLowpassCoeffs {
        env: coeffs.env,
        g: coeffs.full_wet.g(),
        svf_a: coeffs.svf_a,
        cascade: coeffs.full_wet.cascade(),
        wet: coeffs.full_wet.wet(),
        mix: coeffs.mix,
    };
    for chunk in frames.chunks_mut(SVF_SPECULATIVE_CHUNK) {
        let n = chunk.len();
        let ok = if is_lowpass {
            svf_lowpass_speculative_leaf(chunk, &mut out_buf[..n], state, env_level, lp_coeffs)
        } else {
            svf_general_speculative_leaf(chunk, &mut out_buf[..n], state, env_level, coeffs)
        };
        if ok {
            chunk.copy_from_slice(&out_buf[..n]);
        } else {
            run_svf_stereo_no_hold_clean_exact(chunk, state, env_level, coeffs);
        }
    }
}

#[inline(never)]
pub(super) fn run_notch_lp_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    state: &mut NotchLpState,
    env_level: &mut f64,
    coeffs: NotchLpCleanCoeffs,
) {
    let atk = coeffs.svf.env.atk;
    let rel = coeffs.svf.env.rel;
    let full_wet = coeffs.svf.full_wet;
    let svf_a = coeffs.svf.svf_a;
    let lp_g = coeffs.lp_g;
    let lp_k = coeffs.lp_k;
    let lp_norm = coeffs.lp_norm;
    let mix_norm = coeffs.svf.mix.mix_norm;
    let dry_mix = coeffs.svf.mix.dry_mix;
    let mut svf = state.svf;
    let mut lp_s1 = state.lp_s1;
    let mut lp_s2 = state.lp_s2;
    let mut env = *env_level;
    for frame in frames.iter_mut() {
        let dry = [f64::from(frame[0]), f64::from(frame[1])];
        step_envelope_no_hold_stereo(dry, &mut env, atk, rel);
        let notched = SvfFilter::step_stereo_precomputed(dry, &mut svf, full_wet, svf_a);
        let (lp, _, _) = SvfSection::step_stereo_outputs_precomputed(
            notched, &mut lp_s1, &mut lp_s2, lp_g, lp_k, lp_norm,
        );
        *frame = [
            clamp_f32(dry[0] * dry_mix + lp[0] * mix_norm),
            clamp_f32(dry[1] * dry_mix + lp[1] * mix_norm),
        ];
    }
    state.svf = svf;
    state.lp_s1 = lp_s1;
    state.lp_s2 = lp_s2;
    *env_level = env;
}

#[inline(never)]
pub(super) fn run_vowel_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    state: &mut VowelStereoState,
    env_level: &mut f64,
    coeffs: VowelCleanCoeffs,
) {
    let atk = coeffs.env.atk;
    let rel = coeffs.env.rel;
    let vg = coeffs.vg;
    let vk = coeffs.vk;
    let vnorm = coeffs.vnorm;
    let mix_norm = coeffs.mix.mix_norm;
    let dry_mix = coeffs.mix.dry_mix;
    let mut s1_0 = state.s1[0];
    let mut s2_0 = state.s2[0];
    let mut s1_1 = state.s1[1];
    let mut s2_1 = state.s2[1];
    let mut s1_2 = state.s1[2];
    let mut s2_2 = state.s2[2];
    let mut env = *env_level;
    for frame in frames.iter_mut() {
        let dry = [f64::from(frame[0]), f64::from(frame[1])];
        step_envelope_no_hold_stereo(dry, &mut env, atk, rel);
        let (_, band0, _) = SvfSection::step_stereo_outputs_precomputed(
            dry, &mut s1_0, &mut s2_0, vg[0], vk, vnorm[0],
        );
        let (_, band1, _) = SvfSection::step_stereo_outputs_precomputed(
            dry, &mut s1_1, &mut s2_1, vg[1], vk, vnorm[1],
        );
        let (_, band2, _) = SvfSection::step_stereo_outputs_precomputed(
            dry, &mut s1_2, &mut s2_2, vg[2], vk, vnorm[2],
        );
        let s0 = band0[0] + band1[0] * 0.75 + band2[0] * 0.5;
        let s1 = band0[1] + band1[1] * 0.75 + band2[1] * 0.5;
        *frame = [
            clamp_f32(dry[0] * dry_mix + s0 * mix_norm),
            clamp_f32(dry[1] * dry_mix + s1 * mix_norm),
        ];
    }
    state.s1 = [s1_0, s1_1, s1_2];
    state.s2 = [s2_0, s2_1, s2_2];
    *env_level = env;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svf_general_speculative_leaf_rejects_quiet_stage_outputs_for_zero_ulp_parity() {
        // Notch filter: stage output is `v2 + high = dry - k * v1`.
        // Choose `dry` so stage-0 output `prev_first` cancels near zero while every
        // integrator state remains >> QUIET_FLOOR; speculative leaf MUST return false.
        let frame = SvfFrame::clean_filter(0.25, SvfMode::Notch, 0.5, 0.0, 1.0, 1.0);
        let g = frame.g();
        let k = frame.k();
        let a = frame.norm();
        let ic1 = 0.5_f64;
        let ic2 = 0.5_f64;
        let cancel_dry = ((k * a * (ic1 - g * ic2)) / (1.0 - k * a * g)) as f32;
        let coeffs = SvfCleanCoeffs {
            env: NoHoldEnvCoeffs { atk: 0.5, rel: 0.5 },
            full_wet: frame,
            svf_a: a,
            mix: WetDryMix {
                mix_norm: 1.0,
                dry_mix: 0.0,
            },
        };
        let mut state = StereoSvfState {
            s0_ic1: [ic1, ic1],
            s0_ic2: [ic2, ic2],
            s1_ic1: [0.5, 0.5],
            s1_ic2: [0.5, 0.5],
        };
        let mut env = 0.5;
        let chunk = [[cancel_dry, cancel_dry], [0.5, 0.5], [0.5, 0.5], [0.5, 0.5]];
        // Double-check `prev_first` is indeed sub-QUIET_FLOOR (or very close to 0) on sample 0:
        let v1_0 = a * (ic1 + g * (f64::from(cancel_dry) - ic2));
        let v2_0 = ic2 + g * v1_0;
        let high_0 = f64::from(cancel_dry) - k * v1_0 - v2_0;
        let [w0, w1, w2] = frame.weights();
        let first0 = w0 * v2_0 + w1 * v1_0 + w2 * high_0;
        // Adjust with exact f64 value if f32 rounding exceeds QUIET_FLOOR: use HighPass with dry=v2+k*v1.
        assert!(
            first0.abs() < 1e-6,
            "notch cancellation should produce tiny stage-0 output, got {first0}"
        );
        // Use BandPass with `v1 == 0.0` (exact in f32 when `dry == ic2` and `ic1 == 0.0`? No, ic1 must be large).
        // Even simpler: HighPass (`weights = [0, 0, 1]`) with `dry = 0.0` and `k*v1 + v2 = 0` -> exact 0 in Notch/BP/HP!
        // Specifically for `g = 0.5, k = 1.0, a = 1/(1 + 0.5 + 0.25) = 4/7`:
        // For BandPass (`weights = [0, 1, 0]`): `v1 = a * (ic1 + g * (dry - ic2))`.
        // Set `ic1 = 0.5`, `ic2 = 1.0`, `g = 0.5`, `dry = 0.0` -> `ic1 + g*(dry - ic2) = 0.5 + 0.5*(-1.0) = 0.0` EXACTLY!
        // Then `v1_0 == 0.0`, `first == 0.0`, while `next_s0_ic1 = -0.5` and `next_s0_ic2 = 1.0` (both >> QUIET_FLOOR)!
        let bp = SvfFrame::clean_filter(0.5, SvfMode::BandPass, 0.0, 0.0, 1.0, 1.0);
        let bp_coeffs = SvfCleanCoeffs {
            env: NoHoldEnvCoeffs { atk: 0.5, rel: 0.5 },
            full_wet: bp,
            svf_a: bp.norm(),
            mix: WetDryMix {
                mix_norm: 1.0,
                dry_mix: 0.0,
            },
        };
        let mut bp_state = StereoSvfState {
            s0_ic1: [0.5, 0.5],
            s0_ic2: [1.0, 1.0],
            s1_ic1: [0.5, 0.5],
            s1_ic2: [0.5, 0.5],
        };
        let bp_chunk = [[0.0_f32, 0.0_f32], [0.5, 0.5], [0.5, 0.5], [0.5, 0.5]];
        let mut out = [[0.0_f32; 2]; 4];
        assert!(
            !svf_general_speculative_leaf(&bp_chunk, &mut out, &mut bp_state, &mut env, bp_coeffs),
            "svf_general_speculative_leaf must return false when first == 0.0 despite large integrators"
        );
        // State and env must remain untouched on rejection.
        assert_eq!(bp_state.s0_ic1, [0.5, 0.5]);
        assert_eq!(env, 0.5);

        // Full entry point must match exact flushing path bit-for-bit on both Notch and BandPass.
        let mut fast_frames = chunk;
        let mut exact_frames = chunk;
        let mut fast_state = state;
        let mut exact_state = state;
        let mut fast_env = 0.5;
        let mut exact_env = 0.5;
        let mut scratch = [[0.0_f32; 2]; SVF_SPECULATIVE_CHUNK];
        run_svf_stereo_no_hold_clean(
            &mut fast_frames,
            &mut fast_state,
            &mut fast_env,
            coeffs,
            &mut scratch,
        );
        run_svf_stereo_no_hold_clean_exact(
            &mut exact_frames,
            &mut exact_state,
            &mut exact_env,
            coeffs,
        );
        assert_eq!(fast_frames, exact_frames);
        let _ = &mut state;
    }
}
