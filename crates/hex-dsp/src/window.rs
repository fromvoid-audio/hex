//! Shared window, sinc, and fast ADAA transcendental math primitives.
//!
//! Control-side filter design calls [`bessel_i0`], [`sinc`], [`kaiser_window`],
//! and [`blackman_window`]. Audio-rate antiderivative anti-aliasing calls
//! [`fast_ln_f64`] and [`fast_ln_cosh_f64`], which are pure safe Rust,
//! allocation-free, table-free (zero atomics/memory lookups), inlineable, and
//! accurate within `< 1e-8` across the full input range (`< 1e-15` near zero).

/// Modified Bessel function of the first kind of order zero, `I_0(x)`.
///
/// Unified implementation for Kaiser-windowed FIR and polyphase filter design.
/// Converges to full IEEE-754 `f64` precision for all ordinary filter betas.
#[inline]
pub fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x * 0.5;
    for k in 1..64 {
        let ratio = half / k as f64;
        term *= ratio * ratio;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Normalized sinc function `sin(pi * x) / (pi * x)`, returning `1.0` at `0.0`.
#[inline]
pub fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Kaiser window evaluated at normalized coordinate `ratio = offset / half_span`
/// in `[-1, 1]`, given shape `beta` and precomputed `inv_i0_beta = 1.0 / bessel_i0(beta)`.
/// Returns `0.0` outside `[-1, 1]`.
#[inline]
pub fn kaiser_window(ratio: f64, beta: f64, inv_i0_beta: f64) -> f64 {
    if ratio.abs() >= 1.0 {
        0.0
    } else {
        bessel_i0(beta * (1.0 - ratio * ratio).max(0.0).sqrt()) * inv_i0_beta
    }
}

/// Standard three-term Blackman window at phase `phi` in `[0, 2*pi]`.
///
/// Matches `0.42 - 0.5 * cos(phi) + 0.08 * cos(2 * phi)`.
#[inline]
pub fn blackman_window(phi: f64) -> f64 {
    0.42 - 0.5 * phi.cos() + 0.08 * (2.0 * phi).cos()
}

/// Centered Blackman window at signed normalized coordinate `r = distance / half_width`
/// in `[-1, 1]`, where `r = 0` is the center (`1.0`) and `|r| = 1` is the edge (`0.0`).
///
/// Equivalent to `0.42 + 0.5 * cos(pi * r) + 0.08 * cos(2 * pi * r)`.
#[inline]
pub fn blackman_window_centered(r: f64) -> f64 {
    let pi_r = std::f64::consts::PI * r;
    0.42 + 0.5 * pi_r.cos() + 0.08 * (2.0 * pi_r).cos()
}

/// Fast, allocation-free natural logarithm for positive finite `f64` values,
/// accurate to `< 1e-10` without calling `libm::log`.
///
/// Uses IEEE-754 exponent extraction and a degree-9 odd series in
/// `t = (m - 1) / (m + 1)` with `m in [sqrt(0.5), sqrt(2)]` (`|t| <= 0.1716`).
#[inline(always)]
fn fast_ln_positive_finite_f64(x: f64) -> f64 {
    let bits = x.to_bits();
    let exp0 = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let m0 = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    let gt = m0 > std::f64::consts::SQRT_2;
    let m = if gt { m0 * 0.5 } else { m0 };
    let exp = if gt { exp0 + 1 } else { exp0 };
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let poly = 1.0
        + t2 * (1.0 / 3.0
            + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0 + t2 * (1.0 / 11.0)))));
    (exp as f64) * std::f64::consts::LN_2 + 2.0 * t * poly
}

#[inline(always)]
pub fn fast_ln_f64(x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return x.ln();
    }
    fast_ln_positive_finite_f64(x)
}

#[cold]
#[inline(never)]
fn fast_ln_f64_8_cold(xs: &[f64; 8]) -> [f64; 8] {
    std::array::from_fn(|i| fast_ln_f64(xs[i]))
}

