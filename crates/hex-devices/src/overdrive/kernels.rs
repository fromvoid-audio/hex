//! DSP shaper, per-channel filter state, and stereo pre-band / post-band
//! settled and buffered overdrive processing kernels.
use super::*;

/// Guitar-pedal asymmetric diode clipping transfer with exact C1 antiderivative
/// for 8x ADAA oversampling:
/// `f(u) = (tanh(u + b) - tanh(b)) / (1 - tanh²(b))`
/// `F(u) = (ln(cosh(u + b)) - u * tanh(b)) / (1 - tanh²(b))`
///
/// Properties:
/// - `f(0) = 0` (zero quiescent DC offset)
/// - `f'(0) = 1` (unit small-signal gain)
/// - Positive half-wave saturates slightly earlier (`~0.85`) than negative (`~-1.22`),
///   generating warm 2nd + 3rd pedal harmonics while a post-shaper DC blocker removes
///   rectified DC.
pub(super) const ASYMMETRY_BIAS: f64 = 0.18;
/// Precomputed `tanh(ASYMMETRY_BIAS)` (verified bit-exact against `0.18_f64.tanh()` in tests).
pub(super) const ASYMMETRY_TB: f64 = 0.178_080_868_117_330_2;
/// Precomputed `1.0 / (1.0 - tanh(ASYMMETRY_BIAS)^2)`.
pub(super) const ASYMMETRY_INV_SECH2: f64 = 1.0 / (1.0 - ASYMMETRY_TB * ASYMMETRY_TB);

