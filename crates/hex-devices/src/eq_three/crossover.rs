//! Linkwitz-Riley 3-band crossover coefficient design and frequency response.

use super::{MIN_FREQ_HIGH_HZ, MIN_FREQ_LOW_HZ, MIN_GAIN_DB};
use hex_dsp::{BiquadCoefficients, Decibels};

pub(super) fn band_linear_gain(gain_db: f32, killed: bool) -> f64 {
    if killed || gain_db <= MIN_GAIN_DB {
        return 0.0;
    }
    Decibels::new(f64::from(gain_db))
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

pub(super) fn effective_frequencies(freq_low: f64, freq_high: f64, sample_rate: u32) -> (f64, f64) {
    let max_hz = (f64::from(sample_rate) * 0.45).max(100.0);
    let high = freq_high.clamp(f64::from(MIN_FREQ_HIGH_HZ).min(max_hz), max_hz);
    let low = freq_low.clamp(f64::from(MIN_FREQ_LOW_HZ).min(high), high);
    (low, high)
}

/// Precomputed filter stages for one crossover frequency.
///
/// For `24 dB/oct` (LR4), stages `0..2` carry two cascaded 2nd-order Butterworth
/// biquads (`Q = 1/sqrt(2)`) and `all_pass` carries 1 complementary 2nd-order
/// all-pass (`Q = 1/sqrt(2)`).
/// For `48 dB/oct` (LR8), stages `0..4` carry two cascaded 4th-order Butterworth
/// filters (`Q1, Q2, Q1, Q2`) and `all_pass` carries 2 cascaded complementary
/// 2nd-order all-pass filters (`Q1, Q2`).
#[derive(Clone, Copy, Debug)]
pub(super) struct CrossoverPair {
    pub(super) low_lp: [BiquadCoefficients; 4],
    pub(super) low_hp: [BiquadCoefficients; 4],
    pub(super) high_lp: [BiquadCoefficients; 4],
    pub(super) high_hp: [BiquadCoefficients; 4],
    pub(super) low_phase_ap: [BiquadCoefficients; 2],
    pub(super) eff_low_hz: f64,
    pub(super) eff_high_hz: f64,
}

#[inline(always)]
pub(super) fn validate_crossover_trig(frequency_hz: f64, sample_rate: f64) -> Option<(f64, f64)> {
    if !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !frequency_hz.is_finite()
        || frequency_hz <= 0.0
        || frequency_hz >= sample_rate * 0.5
    {
        return None;
    }
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    Some((cosine, sine))
}

#[inline(always)]
pub(super) fn design_lp_hp_from_trig(
    cosine: f64,
    sine: f64,
    q: f64,
) -> (BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    if !q.is_finite() || q <= 0.0 {
        return (unity, unity);
    }
    let alpha = sine / (2.0 * q);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let one_minus_cos = 1.0 - cosine;
    let lp_b1 = one_minus_cos / a0;
    let lp_b0 = lp_b1 * 0.5;
    let one_plus_cos = 1.0 + cosine;
    let hp_b1 = (-one_plus_cos) / a0;
    let hp_b0 = (-hp_b1) * 0.5;
    let lp = if lp_b0.is_finite() && lp_b1.is_finite() && a1.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0: lp_b0,
            b1: lp_b1,
            b2: lp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let hp = if hp_b0.is_finite() && hp_b1.is_finite() && a1.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0: hp_b0,
            b1: hp_b1,
            b2: hp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    (lp, hp)
}

#[inline(always)]
pub(super) fn design_lp_hp_ap_from_trig(
    cosine: f64,
    sine: f64,
    q: f64,
) -> (BiquadCoefficients, BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    if !q.is_finite() || q <= 0.0 {
        return (unity, unity, unity);
    }
    let alpha = sine / (2.0 * q);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let one_minus_cos = 1.0 - cosine;
    let lp_b1 = one_minus_cos / a0;
    let lp_b0 = lp_b1 * 0.5;
    let one_plus_cos = 1.0 + cosine;
    let hp_b1 = (-one_plus_cos) / a0;
    let hp_b0 = (-hp_b1) * 0.5;
    let finite_den = a1.is_finite() && a2.is_finite();
    let lp = if finite_den && lp_b0.is_finite() && lp_b1.is_finite() {
        BiquadCoefficients {
            b0: lp_b0,
            b1: lp_b1,
            b2: lp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let hp = if finite_den && hp_b0.is_finite() && hp_b1.is_finite() {
        BiquadCoefficients {
            b0: hp_b0,
            b1: hp_b1,
            b2: hp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let ap = if finite_den {
        BiquadCoefficients {
            b0: a2,
            b1: a1,
            b2: 1.0,
            a1,
            a2,
        }
    } else {
        unity
    };
    (lp, hp, ap)
}

impl CrossoverPair {
    pub(super) fn compute_low_side(
        fl: f64,
        rate: f64,
        slope_48: bool,
        q_48: [f64; 2],
    ) -> ([BiquadCoefficients; 4], [BiquadCoefficients; 4]) {
        let unity = BiquadCoefficients::IDENTITY;
        let Some((cosine, sine)) = validate_crossover_trig(fl, rate) else {
            return ([unity; 4], [unity; 4]);
        };
        if !slope_48 {
            let (lp_l, hp_l) =
                design_lp_hp_from_trig(cosine, sine, std::f64::consts::FRAC_1_SQRT_2);
            ([lp_l, lp_l, unity, unity], [hp_l, hp_l, unity, unity])
        } else {
            let (lp_l1, hp_l1) = design_lp_hp_from_trig(cosine, sine, q_48[0]);
            let (lp_l2, hp_l2) = design_lp_hp_from_trig(cosine, sine, q_48[1]);
            ([lp_l1, lp_l2, lp_l1, lp_l2], [hp_l1, hp_l2, hp_l1, hp_l2])
        }
    }

    fn compute_high_side(
        fh: f64,
        rate: f64,
        slope_48: bool,
        q_48: [f64; 2],
    ) -> (
        [BiquadCoefficients; 4],
        [BiquadCoefficients; 4],
        [BiquadCoefficients; 2],
    ) {
        let unity = BiquadCoefficients::IDENTITY;
        let Some((cosine, sine)) = validate_crossover_trig(fh, rate) else {
            return ([unity; 4], [unity; 4], [unity; 2]);
        };
        if !slope_48 {
            let (lp_h, hp_h, ap_h) =
                design_lp_hp_ap_from_trig(cosine, sine, std::f64::consts::FRAC_1_SQRT_2);
            (
                [lp_h, lp_h, unity, unity],
                [hp_h, hp_h, unity, unity],
                [ap_h, unity],
            )
        } else {
            let (lp_h1, hp_h1, ap_h1) = design_lp_hp_ap_from_trig(cosine, sine, q_48[0]);
            let (lp_h2, hp_h2, ap_h2) = design_lp_hp_ap_from_trig(cosine, sine, q_48[1]);
            (
                [lp_h1, lp_h2, lp_h1, lp_h2],
                [hp_h1, hp_h2, hp_h1, hp_h2],
                [ap_h1, ap_h2],
            )
        }
    }

    pub(super) fn compute(
        freq_low: f64,
        freq_high: f64,
        slope_48: bool,
        sample_rate: u32,
        q_48: [f64; 2],
    ) -> Self {
        let rate = f64::from(sample_rate);
        let (fl, fh) = effective_frequencies(freq_low, freq_high, sample_rate);
        let (low_lp, low_hp) = Self::compute_low_side(fl, rate, slope_48, q_48);
        let (high_lp, high_hp, low_phase_ap) = Self::compute_high_side(fh, rate, slope_48, q_48);
        Self {
            low_lp,
            low_hp,
            high_lp,
            high_hp,
            low_phase_ap,
            eff_low_hz: fl,
            eff_high_hz: fh,
        }
    }

    #[inline]
    pub(super) fn update_frequencies(
        &mut self,
        freq_low: f64,
        freq_high: f64,
        slope_48: bool,
        sample_rate: u32,
        q_48: [f64; 2],
    ) {
        let (fl, fh) = effective_frequencies(freq_low, freq_high, sample_rate);
        let rate = f64::from(sample_rate);
        if fl != self.eff_low_hz {
            let (low_lp, low_hp) = Self::compute_low_side(fl, rate, slope_48, q_48);
            self.low_lp = low_lp;
            self.low_hp = low_hp;
            self.eff_low_hz = fl;
        }
        if fh != self.eff_high_hz {
            let (high_lp, high_hp, low_phase_ap) =
                Self::compute_high_side(fh, rate, slope_48, q_48);
            self.high_lp = high_lp;
            self.high_hp = high_hp;
            self.low_phase_ap = low_phase_ap;
            self.eff_high_hz = fh;
        }
    }
}
