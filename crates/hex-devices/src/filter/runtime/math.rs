//! Mode coefficients, phase wrapping, drive saturation, RNG, and analytical
//! magnitude response math for Auto Filter (`runtime.rs`).

use super::*;

/// Worst-case resonant filter/comb tail ceiling in seconds.
pub(super) const MAX_TAIL_SECONDS: u32 = 6;
/// Fixed inline comb delay line capacity per channel (zero heap allocation;
/// covers the 96 Hz comb floor at 192 kHz: 192_000 / 96 = 2_000 <= 2_046).
pub(in crate::filter) const MAX_COMB_DELAY: usize = 2_048;
pub(super) const MAX_COMB_MASK: usize = MAX_COMB_DELAY - 1;
/// Explicit fallback tempo (120 BPM) when `NativeInstrumentClock` is unavailable.
pub(super) const DEFAULT_BPM: f64 = 120.0;

#[inline(always)]
pub(super) fn wrap_unit_nonneg(x: f64) -> f64 {
    if x < 1.0 {
        x
    } else if x < 2.0 {
        x - 1.0
    } else {
        x - x.floor()
    }
}

#[inline(always)]
pub(super) fn wrap_unit_signed(x: f64) -> f64 {
    if x >= 0.0 {
        wrap_unit_nonneg(x)
    } else if x >= -1.0 {
        x + 1.0
    } else {
        x.rem_euclid(1.0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct StaticModeCache {
    pub(super) base_cutoff: f64,
    pub(super) morph_norm: f64,
    pub(super) pi_over_sr: f64,
    pub(super) max_freq: f64,
    pub(super) lp_g: f64,
    pub(super) lp_k: f64,
    pub(super) comb_feedback: f64,
    pub(super) comb_polarity: f64,
    pub(super) comb_static_delay: f64,
    pub(super) resample_static_step: f64,
    pub(super) vowel_g: [f64; 3],
    pub(super) vowel_k: f64,
}

impl StaticModeCache {
    #[inline]
    pub(super) fn from_settings(settings: &Settings, sample_rate: f64, mode: u32) -> Self {
        let base_cutoff = settings.float(CUTOFF);
        let res_norm = settings.float(RESONANCE) * 0.01;
        let morph_norm = settings.float(MORPH) * 0.01;
        let pi_over_sr = PI / sample_rate;
        let max_freq = 0.45 * sample_rate;
        let clamped_base = base_cutoff.clamp(20.0, max_freq);
        let (lp_g, lp_k) = if mode == 6 {
            let lp_cutoff = (clamped_base * (1.25 + 2.75 * morph_norm)).clamp(20.0, max_freq);
            (
                (lp_cutoff * pi_over_sr).tan(),
                1.0 / (0.707 + 2.5 * res_norm),
            )
        } else {
            (0.0, 0.0)
        };
        let (comb_feedback, comb_polarity, comb_static_delay) = if mode == 7 {
            (
                (0.15 + 0.78 * res_norm).min(0.93),
                if morph_norm < 0.5 { 1.0 } else { -1.0 },
                (sample_rate / clamped_base.max(96.0)).clamp(2.0, (MAX_COMB_DELAY - 2) as f64),
            )
        } else {
            (0.0, 1.0, 2.0)
        };
        let resample_static_step = if mode == 8 {
            (clamped_base / sample_rate).clamp(0.0005, 1.0)
        } else {
            0.0
        };
        let (vowel_g, vowel_k) = if mode == 9 {
            let formants = vowel_formants_hz(morph_norm, clamped_base);
            (
                [
                    (formants[0].clamp(40.0, max_freq) * pi_over_sr).tan(),
                    (formants[1].clamp(40.0, max_freq) * pi_over_sr).tan(),
                    (formants[2].clamp(40.0, max_freq) * pi_over_sr).tan(),
                ],
                1.0 / (3.0 + 10.0 * res_norm),
            )
        } else {
            ([0.0; 3], 0.0)
        };
        Self {
            base_cutoff,
            morph_norm,
            pi_over_sr,
            max_freq,
            lp_g,
            lp_k,
            comb_feedback,
            comb_polarity,
            comb_static_delay,
            resample_static_step,
            vowel_g,
            vowel_k,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ModeKind {
    Svf,
    NotchLp,
    Comb,
    Resample,
    Vowel,
    Bypass,
}

impl ModeKind {
    #[inline]
    pub(super) const fn from_mode(mode: u32) -> Self {
        match mode {
            0..=5 => Self::Svf,
            6 => Self::NotchLp,
            7 => Self::Comb,
            8 => Self::Resample,
            9 => Self::Vowel,
            _ => Self::Bypass,
        }
    }
}

pub(super) fn max_tail_frames_u32(rate: u32) -> u32 {
    rate.saturating_mul(MAX_TAIL_SECONDS)
}

pub(super) fn envelope_pole(rate: u32, milliseconds: f64) -> Result<f64, DeviceContractError> {
    let seconds = milliseconds * 0.001;
    if rate == 0 || !seconds.is_finite() || seconds < 0.0 {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(if seconds == 0.0 {
        1.0
    } else {
        -(-1.0 / seconds / f64::from(rate)).exp_m1()
    })
}

/// Sync division periods expressed in quarter-note beats per LFO cycle.
pub(in crate::filter) fn sync_division_beats(choice: u32) -> f64 {
    match choice {
        0 => 4.0,       // 1/1
        1 => 2.0,       // 1/2
        2 => 1.0,       // 1/4
        3 => 0.5,       // 1/8
        4 => 0.25,      // 1/16
        5 => 0.125,     // 1/32
        6 => 2.0 / 3.0, // 1/4t
        7 => 1.0 / 3.0, // 1/8t
        8 => 1.5,       // 1/4d
        9 => 0.75,      // 1/8d
        _ => 1.0,
    }
}

/// Interpolated 3-formant vowel frequencies (Hz) across A / E / I / O / U.
pub(in crate::filter) fn vowel_formants_hz(morph: f64, cutoff_hz: f64) -> [f64; 3] {
    const TABLE: [[f64; 3]; 5] = [
        [730.0, 1090.0, 2440.0], // a
        [530.0, 1840.0, 2480.0], // e
        [270.0, 2290.0, 3010.0], // i
        [570.0, 840.0, 2410.0],  // o
        [300.0, 870.0, 2240.0],  // u
    ];
    let pos = morph.clamp(0.0, 1.0) * 4.0;
    let idx0 = (pos.floor() as usize).min(4);
    let idx1 = (idx0 + 1).min(4);
    let frac = pos - idx0 as f64;
    let scale = (cutoff_hz / 1000.0).clamp(0.25, 4.0);
    [
        (TABLE[idx0][0] + (TABLE[idx1][0] - TABLE[idx0][0]) * frac) * scale,
        (TABLE[idx0][1] + (TABLE[idx1][1] - TABLE[idx0][1]) * frac) * scale,
        (TABLE[idx0][2] + (TABLE[idx1][2] - TABLE[idx0][2]) * frac) * scale,
    ]
}

/// Apply circuit-specific drive saturation (0 = clean bypasses nonlinearity when drive == 0).
/// Modulation threshold (octaves) below which Vowel mode reuses static cached
/// formant coefficients across both scalar (`process.rs`) and settled
/// (`env_modulated.rs`) paths.
pub(in crate::filter::runtime) const VOWEL_MOD_EPSILON: f64 = 1.0e-6;

#[inline]
pub(super) fn apply_circuit_drive(sample: f64, circuit: u32, drive_lin: f64) -> f64 {
    if circuit == 0 && (drive_lin - 1.0).abs() < 1e-6 {
        return sample;
    }
    let driven = sample * drive_lin;
    match circuit {
        // clean: pure linear drive gain with gentle safety ceiling
        0 => driven,
        // osr: smooth symmetric soft saturation
        1 => hex_dsp::fast_tanh_f64(driven * 1.15) / 1.15,
        // ms2: asymmetric diode-style clipping
        2 => {
            if driven >= 0.0 {
                hex_dsp::fast_tanh_f64(driven * 1.35) / 1.35
            } else {
                driven / (1.0 + driven.abs() * 0.65)
            }
        }
        // smp: warm even-harmonic bias + tanh coloration
        3 => hex_dsp::fast_tanh_f64(driven + 0.08 * driven * driven) * 0.96,
        // prd: punchy ladder-style pre-saturation
        4 => {
            let x = driven * 1.25;
            x / (1.0 + x * x).sqrt()
        }
        _ => driven,
    }
}

/// Build the primary SVF frame for any filter mode (`0..=9`).
pub(in crate::filter) fn build_frame(
    settings: Settings,
    rate: u32,
) -> Result<SvfFrame, DeviceContractError> {
    let sample_rate = f64::from(rate);
    let frequency = settings.float(CUTOFF).min(0.45 * sample_rate);
    let res = settings.float(RESONANCE) / 100.0;
    let morph = settings.float(MORPH) / 100.0;
    let mix = settings.float(MIX) / 100.0;
    let slope = f64::from(settings.0[SLOPE]);
    let mode_idx = settings.0[TYPE];
    let (svf_mode, eff_freq, eff_morph) = match mode_idx {
        0..=4 => (
            SvfMode::from_index(mode_idx)
                .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            frequency,
            morph,
        ),
        // DJ mode: bipolar LP (<50%) -> neutral (50%) -> HP (>50%) tilt
        5 => {
            if morph < 0.495 {
                let norm = (morph / 0.495).clamp(0.0, 1.0);
                let dj_hz =
                    (20.0 * (frequency.max(40.0) / 20.0).powf(norm)).min(0.45 * sample_rate);
                (SvfMode::LowPass, dj_hz, morph)
            } else if morph > 0.505 {
                let norm = ((morph - 0.505) / 0.495).clamp(0.0, 1.0);
                let dj_hz = (frequency.max(40.0) * (12_000.0 / frequency.max(40.0)).powf(norm))
                    .min(0.45 * sample_rate);
                (SvfMode::HighPass, dj_hz, morph)
            } else {
                // Center deadband is transparent; use LP at nyquist-safe upper bound.
                (SvfMode::LowPass, 0.45 * sample_rate, 0.5)
            }
        }
        // Notch + LP: primary stage is Notch; secondary stage adds LP in runtime
        6 => (SvfMode::Notch, frequency, morph),
        // Comb / Resampling / Vowel still carry a valid SVF frame for cutoff/mix/resonance smoothing
        7..=9 => (SvfMode::LowPass, frequency, morph),
        _ => return Err(DeviceContractError::InvalidParameterValue),
    };
    Ok(SvfFrame::clean_filter(
        (PI * eff_freq / sample_rate).tan(),
        svf_mode,
        res,
        eff_morph,
        mix,
        slope,
    ))
}

#[inline]
pub(super) fn next_xorshift64(state: &mut u64) -> f64 {
    let mut x = if *state == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        *state
    };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    // Map upper 53 bits deterministically to [-1.0, 1.0].
    let unit = ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
    2.0 * unit - 1.0
}

/// Evaluate analytical magnitude response at `hz` for all 10 filter modes (`#8951`).
pub(in crate::filter) fn mode_magnitude_at_hz(
    prepared: &PreparedFilter,
    cutoff_octave_offset: f64,
    hz: f64,
) -> f64 {
    let rate = f64::from(prepared.rate);
    let base_cutoff = prepared.settings.float(CUTOFF);
    let mod_cutoff = (base_cutoff * 2.0_f64.powf(cutoff_octave_offset)).clamp(20.0, 0.45 * rate);
    let res_norm = prepared.settings.float(RESONANCE) / 100.0;
    let morph_norm = prepared.settings.float(MORPH) / 100.0;

    match prepared.mode {
        0..=5 => {
            let frame = if cutoff_octave_offset.abs() > 1e-6 {
                prepared
                    .frame
                    .with_cutoff_offset(cutoff_octave_offset, prepared.rate)
                    .with_full_wet()
            } else {
                prepared.frame.with_full_wet()
            };
            let compact = crate::operator_filter::Prepared {
                frame,
                rate: prepared.rate,
            };
            f64::from(compact.magnitude_at_hz(hz as f32))
        }
        6 => {
            let notch_frame = if cutoff_octave_offset.abs() > 1e-6 {
                prepared
                    .frame
                    .with_cutoff_offset(cutoff_octave_offset, prepared.rate)
                    .with_full_wet()
            } else {
                prepared.frame.with_full_wet()
            };
            let notch_mag = f64::from(
                crate::operator_filter::Prepared {
                    frame: notch_frame,
                    rate: prepared.rate,
                }
                .magnitude_at_hz(hz as f32),
            );
            let lp_cutoff = (mod_cutoff * (1.25 + 2.75 * morph_norm)).clamp(20.0, 0.45 * rate);
            let lp_frame = SvfFrame::clean_filter(
                (PI * lp_cutoff / rate).tan(),
                SvfMode::LowPass,
                res_norm * 0.5,
                0.0,
                1.0,
                0.0,
            );
            let lp_mag = f64::from(
                crate::operator_filter::Prepared {
                    frame: lp_frame,
                    rate: prepared.rate,
                }
                .magnitude_at_hz(hz as f32),
            );
            notch_mag * lp_mag
        }
        7 => {
            let delay_f = (rate / mod_cutoff.max(96.0)).clamp(2.0, (MAX_COMB_DELAY - 2) as f64);
            let fb = (0.15 + 0.78 * res_norm).min(0.93);
            let sign = if morph_norm < 0.5 { 1.0 } else { -1.0 };
            let angle = TAU * hz * delay_f / rate;
            let re = 1.0 - sign * fb * angle.cos();
            let im = sign * fb * angle.sin();
            1.0 / (re * re + im * im).sqrt().max(1e-6)
        }
        8 => {
            // Sinc-envelope magnitude for zero-order hold at `mod_cutoff` Hz.
            let x = PI * hz / mod_cutoff.max(20.0);
            if x.abs() < 1e-6 {
                1.0
            } else {
                (x.sin() / x).abs().max(1e-4)
            }
        }
        9 => {
            let formants = vowel_formants_hz(morph_norm, mod_cutoff);
            let gains = [1.0, 0.75, 0.5];
            let q = 3.0 + 10.0 * res_norm;
            let mut sum = 0.0;
            for (&f0, &gain) in formants.iter().zip(&gains) {
                let f0 = f0.clamp(40.0, 0.45 * rate);
                let ratio = hz / f0 - f0 / hz.max(1.0);
                let mag = 1.0 / (1.0 + q * q * ratio * ratio).sqrt();
                sum += gain * mag;
            }
            sum.max(1e-4)
        }
        _ => 1.0,
    }
}