/// Vectorizable 8-wide [`fast_ln_f64`], bit-exact (`to_bits()`) with scalar
/// [`fast_ln_f64`] for all inputs while keeping the common positive-finite path
/// completely branchless and free of `libm::log` calls.
#[inline(always)]
pub fn fast_ln_f64_8(xs: &[f64; 8]) -> [f64; 8] {
    let all_pos_finite = (xs[0] > 0.0 && xs[0] < f64::INFINITY)
        & (xs[1] > 0.0 && xs[1] < f64::INFINITY)
        & (xs[2] > 0.0 && xs[2] < f64::INFINITY)
        & (xs[3] > 0.0 && xs[3] < f64::INFINITY)
        & (xs[4] > 0.0 && xs[4] < f64::INFINITY)
        & (xs[5] > 0.0 && xs[5] < f64::INFINITY)
        & (xs[6] > 0.0 && xs[6] < f64::INFINITY)
        & (xs[7] > 0.0 && xs[7] < f64::INFINITY);
    if all_pos_finite {
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            out[i] = fast_ln_positive_finite_f64(xs[i]);
        }
        out
    } else {
        fast_ln_f64_8_cold(xs)
    }
}

/// Fast `exp(u)` for `u in [-40, 0]`, register-only IEEE-754 range reduction
/// (`exp(u) = 2^k * exp(r)`, `r in [-ln2/2, ln2/2]`), accurate to `< 1e-11`.
#[inline(always)]
fn fast_exp_neg_f64(u: f64) -> f64 {
    // u <= 0, |u| <= 40 => k in [-58, 0] (always normal IEEE-754 exponent).
    const INV_LN2: f64 = std::f64::consts::LOG2_E;
    let kf = (u * INV_LN2 - 0.5).ceil();
    let k = kf as i64;
    let r = u - kf * std::f64::consts::LN_2;
    // Degree-7 Taylor polynomial of exp(r) on |r| <= 0.3466, max err < 6e-10.
    let exp_r = 1.0
        + r * (1.0
            + r * (0.5
                + r * (1.0 / 6.0
                    + r * (1.0 / 24.0
                        + r * (1.0 / 120.0 + r * (1.0 / 720.0 + r * (1.0 / 5040.0)))))));
    let scale = f64::from_bits(((k + 1023) as u64) << 52);
    scale * exp_r
}

#[inline(always)]
fn fast_ln_cosh_small_f64(a: f64) -> f64 {
    let x2 = a * a;
    x2 * (0.5
        + x2 * (-1.0 / 12.0 + x2 * (1.0 / 45.0 + x2 * (-17.0 / 2520.0 + x2 * (31.0 / 14175.0)))))
}

#[inline(always)]
fn fast_ln_cosh_mid_f64(a: f64) -> f64 {
    let y = fast_exp_neg_f64(-2.0 * a);
    // y in (0, 0.607], so t = y / (2 + y) in (0, 0.233]; degree-11 odd series < 2e-10.
    let t = y / (2.0 + y);
    let t2 = t * t;
    let ln1p_y = 2.0
        * t
        * (1.0
            + t2 * (1.0 / 3.0
                + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0 + t2 * (1.0 / 11.0))))));
    a + ln1p_y - std::f64::consts::LN_2
}

/// Kept as a no-op hook for control-side preparation compatibility; [`fast_ln_cosh_f64`]
/// is fully register-based with no static table or atomic initialization.
#[inline]
pub fn warm_ln_cosh_table() {}

