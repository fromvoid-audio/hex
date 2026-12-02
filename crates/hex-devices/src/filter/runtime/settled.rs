//! Settled constant-tempo block kernels for Filter (`runtime.rs`).
//!
//! Preserves bit-for-bit parity with `FilterRuntime::process_frame_with_cache`
//! while hoisting precomputed SVF/Notch+LP/Vowel norms, `frame.g().atan()`,
//! constant-tempo LFO phase advance, drive-identity dispatch, and register-local
//! filter and envelope state out of the inner sample loop.
use super::*;

#[inline(always)]
fn clamp_f32(v: f64) -> f32 {
    v.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

#[inline(always)]
fn detector_peak_f64(l: f64, r: f64, env_key_routing: u32) -> f64 {
    let raw = match env_key_routing {
        0 => l.abs().max(r.abs()),
        1 => l.abs(),
        2 => r.abs(),
        3 => (0.5 * (l + r)).abs(),
        4 => (0.5 * (l - r)).abs(),
        _ => l.abs().max(r.abs()),
    };
    raw.min(1.0)
}

const SVF_SPECULATIVE_CHUNK: usize = 256;

/// Reusable per-block scratch buffer for `FilterRuntime`, owned by the
/// control-allocated [`crate::InlineOwnedRuntime`] wrapper so hot settled SVF
/// blocks avoid zero-initializing a 2 KiB stack buffer on every call.
pub struct FilterBlockScratch {
    out_buf: [StereoFrame; SVF_SPECULATIVE_CHUNK],
}

impl Default for FilterBlockScratch {
    #[inline]
    fn default() -> Self {
        Self {
            out_buf: [[0.0; 2]; SVF_SPECULATIVE_CHUNK],
        }
    }
}

#[inline(always)]
fn step_envelope_no_hold_stereo(dry: [f64; 2], env_level: &mut f64, atk: f64, rel: f64) {
    let peak = dry[0].abs().max(dry[1].abs()).min(1.0);
    let env = *env_level;
    let coeff = if peak > env { atk } else { rel };
    *env_level = flush_quiet(env + (peak - env) * coeff);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_svf_stereo_no_hold_clean_exact(
    frames: &mut [StereoFrame],
    s0_ic1_io: &mut [f64; 2],
    s0_ic2_io: &mut [f64; 2],
    s1_ic1_io: &mut [f64; 2],
    s1_ic2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    full_wet: SvfFrame,
    svf_a: f64,
    mix_norm: f64,
    dry_mix: f64,
) {
    let mut s0_ic1 = *s0_ic1_io;
    let mut s0_ic2 = *s0_ic2_io;
    let mut s1_ic1 = *s1_ic1_io;
    let mut s1_ic2 = *s1_ic2_io;
    let mut env = *env_level;
    for frame in frames.iter_mut() {
        let dry = [f64::from(frame[0]), f64::from(frame[1])];
        step_envelope_no_hold_stereo(dry, &mut env, atk, rel);
        let w = SvfFilter::step_stereo_precomputed(
            dry,
            &mut s0_ic1,
            &mut s0_ic2,
            &mut s1_ic1,
            &mut s1_ic2,
            full_wet,
            svf_a,
        );
        *frame = [
            clamp_f32(dry[0] * dry_mix + w[0] * mix_norm),
            clamp_f32(dry[1] * dry_mix + w[1] * mix_norm),
        ];
    }
    *s0_ic1_io = s0_ic1;
    *s0_ic2_io = s0_ic2;
    *s1_ic1_io = s1_ic1;
    *s1_ic2_io = s1_ic2;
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
#[allow(clippy::too_many_arguments)]
fn svf_lowpass_speculative_leaf(
    chunk: &[StereoFrame],
    out_buf: &mut [StereoFrame],
    s0_ic1_io: &mut [f64; 2],
    s0_ic2_io: &mut [f64; 2],
    s1_ic1_io: &mut [f64; 2],
    s1_ic2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    g: f64,
    svf_a: f64,
    cascade: f64,
    wet: f64,
    mix_norm: f64,
    dry_mix: f64,
) -> bool {
    let n = chunk.len().min(out_buf.len());
    if n == 0 {
        return true;
    }
    let chunk = &chunk[..n];
    let out_buf = &mut out_buf[..n];

    let mut s0_ic1 = *s0_ic1_io;
    let mut s0_ic2 = *s0_ic2_io;
    let mut s1_ic1 = *s1_ic1_io;
    let mut s1_ic2 = *s1_ic2_io;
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
        *s0_ic1_io = s0_ic1;
        *s0_ic2_io = s0_ic2;
        *s1_ic1_io = s1_ic1;
        *s1_ic2_io = s1_ic2;
        *env_level = env;
        true
    } else {
        false
    }
}

/// Zero-call leaf kernel for speculative unflushed stereo general-mode SVF +
/// no-hold envelope, software-pipelined 1 sample across stages 0 and 1.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn svf_general_speculative_leaf(
    chunk: &[StereoFrame],
    out_buf: &mut [StereoFrame],
    s0_ic1_io: &mut [f64; 2],
    s0_ic2_io: &mut [f64; 2],
    s1_ic1_io: &mut [f64; 2],
    s1_ic2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    full_wet: SvfFrame,
    svf_a: f64,
    mix_norm: f64,
    dry_mix: f64,
) -> bool {
    let n = chunk.len().min(out_buf.len());
    if n == 0 {
        return true;
    }
    let chunk = &chunk[..n];
    let out_buf = &mut out_buf[..n];

    let g = full_wet.g();
    let k_damp = full_wet.k();
    let [w0, w1, w2] = full_wet.weights();
    let cascade = full_wet.cascade();
    let wet = full_wet.wet();

    let mut s0_ic1 = *s0_ic1_io;
    let mut s0_ic2 = *s0_ic2_io;
    let mut s1_ic1 = *s1_ic1_io;
    let mut s1_ic2 = *s1_ic2_io;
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
        s0_ic1[0].abs().min(s0_ic2[0].abs()),
        s0_ic1[1].abs().min(s0_ic2[1].abs()),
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
            s0_ic1[0].abs().min(s0_ic2[0].abs()),
            s0_ic1[1].abs().min(s0_ic2[1].abs()),
        ];
        let m1 = [
            s1_ic1[0].abs().min(s1_ic2[0].abs()),
            s1_ic1[1].abs().min(s1_ic2[1].abs()),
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
            s1_ic1[0].abs().min(s1_ic2[0].abs()),
            s1_ic1[1].abs().min(s1_ic2[1].abs()),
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
        *s0_ic1_io = s0_ic1;
        *s0_ic2_io = s0_ic2;
        *s1_ic1_io = s1_ic1;
        *s1_ic2_io = s1_ic2;
        *env_level = env;
        true
    } else {
        false
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_svf_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    s0_ic1_io: &mut [f64; 2],
    s0_ic2_io: &mut [f64; 2],
    s1_ic1_io: &mut [f64; 2],
    s1_ic2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    full_wet: SvfFrame,
    svf_a: f64,
    mix_norm: f64,
    dry_mix: f64,
    out_buf: &mut [StereoFrame; SVF_SPECULATIVE_CHUNK],
) {
    let is_lowpass = full_wet.weights() == [1.0, 0.0, 0.0];
    for chunk in frames.chunks_mut(SVF_SPECULATIVE_CHUNK) {
        let n = chunk.len();
        let ok = if is_lowpass {
            svf_lowpass_speculative_leaf(
                chunk,
                &mut out_buf[..n],
                s0_ic1_io,
                s0_ic2_io,
                s1_ic1_io,
                s1_ic2_io,
                env_level,
                atk,
                rel,
                full_wet.g(),
                svf_a,
                full_wet.cascade(),
                full_wet.wet(),
                mix_norm,
                dry_mix,
            )
        } else {
            svf_general_speculative_leaf(
                chunk,
                &mut out_buf[..n],
                s0_ic1_io,
                s0_ic2_io,
                s1_ic1_io,
                s1_ic2_io,
                env_level,
                atk,
                rel,
                full_wet,
                svf_a,
                mix_norm,
                dry_mix,
            )
        };
        if ok {
            chunk.copy_from_slice(&out_buf[..n]);
        } else {
            run_svf_stereo_no_hold_clean_exact(
                chunk, s0_ic1_io, s0_ic2_io, s1_ic1_io, s1_ic2_io, env_level, atk, rel, full_wet,
                svf_a, mix_norm, dry_mix,
            );
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_notch_lp_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    s0_ic1_io: &mut [f64; 2],
    s0_ic2_io: &mut [f64; 2],
    s1_ic1_io: &mut [f64; 2],
    s1_ic2_io: &mut [f64; 2],
    lp_s1_io: &mut [f64; 2],
    lp_s2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    full_wet: SvfFrame,
    svf_a: f64,
    lp_g: f64,
    lp_k: f64,
    lp_norm: f64,
    mix_norm: f64,
    dry_mix: f64,
) {
    let mut s0_ic1 = *s0_ic1_io;
    let mut s0_ic2 = *s0_ic2_io;
    let mut s1_ic1 = *s1_ic1_io;
    let mut s1_ic2 = *s1_ic2_io;
    let mut lp_s1 = *lp_s1_io;
    let mut lp_s2 = *lp_s2_io;
    let mut env = *env_level;
    for frame in frames.iter_mut() {
        let dry = [f64::from(frame[0]), f64::from(frame[1])];
        step_envelope_no_hold_stereo(dry, &mut env, atk, rel);
        let notched = SvfFilter::step_stereo_precomputed(
            dry,
            &mut s0_ic1,
            &mut s0_ic2,
            &mut s1_ic1,
            &mut s1_ic2,
            full_wet,
            svf_a,
        );
        let (lp, _, _) = SvfSection::step_stereo_outputs_precomputed(
            notched, &mut lp_s1, &mut lp_s2, lp_g, lp_k, lp_norm,
        );
        *frame = [
            clamp_f32(dry[0] * dry_mix + lp[0] * mix_norm),
            clamp_f32(dry[1] * dry_mix + lp[1] * mix_norm),
        ];
    }
    *s0_ic1_io = s0_ic1;
    *s0_ic2_io = s0_ic2;
    *s1_ic1_io = s1_ic1;
    *s1_ic2_io = s1_ic2;
    *lp_s1_io = lp_s1;
    *lp_s2_io = lp_s2;
    *env_level = env;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_vowel_stereo_no_hold_clean(
    frames: &mut [StereoFrame],
    s1_0_io: &mut [f64; 2],
    s2_0_io: &mut [f64; 2],
    s1_1_io: &mut [f64; 2],
    s2_1_io: &mut [f64; 2],
    s1_2_io: &mut [f64; 2],
    s2_2_io: &mut [f64; 2],
    env_level: &mut f64,
    atk: f64,
    rel: f64,
    vg: [f64; 3],
    vk: f64,
    vnorm: [f64; 3],
    mix_norm: f64,
    dry_mix: f64,
) {
    let mut s1_0 = *s1_0_io;
    let mut s2_0 = *s2_0_io;
    let mut s1_1 = *s1_1_io;
    let mut s2_1 = *s2_1_io;
    let mut s1_2 = *s1_2_io;
    let mut s2_2 = *s2_2_io;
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
    *s1_0_io = s1_0;
    *s2_0_io = s2_0;
    *s1_1_io = s1_1;
    *s2_1_io = s2_1;
    *s1_2_io = s1_2;
    *s2_2_io = s2_2;
    *env_level = env;
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn step_envelope(
    l: f64,
    r: f64,
    env_key_routing: u32,
    env_level: &mut f64,
    env_hold_remaining: &mut u32,
    env_hold_frames: u32,
    env_attack_coeff: f64,
    env_release_coeff: f64,
) {
    let peak = detector_peak_f64(l, r, env_key_routing);
    if peak > *env_level {
        *env_level = flush_quiet(*env_level + (peak - *env_level) * env_attack_coeff);
        *env_hold_remaining = env_hold_frames;
    } else if *env_hold_remaining > 0 {
        *env_hold_remaining -= 1;
    } else {
        *env_level = flush_quiet(*env_level + (peak - *env_level) * env_release_coeff);
    }
}

impl FilterRuntime {
    pub(super) fn constant_lfo_step_for_block(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        len: usize,
    ) -> Option<f64> {
        if !self.base.lfo_sync {
            return Some(self.phase_step);
        }
        let bpm = if let Some(clock) = clock {
            let u = clock.constant_tempo_micro_bpm(0, len)?;
            let b = f64::from(u) / 1_000_000.0;
            if b.is_finite() && (20.0..=999.0).contains(&b) {
                b
            } else {
                DEFAULT_BPM
            }
        } else {
            DEFAULT_BPM
        };
        Some((bpm / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate))
    }

    pub(super) fn advance_lfo_phases_n(&mut self, step_l: f64, count: usize) {
        if count == 0 {
            return;
        }
        if step_l == 0.0 {
            if !self.base.lfo_spin_mode {
                self.phase_r = if self.phase_offset == 0.0 {
                    self.phase_l
                } else {
                    wrap_unit_nonneg(self.phase_l + self.phase_offset)
                };
            }
            return;
        }
        // Fast wrap-free path (0-ULP bit-exact with per-sample `advance_lfo_phases`):
        // when neither channel can cross an integer phase boundary over `count`
        // additions, S&H cannot retrigger and wrapping is needed at most once
        // for `phase_r` at the end of the block.
        if count <= 1024 && step_l > 0.0 && step_l < 1.0 && self.phase_l >= 0.0 {
            let span_l = (count as f64) * step_l;
            if self.phase_l + span_l < 0.999 {
                if !self.base.lfo_spin_mode {
                    let off = self.phase_offset;
                    let r_no_wrap = off == 0.0
                        || (off >= 0.0
                            && (self.phase_l + span_l + off < 0.999
                                || (self.phase_l + off >= 1.001
                                    && self.phase_l + span_l + off < 1.999)));
                    if r_no_wrap {
                        let mut p = self.phase_l;
                        for _ in 0..count {
                            p += step_l;
                        }
                        self.phase_l = p;
                        self.phase_r = if off == 0.0 {
                            p
                        } else {
                            wrap_unit_nonneg(p + off)
                        };
                        return;
                    }
                } else {
                    let step_r = step_l * (1.0 + self.lfo_spin_ratio);
                    if step_r >= 0.0
                        && self.phase_r >= 0.0
                        && self.phase_r + (count as f64) * step_r < 0.999
                    {
                        let mut ph = [self.phase_l, self.phase_r];
                        for _ in 0..count {
                            ph = [ph[0] + step_l, ph[1] + step_r];
                        }
                        self.phase_l = ph[0];
                        self.phase_r = ph[1];
                        return;
                    }
                }
            }
        }
        if !self.base.lfo_spin_mode && self.phase_offset == 0.0 && step_l < 1.0 {
            let mut p = self.phase_l;
            for _ in 0..count {
                let next = p + step_l;
                if next >= 1.0 {
                    self.sh_value[0] = next_xorshift64(&mut self.sh_rng[0]);
                    self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
                    p = wrap_unit_nonneg(next);
                } else {
                    p = next;
                }
            }
            self.phase_l = p;
            self.phase_r = p;
            return;
        }
        for _ in 0..count {
            self.advance_lfo_phases(step_l);
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn run_unmodulated_svf<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        full_wet: SvfFrame,
        svf_a: f64,
        mix_norm: f64,
        dry_mix: f64,
        scratch: &mut FilterBlockScratch,
    ) {
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let st0 = self.lane[0].states();
        let st1 = self.lane[1].states();
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_hold_frames == 0
            && self.env_hold_remaining == 0
            && env_key_routing == 0
        {
            let mut s0_ic1 = [st0[0][0], st1[0][0]];
            let mut s0_ic2 = [st0[0][1], st1[0][1]];
            let mut s1_ic1 = [st0[1][0], st1[1][0]];
            let mut s1_ic2 = [st0[1][1], st1[1][1]];
            run_svf_stereo_no_hold_clean(
                frames,
                &mut s0_ic1,
                &mut s0_ic2,
                &mut s1_ic1,
                &mut s1_ic2,
                &mut self.env_level,
                env_attack_coeff,
                env_release_coeff,
                full_wet,
                svf_a,
                mix_norm,
                dry_mix,
                &mut scratch.out_buf,
            );
            self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
            self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s0_ic1 = [st0[0][0], st1[0][0]];
        let mut s0_ic2 = [st0[0][1], st1[0][1]];
        let mut s1_ic1 = [st0[1][0], st1[1][0]];
        let mut s1_ic2 = [st0[1][1], st1[1][1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                env_key_routing,
                &mut env_level,
                &mut env_hold_remaining,
                env_hold_frames,
                env_attack_coeff,
                env_release_coeff,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let w = SvfFilter::step_stereo_precomputed(
                driven,
                &mut s0_ic1,
                &mut s0_ic2,
                &mut s1_ic1,
                &mut s1_ic2,
                full_wet,
                svf_a,
            );
            if !BYPASSED {
                *frame = [
                    clamp_f32(dry[0] * dry_mix + w[0] * mix_norm),
                    clamp_f32(dry[1] * dry_mix + w[1] * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
        self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn run_unmodulated_notch_lp<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        full_wet: SvfFrame,
        svf_a: f64,
        lp_g: f64,
        lp_k: f64,
        lp_norm: f64,
        mix_norm: f64,
        dry_mix: f64,
    ) {
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let st0 = self.lane[0].states();
        let st1 = self.lane[1].states();
        let sec0 = self.secondary_lp[0].state();
        let sec1 = self.secondary_lp[1].state();
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_hold_frames == 0
            && self.env_hold_remaining == 0
            && env_key_routing == 0
        {
            let mut s0_ic1 = [st0[0][0], st1[0][0]];
            let mut s0_ic2 = [st0[0][1], st1[0][1]];
            let mut s1_ic1 = [st0[1][0], st1[1][0]];
            let mut s1_ic2 = [st0[1][1], st1[1][1]];
            let mut lp_s1 = [sec0[0], sec1[0]];
            let mut lp_s2 = [sec0[1], sec1[1]];
            run_notch_lp_stereo_no_hold_clean(
                frames,
                &mut s0_ic1,
                &mut s0_ic2,
                &mut s1_ic1,
                &mut s1_ic2,
                &mut lp_s1,
                &mut lp_s2,
                &mut self.env_level,
                env_attack_coeff,
                env_release_coeff,
                full_wet,
                svf_a,
                lp_g,
                lp_k,
                lp_norm,
                mix_norm,
                dry_mix,
            );
            self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
            self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
            self.secondary_lp[0].set_state([lp_s1[0], lp_s2[0]]);
            self.secondary_lp[1].set_state([lp_s1[1], lp_s2[1]]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s0_ic1 = [st0[0][0], st1[0][0]];
        let mut s0_ic2 = [st0[0][1], st1[0][1]];
        let mut s1_ic1 = [st0[1][0], st1[1][0]];
        let mut s1_ic2 = [st0[1][1], st1[1][1]];
        let mut lp_s1 = [sec0[0], sec1[0]];
        let mut lp_s2 = [sec0[1], sec1[1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                env_key_routing,
                &mut env_level,
                &mut env_hold_remaining,
                env_hold_frames,
                env_attack_coeff,
                env_release_coeff,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let notched = SvfFilter::step_stereo_precomputed(
                driven,
                &mut s0_ic1,
                &mut s0_ic2,
                &mut s1_ic1,
                &mut s1_ic2,
                full_wet,
                svf_a,
            );
            let (lp, _, _) = SvfSection::step_stereo_outputs_precomputed(
                notched, &mut lp_s1, &mut lp_s2, lp_g, lp_k, lp_norm,
            );
            if !BYPASSED {
                *frame = [
                    clamp_f32(dry[0] * dry_mix + lp[0] * mix_norm),
                    clamp_f32(dry[1] * dry_mix + lp[1] * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
        self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
        self.secondary_lp[0].set_state([lp_s1[0], lp_s2[0]]);
        self.secondary_lp[1].set_state([lp_s1[1], lp_s2[1]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    #[inline(always)]
    fn run_unmodulated_comb<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        mix_norm: f64,
        dry_mix: f64,
    ) {
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let fb_pol = cache.comb_polarity * cache.comb_feedback;
        let d = cache.comb_static_delay as usize;
        let frac = cache.comb_static_delay - d as f64;
        let one_minus_frac = 1.0 - frac;
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut w = self.comb_write;
        let [buf0, buf1] = &mut self.comb_buf;
        let no_hold_stereo =
            env_hold_frames == 0 && env_hold_remaining == 0 && env_key_routing == 0;

        for frame in frames.iter_mut() {
            let dry0 = f64::from(frame[0]);
            let dry1 = f64::from(frame[1]);
            if no_hold_stereo {
                step_envelope_no_hold_stereo(
                    [dry0, dry1],
                    &mut env_level,
                    env_attack_coeff,
                    env_release_coeff,
                );
            } else {
                step_envelope(
                    dry0,
                    dry1,
                    env_key_routing,
                    &mut env_level,
                    &mut env_hold_remaining,
                    env_hold_frames,
                    env_attack_coeff,
                    env_release_coeff,
                );
            }
            let (driven0, driven1) = if IDENTITY_DRIVE {
                (dry0, dry1)
            } else {
                (
                    apply_circuit_drive(dry0, circuit, drive_lin),
                    apply_circuit_drive(dry1, circuit, drive_lin),
                )
            };
            let idx0 = w.wrapping_sub(d) & MAX_COMB_MASK;
            let idx1 = idx0.wrapping_sub(1) & MAX_COMB_MASK;
            let del0 = f64::from(buf0[idx0]) * one_minus_frac + f64::from(buf0[idx1]) * frac;
            let y0 = flush_quiet(driven0 + fb_pol * del0);
            buf0[w] = clamp_f32(y0);

            let del1 = f64::from(buf1[idx0]) * one_minus_frac + f64::from(buf1[idx1]) * frac;
            let y1 = flush_quiet(driven1 + fb_pol * del1);
            buf1[w] = clamp_f32(y1);

            if !BYPASSED {
                *frame = [
                    clamp_f32(dry0 * dry_mix + y0 * mix_norm),
                    clamp_f32(dry1 * dry_mix + y1 * mix_norm),
                ];
            }
            w = (w + 1) & MAX_COMB_MASK;
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.comb_write = w;
    }

    #[inline(always)]
    fn run_unmodulated_vowel<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        vg: [f64; 3],
        vk: f64,
        vnorm: [f64; 3],
        mix_norm: f64,
        dry_mix: f64,
    ) {
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let b0 = [
            self.vowel_banks[0][0].state(),
            self.vowel_banks[0][1].state(),
            self.vowel_banks[0][2].state(),
        ];
        let b1 = [
            self.vowel_banks[1][0].state(),
            self.vowel_banks[1][1].state(),
            self.vowel_banks[1][2].state(),
        ];
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_hold_frames == 0
            && self.env_hold_remaining == 0
            && env_key_routing == 0
        {
            let mut s1_0 = [b0[0][0], b1[0][0]];
            let mut s2_0 = [b0[0][1], b1[0][1]];
            let mut s1_1 = [b0[1][0], b1[1][0]];
            let mut s2_1 = [b0[1][1], b1[1][1]];
            let mut s1_2 = [b0[2][0], b1[2][0]];
            let mut s2_2 = [b0[2][1], b1[2][1]];
            run_vowel_stereo_no_hold_clean(
                frames,
                &mut s1_0,
                &mut s2_0,
                &mut s1_1,
                &mut s2_1,
                &mut s1_2,
                &mut s2_2,
                &mut self.env_level,
                env_attack_coeff,
                env_release_coeff,
                vg,
                vk,
                vnorm,
                mix_norm,
                dry_mix,
            );
            self.vowel_banks[0][0].set_state([s1_0[0], s2_0[0]]);
            self.vowel_banks[0][1].set_state([s1_1[0], s2_1[0]]);
            self.vowel_banks[0][2].set_state([s1_2[0], s2_2[0]]);
            self.vowel_banks[1][0].set_state([s1_0[1], s2_0[1]]);
            self.vowel_banks[1][1].set_state([s1_1[1], s2_1[1]]);
            self.vowel_banks[1][2].set_state([s1_2[1], s2_2[1]]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s1_0 = [b0[0][0], b1[0][0]];
        let mut s2_0 = [b0[0][1], b1[0][1]];
        let mut s1_1 = [b0[1][0], b1[1][0]];
        let mut s2_1 = [b0[1][1], b1[1][1]];
        let mut s1_2 = [b0[2][0], b1[2][0]];
        let mut s2_2 = [b0[2][1], b1[2][1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                env_key_routing,
                &mut env_level,
                &mut env_hold_remaining,
                env_hold_frames,
                env_attack_coeff,
                env_release_coeff,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let (_, band0, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_0, &mut s2_0, vg[0], vk, vnorm[0],
            );
            let (_, band1, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_1, &mut s2_1, vg[1], vk, vnorm[1],
            );
            let (_, band2, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_2, &mut s2_2, vg[2], vk, vnorm[2],
            );
            if !BYPASSED {
                let s0 = band0[0] + band1[0] * 0.75 + band2[0] * 0.5;
                let s1 = band0[1] + band1[1] * 0.75 + band2[1] * 0.5;
                *frame = [
                    clamp_f32(dry[0] * dry_mix + s0 * mix_norm),
                    clamp_f32(dry[1] * dry_mix + s1 * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.vowel_banks[0][0].set_state([s1_0[0], s2_0[0]]);
        self.vowel_banks[0][1].set_state([s1_1[0], s2_1[0]]);
        self.vowel_banks[0][2].set_state([s1_2[0], s2_2[0]]);
        self.vowel_banks[1][0].set_state([s1_0[1], s2_0[1]]);
        self.vowel_banks[1][1].set_state([s1_1[1], s2_1[1]]);
        self.vowel_banks[1][2].set_state([s1_2[1], s2_2[1]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    pub(super) fn process_settled_unmodulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        step_l: f64,
        bypassed: bool,
        scratch: &mut FilterBlockScratch,
    ) {
        self.silent_frames = 0;
        self.modulation[0].reset(0.0);
        self.modulation[1].reset(0.0);
        self.advance_lfo_phases_n(step_l, frames.len());

        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let identity_drive = self.base.circuit == 0 && (self.drive_lin - 1.0).abs() < 1e-6;

        match ModeKind::from_mode(self.base.mode) {
            ModeKind::Svf => {
                let full_wet = self.frame.with_full_wet();
                let svf_a = full_wet.norm();
                match (identity_drive, bypassed) {
                    (true, false) => {
                        self.run_unmodulated_svf::<true, false>(
                            frames, full_wet, svf_a, mix_norm, dry_mix, scratch,
                        );
                    }
                    (false, false) => {
                        self.run_unmodulated_svf::<false, false>(
                            frames, full_wet, svf_a, mix_norm, dry_mix, scratch,
                        );
                    }
                    (true, true) => {
                        self.run_unmodulated_svf::<true, true>(
                            frames, full_wet, svf_a, mix_norm, dry_mix, scratch,
                        );
                    }
                    (false, true) => {
                        self.run_unmodulated_svf::<false, true>(
                            frames, full_wet, svf_a, mix_norm, dry_mix, scratch,
                        );
                    }
                }
            }
            ModeKind::NotchLp => {
                let full_wet = self.frame.with_full_wet();
                let svf_a = full_wet.norm();
                let lp_g = cache.lp_g;
                let lp_k = cache.lp_k;
                let lp_norm = 1.0 / (1.0 + lp_g * (lp_g + lp_k));
                match (identity_drive, bypassed) {
                    (true, false) => self.run_unmodulated_notch_lp::<true, false>(
                        frames, full_wet, svf_a, lp_g, lp_k, lp_norm, mix_norm, dry_mix,
                    ),
                    (false, false) => self.run_unmodulated_notch_lp::<false, false>(
                        frames, full_wet, svf_a, lp_g, lp_k, lp_norm, mix_norm, dry_mix,
                    ),
                    (true, true) => self.run_unmodulated_notch_lp::<true, true>(
                        frames, full_wet, svf_a, lp_g, lp_k, lp_norm, mix_norm, dry_mix,
                    ),
                    (false, true) => self.run_unmodulated_notch_lp::<false, true>(
                        frames, full_wet, svf_a, lp_g, lp_k, lp_norm, mix_norm, dry_mix,
                    ),
                }
            }
            ModeKind::Comb => match (identity_drive, bypassed) {
                (true, false) => {
                    self.run_unmodulated_comb::<true, false>(frames, cache, mix_norm, dry_mix)
                }
                (false, false) => {
                    self.run_unmodulated_comb::<false, false>(frames, cache, mix_norm, dry_mix)
                }
                (true, true) => {
                    self.run_unmodulated_comb::<true, true>(frames, cache, mix_norm, dry_mix)
                }
                (false, true) => {
                    self.run_unmodulated_comb::<false, true>(frames, cache, mix_norm, dry_mix)
                }
            },
            ModeKind::Vowel => {
                let vg = cache.vowel_g;
                let vk = cache.vowel_k;
                let vnorm = [
                    1.0 / (1.0 + vg[0] * (vg[0] + vk)),
                    1.0 / (1.0 + vg[1] * (vg[1] + vk)),
                    1.0 / (1.0 + vg[2] * (vg[2] + vk)),
                ];
                match (identity_drive, bypassed) {
                    (true, false) => self.run_unmodulated_vowel::<true, false>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (false, false) => self.run_unmodulated_vowel::<false, false>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (true, true) => self.run_unmodulated_vowel::<true, true>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (false, true) => self.run_unmodulated_vowel::<false, true>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                }
            }
            ModeKind::Resample => {
                let step = cache.resample_static_step;
                let env_key_routing = self.base.env_key_routing;
                let env_hold_frames = self.env_hold_frames;
                let env_attack_coeff = self.env_attack_coeff;
                let env_release_coeff = self.env_release_coeff;
                let circuit = self.base.circuit;
                let drive_lin = self.drive_lin;
                let mut env_level = self.env_level;
                let mut env_hold_remaining = self.env_hold_remaining;
                let mut phase = self.resample_phase;
                let mut hold = self.resample_hold;
                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    phase[0] += step;
                    if phase[0] >= 1.0 {
                        phase[0] = wrap_unit_nonneg(phase[0]);
                        hold[0] = driven0;
                    }
                    phase[1] += step;
                    if phase[1] >= 1.0 {
                        phase[1] = wrap_unit_nonneg(phase[1]);
                        hold[1] = driven1;
                    }
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + hold[0] * mix_norm),
                            clamp_f32(dry1 * dry_mix + hold[1] * mix_norm),
                        ];
                    }
                }
                self.env_level = env_level;
                self.env_hold_remaining = env_hold_remaining;
                self.resample_phase = phase;
                self.resample_hold = hold;
                self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            }
            ModeKind::Bypass => {
                let env_key_routing = self.base.env_key_routing;
                let env_hold_frames = self.env_hold_frames;
                let env_attack_coeff = self.env_attack_coeff;
                let env_release_coeff = self.env_release_coeff;
                let mut env_level = self.env_level;
                let mut env_hold_remaining = self.env_hold_remaining;
                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    if !bypassed {
                        *frame = [clamp_f32(dry0), clamp_f32(dry1)];
                    }
                }
                self.env_level = env_level;
                self.env_hold_remaining = env_hold_remaining;
                self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            }
        }
    }

    pub(super) fn process_settled_env_modulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        step_l: f64,
        bypassed: bool,
    ) -> bool {
        let mode = ModeKind::from_mode(self.base.mode);
        if !matches!(mode, ModeKind::Svf | ModeKind::NotchLp | ModeKind::Vowel) {
            return false;
        }
        self.silent_frames = 0;
        self.advance_lfo_phases_n(step_l, frames.len());

        let rate = self.base.rate;
        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let identity_drive = circuit == 0 && (drive_lin - 1.0).abs() < 1e-6;
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let envelope_depth = self.envelope_depth;

        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut mod0 = self.modulation[0];

        match mode {
            ModeKind::Svf => {
                let base_frame = self.frame;
                let full_wet = base_frame.with_full_wet();
                let static_a = full_wet.norm();
                let base_angle = base_frame.g().atan();
                let mut lane0 = self.lane[0];
                let mut lane1 = self.lane[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (c, a) = if m.abs() > 1e-6 {
                        let shifted = base_frame
                            .with_cutoff_offset_from_angle(base_angle, m, rate)
                            .with_full_wet();
                        (shifted, shifted.norm())
                    } else {
                        mod0.reset(0.0);
                        (full_wet, static_a)
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let w0 = lane0.process_precomputed(driven0, c, a);
                    let w1 = lane1.process_precomputed(driven1, c, a);
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + w0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + w1 * mix_norm),
                        ];
                    }
                }
                self.lane = [lane0, lane1];
            }
            ModeKind::NotchLp => {
                let base_frame = self.frame;
                let full_wet = base_frame.with_full_wet();
                let static_a = full_wet.norm();
                let base_angle = base_frame.g().atan();
                let lp_k = cache.lp_k;
                let static_lp_g = cache.lp_g;
                let static_lp_norm = 1.0 / (1.0 + static_lp_g * (static_lp_g + lp_k));
                let lp_mul = 1.25 + 2.75 * cache.morph_norm;
                let mut lane0 = self.lane[0];
                let mut lane1 = self.lane[1];
                let mut sec0 = self.secondary_lp[0];
                let mut sec1 = self.secondary_lp[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (c, a) = if m.abs() > 1e-6 {
                        let shifted = base_frame
                            .with_cutoff_offset_from_angle(base_angle, m, rate)
                            .with_full_wet();
                        (shifted, shifted.norm())
                    } else {
                        mod0.reset(0.0);
                        (full_wet, static_a)
                    };
                    let (lp_g, lp_norm) = if m == 0.0 {
                        (static_lp_g, static_lp_norm)
                    } else {
                        let mod_cut = (cache.base_cutoff * (m * std::f64::consts::LN_2).exp())
                            .clamp(20.0, cache.max_freq);
                        let lp_cut = (mod_cut * lp_mul).clamp(20.0, cache.max_freq);
                        let g = (lp_cut * cache.pi_over_sr).tan();
                        (g, 1.0 / (1.0 + g * (g + lp_k)))
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let notched0 = lane0.process_precomputed(driven0, c, a);
                    let notched1 = lane1.process_precomputed(driven1, c, a);
                    let lp0 = sec0
                        .process_outputs_precomputed(notched0, lp_g, lp_k, lp_norm)
                        .low;
                    let lp1 = sec1
                        .process_outputs_precomputed(notched1, lp_g, lp_k, lp_norm)
                        .low;
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + lp0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + lp1 * mix_norm),
                        ];
                    }
                }
                self.lane = [lane0, lane1];
                self.secondary_lp = [sec0, sec1];
            }
            ModeKind::Vowel => {
                let vk = cache.vowel_k;
                let static_vg = cache.vowel_g;
                let static_vnorm = [
                    1.0 / (1.0 + static_vg[0] * (static_vg[0] + vk)),
                    1.0 / (1.0 + static_vg[1] * (static_vg[1] + vk)),
                    1.0 / (1.0 + static_vg[2] * (static_vg[2] + vk)),
                ];
                let mut bank0 = self.vowel_banks[0];
                let mut bank1 = self.vowel_banks[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (vg, vnorm) = if m == 0.0 {
                        (static_vg, static_vnorm)
                    } else {
                        let mod_cut = (cache.base_cutoff * (m * std::f64::consts::LN_2).exp())
                            .clamp(20.0, cache.max_freq);
                        let formants = vowel_formants_hz(cache.morph_norm, mod_cut);
                        let g0 = (formants[0].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        let g1 = (formants[1].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        let g2 = (formants[2].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        (
                            [g0, g1, g2],
                            [
                                1.0 / (1.0 + g0 * (g0 + vk)),
                                1.0 / (1.0 + g1 * (g1 + vk)),
                                1.0 / (1.0 + g2 * (g2 + vk)),
                            ],
                        )
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let s0 = bank0[0]
                        .process_outputs_precomputed(driven0, vg[0], vk, vnorm[0])
                        .band
                        + bank0[1]
                            .process_outputs_precomputed(driven0, vg[1], vk, vnorm[1])
                            .band
                            * 0.75
                        + bank0[2]
                            .process_outputs_precomputed(driven0, vg[2], vk, vnorm[2])
                            .band
                            * 0.5;
                    let s1 = bank1[0]
                        .process_outputs_precomputed(driven1, vg[0], vk, vnorm[0])
                        .band
                        + bank1[1]
                            .process_outputs_precomputed(driven1, vg[1], vk, vnorm[1])
                            .band
                            * 0.75
                        + bank1[2]
                            .process_outputs_precomputed(driven1, vg[2], vk, vnorm[2])
                            .band
                            * 0.5;
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + s0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + s1 * mix_norm),
                        ];
                    }
                }
                self.vowel_banks = [bank0, bank1];
            }
            _ => return false,
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.modulation = [mod0, mod0];
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
        true
    }
}
