//! Inline full-precision dB/linear conversions and static knee gain-reduction laws.
use super::*;

/// Bit patterns of `2^(i / 32)` for `i in 0..32`, each with biased exponent `1023`.
const EXP2_TABLE_32: [u64; 32] = [
    0x3ff0_0000_0000_0000,
    0x3ff0_59b0_d315_8574,
    0x3ff0_b558_6cf9_890f,
    0x3ff1_1301_d012_5b51,
    0x3ff1_72b8_3c7d_517b,
    0x3ff1_d487_3168_b9aa,
    0x3ff2_387a_6e75_6238,
    0x3ff2_9e9d_f51f_dee1,
    0x3ff3_06fe_0a31_b715,
    0x3ff3_71a7_373a_a9cb,
    0x3ff3_dea6_4c12_3422,
    0x3ff4_4e08_6061_892d,
    0x3ff4_bfda_d536_2a27,
    0x3ff5_342b_569d_4f82,
    0x3ff5_ab07_dd48_5429,
    0x3ff6_247e_b03a_5585,
    0x3ff6_a09e_667f_3bcd,
    0x3ff7_1f75_e8ec_5f74,
    0x3ff7_a114_73eb_0187,
    0x3ff8_2589_994c_ce13,
    0x3ff8_ace5_422a_a0db,
    0x3ff9_3737_b0cd_c5e5,
    0x3ff9_c491_82a3_f090,
    0x3ffa_5503_b23e_255d,
    0x3ffa_e89f_995a_d3ad,
    0x3ffb_7f76_f2fb_5e47,
    0x3ffc_199b_dd85_529c,
    0x3ffc_b720_dcef_9069,
    0x3ffd_5818_dcfb_a487,
    0x3ffd_fc97_337b_9b5f,
    0x3ffe_a4af_a2a4_90da,
    0x3fff_5076_5b6e_4540,
];

/// Reciprocals `inv_c[i] = round_f64(32 / (32 + i))` for `i in 0..32`, reducing
/// normalized mantissas `m` into `|m * inv_c[i] - 1| <= 1/64` without division.
const LOG_INV_C_32: [f64; 32] = [
    f64::from_bits(0x3ff0_0000_0000_0000),
    f64::from_bits(0x3fef_07c1_f07c_1f08),
    f64::from_bits(0x3fee_1e1e_1e1e_1e1e),
    f64::from_bits(0x3fed_41d4_1d41_d41d),
    f64::from_bits(0x3fec_71c7_1c71_c71c),
    f64::from_bits(0x3feb_acf9_14c1_bad0),
    f64::from_bits(0x3fea_f286_bca1_af28),
    f64::from_bits(0x3fea_41a4_1a41_a41a),
    f64::from_bits(0x3fe9_9999_9999_999a),
    f64::from_bits(0x3fe8_f9c1_8f9c_18fa),
    f64::from_bits(0x3fe8_6186_1861_8618),
    f64::from_bits(0x3fe7_d05f_417d_05f4),
    f64::from_bits(0x3fe7_45d1_745d_1746),
    f64::from_bits(0x3fe6_c16c_16c1_6c17),
    f64::from_bits(0x3fe6_42c8_590b_2164),
    f64::from_bits(0x3fe5_c988_2b93_1057),
    f64::from_bits(0x3fe5_5555_5555_5555),
    f64::from_bits(0x3fe4_e5e0_a72f_0539),
    f64::from_bits(0x3fe4_7ae1_47ae_147b),
    f64::from_bits(0x3fe4_1414_1414_1414),
    f64::from_bits(0x3fe3_b13b_13b1_3b14),
    f64::from_bits(0x3fe3_521c_fb2b_78c1),
    f64::from_bits(0x3fe2_f684_bda1_2f68),
    f64::from_bits(0x3fe2_9e41_29e4_129e),
    f64::from_bits(0x3fe2_4924_9249_2492),
    f64::from_bits(0x3fe1_f704_7dc1_1f70),
    f64::from_bits(0x3fe1_a7b9_611a_7b96),
    f64::from_bits(0x3fe1_5b1e_5f75_270d),
    f64::from_bits(0x3fe1_1111_1111_1111),
    f64::from_bits(0x3fe0_c971_4fbc_da3b),
    f64::from_bits(0x3fe0_8421_0842_1084),
    f64::from_bits(0x3fe0_4104_1041_0410),
];

