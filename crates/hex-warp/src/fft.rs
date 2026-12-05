//! Radix-two FFT with precomputed bit-reversal and twiddle tables plus
//! real-valued STFT forward/inverse transforms with explicit inverse normalization.
use crate::Error;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    pub const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }
    pub fn polar(magnitude: f64, phase: f64) -> Self {
        let (sin, cos) = phase.sin_cos();
        Self {
            re: magnitude * cos,
            im: magnitude * sin,
        }
    }
    #[inline(always)]
    pub fn magnitude(self) -> f64 {
        fast_hypot(self.re, self.im)
    }
    #[inline(always)]
    pub fn phase(self) -> f64 {
        self.im.atan2(self.re)
    }
    #[inline]
    pub(crate) fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
    #[inline]
    pub(crate) fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }
}

#[inline(always)]
pub(crate) fn fast_hypot(a: f64, b: f64) -> f64 {
    let sq = a.mul_add(a, b * b);
    if sq > 1.0e-200 && sq < 1.0e200 {
        sq.sqrt()
    } else if a == 0.0 && b == 0.0 {
        0.0
    } else {
        a.hypot(b)
    }
}

/// Precomputed bit-reversal swap pairs, per-stage exact twiddles, and real-FFT
/// unpack/pack twiddles for a single power-of-two size `n in 2..=8192`.
struct FftPlan {
    /// Only index pairs `(i, j)` with `i < j`, eliminating branches in bit-reversal.
    swap_pairs: Vec<(u16, u16)>,
    /// Stage twiddles packed sequentially for stage lengths `2, 4, ..., n`.
    /// Stage of length `len` occupies offset `len / 2 - 1 .. len - 1` (`len / 2` entries).
    fwd_twiddles: Vec<Complex>,
    inv_twiddles: Vec<Complex>,
    /// Real-FFT twiddles `e^{-i 2π k / n}` for `k in 0..=n/4` (used when `n >= 4`).
    real_fwd_twiddles: Vec<Complex>,
    /// Inverse real-FFT twiddles `e^{+i 2π k / n}` for `k in 0..=n/4` (used when `n >= 4`).
    real_inv_twiddles: Vec<Complex>,
}

impl FftPlan {
    fn build(n: usize) -> Self {
        let bits = n.trailing_zeros();
        let mut swap_pairs = Vec::with_capacity(n / 2);
        for i in 0..n {
            let rev = ((i as u32).reverse_bits() >> (32 - bits)) as usize;
            if i < rev {
                swap_pairs.push((i as u16, rev as u16));
            }
        }

        let mut fwd_twiddles = Vec::with_capacity(n.saturating_sub(1));
        let mut inv_twiddles = Vec::with_capacity(n.saturating_sub(1));
        let mut length = 2;
        while length <= n {
            let half = length / 2;
            let step = 2.0 * std::f64::consts::PI / length as f64;
            for k in 0..half {
                let angle = step * k as f64;
                let (sin, cos) = angle.sin_cos();
                fwd_twiddles.push(Complex::new(cos, -sin));
                inv_twiddles.push(Complex::new(cos, sin));
            }
            length *= 2;
        }

        let quarter = n / 4;
        let mut real_fwd_twiddles = Vec::with_capacity(quarter + 1);
        let mut real_inv_twiddles = Vec::with_capacity(quarter + 1);
        let real_step = 2.0 * std::f64::consts::PI / n as f64;
        for k in 0..=quarter {
            let angle = real_step * k as f64;
            let (sin, cos) = angle.sin_cos();
            real_fwd_twiddles.push(Complex::new(cos, -sin));
            real_inv_twiddles.push(Complex::new(cos, sin));
        }

        Self {
            swap_pairs,
            fwd_twiddles,
            inv_twiddles,
            real_fwd_twiddles,
            real_inv_twiddles,
        }
    }

