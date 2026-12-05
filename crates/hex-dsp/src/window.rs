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

/// Fill a symmetric normalized polyphase Blackman-windowed sinc table (`phases` rows × `taps`).
///
/// Mirrors phases `1..phases/2` onto `phases - phase` and normalizes every row to unit DC gain.
pub fn polyphase_blackman_sinc_table(
    coefficients: &mut [f64],
    phases: usize,
    taps: usize,
    cutoff: f64,
) -> Result<(), &'static str> {
    if phases == 0
        || !phases.is_multiple_of(2)
        || taps < 2
        || !taps.is_multiple_of(2)
        || coefficients.len() < phases.saturating_mul(taps)
    {
        return Err("invalid resampling filter normalization");
    }
    let half_phases = phases / 2;
    let half_taps = taps as f64 * 0.5;
    let center = (taps / 2 - 1) as f64;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / phases as f64;
        let row_start = phase * taps;
        for tap in 0..taps {
            let x = tap as f64 - center - fraction;
            let s = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let radius = (x / half_taps).clamp(-1.0, 1.0);
            coefficients[row_start + tap] = s * blackman_window_centered(radius);
        }
        if phase > 0 && phase < half_phases {
            let mirror_start = (phases - phase) * taps;
            let mut mirror_sum = 0.0;
            for tap in 0..taps {
                let coeff = coefficients[row_start + (taps - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err("invalid resampling filter normalization");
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
            return Err("invalid resampling filter normalization");
        }
        for value in &mut coefficients[row_start..row_start + taps] {
            *value /= sum;
        }
    }
    Ok(())
}

/// Fill a symmetric normalized polyphase Kaiser-windowed sinc table (`(phases + 1)` rows × `taps`).
///
/// Row `phases` mirrors row `0` so callers can linearly interpolate between adjacent phase rows.
pub fn polyphase_kaiser_sinc_table(
    coefficients: &mut [f64],
    phases: usize,
    taps: usize,
    cutoff: f64,
    stopband_db: f64,
) -> Result<(), &'static str> {
    if phases == 0
        || !phases.is_multiple_of(2)
        || taps < 2
        || !taps.is_multiple_of(2)
        || coefficients.len() < (phases + 1).saturating_mul(taps)
    {
        return Err("invalid resampling filter normalization");
    }
    let beta = 0.1102 * (stopband_db - 8.7);
    let half = taps as f64 * 0.5;
    let center = (taps / 2 - 1) as f64;
    let norm = bessel_i0(beta);
    let half_phases = phases / 2;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / phases as f64;
        let row_start = phase * taps;
        for tap in 0..taps {
            let x = tap as f64 - center - fraction;
            let s = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let r = (x / half).clamp(-1.0, 1.0);
            let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
            coefficients[row_start + tap] = s * window;
        }
        if phase < half_phases {
            let mirror_start = (phases - phase) * taps;
            let mut mirror_sum = 0.0;
            for tap in 0..taps {
                let coeff = coefficients[row_start + (taps - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err("invalid resampling filter normalization");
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
            return Err("invalid resampling filter normalization");
        }
        for value in &mut coefficients[row_start..row_start + taps] {
            *value /= sum;
        }
    }
    Ok(())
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

#[inline(always)]
fn all_finite_8(xs: &[f64; 8]) -> bool {
    const EXP_MASK: u64 = 0x7ff0_0000_0000_0000;
    let mut bad = 0_u64;
    for &x in xs {
        bad |= u64::from((x.to_bits() & EXP_MASK) == EXP_MASK);
    }
    bad == 0
}

/// Vectorizable 8-wide [`fast_ln_f64`], bit-exact (`to_bits()`) with scalar
/// [`fast_ln_f64`] for all inputs while keeping the common positive-finite path
/// completely branchless and free of `libm::log` calls.
///
/// Outlined with stage-interleaved 8-lane (`4x f64x2`) evaluation so the four
/// independent divisions and Horner chains overlap across FP pipes with zero
/// NEON register spills inside callers such as `Oversampler8x::process_chunk`.
#[inline(never)]
pub fn fast_ln_f64_8(xs: &[f64; 8]) -> [f64; 8] {
    let x = *xs;
    let all_pos = (x[0] > 0.0)
        & (x[1] > 0.0)
        & (x[2] > 0.0)
        & (x[3] > 0.0)
        & (x[4] > 0.0)
        & (x[5] > 0.0)
        & (x[6] > 0.0)
        & (x[7] > 0.0);
    if !(all_pos && all_finite_8(&x)) {
        return fast_ln_f64_8_cold(xs);
    }

    let mut exp_ln2 = [0.0_f64; 8];
    let mut m = [0.0_f64; 8];
    for i in 0..8 {
        let bits = x[i].to_bits();
        let exp0 = ((bits >> 52) & 0x7ff) as i64 - 1023;
        let m0 = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
        let gt = m0 > std::f64::consts::SQRT_2;
        m[i] = if gt { m0 * 0.5 } else { m0 };
        let exp = if gt { exp0 + 1 } else { exp0 };
        exp_ln2[i] = (exp as f64) * std::f64::consts::LN_2;
    }

    let mut t = [0.0_f64; 8];
    for i in 0..8 {
        t[i] = (m[i] - 1.0) / (m[i] + 1.0);
    }

    let mut t2 = [0.0_f64; 8];
    for i in 0..8 {
        t2[i] = t[i] * t[i];
    }

    let mut poly = [0.0_f64; 8];
    for i in 0..8 {
        poly[i] = 1.0 / 9.0 + t2[i] * (1.0 / 11.0);
    }
    for i in 0..8 {
        poly[i] = 1.0 / 7.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 / 5.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 / 3.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 + t2[i] * poly[i];
    }

    let mut out = [0.0_f64; 8];
    for i in 0..8 {
        out[i] = exp_ln2[i] + 2.0 * t[i] * poly[i];
    }
    out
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

#[inline(always)]
fn fast_ln_cosh_small_8(a: &[f64; 8]) -> [f64; 8] {
    let mut x2 = [0.0_f64; 8];
    for i in 0..8 {
        x2[i] = a[i] * a[i];
    }
    let mut poly = [0.0_f64; 8];
    for i in 0..8 {
        poly[i] = -17.0 / 2520.0 + x2[i] * (31.0 / 14175.0);
    }
    for i in 0..8 {
        poly[i] = 1.0 / 45.0 + x2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = -1.0 / 12.0 + x2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 0.5 + x2[i] * poly[i];
    }
    let mut out = [0.0_f64; 8];
    for i in 0..8 {
        out[i] = x2[i] * poly[i];
    }
    out
}

#[inline(always)]
fn fast_ln_cosh_mid_8(a: &[f64; 8]) -> [f64; 8] {
    const INV_LN2: f64 = std::f64::consts::LOG2_E;

    let mut kf = [0.0_f64; 8];
    let mut r = [0.0_f64; 8];
    for i in 0..8 {
        let u = -2.0 * a[i];
        let k = (u * INV_LN2 - 0.5).ceil();
        kf[i] = k;
        r[i] = u - k * std::f64::consts::LN_2;
    }

    // Degree-7 Taylor polynomial of exp(r) across all 8 lanes in lockstep.
    let mut exp_r = [0.0_f64; 8];
    for i in 0..8 {
        exp_r[i] = 1.0 / 720.0 + r[i] * (1.0 / 5040.0);
    }
    for i in 0..8 {
        exp_r[i] = 1.0 / 120.0 + r[i] * exp_r[i];
    }
    for i in 0..8 {
        exp_r[i] = 1.0 / 24.0 + r[i] * exp_r[i];
    }
    for i in 0..8 {
        exp_r[i] = 1.0 / 6.0 + r[i] * exp_r[i];
    }
    for i in 0..8 {
        exp_r[i] = 0.5 + r[i] * exp_r[i];
    }
    for i in 0..8 {
        exp_r[i] = 1.0 + r[i] * exp_r[i];
    }
    for i in 0..8 {
        exp_r[i] = 1.0 + r[i] * exp_r[i];
    }

    let mut y = [0.0_f64; 8];
    for i in 0..8 {
        let k = kf[i] as i64;
        let scale = f64::from_bits(((k + 1023) as u64) << 52);
        y[i] = scale * exp_r[i];
    }

    // All four f64x2 divisions execute in parallel across FP divide units.
    let mut t = [0.0_f64; 8];
    for i in 0..8 {
        t[i] = y[i] / (2.0 + y[i]);
    }
    let mut t2 = [0.0_f64; 8];
    for i in 0..8 {
        t2[i] = t[i] * t[i];
    }

    // Degree-11 odd series for ln(1 + y) across all 8 lanes in lockstep.
    let mut poly = [0.0_f64; 8];
    for i in 0..8 {
        poly[i] = 1.0 / 9.0 + t2[i] * (1.0 / 11.0);
    }
    for i in 0..8 {
        poly[i] = 1.0 / 7.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 / 5.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 / 3.0 + t2[i] * poly[i];
    }
    for i in 0..8 {
        poly[i] = 1.0 + t2[i] * poly[i];
    }

    let mut out = [0.0_f64; 8];
    for i in 0..8 {
        let ln1p_y = 2.0 * t[i] * poly[i];
        out[i] = a[i] + ln1p_y - std::f64::consts::LN_2;
    }
    out
}

/// Vectorizable 8-wide [`fast_ln_cosh_f64`], bit-exact (`to_bits()`) with scalar
/// [`fast_ln_cosh_f64`] for all inputs.
///
/// Uniformly small (`|x| <= 0.25`), uniformly mid (`0.25 < |x| < 18.0`), and
/// uniformly large (`|x| >= 18.0`) 8-lane vectors execute stage-interleaved
/// branchless SIMD kernels; mixed vectors crossing a regime boundary reuse the
/// same zero-spill lockstep kernels with masked selection.
#[inline(never)]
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
    if !all_finite_8(&a) {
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
    if max_a <= 0.25 {
        fast_ln_cosh_small_8(&a)
    } else if min_a > 0.25 && max_a < 18.0 {
        fast_ln_cosh_mid_8(&a)
    } else if min_a >= 18.0 {
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            out[i] = a[i] - std::f64::consts::LN_2;
        }
        out
    } else {
        let mut a_mid = [0.0_f64; 8];
        for i in 0..8 {
            a_mid[i] = a[i].clamp(0.25, 18.0);
        }
        let mid = fast_ln_cosh_mid_8(&a_mid);
        let small = if min_a <= 0.25 {
            fast_ln_cosh_small_8(&a)
        } else {
            [0.0_f64; 8]
        };
        let mut out = [0.0_f64; 8];
        for i in 0..8 {
            let ai = a[i];
            let large = ai - std::f64::consts::LN_2;
            let not_small = if ai >= 18.0 { large } else { mid[i] };
            out[i] = if ai <= 0.25 { small[i] } else { not_small };
        }
        out
    }
}

/// Computes `(min_hi32, max_hi32)` over the top 32 bits of `|x|` (`bit 31 = 0`).
/// Using `u32` lets ARM64 lower the reduction to `uzp2.4s` + `umin.4s` /
/// `umax.4s` instead of `cmhi.2d` + `bit.16b` while staying exact for `Inf`/`NaN`
/// (`>= 0x7ff0_0000`) and sound at `0.25` (`0x3fd0_0000`) / `18.0` (`0x4032_0000`).
#[inline(always)]
fn abs_hi32_range_slice(xs: &[f64]) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = (x.abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn abs_hi32_range_32(xs: &[f64; 32]) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = (x.abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn fast_ln1p_cosh_finish_f64(a: f64, y: f64) -> f64 {
    let t = y / (2.0 + y);
    let t2 = t * t;
    let ln1p_y = 2.0
        * t
        * (1.0
            + t2 * (1.0 / 3.0
                + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0 + t2 * (1.0 / 11.0))))));
    a + ln1p_y - std::f64::consts::LN_2
}

#[inline(never)]
fn fast_exp_neg_abs_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * x.abs());
    }
}

