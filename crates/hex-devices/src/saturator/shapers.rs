//! Saturator ADAA shaping curves, soft-clip ceiling, and transfer-curve preview.
use super::*;

/// Curve 0 (`analog clip`, v1 `soft clip`): `x` inside `|x| <= 0.5`,
/// `sgn(x) * (1 - 0.25 / |x|)` outside, with exact C1 antiderivative.
pub(super) struct AnalogClip;
impl Shaper for AnalogClip {
    fn tag(&self) -> u8 {
        1
    }
    fn value(&self, x: f64) -> f64 {
        soft_clip(x)
    }
    fn antiderivative(&self, x: f64) -> f64 {
        let magnitude = x.abs();
        if magnitude <= 0.5 {
            0.5 * x * x
        } else {
            magnitude - 0.25 * hex_dsp::fast_ln_f64(magnitude) - 0.375 - 0.25 * LN_2
        }
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let mag = [
            x[0].abs(),
            x[1].abs(),
            x[2].abs(),
            x[3].abs(),
            x[4].abs(),
            x[5].abs(),
            x[6].abs(),
            x[7].abs(),
        ];
        let clamped = [
            mag[0].max(0.5),
            mag[1].max(0.5),
            mag[2].max(0.5),
            mag[3].max(0.5),
            mag[4].max(0.5),
            mag[5].max(0.5),
            mag[6].max(0.5),
            mag[7].max(0.5),
        ];
        let ln_mag = hex_dsp::fast_ln_f64_8(&clamped);
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            let lin = 0.5 * x[i] * x[i];
            let clip = mag[i] - 0.25 * ln_mag[i] - 0.375 - 0.25 * LN_2;
            out[i] = if mag[i] <= 0.5 { lin } else { clip };
        }
        out
    }
    #[inline(always)]
    fn linear_limit(&self) -> f64 {
        0.5
    }
}

/// Curve 1 (`digital clip`): hard clamp to `[-1, 1]` with exact C1 antiderivative.
pub(super) struct DigitalClip;
impl Shaper for DigitalClip {
    fn tag(&self) -> u8 {
        2
    }
    fn value(&self, x: f64) -> f64 {
        x.clamp(-1.0, 1.0)
    }
    fn antiderivative(&self, x: f64) -> f64 {
        if x.abs() <= 1.0 {
            0.5 * x * x
        } else {
            x.abs() - 0.5
        }
    }
    #[inline(always)]
    fn linear_limit(&self) -> f64 {
        1.0
    }
}

/// Curve 2 (`soft sine`): `sin(pi/2 * x)` inside `|x| <= 1`, clamped to `±1`
/// outside, with exact C1 antiderivative (`F(0) = 0`).
pub(super) struct SoftSine;
impl Shaper for SoftSine {
    fn tag(&self) -> u8 {
        3
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        if x.abs() <= 1.0 {
            hex_dsp::fast_sin_half_pi_unit_f64(x)
        } else {
            x.signum()
        }
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        let magnitude = x.abs();
        if magnitude <= 1.0 {
            FRAC_2_PI * hex_dsp::fast_one_minus_cos_half_pi_unit_f64(magnitude)
        } else {
            magnitude - 1.0 + FRAC_2_PI
        }
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let mag = [
            x[0].abs(),
            x[1].abs(),
            x[2].abs(),
            x[3].abs(),
            x[4].abs(),
            x[5].abs(),
            x[6].abs(),
            x[7].abs(),
        ];
        let min_mag = mag[0]
            .min(mag[1])
            .min(mag[2].min(mag[3]))
            .min(mag[4].min(mag[5]).min(mag[6].min(mag[7])));
        if min_mag > 1.0 {
            return [
                mag[0] - 1.0 + FRAC_2_PI,
                mag[1] - 1.0 + FRAC_2_PI,
                mag[2] - 1.0 + FRAC_2_PI,
                mag[3] - 1.0 + FRAC_2_PI,
                mag[4] - 1.0 + FRAC_2_PI,
                mag[5] - 1.0 + FRAC_2_PI,
                mag[6] - 1.0 + FRAC_2_PI,
                mag[7] - 1.0 + FRAC_2_PI,
            ];
        }
        let clamped = [
            mag[0].min(1.0),
            mag[1].min(1.0),
            mag[2].min(1.0),
            mag[3].min(1.0),
            mag[4].min(1.0),
            mag[5].min(1.0),
            mag[6].min(1.0),
            mag[7].min(1.0),
        ];
        let omc = hex_dsp::fast_one_minus_cos_half_pi_unit_f64_8(&clamped);
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            let sine_ad = FRAC_2_PI * omc[i];
            let clip_ad = mag[i] - 1.0 + FRAC_2_PI;
            out[i] = if mag[i] <= 1.0 { sine_ad } else { clip_ad };
        }
        out
    }
}