    #[inline]
    fn execute_complex(&self, values: &mut [Complex], inverse: bool) {
        let n = values.len();
        for &(i, j) in &self.swap_pairs {
            values.swap(usize::from(i), usize::from(j));
        }
        let twiddles = if inverse {
            &self.inv_twiddles
        } else {
            &self.fwd_twiddles
        };
        // Fuse stages `length = 2` and `length = 4` (radix-4, fits cleanly in
        // registers with zero stack spills) and keep `length = 8` hoisted separately.
        if n >= 4 {
            let w4_1 = twiddles[2];
            for block in values.chunks_exact_mut(4) {
                let a0 = block[0];
                let a1 = block[1];
                let s0 = Complex::new(a0.re + a1.re, a0.im + a1.im);
                let s1 = Complex::new(a0.re - a1.re, a0.im - a1.im);

                let a2 = block[2];
                let a3 = block[3];
                let s2 = Complex::new(a2.re + a3.re, a2.im + a3.im);
                let s3 = Complex::new(a2.re - a3.re, a2.im - a3.im);

                block[0] = Complex::new(s0.re + s2.re, s0.im + s2.im);
                block[2] = Complex::new(s0.re - s2.re, s0.im - s2.im);
                let t3 = s3.mul(w4_1);
                block[1] = Complex::new(s1.re + t3.re, s1.im + t3.im);
                block[3] = Complex::new(s1.re - t3.re, s1.im - t3.im);
            }
        } else if n >= 2 {
            for block in values.chunks_exact_mut(2) {
                let a = block[0];
                let b = block[1];
                block[0] = Complex::new(a.re + b.re, a.im + b.im);
                block[1] = Complex::new(a.re - b.re, a.im - b.im);
            }
        }
        if n >= 8 {
            let w1 = twiddles[4];
            let w2 = twiddles[5];
            let w3 = twiddles[6];
            for block in values.chunks_exact_mut(8) {
                let a0 = block[0];
                let b0 = block[4];
                block[0] = Complex::new(a0.re + b0.re, a0.im + b0.im);
                block[4] = Complex::new(a0.re - b0.re, a0.im - b0.im);

                let a1 = block[1];
                let t1 = block[5].mul(w1);
                block[1] = Complex::new(a1.re + t1.re, a1.im + t1.im);
                block[5] = Complex::new(a1.re - t1.re, a1.im - t1.im);

                let a2 = block[2];
                let t2 = block[6].mul(w2);
                block[2] = Complex::new(a2.re + t2.re, a2.im + t2.im);
                block[6] = Complex::new(a2.re - t2.re, a2.im - t2.im);

                let a3 = block[3];
                let t3 = block[7].mul(w3);
                block[3] = Complex::new(a3.re + t3.re, a3.im + t3.im);
                block[7] = Complex::new(a3.re - t3.re, a3.im - t3.im);
            }
        }
        let mut length = 16;
        let mut twiddle_offset = 7;
        while length <= n {
            let half = length / 2;
            let stage = &twiddles[twiddle_offset..twiddle_offset + half];
            twiddle_offset += half;
            for block in values.chunks_exact_mut(length) {
                let (lo, hi) = block.split_at_mut(half);
                for ((a, b), &w) in lo.iter_mut().zip(hi.iter_mut()).zip(stage) {
                    let t = b.mul(w);
                    let a_val = *a;
                    *a = Complex::new(a_val.re + t.re, a_val.im + t.im);
                    *b = Complex::new(a_val.re - t.re, a_val.im - t.im);
                }
            }
            length *= 2;
        }
        if inverse {
            let scale = 1.0 / n as f64;
            for value in values {
                value.re *= scale;
                value.im *= scale;
            }
        }
    }
}

/// Control-only process-wide cache of precomputed FFT plans for sizes
/// `2^1 ..= 2^13` (`2..=8192`).
///
/// Lazy initialization allocates plan tables once per size; callers must only
/// invoke FFT transforms on control or background worker threads, never on an
/// audio callback thread.
static PLANS: [OnceLock<FftPlan>; 14] = [const { OnceLock::new() }; 14];

fn plan_for(n: usize) -> Result<&'static FftPlan, Error> {
    if !(2..=8_192).contains(&n) || !n.is_power_of_two() {
        return Err(Error::Invalid(
            "fft length must be a power of two within 2..8192",
        ));
    }
    let idx = n.trailing_zeros() as usize;
    Ok(PLANS[idx].get_or_init(|| FftPlan::build(n)))
}