/// Exact `-20 * log10(LOG_INV_C_32[i])` matching the rounded `LOG_INV_C_32` entries.
const LOG_DB_C_32: [f64; 32] = [
    f64::from_bits(0x0000_0000_0000_0000),
    f64::from_bits(0x3fd1_1b1a_592e_c2b6),
    f64::from_bits(0x3fe0_d9bb_bae0_8fcb),
    f64::from_bits(0x3fe8_e856_000f_5d31),
    f64::from_bits(0x3ff0_5e6a_25c6_35f4),
    f64::from_bits(0x3ff4_2d32_f26c_a019),
    f64::from_bits(0x3ff7_e1fc_6b35_8d60),
    f64::from_bits(0x3ffb_7e20_5aad_b23d),
    f64::from_bits(0x3fff_02de_46a7_da0e),
    f64::from_bits(0x4001_38af_044b_067e),
    f64::from_bits(0x4002_e559_0ae8_d040),
    f64::from_bits(0x4004_87ec_c190_74a4),
    f64::from_bits(0x4006_20e0_e67b_a359),
    f64::from_bits(0x4007_b0a4_3637_0800),
    f64::from_bits(0x4009_379e_1fdc_fb03),
    f64::from_bits(0x400a_b62f_65ed_d537),
    f64::from_bits(0x400c_2cb2_ae38_e5fc),
    f64::from_bits(0x400d_9b7d_02ee_8586),
    f64::from_bits(0x400f_02de_46a7_da0f),
    f64::from_bits(0x4010_3190_ce78_84f7),
    f64::from_bits(0x4010_de46_e456_520f),
    f64::from_bits(0x4011_87b2_c0bc_a8d8),
    f64::from_bits(0x4012_2df3_e08e_007b),
    f64::from_bits(0x4012_d128_04e7_c831),
    f64::from_bits(0x4013_716b_531f_4da1),
    f64::from_bits(0x4014_0ed8_71e9_d656),
    f64::from_bits(0x4014_a988_a3fb_9198),
    f64::from_bits(0x4015_4193_e05f_fa2c),
    f64::from_bits(0x4015_d710_e8c6_6982),
    f64::from_bits(0x4016_6a15_5df6_d134),
    f64::from_bits(0x4016_fab5_d29c_a584),
    f64::from_bits(0x4017_8905_dc90_db1e),
];

#[inline(always)]
pub(super) fn fast_linear_from_db_in_range(db: f64) -> f64 {
    const SCALE_32: f64 = 5.315_084_951_819_78;
    const LN10_DIV_20_HI: f64 = 0.115_129_254_649_702_28;
    const LN10_DIV_20_LO: f64 = 5.799_564_252_466_100_6e-18;
    // Top 30 mantissa bits of `ln(2)/32` so `jf * LN2_DIV_32_HI` is exact for all |jf| <= 2^22.
    const LN2_DIV_32_HI: f64 = f64::from_bits(0x3f96_2e42_fec0_0000);
    const LN2_DIV_32_LO: f64 = 1.323_912_926_815_401_2e-11;

    let jf = (db * SCALE_32).round_ties_even();
    let j = jf as i64;
    let k = j >> 5;
    let idx = (j & 31) as usize;
    let prod_hi = db * LN10_DIV_20_HI;
    let prod_err = db.mul_add(LN10_DIV_20_HI, -prod_hi);
    let r = (prod_hi - jf * LN2_DIV_32_HI) + (prod_err + db * LN10_DIV_20_LO - jf * LN2_DIV_32_LO);

    // Degree-6 Estrin Taylor polynomial for `exp(r)` on `|r| <= ln(2)/64 (~0.01083)`:
    // truncation term `|r^7 / 5040| <= 3.4e-18 < 0.5 ULP`.
    let r2 = r * r;
    let p01 = 1.0 + r;
    let p23 = r.mul_add(1.0 / 6.0, 0.5);
    let p45 = r.mul_add(1.0 / 120.0, 1.0 / 24.0);
    let exp_r = r2.mul_add(r2.mul_add(r2.mul_add(1.0 / 720.0, p45), p23), p01);

    let scale = f64::from_bits(EXP2_TABLE_32[idx].wrapping_add((k as u64).wrapping_shl(52)));
    scale * exp_r
}

