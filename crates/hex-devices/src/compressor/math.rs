//! Inline full-precision dB/linear conversions and static knee gain-reduction laws.
use super::*;

#[inline(always)]
pub(super) fn fast_linear_from_db_in_range(db: f64) -> f64 {
    const LOG2_10_DIV_20: f64 = 0.166_096_404_744_368_13;
    const LN10_DIV_20_HI: f64 = 0.115_129_254_649_702_28;
    const LN10_DIV_20_LO: f64 = 5.799_564_252_466_100_6e-18;
    // Top 32 mantissa bits of ln(2) so `k * LN2_HI` is exact for all |k| <= 2^20.
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10;

    let kf = (db * LOG2_10_DIV_20).round_ties_even();
    let k = kf as i64;
    let prod_hi = db * LN10_DIV_20_HI;
    let prod_err = db.mul_add(LN10_DIV_20_HI, -prod_hi);
    let r = (prod_hi - kf * LN2_HI) + (prod_err + db * LN10_DIV_20_LO - kf * LN2_LO);

    // Degree-13 Estrin Taylor polynomial for exp(r) on |r| <= ln(2)/2 (~0.3466).
    let r2 = r * r;
    let r4 = r2 * r2;
    let p01 = 1.0 + r;
    let p23 = r.mul_add(1.0 / 6.0, 0.5);
    let p45 = r.mul_add(1.0 / 120.0, 1.0 / 24.0);
    let p67 = r.mul_add(1.0 / 5_040.0, 1.0 / 720.0);
    let p89 = r.mul_add(1.0 / 362_880.0, 1.0 / 40_320.0);
    let p1011 = r.mul_add(1.0 / 39_916_800.0, 1.0 / 3_628_800.0);
    let p1213 = r.mul_add(1.0 / 6_227_020_800.0, 1.0 / 479_001_600.0);
    let q0 = r2.mul_add(p23, p01);
    let q1 = r2.mul_add(p67, p45);
    let q2 = r2.mul_add(p1011, p89);
    let exp_r = r4.mul_add(r4.mul_add(r4.mul_add(p1213, q2), q1), q0);

    let scale = f64::from_bits(((k + 1023) as u64) << 52);
    scale * exp_r
}

/// Inline full-precision `10^(db / 20)` for audio-range finite decibels
/// (`|db| <= 2000`, `< 2e-15` relative error vs `Decibels::linear_amplitude`).
/// Avoids external libm `__exp10` calls and caller-saved FP register spills in
/// the per-frame dynamics loop; out-of-range/non-finite inputs fall back to the
/// canonical `hex_dsp::Decibels` path.
#[inline]
pub(super) fn fast_linear_from_db(db: f64) -> f64 {
    if !db.is_finite() || !(-2000.0..=2000.0).contains(&db) {
        return linear_from_db_cold(db);
    }
    fast_linear_from_db_in_range(db)
}

#[cold]
#[inline(never)]
fn linear_from_db_cold(db: f64) -> f64 {
    hex_dsp::Decibels::new(db)
        .and_then(hex_dsp::Decibels::linear_amplitude)
        .map_or(0.0, hex_dsp::LinearAmplitude::value)
}

#[inline(always)]
pub(super) fn fast_db_from_normal_positive(amplitude: f64) -> f64 {
    // Bias by `2^52 - (sqrt(2) - 1) * 2^52` so reduced mantissa lands in `[sqrt(0.5), sqrt(2))`.
    const SQRT_HALF_BIAS: u64 = 0x0009_5f61_9980_c433;
    const TWENTY_OVER_LN10: f64 = 8.685_889_638_065_037;
    const DB_PER_OCTAVE_HI: f64 = 6.020_599_913_279_624;
    const DB_PER_OCTAVE_LO: f64 = -2.781_191_674_807_347e-16;

    let bits = amplitude.to_bits();
    let k = ((bits.wrapping_add(SQRT_HALF_BIAS) >> 52) as i64) - 1023;
    let m = f64::from_bits(bits.wrapping_sub((k as u64) << 52));
    let u = (m - 1.0) / (m + 1.0);
    let s = u * u;
    let s2 = s * s;
    let s4 = s2 * s2;

    // Odd-power series `ln(m) = 2 * u * sum_{n=0..9} s^n / (2n + 1)` with `s <= 0.0295`.
    let p01 = s.mul_add(1.0 / 3.0, 1.0);
    let p23 = s.mul_add(1.0 / 7.0, 1.0 / 5.0);
    let p45 = s.mul_add(1.0 / 11.0, 1.0 / 9.0);
    let p67 = s.mul_add(1.0 / 15.0, 1.0 / 13.0);
    let p89 = s.mul_add(1.0 / 19.0, 1.0 / 17.0);
    let poly = s4.mul_add(s4.mul_add(p89, s2.mul_add(p67, p45)), s2.mul_add(p23, p01));
    let ln_m = (2.0 * u) * poly;
    let kf = k as f64;
    kf.mul_add(DB_PER_OCTAVE_HI, ln_m * TWENTY_OVER_LN10) + kf * DB_PER_OCTAVE_LO
}

