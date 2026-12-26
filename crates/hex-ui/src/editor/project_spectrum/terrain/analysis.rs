//! Centered, buffered analysis of stereo PCM, independent of display geometry.
pub(super) const BANDS: usize = 30;
pub(super) type Frame = [f32; 2];

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Column {
    pub bands: [[f32; 2]; BANDS],
    pub power: [f64; 2],
}

/// Bilinear transform of a third-order Butterworth prototype. Prewarp both
/// band edges and factor the three analog poles into real biquad sections.
/// Each section has zeros at DC and Nyquist and unit gain at the warped center.
struct Section {
    gain: f64,
    a1: f64,
    a2: f64,
}

fn sections(lo: f64, hi: f64, rate: f64) -> [Section; 3] {
    let warp = |hz: f64| (std::f64::consts::PI * hz / rate).tan();
    let (low, high) = (warp(lo), warp(hi));
    let width = high - low;
    let center = low * high;
    let pair = |re: f64, norm: f64| {
        let denom = 1.0 - 2.0 * re + norm;
        Section {
            gain: ((norm - center).powi(2) / center + 4.0 * re * re).sqrt() / denom,
            a1: 2.0 * (norm - 1.0) / denom,
            a2: (1.0 + 2.0 * re + norm) / denom,
        }
    };
    // s² - width * pole * s + center = 0 for pole = (-1 + i√3) / 2.
    let x = -width / 4.0;
    let y = -x * 3.0_f64.sqrt();
    let real = x * x - y * y - center;
    let im = 2.0 * x * y;
    let v = -((real.hypot(im) - real) / 2.0).sqrt();
    let u = im / (2.0 * v);
    let complex_pair = |sign: f64| {
        let re = x + sign * u;
        pair(re, re * re + (y + sign * v).powi(2))
    };
    [
        pair(-width / 2.0, center),
        complex_pair(1.0),
        complex_pair(-1.0),
    ]
}

type Stereo = [f64; 2];

struct Band {
    stage: usize,
    half_window: usize,
    radius: usize,
    filters: [Section; 3],
}

impl Band {
    fn new(index: usize, rate: f64, upper: f64) -> Self {
        let edge = |i| 25.0 * (upper / 25.0).powf(i as f64 / BANDS as f64);
        let (lo, hi) = (edge(index), edge(index + 1));
        let center = (lo * hi).sqrt();
        let mut stage = 0;
        let mut local_rate = rate;
        while local_rate >= 48.0 * hi {
            stage += 1;
            local_rate *= 0.5;
        }
        let half_window = ((4.0 / center).clamp(0.018, 0.120) * local_rate * 0.5).round() as usize;
        let radius = half_window + ((12.0 / center).min(0.25) * local_rate).ceil() as usize;
        Self {
            stage,
            half_window,
            radius,
            filters: sections(lo, hi, local_rate),
        }
    }

    // Apply all three sections while the stereo pair is in registers.
    // Each direction starts with its own zero filter state.
    fn cascade(&self) -> impl FnMut(Stereo) -> Stereo {
        let mut state = [([0.0; 2], [0.0; 2]); 3];
        move |mut frame: Stereo| {
            for (section, (z1, z2)) in self.filters.iter().zip(&mut state) {
                for i in 0..2 {
                    let x = section.gain * frame[i];
                    let output = x + z1[i];
                    z1[i] = z2[i] - section.a1 * output;
                    z2[i] = -x - section.a2 * output;
                    frame[i] = output;
                }
            }
            frame
        }
    }

    fn measure(&self, data: &[Frame], work: &mut Vec<Stereo>) -> [f32; 2] {
        let mid = data.len() / 2;
        let input = &data[mid - self.radius..mid + self.radius];
        work.clear();
        // Keep the padded forward pass, then run back from the right edge
        // just through the measurement window. Earlier output is discarded.
        let mut forward = self.cascade();
        let mut backward = self.cascade();
        work.extend(input.iter().map(|s| forward(s.map(f64::from))));
        for frame in work[self.radius - self.half_window..].iter_mut().rev() {
            *frame = backward(*frame);
        }
        let window = &work[self.radius - self.half_window..self.radius + self.half_window];
        power(window.iter().copied()).map(|p| (10.0 * p.max(1e-14).log10()) as f32)
    }
}

fn power(samples: impl ExactSizeIterator<Item = Stereo>) -> Stereo {
    let n = samples.len() as f64;
    let (mut stereo, mut mono) = (0.0, 0.0);
    for [l, r] in samples {
        stereo += (l * l + r * r) * 0.5;
        mono += ((l + r) * 0.5).powi(2);
    }
    [stereo / n, mono / n]
}

/// The same 50 Hz sample clock and lookahead apply to both inputs. Bounded
/// padding at file boundaries is silence. No transport compensation is needed.
pub(super) struct Analyzer {
    pub hop: usize,
    pub margin: usize,
    pub upper: f32,
    bands: [Band; BANDS],
    stages: Vec<Vec<Frame>>,
    work: Vec<Stereo>,
}