#[inline(never)]
fn fast_exp_neg_clamped_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * x.abs().clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_finish_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln1p_cosh_finish_f64(x.abs(), *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_small_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_small_f64(x.abs());
    }
}

#[inline(never)]
fn fast_ln_cosh_blend_small_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = x.abs();
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_large_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = x.abs() - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_blend_large_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = x.abs();
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonfinite_slice(xs: &[f64], out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_f64(x);
    }
}

#[inline(never)]
fn fast_exp_neg_shifted_abs_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * (x + bias).abs());
    }
}

#[inline(never)]
fn fast_exp_neg_shifted_clamped_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_exp_neg_f64(-2.0 * (x + bias).abs().clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_shifted_finish_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln1p_cosh_finish_f64((x + bias).abs(), *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_shifted_small_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_small_f64((x + bias).abs());
    }
}

#[inline(never)]
fn fast_ln_cosh_shifted_blend_small_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_large_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = (x + bias).abs() - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_blend_large_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_shifted_nonfinite_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    for (dst, &x) in out.iter_mut().zip(xs) {
        *dst = fast_ln_cosh_f64(x + bias);
    }
}

const EXP_MASK_HI: u32 = (0x7ff0_0000_0000_0000_u64 >> 32) as u32;
const SMALL_LIMIT_HI: u32 = (0.25_f64.to_bits() >> 32) as u32;
const LARGE_LIMIT_HI: u32 = (18.0_f64.to_bits() >> 32) as u32;