/// Curve 3 (`medium curve`): smooth hyperbolic tangent `tanh(x)` with exact C∞
/// antiderivative `ln(cosh(x))`.
pub(super) struct MediumCurve;
impl Shaper for MediumCurve {
    fn tag(&self) -> u8 {
        4
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        hex_dsp::fast_tanh_f64(x)
    }
    fn antiderivative(&self, x: f64) -> f64 {
        hex_dsp::fast_ln_cosh_f64(x)
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        hex_dsp::fast_ln_cosh_f64_8(x)
    }
    #[inline(always)]
    fn prefers_slice_antiderivative(&self) -> bool {
        true
    }
    #[inline]
    fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
        hex_dsp::fast_ln_cosh_f64_slice(xs, out);
    }
}

/// Curve 4 (`hard curve`): linear inside `|x| <= 0.75`, tight hyperbolic knee
/// `sgn(x) * (1 - 0.0625 / (|x| - 0.5))` outside, with exact C1 antiderivative.
pub(super) struct HardCurve;
impl Shaper for HardCurve {
    fn tag(&self) -> u8 {
        5
    }
    fn value(&self, x: f64) -> f64 {
        let magnitude = x.abs();
        if magnitude <= 0.75 {
            x
        } else {
            x.signum() * (1.0 - 0.0625 / (magnitude - 0.5))
        }
    }
    fn antiderivative(&self, x: f64) -> f64 {
        let magnitude = x.abs();
        if magnitude <= 0.75 {
            0.5 * x * x
        } else {
            magnitude - 0.0625 * hex_dsp::fast_ln_f64(magnitude - 0.5) - 0.46875 - 0.125 * LN_2
        }
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let mag = [
            x[0].abs(),
            x[1].abs(),
            x[2].abs(),
            x[3].abs(),
            x[4].abs(),
            x[5].abs(),
            x[6].abs(),
            x[7].abs(),
        ];
        let arg = [
            (mag[0] - 0.5).max(0.25),
            (mag[1] - 0.5).max(0.25),
            (mag[2] - 0.5).max(0.25),
            (mag[3] - 0.5).max(0.25),
            (mag[4] - 0.5).max(0.25),
            (mag[5] - 0.5).max(0.25),
            (mag[6] - 0.5).max(0.25),
            (mag[7] - 0.5).max(0.25),
        ];
        let ln_arg = hex_dsp::fast_ln_f64_8(&arg);
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            let lin = 0.5 * x[i] * x[i];
            let clip = mag[i] - 0.0625 * ln_arg[i] - 0.46875 - 0.125 * LN_2;
            out[i] = if mag[i] <= 0.75 { lin } else { clip };
        }
        out
    }
    #[inline(always)]
    fn linear_limit(&self) -> f64 {
        0.75
    }
}

/// Curve 5 (`sinoid fold`): continuous sinusoidal wavefolder `sin(pi/2 * x)`
/// with exact C∞ antiderivative `(2/pi) * (1 - cos(pi/2 * x))`.
pub(super) struct SinoidFold;
impl Shaper for SinoidFold {
    fn tag(&self) -> u8 {
        6
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        hex_dsp::fast_sin_half_pi_f64(x)
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        FRAC_2_PI * hex_dsp::fast_one_minus_cos_half_pi_f64(x)
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let omc = hex_dsp::fast_one_minus_cos_half_pi_f64_8(x);
        [
            FRAC_2_PI * omc[0],
            FRAC_2_PI * omc[1],
            FRAC_2_PI * omc[2],
            FRAC_2_PI * omc[3],
            FRAC_2_PI * omc[4],
            FRAC_2_PI * omc[5],
            FRAC_2_PI * omc[6],
            FRAC_2_PI * omc[7],
        ]
    }
}