impl Analyzer {
    pub fn new(rate: u32) -> Self {
        // The player supplies a validated device rate.
        let rate = rate.clamp(8_000, 384_000);
        let upper = (f64::from(rate) * 0.475).min(16_000.0);
        let bands: [Band; BANDS] = std::array::from_fn(|i| Band::new(i, f64::from(rate), upper));
        let depth = bands[0].stage;
        let margin = bands
            .iter()
            .map(|b| b.radius << b.stage)
            .max()
            .unwrap_or_default()
            .next_multiple_of(1 << depth);
        let stages = (0..=depth)
            .map(|s| vec![[0.0; 2]; (margin >> s) * 2 + 1])
            .collect();
        Self {
            hop: (rate as usize + 25) / 50,
            margin,
            upper: upper as f32,
            bands,
            stages,
            work: Vec::new(),
        }
    }

    pub fn measure(&mut self, pcm: &[Frame], center: usize) -> Column {
        let source = &mut self.stages[0];
        let start = center.saturating_sub(self.margin).min(pcm.len());
        let end = center.saturating_add(self.margin + 1).min(pcm.len());
        let offset = self.margin.saturating_sub(center);
        source[..offset].fill([0.0; 2]);
        source[offset..offset + end - start].copy_from_slice(&pcm[start..end]);
        source[offset + end - start..].fill([0.0; 2]);
        let power = power(
            source[self.margin..self.margin + self.hop]
                .iter()
                .map(|s| s.map(f64::from)),
        );
        for i in 1..self.stages.len() {
            let (before, after) = self.stages.split_at_mut(i);
            let input = &before[i - 1];
            let out = &mut after[0];
            // Centered half-band decimator. Keep the highest edge below
            // 1/24 of the reduced rate, far inside its flat passband.
            for (dst, taps) in out[2..].iter_mut().zip(input[1..].windows(7).step_by(2)) {
                for (ch, sample) in dst.iter_mut().enumerate() {
                    *sample = (16.0 * taps[3][ch] + 9.0 * (taps[2][ch] + taps[4][ch])
                        - (taps[0][ch] + taps[6][ch]))
                        / 32.0;
                }
            }
        }
        let bands = std::array::from_fn(|i| {
            let band = &self.bands[i];
            band.measure(&self.stages[band.stage], &mut self.work)
        });
        Column { bands, power }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn tone(rate: u32, band: usize, polarity: f32) -> Vec<Frame> {
        let hz = 25.0 * 640.0_f64.powf((band as f64 + 0.5) / 30.0);
        (0..rate)
            .map(|i| {
                let v = 0.5 * (TAU * hz * f64::from(i) / f64::from(rate)).sin() as f32;
                [v, v * polarity]
            })
            .collect()
    }

    #[test]
    fn centered_tones_are_calibrated_with_separate_stereo_and_mid_power() {
        for rate in [44_100, 48_000, 96_000] {
            let mut analyzer = Analyzer::new(rate);
            for band in [3, 14, 25] {
                let input = tone(rate, band, 1.0);
                let center = input.len() / 2;
                let a = analyzer.measure(&input, center);
                let b = analyzer.measure(&tone(rate, band, -1.0), center);
                let level = a.bands[band][0];
                assert!((level + 9.031).abs() < 0.45, "{band} at {rate}: {level}");
                assert_eq!(a.bands[band][1], level);
                assert_eq!(b.bands[band][0], level);
                assert_eq!(b.bands[band][1], -140.0);
                assert_eq!(b.power[1], 0.0);
                assert!((a.power[0] - 0.125).abs() < 0.01);
                assert!(a.bands[band + 2][0] < level - 35.0);
            }
        }
    }

    #[test]
    fn silence_and_small_rates_keep_every_band_finite_and_below_nyquist() {
        for rate in [8_000, 22_050, 32_000, 44_100, 192_000] {
            let mut analyzer = Analyzer::new(rate);
            assert_eq!(analyzer.upper, (0.475 * rate as f32).min(16_000.));
            let mut input = vec![[0.; 2]; analyzer.hop * 2];
            assert_eq!(analyzer.measure(&input, 0).bands, [[-140.; 2]; BANDS]);
            input[0] = [1., -1.];
            let column = analyzer.measure(&input, 0);
            assert!(
                column
                    .bands
                    .iter()
                    .all(|b| b[0].is_finite() && b[1] == -140.)
            );
        }
    }

    #[test]
    fn extended_tail_fills_the_valley_without_moving_the_attack() {
        let mut analyzer = Analyzer::new(48_000);
        let mut dry = tone(48_000, 16, 1.0);
        let mut wet = dry.clone();
        let hop = analyzer.hop;
        for (i, (short, long)) in dry.iter_mut().zip(&mut wet).enumerate() {
            if !(20..22).contains(&(i / hop)) && !(30..32).contains(&(i / hop)) {
                *short = [0.0; 2];
                let tail = if (22..30).contains(&(i / hop)) {
                    0.75_f32.powf(i as f32 / hop as f32 - 21.0)
                } else {
                    0.0
                };
                *long = long.map(|v| v * tail);
            }
        }
        let mut level = |pcm: &[Frame], i| analyzer.measure(pcm, i * hop).bands[16][0];
        assert!(level(&dry, 21) > -10.0);
        assert!(level(&dry, 20) > level(&dry, 19) + 20.0);
        assert!(level(&wet, 25) > level(&dry, 25) + 20.0);
        assert!(level(&wet, 23) > level(&wet, 27) + 5.0);
        assert!(level(&dry, 31) > level(&dry, 29) + 20.0);
    }
}
