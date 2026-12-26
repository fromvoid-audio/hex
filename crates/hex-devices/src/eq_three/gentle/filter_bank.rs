//! the gentle shape 4-band filter bank design (HPF, low/high shelves, proportional-Q mid bell).

use super::{HIGH_SHELF_HZ, HPF_HZ, LOW_SHELF_HZ, SHELF_SLOPE};
use hex_dsp::{BiquadCoefficients, Decibels};

pub(super) fn proportional_mid_q(mid_gain_db: f64) -> f64 {
    let norm = (mid_gain_db.abs() / 12.0).clamp(0.0, 1.0);
    0.7 + 1.3 * norm
}

pub(super) fn db_to_linear(db: f64) -> f64 {
    Decibels::new(db)
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FilterBank {
    pub(super) hpf: BiquadCoefficients,
    pub(super) low: BiquadCoefficients,
    pub(super) mid: BiquadCoefficients,
    pub(super) high: BiquadCoefficients,
    pub(super) output_gain: f64,
    pub(super) mid_cache_db: f64,
    pub(super) mid_cache_a: f64,
    pub(super) mid_cache_two_q: f64,
}

#[inline(always)]
pub(super) fn peaking_with_cached_gain(
    frequency_hz: f64,
    sample_rate: f64,
    two_q: f64,
    a: f64,
) -> BiquadCoefficients {
    let unity = BiquadCoefficients::IDENTITY;
    if !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !frequency_hz.is_finite()
        || frequency_hz <= 0.0
        || frequency_hz >= sample_rate * 0.5
        || !two_q.is_finite()
        || two_q <= 0.0
        || !a.is_finite()
    {
        return unity;
    }
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    let alpha = sine / two_q;
    let alpha_div_a = alpha / a;
    let a0 = 1.0 + alpha_div_a;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return unity;
    }
    let alpha_mul_a = alpha * a;
    let b0 = (1.0 + alpha_mul_a) / a0;
    let b1 = (-2.0 * cosine) / a0;
    let b2 = (1.0 - alpha_mul_a) / a0;
    let a2 = (1.0 - alpha_div_a) / a0;
    if b0.is_finite() && b1.is_finite() && b2.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0,
            b1,
            b2,
            a1: b1,
            a2,
        }
    } else {
        unity
    }
}

impl FilterBank {
    pub(super) fn compute_low(low_db: f64, rate: f64, max_hz: f64) -> BiquadCoefficients {
        if low_db.abs() < 1.0e-5 {
            BiquadCoefficients::IDENTITY
        } else {
            BiquadCoefficients::low_shelf_slope(LOW_SHELF_HZ.min(max_hz), rate, SHELF_SLOPE, low_db)
                .unwrap_or(BiquadCoefficients::IDENTITY)
        }
    }

    #[inline(always)]
    pub(super) fn update_mid(&mut self, mid_db: f64, mid_hz: f64, rate: f64, max_hz: f64) {
        if mid_db.abs() < 1.0e-5 {
            self.mid = BiquadCoefficients::IDENTITY;
            return;
        }
        if mid_db != self.mid_cache_db {
            self.mid_cache_db = mid_db;
            self.mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
            self.mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        }
        self.mid = peaking_with_cached_gain(
            mid_hz.clamp(20.0, max_hz),
            rate,
            self.mid_cache_two_q,
            self.mid_cache_a,
        );
    }

    pub(super) fn compute_high(high_db: f64, rate: f64, max_hz: f64) -> BiquadCoefficients {
        if high_db.abs() < 1.0e-5 {
            BiquadCoefficients::IDENTITY
        } else {
            BiquadCoefficients::high_shelf_slope(
                HIGH_SHELF_HZ.min(max_hz),
                rate,
                SHELF_SLOPE,
                high_db,
            )
            .unwrap_or(BiquadCoefficients::IDENTITY)
        }
    }

    pub(super) fn compute(
        low_db: f64,
        mid_db: f64,
        mid_hz: f64,
        high_db: f64,
        output_db: f64,
        sample_rate: u32,
    ) -> Self {
        let rate = f64::from(sample_rate);
        let max_hz = (rate * 0.45).max(100.0);
        let hpf = BiquadCoefficients::butterworth_high_pass(HPF_HZ.min(max_hz), rate)
            .unwrap_or(BiquadCoefficients::IDENTITY);
        let mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
        let mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        let mut bank = Self {
            hpf,
            low: Self::compute_low(low_db, rate, max_hz),
            mid: BiquadCoefficients::IDENTITY,
            high: Self::compute_high(high_db, rate, max_hz),
            output_gain: db_to_linear(output_db),
            mid_cache_db: mid_db,
            mid_cache_a,
            mid_cache_two_q,
        };
        bank.update_mid(mid_db, mid_hz, rate, max_hz);
        bank
    }

    pub(super) fn magnitude_at_hz(
        &self,
        frequency_hz: f64,
        sample_rate: u32,
        hpf_enabled: bool,
    ) -> f64 {
        let rate = f64::from(sample_rate);
        let hpf_mag = if hpf_enabled {
            self.hpf.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0)
        } else {
            1.0
        };
        let low_mag = self.low.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        let mid_mag = self.mid.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        let high_mag = self.high.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        hpf_mag * low_mag * mid_mag * high_mag * self.output_gain
    }
}