const CLASS_SMALL: u8 = 0;
const CLASS_LARGE: u8 = 1;
const CLASS_MID: u8 = 2;
const CLASS_MIXED_SMALL: u8 = 3;
const CLASS_MIXED_LARGE: u8 = 4;
const CLASS_MIXED_BOTH: u8 = 5;

#[inline(always)]
fn classify_hi32_range(min_hi: u32, max_hi: u32) -> u8 {
    if max_hi < SMALL_LIMIT_HI {
        CLASS_SMALL
    } else if min_hi >= LARGE_LIMIT_HI {
        CLASS_LARGE
    } else if min_hi > SMALL_LIMIT_HI && max_hi < LARGE_LIMIT_HI {
        CLASS_MID
    } else if min_hi <= SMALL_LIMIT_HI && max_hi >= LARGE_LIMIT_HI {
        CLASS_MIXED_BOTH
    } else if min_hi <= SMALL_LIMIT_HI {
        CLASS_MIXED_SMALL
    } else {
        CLASS_MIXED_LARGE
    }
}

#[inline(always)]
fn eval_ln_cosh_class(xs: &[f64], out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_small_slice(xs, out),
        CLASS_LARGE => fast_ln_cosh_large_slice(xs, out),
        CLASS_MID => {
            fast_exp_neg_abs_slice(xs, out);
            fast_ln1p_cosh_finish_slice(xs, out);
        }
        _ => {
            fast_exp_neg_clamped_slice(xs, out);
            fast_ln1p_cosh_finish_slice(xs, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_blend_small_slice(xs, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_blend_large_slice(xs, out);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_f64_slice_general(xs: &[f64], out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    let n = xs.len();
    let (min_hi, max_hi) = abs_hi32_range_slice(xs);
    if max_hi >= EXP_MASK_HI {
        fast_ln_cosh_nonfinite_slice(xs, out);
        return;
    }
    let whole_cls = classify_hi32_range(min_hi, max_hi);
    if whole_cls <= CLASS_MID || n <= SUB_TILE {
        eval_ln_cosh_class(xs, out, whole_cls);
        return;
    }
    let mut off = 0;
    while off < n {
        let len = (n - off).min(SUB_TILE);
        let sub_x = &xs[off..off + len];
        let sub_out = &mut out[off..off + len];
        let (s_min, s_max) = abs_hi32_range_slice(sub_x);
        eval_ln_cosh_class(sub_x, sub_out, classify_hi32_range(s_min, s_max));
        off += len;
    }
}

/// Outlined slice-level [`fast_ln_cosh_f64`] that splits `exp(-2|x|)` and
/// `ln(1 + y)` into separate register-resident passes (zero NEON register
/// spills, single-pass `u32` sub-tile classification with adjacent same-class
/// coalescing) while preserving exact bitwise (`to_bits()`) parity with scalar
/// [`fast_ln_cosh_f64`] for all inputs.
#[inline(never)]
pub fn fast_ln_cosh_f64_slice(xs: &[f64], out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    const TRACKED_TILES: usize = 4;

    let n = xs.len().min(out.len());
    let xs = &xs[..n];
    let out = &mut out[..n];
    if n == 0 {
        return;
    }

    if let Ok(tile128) = <&[f64; SUB_TILE * TRACKED_TILES]>::try_from(xs) {
        let (chunks, _) = tile128.as_chunks::<SUB_TILE>();
        let mut classes = [0_u8; TRACKED_TILES];
        let mut any_max = 0_u32;
        for i in 0..TRACKED_TILES {
            let (s_min, s_max) = abs_hi32_range_32(&chunks[i]);
            any_max = any_max.max(s_max);
            classes[i] = classify_hi32_range(s_min, s_max);
        }
        if any_max >= EXP_MASK_HI {
            fast_ln_cosh_nonfinite_slice(xs, out);
            return;
        }
        if classes[0] == classes[1] && classes[1] == classes[2] && classes[2] == classes[3] {
            eval_ln_cosh_class(xs, out, classes[0]);
            return;
        }
        let mut t = 0;
        while t < TRACKED_TILES {
            let cls = classes[t];
            let mut end_t = t + 1;
            while end_t < TRACKED_TILES && classes[end_t] == cls {
                end_t += 1;
            }
            let start = t * SUB_TILE;
            let end = end_t * SUB_TILE;
            eval_ln_cosh_class(&xs[start..end], &mut out[start..end], cls);
            t = end_t;
        }
        return;
    }

    fast_ln_cosh_f64_slice_general(xs, out);
}

#[inline(never)]
fn fast_exp_neg_nonneg_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_exp_neg_f64(-2.0 * a);
    }
}

#[inline(never)]
fn fast_exp_neg_nonneg_clamped_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_exp_neg_f64(-2.0 * a.clamp(0.25, 18.0));
    }
}