#[derive(Clone, Copy)]
pub(super) struct AsymmetricPedal {
    tb: f64,
    inv_sech2: f64,
}
static ASYMMETRIC_PEDAL: AsymmetricPedal = AsymmetricPedal {
    tb: ASYMMETRY_TB,
    inv_sech2: ASYMMETRY_INV_SECH2,
};
impl AsymmetricPedal {
    #[inline(always)]
    pub(super) const fn shared() -> &'static Self {
        &ASYMMETRIC_PEDAL
    }
}
impl Shaper for AsymmetricPedal {
    fn tag(&self) -> u8 {
        2
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        ((x + ASYMMETRY_BIAS).tanh() - self.tb) * self.inv_sech2
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        (hex_dsp::fast_ln_cosh_f64(x + ASYMMETRY_BIAS) - x * self.tb) * self.inv_sech2
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let shifted = [
            x[0] + ASYMMETRY_BIAS,
            x[1] + ASYMMETRY_BIAS,
            x[2] + ASYMMETRY_BIAS,
            x[3] + ASYMMETRY_BIAS,
            x[4] + ASYMMETRY_BIAS,
            x[5] + ASYMMETRY_BIAS,
            x[6] + ASYMMETRY_BIAS,
            x[7] + ASYMMETRY_BIAS,
        ];
        let lc = hex_dsp::fast_ln_cosh_f64_8(&shifted);
        let tb = self.tb;
        let inv = self.inv_sech2;
        [
            (lc[0] - x[0] * tb) * inv,
            (lc[1] - x[1] * tb) * inv,
            (lc[2] - x[2] * tb) * inv,
            (lc[3] - x[3] * tb) * inv,
            (lc[4] - x[4] * tb) * inv,
            (lc[5] - x[5] * tb) * inv,
            (lc[6] - x[6] * tb) * inv,
            (lc[7] - x[7] * tb) * inv,
        ]
    }
    #[inline(always)]
    fn prefers_slice_antiderivative(&self) -> bool {
        true
    }
    #[inline]
    fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
        let mut abs_scratch = [0.0_f64; 128];
        self.antiderivative_slice_with_scratch(xs, out, &mut abs_scratch);
    }
    #[inline]
    fn antiderivative_slice_with_scratch(
        &self,
        xs: &[f64],
        out: &mut [f64],
        abs_scratch: &mut [f64; 128],
    ) {
        let n = xs.len().min(out.len());
        let src = &xs[..n];
        let dst = &mut out[..n];
        hex_dsp::fast_ln_cosh_f64_shifted_slice_with_scratch(src, ASYMMETRY_BIAS, dst, abs_scratch);
        let tb = self.tb;
        let inv = self.inv_sech2;
        for (d, &x) in dst.iter_mut().zip(src) {
            *d = (*d - x * tb) * inv;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Channel {
    pub(super) high: [f64; 2],
    pub(super) low: [f64; 2],
    pub(super) oversampler: Oversampler,
    pub(super) dc_in: f64,
    pub(super) dc_out: f64,
    pub(super) tone: f64,
}
pub(super) fn quiet(value: f64) -> f64 {
    hex_dsp::flush_quiet(value)
}
pub(super) fn lowpass(input: f64, state: &mut f64, pole: f64) -> f64 {
    *state = quiet(input + pole * (*state - input));
    *state
}
impl Channel {
    pub(super) fn band(&mut self, input: f64, hp: f64, lp: f64) -> f64 {
        let mut sample = input;
        for state in &mut self.high {
            sample -= lowpass(sample, state, hp);
        }
        for state in &mut self.low {
            sample = lowpass(sample, state, lp);
        }
        sample
    }
    fn block_dc(&mut self, input: f64, dc_pole: f64) -> f64 {
        let out = quiet(input - self.dc_in + dc_pole * self.dc_out);
        self.dc_in = quiet(input);
        self.dc_out = out;
        out
    }
    pub(super) fn distort(
        &mut self,
        input: f64,
        drive: f64,
        kernel: &Kernel,
        dc_pole: f64,
        tone: f64,
    ) -> f64 {
        let shaper = *AsymmetricPedal::shared();
        let shaped = self
            .oversampler
            .process_sample(input, drive, kernel, &shaper);
        let centered = self.block_dc(shaped, dc_pole);
        lowpass(centered, &mut self.tone, tone)
    }
}

#[inline(always)]
pub(super) fn samples_all_finite(samples: &[f32]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    let mut bad = 0u32;
    let chunks = samples.chunks_exact(8);
    let remainder = chunks.remainder();
    for c in chunks {
        bad |= u32::from((c[0].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[1].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[2].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[3].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[4].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[5].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[6].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[7].to_bits() & EXP_MASK) == EXP_MASK);
    }
    for &s in remainder {
        bad |= u32::from((s.to_bits() & EXP_MASK) == EXP_MASK);
    }
    bad == 0
}

pub(super) const SETTLED_BLOCK_CHUNK: usize = 256;

#[derive(Clone, Copy)]
pub(super) struct PreBandPoles {
    pub(super) hp: f64,
    pub(super) lp: f64,
}

#[derive(Clone, Copy)]
pub(super) struct PreBandState {
    pub(super) h0: [f64; 2],
    pub(super) h1: [f64; 2],
    pub(super) l0: [f64; 2],
    pub(super) l1: [f64; 2],
}

pub(super) struct PreBandOutputs<'a> {
    pub(super) band_l: &'a mut [f32],
    pub(super) band_r: &'a mut [f32],
    pub(super) dry_lr: &'a mut [StereoFrame],
    pub(super) delayed_peak: &'a mut [f64],
}

#[derive(Clone, Copy)]
pub(super) struct PostSettledInputs<'a> {
    pub(super) band_l: &'a [f32],
    pub(super) band_r: &'a [f32],
    pub(super) dry_lr: &'a [StereoFrame],
    pub(super) delayed_peak: &'a [f64],
}

#[derive(Clone, Copy)]
pub(super) struct PostSettledCoeffs {
    pub(super) dc_pole: f64,
    pub(super) tone: f64,
    pub(super) attack: f64,
    pub(super) release: f64,
    pub(super) dynamics: f64,
    pub(super) mix: f64,
    pub(super) dry_mix: f64,
}

#[derive(Clone, Copy)]
pub(super) struct PostStereoState {
    pub(super) dc_in: [f64; 2],
    pub(super) dc_out: [f64; 2],
    pub(super) tone: [f64; 2],
    pub(super) env: [f64; 2],
}