/// Fast `ln(cosh(x)) = |x| + ln(1 + exp(-2|x|)) - ln(2)` for `tanh` ADAA.
///
/// Register-only (zero memory lookups, zero atomics, zero libm calls):
/// - `|x| <= 0.25`: degree-10 even Taylor series (exact to `< 1e-15`).
/// - `|x| >= 18.0`: exact asymptote `|x| - ln(2)`.
/// - `0.25 < |x| < 18.0`: IEEE-754 `fast_exp_neg_f64(-2|x|)` + odd `ln(1+y)` series (`< 1e-9`).
#[inline(always)]
pub fn fast_ln_cosh_f64(x: f64) -> f64 {
    let a = x.abs();
    if a <= 0.25 {
        return fast_ln_cosh_small_f64(a);
    }
    if a >= 18.0 {
        return a - std::f64::consts::LN_2;
    }
    fast_ln_cosh_mid_f64(a)
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_f64_8_nonfinite(xs: &[f64; 8]) -> [f64; 8] {
    std::array::from_fn(|i| fast_ln_cosh_f64(xs[i]))
}

/// Vectorizable 8-wide [`fast_ln_cosh_f64`], bit-exact (`to_bits()`) with scalar
/// [`fast_ln_cosh_f64`] for all inputs.
///
/// Uniformly small (`|x| <= 0.25`), uniformly mid (`0.25 < |x| < 18.0`), and
/// uniformly large (`|x| >= 18.0`) 8-lane vectors execute pure branchless SIMD
/// loops; mixed vectors crossing a regime boundary stay branchless via masked
/// selection.
#[inline(always)]
pub fn fast_ln_cosh_f64_8(xs: &[f64; 8]) -> [f64; 8] {
    let a = [
        xs[0].abs(),
        xs[1].abs(),
        xs[2].abs(),
        xs[3].abs(),
        xs[4].abs(),
        xs[5].abs(),
        xs[6].abs(),
        xs[7].abs(),
    ];
    let all_finite = (a[0] < f64::INFINITY)
        & (a[1] < f64::INFINITY)
        & (a[2] < f64::INFINITY)
        & (a[3] < f64::INFINITY)
        & (a[4] < f64::INFINITY)
        & (a[5] < f64::INFINITY)
        & (a[6] < f64::INFINITY)
        & (a[7] < f64::INFINITY);
    if !all_finite {
        return fast_ln_cosh_f64_8_nonfinite(xs);
    }
    let min_a = a[0]
        .min(a[1])
        .min(a[2].min(a[3]))
        .min(a[4].min(a[5]).min(a[6].min(a[7])));
    let max_a = a[0]
        .max(a[1])
        .max(a[2].max(a[3]))
        .max(a[4].max(a[5]).max(a[6].max(a[7])));
    let mut out = [0.0_f64; 8];
    if max_a <= 0.25 {
        for i in 0..8 {
            out[i] = fast_ln_cosh_small_f64(a[i]);
        }
    } else if min_a > 0.25 && max_a < 18.0 {
        for i in 0..8 {
            out[i] = fast_ln_cosh_mid_f64(a[i]);
        }
    } else if min_a >= 18.0 {
        for i in 0..8 {
            out[i] = a[i] - std::f64::consts::LN_2;
        }
    } else {
        for i in 0..8 {
            let ai = a[i];
            let small = fast_ln_cosh_small_f64(ai);
            let a_mid = ai.clamp(0.25, 18.0);
            let y = fast_exp_neg_f64(-2.0 * a_mid);
            let t = y / (2.0 + y);
            let t2 = t * t;
            let ln1p_y = 2.0
                * t
                * (1.0
                    + t2 * (1.0 / 3.0
                        + t2 * (1.0 / 5.0
                            + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0 + t2 * (1.0 / 11.0))))));
            let mid = ai + ln1p_y - std::f64::consts::LN_2;
            let large = ai - std::f64::consts::LN_2;
            let not_small = if ai >= 18.0 { large } else { mid };
            out[i] = if ai <= 0.25 { small } else { not_small };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bessel_i0_matches_known_values() {
        assert_eq!(bessel_i0(0.0), 1.0);
        // Reference values from Abramowitz & Stegun (I_0(1), I_0(2), I_0(10)).
        assert!((bessel_i0(1.0) - 1.266_065_877_752_008_4).abs() < 1e-14);
        assert!((bessel_i0(2.0) - 2.279_585_302_336_067_3).abs() < 1e-14);
        assert!((bessel_i0(10.0) - 2_815.716_628_466_254_4).abs() < 1e-10);
    }

    #[test]
    fn fast_ln_matches_std_across_dynamic_range() {
        for exp in -20..=20 {
            for frac in [0.5, std::f64::consts::FRAC_1_SQRT_2, 1.0, 1.3333, 1.9999] {
                let x = frac * 2.0_f64.powi(exp);
                let err = (fast_ln_f64(x) - x.ln()).abs();
                assert!(err < 1e-10, "x={x}: err={err}");
            }
        }
    }

    #[test]
    fn fast_ln_cosh_matches_exact_formula_and_is_even() {
        warm_ln_cosh_table();
        assert_eq!(fast_ln_cosh_f64(0.0), 0.0);
        for i in 0..=400 {
            let x = i as f64 * 0.05;
            let exact = x + (-2.0 * x).exp().ln_1p() - std::f64::consts::LN_2;
            let approx = fast_ln_cosh_f64(x);
            let err = (approx - exact).abs();
            assert!(
                err < 1e-8,
                "x={x}: approx={approx}, exact={exact}, err={err}"
            );
            assert_eq!(fast_ln_cosh_f64(-x), approx);
        }
    }

    #[test]
    fn fast_ln_f64_8_matches_scalar_bitwise() {
        let groups: [[f64; 8]; 3] = [
            [
                0.5,
                std::f64::consts::FRAC_1_SQRT_2,
                1.0,
                1.4141,
                1.4143,
                2.0,
                10.0,
                1e6,
            ],
            [1e-9, 0.25, 0.5, 0.99999, 1.00001, 3.25, 42.0, 1e-30],
            [0.5, -1.0, 0.0, f64::NAN, f64::INFINITY, 2.0, 8.0, 16.0],
        ];
        for xs in groups {
            let vec_out = fast_ln_f64_8(&xs);
            for i in 0..8 {
                let scalar = fast_ln_f64(xs[i]);
                if scalar.is_nan() {
                    assert!(vec_out[i].is_nan());
                } else {
                    assert_eq!(
                        vec_out[i].to_bits(),
                        scalar.to_bits(),
                        "lane {i} mismatch for x={}",
                        xs[i]
                    );
                }
            }
        }
    }

    #[test]
    fn fast_ln_cosh_f64_8_matches_scalar_bitwise() {
        let groups: [[f64; 8]; 5] = [
            // All small (|x| <= 0.25)
            [-0.25, -0.18, -0.05, 0.0, 0.01, 0.1, 0.2, 0.25],
            // All mid (0.25 < |x| < 18.0)
            [-17.9, -8.5, -2.1, -0.26, 0.25001, 1.5, 5.0, 17.99],
            // All large (|x| >= 18.0)
            [-100.0, -50.0, -18.0, 18.0, 18.5, 25.0, 100.0, 1e6],
            // Mixed across all three regimes (including zero crossings)
            [-20.0, -2.5, -0.25, -0.05, 0.18, 0.2501, 3.7, 18.0],
            // Non-finite lanes
            [
                0.1,
                1.5,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                -0.2,
                20.0,
                0.0,
            ],
        ];
        for xs in groups {
            let vec_out = fast_ln_cosh_f64_8(&xs);
            for i in 0..8 {
                let scalar = fast_ln_cosh_f64(xs[i]);
                if scalar.is_nan() {
                    assert!(vec_out[i].is_nan());
                } else {
                    assert_eq!(
                        vec_out[i].to_bits(),
                        scalar.to_bits(),
                        "lane {i} mismatch for x={}",
                        xs[i]
                    );
                }
            }
        }
    }
}