/// 4-wide stage-interleaved (`2 × f64x2`) version of
/// [`fast_linear_from_db_in_range`] preserving 0-ULP bitwise parity while
/// overlapping the 4 integer table lookups (`EXP2_TABLE_32`) on the integer
/// pipes with the Estrin polynomial evaluation on the FP/SIMD pipes.
#[inline(always)]
pub(super) fn fast_linear_from_db_in_range_4(dbs: [f64; 4]) -> [f64; 4] {
    const SCALE_32: f64 = 5.315_084_951_819_78;
    const LN10_DIV_20_HI: f64 = 0.115_129_254_649_702_28;
    const LN10_DIV_20_LO: f64 = 5.799_564_252_466_100_6e-18;
    const LN2_DIV_32_HI: f64 = f64::from_bits(0x3f96_2e42_fec0_0000);
    const LN2_DIV_32_LO: f64 = 1.323_912_926_815_401_2e-11;

    let jf = [
        (dbs[0] * SCALE_32).round_ties_even(),
        (dbs[1] * SCALE_32).round_ties_even(),
        (dbs[2] * SCALE_32).round_ties_even(),
        (dbs[3] * SCALE_32).round_ties_even(),
    ];
    let j = [jf[0] as i64, jf[1] as i64, jf[2] as i64, jf[3] as i64];

    let mut r = [0.0_f64; 4];
    for m in 0..4 {
        let db = dbs[m];
        let prod_hi = db * LN10_DIV_20_HI;
        let prod_err = db.mul_add(LN10_DIV_20_HI, -prod_hi);
        r[m] = (prod_hi - jf[m] * LN2_DIV_32_HI)
            + (prod_err + db * LN10_DIV_20_LO - jf[m] * LN2_DIV_32_LO);
    }

    let scales = [
        f64::from_bits(
            EXP2_TABLE_32[(j[0] & 31) as usize].wrapping_add(((j[0] >> 5) as u64).wrapping_shl(52)),
        ),
        f64::from_bits(
            EXP2_TABLE_32[(j[1] & 31) as usize].wrapping_add(((j[1] >> 5) as u64).wrapping_shl(52)),
        ),
        f64::from_bits(
            EXP2_TABLE_32[(j[2] & 31) as usize].wrapping_add(((j[2] >> 5) as u64).wrapping_shl(52)),
        ),
        f64::from_bits(
            EXP2_TABLE_32[(j[3] & 31) as usize].wrapping_add(((j[3] >> 5) as u64).wrapping_shl(52)),
        ),
    ];

    let mut out = [0.0_f64; 4];
    for m in 0..4 {
        let rm = r[m];
        let r2 = rm * rm;
        let p01 = 1.0 + rm;
        let p23 = rm.mul_add(1.0 / 6.0, 0.5);
        let p45 = rm.mul_add(1.0 / 120.0, 1.0 / 24.0);
        let exp_r = r2.mul_add(r2.mul_add(r2.mul_add(1.0 / 720.0, p45), p23), p01);
        out[m] = scales[m] * exp_r;
    }
    out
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
    const TWENTY_OVER_LN10: f64 = 8.685_889_638_065_037;
    const DB_PER_OCTAVE_HI: f64 = 6.020_599_913_279_624;
    const DB_PER_OCTAVE_LO: f64 = -2.781_191_674_807_347e-16;

    let bits = amplitude.to_bits();
    let rounded = bits.wrapping_add(1_u64 << 46);
    let k = ((rounded >> 52) as i64) - 1023;
    let idx = ((rounded >> 47) & 31) as usize;
    let m = f64::from_bits(bits.wrapping_sub((k as u64).wrapping_shl(52)));
    let t = m.mul_add(LOG_INV_C_32[idx], -1.0);
    let t2 = t * t;
    let t4 = t2 * t2;

    // Degree-8 Estrin series for `ln(1 + t)` on `|t| <= 1/64`:
    // truncation term `|t^9 / 9| <= 6.2e-18`, eliminating `fdiv.2d`.
    let q01 = t.mul_add(-0.5, 1.0);
    let q23 = t.mul_add(-0.25, 1.0 / 3.0);
    let q45 = t.mul_add(-1.0 / 6.0, 1.0 / 5.0);
    let q67 = t.mul_add(-1.0 / 8.0, 1.0 / 7.0);
    let poly = t4.mul_add(t2.mul_add(q67, q45), t2.mul_add(q23, q01));
    let ln_db = (t * poly) * TWENTY_OVER_LN10;
    let kf = k as f64;
    kf.mul_add(DB_PER_OCTAVE_HI, LOG_DB_C_32[idx] + ln_db) + kf * DB_PER_OCTAVE_LO
}