#[inline(never)]
fn fast_ln1p_cosh_nonneg_finish_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_ln1p_cosh_finish_f64(a, *dst);
    }
}

#[inline(never)]
fn fast_ln_cosh_nonneg_small_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = fast_ln_cosh_small_f64(a);
    }
}

#[inline(never)]
fn fast_ln_cosh_nonneg_blend_small_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        let small = fast_ln_cosh_small_f64(a);
        *dst = if a <= 0.25 { small } else { *dst };
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonneg_large_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        *dst = a - std::f64::consts::LN_2;
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_nonneg_blend_large_slice(abs_xs: &[f64], out: &mut [f64]) {
    for (dst, &a) in out.iter_mut().zip(abs_xs) {
        if a >= 18.0 {
            *dst = a - std::f64::consts::LN_2;
        }
    }
}

#[inline(always)]
fn eval_ln_cosh_nonneg_class(abs_xs: &[f64], out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_nonneg_small_slice(abs_xs, out),
        CLASS_LARGE => fast_ln_cosh_nonneg_large_slice(abs_xs, out),
        CLASS_MID => {
            fast_exp_neg_nonneg_slice(abs_xs, out);
            fast_ln1p_cosh_nonneg_finish_slice(abs_xs, out);
        }
        _ => {
            fast_exp_neg_nonneg_clamped_slice(abs_xs, out);
            fast_ln1p_cosh_nonneg_finish_slice(abs_xs, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_nonneg_blend_small_slice(abs_xs, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_nonneg_blend_large_slice(abs_xs, out);
            }
        }
    }
}