/// Precomputed `tanh(BASS_SHAPER_BIAS)` for `BASS_SHAPER_BIAS = 0.14`.
const BASS_SHAPER_TB: f64 = 0.139_092_447_878_458_04;
const BASS_SHAPER_INV_SECH2: f64 = 1.0 / (1.0 - BASS_SHAPER_TB * BASS_SHAPER_TB);
const BASS_SHAPER_F0: f64 = {
    let x2 = BASS_SHAPER_BIAS * BASS_SHAPER_BIAS;
    x2 * (0.5
        + x2 * (-1.0 / 12.0 + x2 * (1.0 / 45.0 + x2 * (-17.0 / 2520.0 + x2 * (31.0 / 14175.0)))))
};

/// Curve 6 (`bass shaper`): asymmetric warm saturation generating rich 2nd and
/// 3rd harmonics with unit small-signal gain and `f(0) = F(0) = 0`.
pub(super) struct BassShaper;
impl Shaper for BassShaper {
    fn tag(&self) -> u8 {
        7
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        ((x + BASS_SHAPER_BIAS).tanh() - BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        (hex_dsp::fast_ln_cosh_f64(x + BASS_SHAPER_BIAS) - BASS_SHAPER_F0 - x * BASS_SHAPER_TB)
            * BASS_SHAPER_INV_SECH2
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let shifted = [
            x[0] + BASS_SHAPER_BIAS,
            x[1] + BASS_SHAPER_BIAS,
            x[2] + BASS_SHAPER_BIAS,
            x[3] + BASS_SHAPER_BIAS,
            x[4] + BASS_SHAPER_BIAS,
            x[5] + BASS_SHAPER_BIAS,
            x[6] + BASS_SHAPER_BIAS,
            x[7] + BASS_SHAPER_BIAS,
        ];
        let lc = hex_dsp::fast_ln_cosh_f64_8(&shifted);
        [
            (lc[0] - BASS_SHAPER_F0 - x[0] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[1] - BASS_SHAPER_F0 - x[1] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[2] - BASS_SHAPER_F0 - x[2] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[3] - BASS_SHAPER_F0 - x[3] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[4] - BASS_SHAPER_F0 - x[4] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[5] - BASS_SHAPER_F0 - x[5] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[6] - BASS_SHAPER_F0 - x[6] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
            (lc[7] - BASS_SHAPER_F0 - x[7] * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2,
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
        hex_dsp::fast_ln_cosh_f64_shifted_slice_with_scratch(
            src,
            BASS_SHAPER_BIAS,
            dst,
            abs_scratch,
        );
        for (d, &x) in dst.iter_mut().zip(src) {
            *d = (*d - BASS_SHAPER_F0 - x * BASS_SHAPER_TB) * BASS_SHAPER_INV_SECH2;
        }
    }
}

/// Curve 7 (`waveshaper`): 6-parameter C∞ closed-form shaper controlled by
/// `ws_drive`, `ws_curve`, `ws_depth`, `ws_lin`, `ws_damp`, and `ws_period`,
/// with exact closed-form antiderivative (`f(0) = F(0) = 0`).
#[derive(Clone, Copy, Debug)]
pub(super) struct Waveshaper {
    pub(super) tag: u8,
    pub(super) a: f64,
    k1: f64,
    a_over_k1: f64,
    pub(super) b: f64,
    k2: f64,
    b_over_k2: f64,
    pub(super) r: f64,
    omega_half_pi: f64,
    r_over_omega: f64,
    pub(super) d: f64,
    d_over_damp: f64,
}

impl Waveshaper {
    pub(super) fn from_settings(settings: SaturatorSettings, tag: u8) -> Self {
        let drive = f64::from(settings.ws_drive);
        let curve = f64::from(settings.ws_curve);
        let depth = f64::from(settings.ws_depth);
        let lin = f64::from(settings.ws_lin);
        let damp = f64::from(settings.ws_damp);
        let period = f64::from(settings.ws_period);

        let k_base = 0.25 + 3.75 * drive;
        let k1 = (k_base * (1.6 - lin)).max(0.15);
        let alpha = 1.0 - 0.45 * curve;
        let k2 = k1 * (1.0 + 3.0 * curve);
        let beta = 0.65 * curve;
        let ripple = 0.65 * depth;
        let omega_half_pi = 2.0 * (1.0 + 5.0 * period);
        let omega = PI * (1.0 + 5.0 * period);
        let damp_weight = (0.85 * alpha * k1 / WS_DAMP_SLOPE).min(0.55) * damp;
        let norm = 1.0 / (alpha + beta + 0.5 * ripple).max(1.0);
        let a = alpha * norm;
        let b = beta * norm;
        let r = ripple * norm;
        let d = damp_weight * norm;
        Self {
            tag,
            a,
            k1,
            a_over_k1: a / k1,
            b,
            k2,
            b_over_k2: b / k2,
            r,
            omega_half_pi,
            r_over_omega: r / omega,
            d,
            d_over_damp: d / WS_DAMP_SLOPE,
        }
    }
}

impl Shaper for Waveshaper {
    fn tag(&self) -> u8 {
        self.tag
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        let mut y = self.a * hex_dsp::fast_tanh_f64(self.k1 * x);
        if self.b != 0.0 {
            y += self.b * hex_dsp::fast_tanh_f64(self.k2 * x);
        }
        if self.r != 0.0 {
            y += self.r * hex_dsp::fast_sin_half_pi_f64(self.omega_half_pi * x);
        }
        if self.d != 0.0 {
            y -= self.d * hex_dsp::fast_tanh_f64(WS_DAMP_SLOPE * x);
        }
        y
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        let mut f = self.a_over_k1 * hex_dsp::fast_ln_cosh_f64(self.k1 * x);
        if self.b != 0.0 {
            f += self.b_over_k2 * hex_dsp::fast_ln_cosh_f64(self.k2 * x);
        }
        if self.r != 0.0 {
            f +=
                self.r_over_omega * hex_dsp::fast_one_minus_cos_half_pi_f64(self.omega_half_pi * x);
        }
        if self.d != 0.0 {
            f -= self.d_over_damp * hex_dsp::fast_ln_cosh_f64(WS_DAMP_SLOPE * x);
        }
        f
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let k1x = [
            self.k1 * x[0],
            self.k1 * x[1],
            self.k1 * x[2],
            self.k1 * x[3],
            self.k1 * x[4],
            self.k1 * x[5],
            self.k1 * x[6],
            self.k1 * x[7],
        ];
        let lc1 = hex_dsp::fast_ln_cosh_f64_8(&k1x);
        let mut f = [
            self.a_over_k1 * lc1[0],
            self.a_over_k1 * lc1[1],
            self.a_over_k1 * lc1[2],
            self.a_over_k1 * lc1[3],
            self.a_over_k1 * lc1[4],
            self.a_over_k1 * lc1[5],
            self.a_over_k1 * lc1[6],
            self.a_over_k1 * lc1[7],
        ];
        if self.b != 0.0 {
            let k2x = [
                self.k2 * x[0],
                self.k2 * x[1],
                self.k2 * x[2],
                self.k2 * x[3],
                self.k2 * x[4],
                self.k2 * x[5],
                self.k2 * x[6],
                self.k2 * x[7],
            ];
            let lc2 = hex_dsp::fast_ln_cosh_f64_8(&k2x);
            for i in 0..8 {
                f[i] += self.b_over_k2 * lc2[i];
            }
        }
        if self.r != 0.0 {
            let wx = [
                self.omega_half_pi * x[0],
                self.omega_half_pi * x[1],
                self.omega_half_pi * x[2],
                self.omega_half_pi * x[3],
                self.omega_half_pi * x[4],
                self.omega_half_pi * x[5],
                self.omega_half_pi * x[6],
                self.omega_half_pi * x[7],
            ];
            let omc = hex_dsp::fast_one_minus_cos_half_pi_f64_8(&wx);
            for i in 0..8 {
                f[i] += self.r_over_omega * omc[i];
            }
        }
        if self.d != 0.0 {
            let dx = [
                WS_DAMP_SLOPE * x[0],
                WS_DAMP_SLOPE * x[1],
                WS_DAMP_SLOPE * x[2],
                WS_DAMP_SLOPE * x[3],
                WS_DAMP_SLOPE * x[4],
                WS_DAMP_SLOPE * x[5],
                WS_DAMP_SLOPE * x[6],
                WS_DAMP_SLOPE * x[7],
            ];
            let lcd = hex_dsp::fast_ln_cosh_f64_8(&dx);
            for i in 0..8 {
                f[i] -= self.d_over_damp * lcd[i];
            }
        }
        f
    }
}

pub(super) fn soft_clip(input: f64) -> f64 {
    let magnitude = input.abs();
    if magnitude <= 0.5 {
        input
    } else {
        input.signum() * (1.0 - 0.25 / magnitude)
    }
}

fn shape_value(driven: f64, settings: SaturatorSettings) -> f64 {
    match settings.curve {
        SaturationCurve::AnalogClip => AnalogClip.value(driven),
        SaturationCurve::DigitalClip => DigitalClip.value(driven),
        SaturationCurve::SoftSine => SoftSine.value(driven),
        SaturationCurve::MediumCurve => MediumCurve.value(driven),
        SaturationCurve::HardCurve => HardCurve.value(driven),
        SaturationCurve::SinoidFold => SinoidFold.value(driven),
        SaturationCurve::BassShaper => BassShaper.value(driven),
        SaturationCurve::Waveshaper => Waveshaper::from_settings(settings, WS_TAG_A).value(driven),
    }
}

#[inline]
/// The static transfer: the value a held finite input settles to once the
/// oversampled stage and dry delay are full (`transfer_curve` previews it).
pub(super) fn process_sample(
    sample: f64,
    settings: SaturatorSettings,
    drive: f64,
    output: f64,
    wet: f64,
) -> f64 {
    if !sample.is_finite() {
        return sample;
    }
    let driven = sample * drive;
    let clipped = shape_value(driven, settings);
    let mut processed = clipped * output;
    if settings.soft_clip_out {
        processed = soft_clip(processed);
    }
    if wet == 1.0 {
        processed
    } else {
        sample * (1.0 - wet) + processed * wet
    }
}

/// Bounded control-side view of the actual sample-processing law.
/// Coordinates are normalized; the horizontal input range is ±1 and the
/// vertical output range is ±`output_peak`. No audio history is inspected.
#[derive(Clone, Debug, PartialEq)]
pub struct SaturatorTransferCurve {
    pub points: [[f32; 2]; 129],
    pub output_peak: f32,
}

/// Sample the current drive, curve, waveshaper, output, soft clip and mix
/// through the same law as DSP. The output axis expands for peaks above ±1
/// rather than clipping the preview.
pub fn transfer_curve(
    state: &NativeDeviceState,
) -> Result<SaturatorTransferCurve, DeviceContractError> {
    let settings = decode(state)?;
    let drive = amplitude_from_db(settings.drive_db)?;
    let output = amplitude_from_db(settings.output_db)?;
    let wet = f64::from(settings.dry_wet);
    let raw: [f64; 129] = std::array::from_fn(|index| {
        let x = index as f64 / 128.0;
        let input = x * 2.0 - 1.0;
        process_sample(input, settings, drive, output, wet)
    });
    let peak = if settings.soft_clip_out {
        1.0
    } else {
        let max_sample = raw.iter().copied().map(f64::abs).fold(0.0_f64, f64::max);
        output.max(max_sample).max(1.0)
    };
    let points = std::array::from_fn(|index| {
        let x = index as f64 / 128.0;
        [x as f32, ((raw[index] / peak + 1.0) * 0.5) as f32]
    });
    Ok(SaturatorTransferCurve {
        points,
        output_peak: peak as f32,
    })
}
