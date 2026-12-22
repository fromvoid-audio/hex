//! Single FFT decimation stage for [`super::SpectrumKernel`].
use super::*;

/// One FFT stage's fixed workspace.
pub(super) struct Stage {
    size: usize,
    pub(super) resolution_hz: f64,
    /// `REFERENCE_BANDWIDTH_HZ / resolution_hz`, never above one.
    noise_scale: f64,
    /// Precomputed `1.0 / sum(window)` so transforms avoid per-sample summation.
    inv_window_sum: f64,
    window: Box<[f64]>,
    twiddles: Box<[(f64, f64)]>,
    real: Box<[f64]>,
    imaginary: Box<[f64]>,
    /// One-sided, window-normalized stereo-mean power per bin.
    pub(super) power: Box<[f64]>,
    /// Exact integral of the piecewise-linear power density up to each bin.
    linear_integral: Box<[f64]>,
    /// Plain power prefix sums for detector reference means.
    prefix: Box<[f64]>,
    /// Inverse decimator power response per bin (1 at full rate).
    correction: Box<[f64]>,
    /// Highest point-level tonal power detected in this stage's last analysis.
    pub(super) tonal: Box<[f64; SPECTRUM_BANDS]>,
}

impl Stage {
    pub(super) fn new(size: usize, rate_hz: f64, decimation_input_rates: &[f64]) -> Self {
        let half = size / 2;
        let window: Box<[f64]> = (0..size)
            .map(|index| {
                let phase = std::f64::consts::TAU * index as f64 / size as f64;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let window_sum: f64 = window.iter().copied().sum();
        let inv_window_sum = if window_sum > 0.0 {
            1.0 / window_sum
        } else {
            0.0
        };
        let resolution_hz = rate_hz / size as f64;
        let correction = (0..=half)
            .map(|bin| {
                let frequency = bin as f64 * resolution_hz;
                let response: f64 = decimation_input_rates
                    .iter()
                    .map(|input| (std::f64::consts::PI * frequency / input).cos().powi(8))
                    .product();
                (1.0 / response.max(1.0e-6)).min(1.0e6)
            })
            .collect();
        Self {
            size,
            resolution_hz,
            noise_scale: (REFERENCE_BANDWIDTH_HZ / resolution_hz).min(1.0),
            inv_window_sum,
            window,
            twiddles: (0..half)
                .map(|index| {
                    let angle = -std::f64::consts::TAU * index as f64 / size as f64;
                    (angle.cos(), angle.sin())
                })
                .collect(),
            real: vec![0.0; size].into_boxed_slice(),
            imaginary: vec![0.0; size].into_boxed_slice(),
            power: vec![0.0; half + 1].into_boxed_slice(),
            linear_integral: vec![0.0; half + 1].into_boxed_slice(),
            prefix: vec![0.0; half + 2].into_boxed_slice(),
            correction,
            tonal: Box::new([0.0; SPECTRUM_BANDS]),
        }
    }

    pub(super) fn storage_quote(size: usize) -> Option<usize> {
        let half = size / 2;
        let f64s = size
            .checked_mul(3)?
            .checked_add((half + 1).checked_mul(3)?)?
            .checked_add(half + 2)?;
        f64s.checked_mul(std::mem::size_of::<f64>())?
            .checked_add(half.checked_mul(std::mem::size_of::<(f64, f64)>())?)?
            .checked_add(std::mem::size_of::<[f64; SPECTRUM_BANDS]>())
    }

    pub(super) fn data_bytes(&self) -> Option<usize> {
        [
            std::mem::size_of_val(self.window.as_ref()),
            std::mem::size_of_val(self.twiddles.as_ref()),
            std::mem::size_of_val(self.real.as_ref()),
            std::mem::size_of_val(self.imaginary.as_ref()),
            std::mem::size_of_val(self.power.as_ref()),
            std::mem::size_of_val(self.linear_integral.as_ref()),
            std::mem::size_of_val(self.prefix.as_ref()),
            std::mem::size_of_val(self.correction.as_ref()),
            std::mem::size_of_val(self.tonal.as_ref()),
        ]
        .into_iter()
        .try_fold(0usize, usize::checked_add)
    }

    pub(super) fn reset(&mut self) {
        self.real.fill(0.0);
        self.imaginary.fill(0.0);
        self.power.fill(0.0);
        self.linear_integral.fill(0.0);
        self.prefix.fill(0.0);
        self.tonal.fill(0.0);
    }

    /// Transform one ring (oldest frame at `oldest`) and derive power tables.
    /// Left and right are packed as one complex sequence; for real channels
    /// `|L(k)|^2 + |R(k)|^2 = (|Z(k)|^2 + |Z(N - k)|^2) / 2`.
    pub(super) fn transform(&mut self, ring: &[[f32; 2]], oldest: usize) {
        let size = self.size;
        let oldest = oldest & (size - 1);
        let tail = size - oldest;
        for (index, (frame, &weight)) in ring[oldest..size]
            .iter()
            .zip(self.window[..tail].iter())
            .enumerate()
        {
            self.real[index] = f64::from(frame[0]) * weight;
            self.imaginary[index] = f64::from(frame[1]) * weight;
        }
        for (offset, (frame, &weight)) in ring[..oldest]
            .iter()
            .zip(self.window[tail..size].iter())
            .enumerate()
        {
            let index = tail + offset;
            self.real[index] = f64::from(frame[0]) * weight;
            self.imaginary[index] = f64::from(frame[1]) * weight;
        }
        fft(&mut self.real, &mut self.imaginary, &self.twiddles);
        let half = size / 2;
        let inv_w = self.inv_window_sum;
        let edge_scale = 0.25 * inv_w * inv_w;
        let interior_scale = inv_w * inv_w;
        let mut linear = 0.0;
        let mut prefix = 0.0;
        for bin in 0..=half {
            let mirror = if bin == 0 { 0 } else { size - bin };
            let r_b = self.real[bin];
            let i_b = self.imaginary[bin];
            let r_m = self.real[mirror];
            let i_m = self.imaginary[mirror];
            let packed = r_b.mul_add(r_b, i_b * i_b) + r_m.mul_add(r_m, i_m * i_m);
            let scale = if bin == 0 || bin == half {
                edge_scale
            } else {
                interior_scale
            };
            // Stereo mean of per-channel one-sided power.
            let power = packed * scale * self.correction[bin];
            if bin > 0 {
                linear += 0.5 * (self.power[bin - 1] + power);
            }
            self.power[bin] = power;
            self.linear_integral[bin] = linear;
            self.prefix[bin] = prefix;
            prefix += power;
        }
        self.prefix[half + 1] = prefix;
    }

    /// Integral of the piecewise-linear density from bin 0 to `position`.
    fn integral(&self, position: f64) -> f64 {
        let half = self.size / 2;
        let position = position.clamp(0.0, half as f64);
        let bin = (position.floor() as usize).min(half - 1);
        let t = position - bin as f64;
        let low = self.power[bin];
        let high = self.power[bin + 1];
        self.linear_integral[bin] + low * t + (high - low) * t * t * 0.5
    }

    fn density(&self, position: f64) -> f64 {
        let half = self.size / 2;
        let position = position.clamp(0.0, half as f64);
        let bin = (position.floor() as usize).min(half - 1);
        let t = position - bin as f64;
        self.power[bin] + (self.power[bin + 1] - self.power[bin]) * t
    }

    /// Mean density over a band, in Hz, per reference bandwidth. Narrow
    /// bands converge on interpolation.
    pub(super) fn smoothed(&self, low_hz: f64, high_hz: f64) -> f64 {
        let half = self.size as f64 / 2.0;
        let low = (low_hz / self.resolution_hz).clamp(1.0, half);
        let high = (high_hz / self.resolution_hz).clamp(1.0, half);
        let mean = if high - low < 1.0e-6 {
            self.density((low + high) * 0.5)
        } else {
            ((self.integral(high) - self.integral(low)) / (high - low)).max(0.0)
        };
        mean * self.noise_scale
    }

    /// Total integrated one-sided Hann power across `[low_hz, high_hz]`.
    /// By Parseval's theorem, steady-state signals yield identical totals in
    /// the full-rate and decimated stages over the same frequency interval.
    pub(super) fn band_energy(&self, low_hz: f64, high_hz: f64) -> f64 {
        let half = self.size as f64 / 2.0;
        let low = (low_hz / self.resolution_hz).clamp(0.0, half);
        let high = (high_hz / self.resolution_hz).clamp(0.0, half);
        if high <= low {
            return 0.0;
        }
        (self.integral(high) - self.integral(low)).max(0.0)
    }

    /// Deposit a calibrated tone continuously between adjacent log-frequency
    /// display points. The containing band retains the calibrated peak; its
    /// neighbor rises toward the same level at their shared boundary. This is
    /// a display interpolation, not an energy-conserving spectral estimate.
    pub(super) fn detect_tonal(&mut self, sample_rate_hz: u32, limit_hz: f64) {
        self.tonal.fill(0.0);
        let half = self.size / 2;
        let maximum = maximum_frequency(sample_rate_hz);
        let log_scale = SPECTRUM_BANDS as f64 / (maximum / MIN_FREQUENCY_HZ).ln();
        let last = ((limit_hz / self.resolution_hz).ceil() as usize).min(half - 1);
        for bin in 2..=last {
            let peak = self.power[bin];
            if peak <= SILENT_POWER || peak <= self.power[bin - 1] || peak < self.power[bin + 1] {
                continue;
            }
            let left_end = bin.saturating_sub(GUARD_BINS);
            let left_start = bin.saturating_sub(GUARD_BINS + REFERENCE_BINS).max(1);
            let right_start = (bin + GUARD_BINS + 1).min(half + 1);
            let right_end = (bin + GUARD_BINS + 1 + REFERENCE_BINS).min(half + 1);
            let left_count = left_end.saturating_sub(left_start);
            let right_count = right_end.saturating_sub(right_start);
            let count = left_count + right_count;
            if count < REFERENCE_BINS {
                continue;
            }
            let reference = ((self.prefix[left_end.max(left_start)] - self.prefix[left_start]
                + self.prefix[right_end]
                - self.prefix[right_start])
                / count as f64)
                .max(0.0);
            let low = reference * TONAL_LOW_RATIO;
            let high = reference * TONAL_HIGH_RATIO;
            if peak <= low {
                continue;
            }
            let confidence = if high <= low {
                1.0
            } else {
                let t = ((peak - low) / (high - low)).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let (offset, level) = hann_peak(self.power[bin - 1], peak, self.power[bin + 1]);
            let level = level * confidence;
            let frequency = (bin as f64 + offset) * self.resolution_hz;
            if (MIN_FREQUENCY_HZ..maximum).contains(&frequency) {
                let position = (frequency / MIN_FREQUENCY_HZ).ln() * log_scale;
                let point = (position as usize).min(SPECTRUM_BANDS - 1);
                self.tonal[point] = self.tonal[point].max(level);
                let fraction = position - point as f64;
                let neighbor = if fraction < 0.5 {
                    point.checked_sub(1)
                } else {
                    (point + 1 < SPECTRUM_BANDS).then_some(point + 1)
                };
                if let Some(neighbor) = neighbor {
                    let weight = (2.0 * (fraction - 0.5).abs()).clamp(0.0, 1.0);
                    self.tonal[neighbor] = self.tonal[neighbor].max(level * weight * weight);
                }
            }
        }
    }
}

/// Interpolate a Hann-windowed tone from its peak bin and larger neighbor.
///
/// For a Hann window the neighbor/peak magnitude ratio `a` gives the exact
/// fractional offset `d = (2a - 1) / (a + 1)`, and the peak bin sits at
/// `W(d) = sin(pi d) / (pi d (1 - d^2))` of the tone's amplitude. Returns the
/// signed bin offset and the corrected tone power.
pub(super) fn hann_peak(left: f64, center: f64, right: f64) -> (f64, f64) {
    let (neighbor, direction) = if right >= left {
        (right, 1.0)
    } else {
        (left, -1.0)
    };
    let ratio = (neighbor / center).sqrt();
    let offset = ((2.0 * ratio - 1.0) / (ratio + 1.0)).clamp(0.0, 0.5);
    let response = if offset < 1.0e-9 {
        1.0
    } else {
        let phase = std::f64::consts::PI * offset;
        phase.sin() / (phase * (1.0 - offset * offset))
    };
    (direction * offset, center / (response * response))
}