/// Execute an in-place complex radix-2/4 FFT (control/worker threads only).
pub fn transform(values: &mut [Complex], inverse: bool) -> Result<(), Error> {
    let plan = plan_for(values.len())?;
    plan.execute_complex(values, inverse);
    Ok(())
}

/// Real-valued forward FFT for real input staged in `values[i].re` (`im == 0.0`).
///
/// Computes exact positive-frequency bins `0..=n/2` using a single `n/2`-point
/// complex FFT and precomputed unpack twiddles, cutting STFT analysis work in half.
/// Bins `n/2 + 1 .. n` are left unspecified (callers only consume `0..=n/2`).
pub fn transform_real_forward(values: &mut [Complex]) -> Result<(), Error> {
    let n = values.len();
    if n == 2 {
        return transform(values, false);
    }
    let full_plan = plan_for(n)?;
    let half = n / 2;
    let half_plan = plan_for(half)?;

    // Pack real pairs `(x[2k], x[2k+1])` into `values[0..half]`.
    for k in 0..half {
        values[k] = Complex::new(values[2 * k].re, values[2 * k + 1].re);
    }
    half_plan.execute_complex(&mut values[..half], false);

    // Unpack DC (`0`) and Nyquist (`half`).
    let z0 = values[0];
    values[0] = Complex::new(z0.re + z0.im, 0.0);
    values[half] = Complex::new(z0.re - z0.im, 0.0);

    // Unpack interior pairs `(k, half - k)` for `k in 1..=quarter`.
    let quarter = half / 2;
    let twiddles = &full_plan.real_fwd_twiddles;
    for k in 1..quarter {
        let m = half - k;
        let zk = values[k];
        let zm_conj = values[m].conj();
        let even = Complex::new(0.5 * (zk.re + zm_conj.re), 0.5 * (zk.im + zm_conj.im));
        // -0.5i * (zk - conj(zm))
        let odd_rot = Complex::new(0.5 * (zk.im - zm_conj.im), -0.5 * (zk.re - zm_conj.re));
        let t = odd_rot.mul(twiddles[k]);
        values[k] = Complex::new(even.re + t.re, even.im + t.im);
        values[m] = Complex::new(even.re - t.re, -(even.im - t.im));
    }
    if quarter > 0 {
        let zq = values[quarter];
        values[quarter] = zq.conj();
    }
    Ok(())
}