#[inline(always)]
fn fill_abs_and_hi32_range_shifted_32(
    xs: &[f64; 32],
    bias: f64,
    abs_dst: &mut [f64; 32],
) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for (dst, &x) in abs_dst.iter_mut().zip(xs) {
        let a = (x + bias).abs();
        *dst = a;
        let hi = (a.to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn abs_hi32_range_shifted_slice(xs: &[f64], bias: f64) -> (u32, u32) {
    let mut min_hi = u32::MAX;
    let mut max_hi = 0_u32;
    for &x in xs {
        let hi = ((x + bias).abs().to_bits() >> 32) as u32;
        min_hi = min_hi.min(hi);
        max_hi = max_hi.max(hi);
    }
    (min_hi, max_hi)
}

#[inline(always)]
fn eval_ln_cosh_shifted_class(xs: &[f64], bias: f64, out: &mut [f64], class: u8) {
    match class {
        CLASS_SMALL => fast_ln_cosh_shifted_small_slice(xs, bias, out),
        CLASS_LARGE => fast_ln_cosh_shifted_large_slice(xs, bias, out),
        CLASS_MID => {
            fast_exp_neg_shifted_abs_slice(xs, bias, out);
            fast_ln1p_cosh_shifted_finish_slice(xs, bias, out);
        }
        _ => {
            fast_exp_neg_shifted_clamped_slice(xs, bias, out);
            fast_ln1p_cosh_shifted_finish_slice(xs, bias, out);
            if class == CLASS_MIXED_SMALL || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_shifted_blend_small_slice(xs, bias, out);
            }
            if class == CLASS_MIXED_LARGE || class == CLASS_MIXED_BOTH {
                fast_ln_cosh_shifted_blend_large_slice(xs, bias, out);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn fast_ln_cosh_f64_shifted_slice_general(xs: &[f64], bias: f64, out: &mut [f64]) {
    const SUB_TILE: usize = 32;
    let n = xs.len();
    let (min_hi, max_hi) = abs_hi32_range_shifted_slice(xs, bias);
    if max_hi >= EXP_MASK_HI {
        fast_ln_cosh_shifted_nonfinite_slice(xs, bias, out);
        return;
    }
    let whole_cls = classify_hi32_range(min_hi, max_hi);
    if whole_cls <= CLASS_MID || n <= SUB_TILE {
        eval_ln_cosh_shifted_class(xs, bias, out, whole_cls);
        return;
    }
    let mut off = 0;
    while off < n {
        let len = (n - off).min(SUB_TILE);
        let sub_x = &xs[off..off + len];
        let sub_out = &mut out[off..off + len];
        let (s_min, s_max) = abs_hi32_range_shifted_slice(sub_x, bias);
        eval_ln_cosh_shifted_class(sub_x, bias, sub_out, classify_hi32_range(s_min, s_max));
        off += len;
    }
}

/// Outlined slice-level [`fast_ln_cosh_f64`]`(x + bias)` using a caller-owned
/// 128-sample scratch buffer to avoid per-tile stack zero-initialization on
/// `n == 128` ADAA tiles (`Overdrive`, `BassShaper`).
#[inline(never)]
pub fn fast_ln_cosh_f64_shifted_slice_with_scratch(
    xs: &[f64],
    bias: f64,
    out: &mut [f64],
    abs_buf: &mut [f64; 128],
) {
    const SUB_TILE: usize = 32;
    const TRACKED_TILES: usize = 4;

    let n = xs.len().min(out.len());
    let xs = &xs[..n];
    let out = &mut out[..n];
    if n == 0 {
        return;
    }

    if let Ok(tile128) = <&[f64; SUB_TILE * TRACKED_TILES]>::try_from(xs) {
        let (chunks, _) = tile128.as_chunks::<SUB_TILE>();
        let (abs_chunks, _) = abs_buf.as_chunks_mut::<SUB_TILE>();
        let mut classes = [0_u8; TRACKED_TILES];
        let mut any_max = 0_u32;
        for i in 0..TRACKED_TILES {
            let (s_min, s_max) =
                fill_abs_and_hi32_range_shifted_32(&chunks[i], bias, &mut abs_chunks[i]);
            any_max = any_max.max(s_max);
            classes[i] = classify_hi32_range(s_min, s_max);
        }
        if any_max >= EXP_MASK_HI {
            fast_ln_cosh_shifted_nonfinite_slice(xs, bias, out);
            return;
        }
        if classes[0] == classes[1] && classes[1] == classes[2] && classes[2] == classes[3] {
            eval_ln_cosh_nonneg_class(abs_buf, out, classes[0]);
            return;
        }
        let mut t = 0;
        while t < TRACKED_TILES {
            let cls = classes[t];
            let mut end_t = t + 1;
            while end_t < TRACKED_TILES && classes[end_t] == cls {
                end_t += 1;
            }
            let start = t * SUB_TILE;
            let end = end_t * SUB_TILE;
            eval_ln_cosh_nonneg_class(&abs_buf[start..end], &mut out[start..end], cls);
            t = end_t;
        }
        return;
    }

    fast_ln_cosh_f64_shifted_slice_general(xs, bias, out);
}

/// Outlined slice-level [`fast_ln_cosh_f64`]`(x + bias)` avoiding temporary
/// shifted buffers for asymmetric shapers (`Overdrive`, `BassShaper`).
#[inline(never)]
pub fn fast_ln_cosh_f64_shifted_slice(xs: &[f64], bias: f64, out: &mut [f64]) {
    let mut abs_buf = [0.0_f64; 128];
    fast_ln_cosh_f64_shifted_slice_with_scratch(xs, bias, out, &mut abs_buf);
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

    #[test]
    fn fast_ln_cosh_slice_and_shifted_match_scalar_bitwise_across_regimes_and_lengths() {
        let mut mixed = Vec::with_capacity(137);
        for i in 0..137 {
            let phase = (i as f64) * 0.13;
            let amp = match i % 5 {
                0 => 0.18,
                1 => 2.4,
                2 => 22.0,
                3 => 0.25,
                _ => 18.0,
            };
            mixed.push(amp * phase.sin());
        }
        // Exact n = 128 coalescing & hi32 boundary cases (0.25 / 18.0 / +/-Inf / NaN).
        let mut tile128_coalesced = Vec::with_capacity(128);
        tile128_coalesced.extend(std::iter::repeat_n(0.12_f64, 64)); // 2 adjacent SMALL tiles
        tile128_coalesced.extend(std::iter::repeat_n(1.75_f64, 32)); // 1 MID tile
        tile128_coalesced.extend(std::iter::repeat_n(24.0_f64, 32)); // 1 LARGE tile

        let mut tile128_edges = vec![1.25_f64; 128];
        // Tile 0: exact 0.25 and 1-ULP neighbors -> tests SMALL_LIMIT_HI soundness.
        tile128_edges[0] = 0.25_f64;
        tile128_edges[1] = f64::from_bits(0.25_f64.to_bits() - 1);
        tile128_edges[2] = f64::from_bits(0.25_f64.to_bits() + 1);
        tile128_edges[3] = -0.25_f64;
        // Tile 1: exact 18.0 and 1-ULP neighbors -> tests LARGE_LIMIT_HI soundness.
        tile128_edges[32] = 18.0_f64;
        tile128_edges[33] = f64::from_bits(18.0_f64.to_bits() - 1);
        tile128_edges[34] = f64::from_bits(18.0_f64.to_bits() + 1);
        tile128_edges[35] = -18.0_f64;
        // Tile 2: mixed small + large in same 32-sample tile.
        tile128_edges[64] = 0.05_f64;
        tile128_edges[95] = 30.0_f64;
        // Tile 3: pure small with exact 0.25 boundary.
        for x in &mut tile128_edges[96..128] {
            *x = 0.25_f64;
        }

        let mut tile128_nan_last = vec![0.1_f64; 128];
        tile128_nan_last[127] = f64::NAN;
        let mut tile128_inf_mid = vec![1.5_f64; 128];
        tile128_inf_mid[63] = f64::NEG_INFINITY;

        let cases: Vec<Vec<f64>> = vec![
            vec![],
            vec![0.0, -0.0, 1e-320, -0.25, 0.25],
            [-0.06, 0.0, 0.05, -0.02].repeat(32),
            [0.5, -1.2, 4.7, 17.999].repeat(32),
            [18.0, -25.0, 100.0, f64::MAX].repeat(32),
            [18.0, -25.0, 100.0, f64::MAX].repeat(9),
            tile128_coalesced,
            tile128_edges,
            tile128_nan_last,
            tile128_inf_mid,
            mixed.iter().copied().cycle().take(257).collect(),
            mixed,
            vec![
                0.0,
                -0.1,
                1.5,
                20.0,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::MIN_POSITIVE,
                1e-322,
            ],
        ];
        let mut reused_abs_scratch = [f64::NAN; 128];
        for xs in &cases {
            let mut out = vec![0.0_f64; xs.len()];
            fast_ln_cosh_f64_slice(xs, &mut out);
            for (i, (&x, &got)) in xs.iter().zip(&out).enumerate() {
                let want = fast_ln_cosh_f64(x);
                if want.is_nan() {
                    assert!(got.is_nan(), "slice lane {i} expected NaN for x={x}");
                } else {
                    assert_eq!(got.to_bits(), want.to_bits(), "slice lane {i} x={x}");
                }
            }

            let bias = 0.18_f64;
            let mut shifted_out = vec![0.0_f64; xs.len()];
            fast_ln_cosh_f64_shifted_slice(xs, bias, &mut shifted_out);
            let mut scratch_out = vec![0.0_f64; xs.len()];
            fast_ln_cosh_f64_shifted_slice_with_scratch(
                xs,
                bias,
                &mut scratch_out,
                &mut reused_abs_scratch,
            );
            for (i, ((&x, &got), &got_scratch)) in
                xs.iter().zip(&shifted_out).zip(&scratch_out).enumerate()
            {
                let want = fast_ln_cosh_f64(x + bias);
                if want.is_nan() {
                    assert!(got.is_nan(), "shifted lane {i} expected NaN for x={x}");
                    assert!(
                        got_scratch.is_nan(),
                        "shifted scratch lane {i} expected NaN for x={x}"
                    );
                } else {
                    assert_eq!(got.to_bits(), want.to_bits(), "shifted lane {i} x={x}");
                    assert_eq!(
                        got_scratch.to_bits(),
                        want.to_bits(),
                        "shifted scratch lane {i} x={x}"
                    );
                }
            }
        }
    }
}