#[derive(Clone, Copy)]
pub(super) struct PostBufferedInputs<'a> {
    pub(super) band_l: &'a [f32],
    pub(super) band_r: &'a [f32],
    pub(super) delayed_peak: &'a [f64],
}

#[derive(Clone, Copy)]
pub(super) struct PostBufferedCoeffs {
    pub(super) dc_pole: f64,
    pub(super) tone: f64,
    pub(super) attack: f64,
    pub(super) release: f64,
    pub(super) compute_restore: bool,
}

#[cold]
#[inline(never)]
fn run_overdrive_pre_band_stereo_exact(
    chunk: &[StereoFrame],
    poles: PreBandPoles,
    state: &mut PreBandState,
    band_l: &mut [f32],
    band_r: &mut [f32],
    band_peak: &mut [f64],
) {
    let hp = poles.hp;
    let lp = poles.lp;
    let mut h0 = state.h0;
    let mut h1 = state.h1;
    let mut l0 = state.l0;
    let mut l1 = state.l1;
    for i in 0..chunk.len() {
        let frame = chunk[i];
        let input = [f64::from(frame[0]), f64::from(frame[1])];
        h0 = [
            quiet(input[0] + hp * (h0[0] - input[0])),
            quiet(input[1] + hp * (h0[1] - input[1])),
        ];
        let s0 = [input[0] - h0[0], input[1] - h0[1]];
        h1 = [
            quiet(s0[0] + hp * (h1[0] - s0[0])),
            quiet(s0[1] + hp * (h1[1] - s0[1])),
        ];
        let s1 = [s0[0] - h1[0], s0[1] - h1[1]];
        l0 = [
            quiet(s1[0] + lp * (l0[0] - s1[0])),
            quiet(s1[1] + lp * (l0[1] - s1[1])),
        ];
        l1 = [
            quiet(l0[0] + lp * (l1[0] - l0[0])),
            quiet(l0[1] + lp * (l1[1] - l0[1])),
        ];
        band_l[i] = l1[0] as f32;
        band_r[i] = l1[1] as f32;
        band_peak[i] = l1[0].abs().max(l1[1].abs());
    }
    state.h0 = h0;
    state.h1 = h1;
    state.l0 = l0;
    state.l1 = l1;
}

