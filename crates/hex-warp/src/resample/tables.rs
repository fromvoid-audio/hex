//! Polyphase sinc/Kaiser coefficient table builders and unity-rate caches.

use super::super::*;
use super::{PHASES, TAPS, V2_BASE_TAPS, V2_STOPBAND_DB};
use std::sync::OnceLock;

pub(super) fn build_v1_table_into(coefficients: &mut [f64], cutoff: f64) -> Result<(), Error> {
    let half_phases = PHASES / 2;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / PHASES as f64;
        let row_start = phase * TAPS;
        for tap in 0..TAPS {
            let x = tap as f64 - (TAPS / 2 - 1) as f64 - fraction;
            let sinc = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let radius = (x / (TAPS as f64 * 0.5)).clamp(-1.0, 1.0);
            let window = 0.42
                + 0.5 * (std::f64::consts::PI * radius).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * radius).cos();
            coefficients[row_start + tap] = sinc * window;
        }
        if phase > 0 && phase < half_phases {
            let mirror_start = (PHASES - phase) * TAPS;
            let mut mirror_sum = 0.0;
            for tap in 0..TAPS {
                let coeff = coefficients[row_start + (TAPS - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err(Error::Invalid("invalid resampling filter normalization"));
            }
            for value in &mut coefficients[mirror_start..mirror_start + TAPS] {
                *value /= mirror_sum;
            }
        }
        let sum: f64 = coefficients[row_start..row_start + TAPS]
            .iter()
            .copied()
            .sum();
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("invalid resampling filter normalization"));
        }
        for value in &mut coefficients[row_start..row_start + TAPS] {
            *value /= sum;
        }
    }
    Ok(())
}

pub(super) fn build_v2_table_into(
    coefficients: &mut [f64],
    taps: usize,
    cutoff: f64,
) -> Result<(), Error> {
    let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
    let half = taps as f64 * 0.5;
    let norm = bessel_i0(beta);
    let half_phases = PHASES / 2;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / PHASES as f64;
        let row_start = phase * taps;
        for tap in 0..taps {
            let x = tap as f64 - (taps / 2 - 1) as f64 - fraction;
            let sinc = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let r = (x / half).clamp(-1.0, 1.0);
            let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
            coefficients[row_start + tap] = sinc * window;
        }
        if phase < half_phases {
            let mirror_start = (PHASES - phase) * taps;
            let mut mirror_sum = 0.0;
            for tap in 0..taps {
                let coeff = coefficients[row_start + (taps - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err(Error::Invalid("invalid resampling filter normalization"));
            }
            for value in &mut coefficients[mirror_start..mirror_start + taps] {
                *value /= mirror_sum;
            }
        }
        let sum: f64 = coefficients[row_start..row_start + taps]
            .iter()
            .copied()
            .sum();
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("invalid resampling filter normalization"));
        }
        for value in &mut coefficients[row_start..row_start + taps] {
            *value /= sum;
        }
    }
    Ok(())
}

static UNITY_V1_TABLE: OnceLock<Vec<f64>> = OnceLock::new();
static UNITY_V2_TABLE: OnceLock<Vec<f64>> = OnceLock::new();

pub(super) fn unity_v1_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V1_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(TAPS * PHASES, 0.0)?;
    build_v1_table_into(&mut table, 1.0)?;
    Ok(UNITY_V1_TABLE.get_or_init(|| table).as_slice())
}

pub(super) fn unity_v2_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V2_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(V2_BASE_TAPS * (PHASES + 1), 0.0)?;
    build_v2_table_into(&mut table, V2_BASE_TAPS, 1.0)?;
    Ok(UNITY_V2_TABLE.get_or_init(|| table).as_slice())
}

/// Modified Bessel function of the first kind, order zero (power series).
pub(super) fn bessel_i0(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..64 {
        term *= quarter / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}