/// Real-valued inverse FFT from positive-frequency Hermitian bins `values[0..=n/2]`.
///
/// Writes normalized real time-domain output to `values[0..n].re` (with `.im = 0.0`)
/// using a single `n/2`-point complex inverse FFT, cutting STFT synthesis work in half.
pub fn transform_real_inverse(values: &mut [Complex]) -> Result<(), Error> {
    let n = values.len();
    if n == 2 {
        values[0].im = 0.0;
        values[1].im = 0.0;
        return transform(values, true);
    }
    let full_plan = plan_for(n)?;
    let half = n / 2;
    let half_plan = plan_for(half)?;

    let dc = values[0].re;
    let nyq = values[half].re;
    values[0] = Complex::new(0.5 * (dc + nyq), 0.5 * (dc - nyq));

    let quarter = half / 2;
    let twiddles = &full_plan.real_inv_twiddles;
    for k in 1..quarter {
        let m = half - k;
        let xk = values[k];
        let xm_conj = values[m].conj();
        let even = Complex::new(0.5 * (xk.re + xm_conj.re), 0.5 * (xk.im + xm_conj.im));
        let diff = Complex::new(0.5 * (xk.re - xm_conj.re), 0.5 * (xk.im - xm_conj.im));
        let rot = diff.mul(twiddles[k]);
        // +i * rot = (-rot.im, rot.re)
        let i_rot = Complex::new(-rot.im, rot.re);
        values[k] = Complex::new(even.re + i_rot.re, even.im + i_rot.im);
        values[m] = Complex::new(even.re - i_rot.re, -(even.im - i_rot.im));
    }
    if quarter > 0 {
        let xq = values[quarter];
        values[quarter] = xq.conj();
    }

    half_plan.execute_complex(&mut values[..half], true);

    // Unpack in reverse order so in-place writes never overwrite unread `values[..half]`.
    for k in (0..half).rev() {
        let z = values[k];
        values[2 * k + 1] = Complex::new(z.im, 0.0);
        values[2 * k] = Complex::new(z.re, 0.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_dft_inverse_and_normalization() {
        for n in [2, 8, 64] {
            let input: Vec<_> = (0..n)
                .map(|i| Complex::new((i as f64 * 0.37).sin(), (i as f64 * 0.19).cos()))
                .collect();
            let mut fft = input.clone();
            transform(&mut fft, false).unwrap();
            for (k, actual) in fft.iter().enumerate() {
                let mut expected = Complex::default();
                for (i, value) in input.iter().enumerate() {
                    let term = value.mul(Complex::polar(
                        1.0,
                        -2.0 * std::f64::consts::PI * k as f64 * i as f64 / n as f64,
                    ));
                    expected.re += term.re;
                    expected.im += term.im;
                }
                assert!((actual.re - expected.re).abs() < 1e-9);
                assert!((actual.im - expected.im).abs() < 1e-9);
            }
            transform(&mut fft, true).unwrap();
            for (actual, expected) in fft.iter().zip(input) {
                assert!((actual.re - expected.re).abs() < 1e-10);
                assert!((actual.im - expected.im).abs() < 1e-10);
            }
        }
        assert!(transform(&mut [Complex::default(); 3], false).is_err());
    }

    #[test]
    fn fast_hypot_matches_std_hypot_across_normal_subnormal_and_extreme_ranges() {
        for (a, b) in [
            (0.0, 0.0),
            (-0.0, 0.0),
            (3.0, 4.0),
            (-1.25, 0.75),
            (1e-200, 2e-200),
            (1e200, 2e200),
            (f64::MIN_POSITIVE, f64::MIN_POSITIVE),
            (f64::INFINITY, 1.0),
            (1.0, f64::NEG_INFINITY),
        ] {
            let actual = fast_hypot(a, b);
            let expected = a.hypot(b);
            if expected.is_infinite() || expected == 0.0 {
                assert_eq!(actual, expected, "a={a} b={b}");
            } else {
                let rel = (actual - expected).abs() / expected;
                assert!(
                    rel <= 1e-15,
                    "a={a} b={b} actual={actual} expected={expected}"
                );
            }
        }
        assert!(fast_hypot(f64::NAN, 1.0).is_nan());
    }

    #[test]
    fn real_fft_matches_complex_fft_across_stft_sizes_up_to_8192() {
        for n in [2, 4, 8, 64, 512, 4096, 8192] {
            let input: Vec<_> = (0..n)
                .map(|i| {
                    let x = (i as f64 * 0.23).sin() + 0.4 * (i as f64 * 0.71).cos();
                    Complex::new(x, 0.0)
                })
                .collect();
            let mut complex_spec = input.clone();
            transform(&mut complex_spec, false).unwrap();

            let mut real_spec = input.clone();
            transform_real_forward(&mut real_spec).unwrap();
            for bin in 0..=n / 2 {
                assert!(
                    (real_spec[bin].re - complex_spec[bin].re).abs() < 1e-10,
                    "n={n} bin={bin} re mismatch: {} vs {}",
                    real_spec[bin].re,
                    complex_spec[bin].re
                );
                assert!(
                    (real_spec[bin].im - complex_spec[bin].im).abs() < 1e-10,
                    "n={n} bin={bin} im mismatch: {} vs {}",
                    real_spec[bin].im,
                    complex_spec[bin].im
                );
            }

            // Round-trip via real inverse FFT.
            transform_real_inverse(&mut real_spec).unwrap();
            for (i, (actual, expected)) in real_spec.iter().zip(&input).enumerate() {
                assert!(
                    (actual.re - expected.re).abs() < 1e-11,
                    "n={n} sample={i} inverse mismatch: {} vs {}",
                    actual.re,
                    expected.re
                );
                assert_eq!(actual.im, 0.0);
            }
        }
    }
}