/// Inline full-precision `20 * log10(amplitude)` for normal positive finite
/// amplitudes (`< 1e-15` relative error vs `LinearAmplitude::decibels`).
/// Zero, subnormal, negative, and non-finite inputs fall back to the canonical
/// `hex_dsp::LinearAmplitude` path with `SILENCE_FLOOR_DB`.
#[inline]
pub(super) fn fast_db_from_linear(amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude < f64::MIN_POSITIVE {
        return db_from_linear_cold(amplitude);
    }
    fast_db_from_normal_positive(amplitude)
}

#[cold]
#[inline(never)]
fn db_from_linear_cold(amplitude: f64) -> f64 {
    hex_dsp::LinearAmplitude::new(amplitude)
        .ok()
        .and_then(hex_dsp::LinearAmplitude::decibels)
        .map_or(SILENCE_FLOOR_DB, hex_dsp::Decibels::value)
}

#[inline(always)]
pub(super) fn compress_reduction_db_precomputed(
    level_db: f64,
    threshold_db: f64,
    ratio_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
) -> f64 {
    let over_threshold = level_db - threshold_db;
    if knee_db <= 0.0 {
        return if over_threshold > 0.0 {
            ratio_slope * over_threshold
        } else {
            0.0
        };
    }
    if over_threshold <= -knee_half {
        0.0
    } else if over_threshold >= knee_half {
        ratio_slope * over_threshold
    } else {
        let delta = over_threshold + knee_half;
        ratio_slope * (delta * delta) * inv_two_knee
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn gain_reduction_db_precomputed(
    level_db: f64,
    threshold_db: f64,
    ratio_slope: f64,
    expand_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
    mode: CompressorMode,
) -> f64 {
    match mode {
        CompressorMode::Compress => compress_reduction_db_precomputed(
            level_db,
            threshold_db,
            ratio_slope,
            knee_db,
            knee_half,
            inv_two_knee,
        ),
        CompressorMode::Expand => {
            let under = threshold_db - level_db;
            let raw = if knee_db <= 0.0 {
                if under > 0.0 {
                    expand_slope * under
                } else {
                    0.0
                }
            } else if under <= -knee_half {
                0.0
            } else if under >= knee_half {
                expand_slope * under
            } else {
                let delta = under + knee_half;
                expand_slope * (delta * delta) * inv_two_knee
            };
            raw.max(-60.0)
        }
    }
}

#[inline]
pub(super) fn linear_amplitude_to_clamped_db(amplitude: f64) -> f64 {
    if amplitude == 0.0 {
        SILENCE_FLOOR_DB
    } else {
        hex_dsp::LinearAmplitude::new(amplitude)
            .ok()
            .and_then(hex_dsp::LinearAmplitude::decibels)
            .map_or(SILENCE_FLOOR_DB, hex_dsp::Decibels::value)
            .clamp(SILENCE_FLOOR_DB, 60.0)
    }
}

pub(super) fn gain_reduction_db_for_mode(
    level_db: f64,
    threshold_db: f64,
    ratio: f64,
    knee_db: f64,
    mode: CompressorMode,
) -> f64 {
    match mode {
        CompressorMode::Compress => gain_reduction_db(level_db, threshold_db, ratio, knee_db),
        CompressorMode::Expand => {
            let under = threshold_db - level_db;
            let slope = 1.0 - ratio;
            let raw = if knee_db <= 0.0 {
                if under > 0.0 { slope * under } else { 0.0 }
            } else {
                let knee_start = -knee_db * 0.5;
                let knee_end = knee_db * 0.5;
                if under <= knee_start {
                    0.0
                } else if under >= knee_end {
                    slope * under
                } else {
                    slope * (under - knee_start).powi(2) / (2.0 * knee_db)
                }
            };
            raw.max(-60.0)
        }
    }
}

pub(super) fn gain_reduction_db(level_db: f64, threshold_db: f64, ratio: f64, knee_db: f64) -> f64 {
    let over_threshold = level_db - threshold_db;
    let ratio_slope = 1.0 / ratio - 1.0;
    if knee_db <= 0.0 {
        return if over_threshold > 0.0 {
            ratio_slope * over_threshold
        } else {
            0.0
        };
    }
    let knee_start = -knee_db * 0.5;
    let knee_end = knee_db * 0.5;
    if over_threshold <= knee_start {
        0.0
    } else if over_threshold >= knee_end {
        ratio_slope * over_threshold
    } else {
        ratio_slope * (over_threshold - knee_start).powi(2) / (2.0 * knee_db)
    }
}