/// 4-wide stage-interleaved (`2 × f64x2`) version of
/// [`fast_db_from_normal_positive`] preserving 0-ULP bitwise parity while
/// batching integer exponent/index extraction and `LOG_INV_C_32`/`LOG_DB_C_32`
/// table loads separately from the degree-8 Estrin polynomial so LLVM emits
/// vectorized NEON for both hard-knee and soft-knee compressor loops.
#[inline(always)]
pub(super) fn fast_db_from_normal_positive_4(amps: [f64; 4]) -> [f64; 4] {
    const TWENTY_OVER_LN10: f64 = 8.685_889_638_065_037;
    const DB_PER_OCTAVE_HI: f64 = 6.020_599_913_279_624;
    const DB_PER_OCTAVE_LO: f64 = -2.781_191_674_807_347e-16;

    let mut kf = [0.0_f64; 4];
    let mut m = [0.0_f64; 4];
    let mut inv_c = [0.0_f64; 4];
    let mut db_c = [0.0_f64; 4];
    for lane in 0..4 {
        let bits = amps[lane].to_bits();
        let rounded = bits.wrapping_add(1_u64 << 46);
        let k = ((rounded >> 52) as i64) - 1023;
        let idx = ((rounded >> 47) & 31) as usize;
        kf[lane] = k as f64;
        m[lane] = f64::from_bits(bits.wrapping_sub((k as u64).wrapping_shl(52)));
        inv_c[lane] = LOG_INV_C_32[idx];
        db_c[lane] = LOG_DB_C_32[idx];
    }

    #[inline(always)]
    fn finish_pair(m: [f64; 2], inv_c: [f64; 2], db_c: [f64; 2], kf: [f64; 2]) -> [f64; 2] {
        let t = [m[0].mul_add(inv_c[0], -1.0), m[1].mul_add(inv_c[1], -1.0)];
        let t2 = [t[0] * t[0], t[1] * t[1]];
        let t4 = [t2[0] * t2[0], t2[1] * t2[1]];
        let q01 = [t[0].mul_add(-0.5, 1.0), t[1].mul_add(-0.5, 1.0)];
        let q23 = [
            t[0].mul_add(-0.25, 1.0 / 3.0),
            t[1].mul_add(-0.25, 1.0 / 3.0),
        ];
        let q45 = [
            t[0].mul_add(-1.0 / 6.0, 1.0 / 5.0),
            t[1].mul_add(-1.0 / 6.0, 1.0 / 5.0),
        ];
        let q67 = [
            t[0].mul_add(-1.0 / 8.0, 1.0 / 7.0),
            t[1].mul_add(-1.0 / 8.0, 1.0 / 7.0),
        ];
        let poly = [
            t4[0].mul_add(t2[0].mul_add(q67[0], q45[0]), t2[0].mul_add(q23[0], q01[0])),
            t4[1].mul_add(t2[1].mul_add(q67[1], q45[1]), t2[1].mul_add(q23[1], q01[1])),
        ];
        let ln_db = [
            (t[0] * poly[0]) * TWENTY_OVER_LN10,
            (t[1] * poly[1]) * TWENTY_OVER_LN10,
        ];
        [
            kf[0].mul_add(DB_PER_OCTAVE_HI, db_c[0] + ln_db[0]) + kf[0] * DB_PER_OCTAVE_LO,
            kf[1].mul_add(DB_PER_OCTAVE_HI, db_c[1] + ln_db[1]) + kf[1] * DB_PER_OCTAVE_LO,
        ]
    }

    let lo = finish_pair(
        [m[0], m[1]],
        [inv_c[0], inv_c[1]],
        [db_c[0], db_c[1]],
        [kf[0], kf[1]],
    );
    let hi = finish_pair(
        [m[2], m[3]],
        [inv_c[2], inv_c[3]],
        [db_c[2], db_c[3]],
        [kf[2], kf[3]],
    );
    [lo[0], lo[1], hi[0], hi[1]]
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

#[derive(Clone, Copy)]
pub(super) struct GainReductionLaw {
    pub(super) threshold_db: f64,
    pub(super) ratio_slope: f64,
    pub(super) expand_slope: f64,
    pub(super) knee_db: f64,
    pub(super) knee_half: f64,
    pub(super) inv_two_knee: f64,
    pub(super) mode: CompressorMode,
}

#[inline(always)]
pub(super) fn gain_reduction_db_precomputed(level_db: f64, law: GainReductionLaw) -> f64 {
    match law.mode {
        CompressorMode::Compress => compress_reduction_db_precomputed(
            level_db,
            law.threshold_db,
            law.ratio_slope,
            law.knee_db,
            law.knee_half,
            law.inv_two_knee,
        ),
        CompressorMode::Expand => {
            let under = law.threshold_db - level_db;
            let raw = if law.knee_db <= 0.0 {
                if under > 0.0 {
                    law.expand_slope * under
                } else {
                    0.0
                }
            } else if under <= -law.knee_half {
                0.0
            } else if under >= law.knee_half {
                law.expand_slope * under
            } else {
                let delta = under + law.knee_half;
                law.expand_slope * (delta * delta) * law.inv_two_knee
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