#[inline(never)]
pub(super) fn run_overdrive_pre_band_stereo(
    chunk: &[StereoFrame],
    poles: PreBandPoles,
    state: &mut PreBandState,
    delay: &mut [[f64; 3]; LATENCY_FRAMES],
    delay_index_io: &mut usize,
    outputs: PreBandOutputs<'_>,
) {
    let hp = poles.hp;
    let lp = poles.lp;
    let n = chunk
        .len()
        .min(outputs.band_l.len())
        .min(outputs.band_r.len())
        .min(outputs.dry_lr.len())
        .min(outputs.delayed_peak.len());
    let chunk = &chunk[..n];
    let band_l = &mut outputs.band_l[..n];
    let band_r = &mut outputs.band_r[..n];
    let dry_lr = &mut outputs.dry_lr[..n];
    let delayed_peak = &mut outputs.delayed_peak[..n];

    let orig = *state;
    let mut h0 = orig.h0;
    let mut h1 = orig.h1;
    let mut l0 = orig.l0;
    let mut l1 = orig.l1;
    let mut min_abs = [f64::INFINITY, f64::INFINITY];
    if n >= 4 {
        // Software-pipeline the 4-stage one-pole cascade (h0 -> h1 -> l0 -> l1)
        // by 1 sample per stage so all four f64x2 stages execute concurrently in
        // the main loop (4x lower serial recurrence latency, 0-ULP bit-exact).
        let in0 = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
        h0 = [
            in0[0] + hp * (h0[0] - in0[0]),
            in0[1] + hp * (h0[1] - in0[1]),
        ];
        let mut s0_prev = [in0[0] - h0[0], in0[1] - h0[1]];
        min_abs = [min_abs[0].min(h0[0].abs()), min_abs[1].min(h0[1].abs())];

        let in1 = [f64::from(chunk[1][0]), f64::from(chunk[1][1])];
        h0 = [
            in1[0] + hp * (h0[0] - in1[0]),
            in1[1] + hp * (h0[1] - in1[1]),
        ];
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        let mut s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        s0_prev = [in1[0] - h0[0], in1[1] - h0[1]];
        min_abs = [
            min_abs[0].min(h0[0].abs()).min(h1[0].abs()),
            min_abs[1].min(h0[1].abs()).min(h1[1].abs()),
        ];

        let in2 = [f64::from(chunk[2][0]), f64::from(chunk[2][1])];
        h0 = [
            in2[0] + hp * (h0[0] - in2[0]),
            in2[1] + hp * (h0[1] - in2[1]),
        ];
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        let mut l0_prev = l0;
        s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        s0_prev = [in2[0] - h0[0], in2[1] - h0[1]];
        min_abs = [
            min_abs[0]
                .min(h0[0].abs())
                .min(h1[0].abs())
                .min(l0[0].abs()),
            min_abs[1]
                .min(h0[1].abs())
                .min(h1[1].abs())
                .min(l0[1].abs()),
        ];

        for (((&frame, bl), br), dp) in chunk[3..]
            .iter()
            .zip(&mut band_l[..n - 3])
            .zip(&mut band_r[..n - 3])
            .zip(&mut delayed_peak[..n - 3])
        {
            let input = [f64::from(frame[0]), f64::from(frame[1])];
            h0 = [
                input[0] + hp * (h0[0] - input[0]),
                input[1] + hp * (h0[1] - input[1]),
            ];
            h1 = [
                s0_prev[0] + hp * (h1[0] - s0_prev[0]),
                s0_prev[1] + hp * (h1[1] - s0_prev[1]),
            ];
            l0 = [
                s1_prev[0] + lp * (l0[0] - s1_prev[0]),
                s1_prev[1] + lp * (l0[1] - s1_prev[1]),
            ];
            l1 = [
                l0_prev[0] + lp * (l1[0] - l0_prev[0]),
                l0_prev[1] + lp * (l1[1] - l0_prev[1]),
            ];
            l0_prev = l0;
            s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
            s0_prev = [input[0] - h0[0], input[1] - h0[1]];
            min_abs = [
                min_abs[0]
                    .min(h0[0].abs())
                    .min(h1[0].abs())
                    .min(l0[0].abs())
                    .min(l1[0].abs()),
                min_abs[1]
                    .min(h0[1].abs())
                    .min(h1[1].abs())
                    .min(l0[1].abs())
                    .min(l1[1].abs()),
            ];
            *bl = l1[0] as f32;
            *br = l1[1] as f32;
            *dp = l1[0].abs().max(l1[1].abs());
        }

        // Epilogue: drain the final 3 pipelined samples (`n - 3`, `n - 2`, `n - 1`).
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        l0_prev = l0;
        s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        min_abs = [
            min_abs[0]
                .min(h1[0].abs())
                .min(l0[0].abs())
                .min(l1[0].abs()),
            min_abs[1]
                .min(h1[1].abs())
                .min(l0[1].abs())
                .min(l1[1].abs()),
        ];
        band_l[n - 3] = l1[0] as f32;
        band_r[n - 3] = l1[1] as f32;
        delayed_peak[n - 3] = l1[0].abs().max(l1[1].abs());

        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        l0_prev = l0;
        min_abs = [
            min_abs[0].min(l0[0].abs()).min(l1[0].abs()),
            min_abs[1].min(l0[1].abs()).min(l1[1].abs()),
        ];
        band_l[n - 2] = l1[0] as f32;
        band_r[n - 2] = l1[1] as f32;
        delayed_peak[n - 2] = l1[0].abs().max(l1[1].abs());

        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        min_abs = [min_abs[0].min(l1[0].abs()), min_abs[1].min(l1[1].abs())];
        band_l[n - 1] = l1[0] as f32;
        band_r[n - 1] = l1[1] as f32;
        delayed_peak[n - 1] = l1[0].abs().max(l1[1].abs());
    } else {
        for i in 0..n {
            let frame = chunk[i];
            let input = [f64::from(frame[0]), f64::from(frame[1])];
            h0 = [
                input[0] + hp * (h0[0] - input[0]),
                input[1] + hp * (h0[1] - input[1]),
            ];
            let s0 = [input[0] - h0[0], input[1] - h0[1]];
            h1 = [s0[0] + hp * (h1[0] - s0[0]), s0[1] + hp * (h1[1] - s0[1])];
            let s1 = [s0[0] - h1[0], s0[1] - h1[1]];
            l0 = [s1[0] + lp * (l0[0] - s1[0]), s1[1] + lp * (l0[1] - s1[1])];
            l1 = [l0[0] + lp * (l1[0] - l0[0]), l0[1] + lp * (l1[1] - l0[1])];
            min_abs[0] = min_abs[0]
                .min(h0[0].abs())
                .min(h1[0].abs())
                .min(l0[0].abs())
                .min(l1[0].abs());
            min_abs[1] = min_abs[1]
                .min(h0[1].abs())
                .min(h1[1].abs())
                .min(l0[1].abs())
                .min(l1[1].abs());
            band_l[i] = l1[0] as f32;
            band_r[i] = l1[1] as f32;
            delayed_peak[i] = l1[0].abs().max(l1[1].abs());
        }
    }
    if min_abs[0].min(min_abs[1]) >= hex_dsp::QUIET_FLOOR
        && (h0[0] + h0[1] + h1[0] + h1[1] + l0[0] + l0[1] + l1[0] + l1[1]).is_finite()
    {
        *state = PreBandState { h0, h1, l0, l1 };
    } else {
        *state = orig;
        run_overdrive_pre_band_stereo_exact(chunk, poles, state, band_l, band_r, delayed_peak);
    }

    let old_idx = (*delay_index_io) % LATENCY_FRAMES;
    if n >= LATENCY_FRAMES {
        let mut tail_peak = [0.0_f64; LATENCY_FRAMES];
        tail_peak.copy_from_slice(&delayed_peak[n - LATENCY_FRAMES..n]);
        delayed_peak.copy_within(..n - LATENCY_FRAMES, LATENCY_FRAMES);
        dry_lr[LATENCY_FRAMES..n].copy_from_slice(&chunk[..n - LATENCY_FRAMES]);
        let mut idx = old_idx;
        for i in 0..LATENCY_FRAMES {
            let [dl, dr, bp] = delay[idx];
            dry_lr[i] = [dl as f32, dr as f32];
            delayed_peak[i] = bp;
            idx += 1;
            if idx == LATENCY_FRAMES {
                idx = 0;
            }
        }
        let new_idx = (old_idx + n) % LATENCY_FRAMES;
        let mut write_idx = new_idx;
        let tail_chunk = &chunk[n - LATENCY_FRAMES..n];
        for i in 0..LATENCY_FRAMES {
            let frame = tail_chunk[i];
            delay[write_idx] = [f64::from(frame[0]), f64::from(frame[1]), tail_peak[i]];
            write_idx += 1;
            if write_idx == LATENCY_FRAMES {
                write_idx = 0;
            }
        }
        *delay_index_io = new_idx;
    } else {
        let mut delay_idx = old_idx;
        for i in 0..n {
            let frame = chunk[i];
            let slot = &mut delay[delay_idx];
            let [dl, dr, bp] = *slot;
            *slot = [f64::from(frame[0]), f64::from(frame[1]), delayed_peak[i]];
            delay_idx += 1;
            if delay_idx == LATENCY_FRAMES {
                delay_idx = 0;
            }
            dry_lr[i] = [dl as f32, dr as f32];
            delayed_peak[i] = bp;
        }
        *delay_index_io = delay_idx;
    }
}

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
pub(super) fn run_overdrive_post_stereo_settled<const MIX_MODE: u8>(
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
pub(super) fn run_overdrive_post_stereo_buffered(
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
