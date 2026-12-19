//! Per-stack, per-layer filter memory. Modal coefficients are cached until
//! tuning or controls change. Delay memory decimates at long comb periods.
use hex_dsp::SvfSection;
use std::f64::consts::{PI, TAU};
#[derive(Default, Copy, Clone, PartialEq)]
pub struct Filter {
    pub kind: u8,
    pub hz: f64,
    pub a: f64,
    pub b: f64,
    pub scale: bool,
}
#[derive(Clone, Copy, Default)]
struct Mode {
    re: f64,
    im: f64,
    cos: f64,
    sin: f64,
}
#[derive(Clone, Copy, Default)]
pub(super) struct State {
    svf: [SvfSection; 3],
    phases: [f64; 6],
    feedback: f64,
    hold: f64,
    clock: f64,
    delay: [[f32; 32]; 16],
    cursor: usize,
    count: usize,
    modes: [Mode; 32],
    cached: Option<Filter>,
    refresh: u8,
    kind: u8,
}
fn svf(section: &mut SvfSection, x: f64, hz: f64, rate: f64, k: f64) -> hex_dsp::SvfOutputs {
    let g = (PI * (hz / rate).clamp(0.00001, 0.46)).tan();
    section.process_outputs_precomputed(x, g, k, 1. / (1. + g * (g + k)))
}
fn morph(y: hex_dsp::SvfOutputs, m: f64) -> f64 {
    let outputs = [y.low, y.band, y.high, y.low + y.high];
    let index = ((m * 3.) as usize).min(2);
    outputs[index] + (outputs[index + 1] - outputs[index]) * (3. * m - index as f64)
}
impl State {
    pub(super) fn invalidate(&mut self) {
        self.cached = None;
        self.refresh = 0;
    }
    pub(super) fn process(&mut self, x: f64, p: Filter, rate: f64, table: &[f64; 128]) -> f64 {
        let Filter { kind, hz, a, b, .. } = p;
        if kind == 0 {
            self.kind = 0;
            return x;
        }
        if !(20.0..=20000.0).contains(&hz) || !(0.0..=1.0).contains(&a) || !(0.0..=1.0).contains(&b)
        {
            return x;
        }
        if kind != self.kind {
            *self = Self {
                kind,
                ..Self::default()
            };
        }
        let k = 2. * (1. - a) + 0.07;
        let drive = 1. + b * 12.;
        let y = match kind {
            1 | 2 => {
                let first = morph(svf(&mut self.svf[0], x, hz, rate, k), b);
                if kind == 1 {
                    first
                } else {
                    morph(svf(&mut self.svf[1], first, hz, rate, k), b)
                }
            }
            3 | 4 => {
                let c = 1. - (-TAU * hz / rate).exp();
                let input = (x * drive + 3.8 * a * (self.phases[0] - self.phases[1])).tanh();
                self.phases[0] += c * (input - self.phases[0]);
                self.phases[1] += c * (self.phases[0] - self.phases[1]);
                if kind == 3 {
                    self.phases[1]
                } else {
                    input - 2. * self.phases[0] + self.phases[1]
                }
            }
            5 => svf(&mut self.svf[0], (x * drive).clamp(-1., 1.), hz, rate, k)
                .band
                .clamp(-1., 1.),
            6 => {
                let y = svf(&mut self.svf[0], x + self.feedback, hz, rate, k).low;
                self.feedback = 0.8 * ((y * drive).tanh() - y.clamp(-1., 1.));
                y
            }
            7 => {
                if self.clock <= 0. {
                    self.hold = x;
                    self.clock += 1. + b * b * 63.;
                }
                self.clock -= 1.;
                svf(&mut self.svf[0], self.hold, hz, rate, k).low
            }
            8 => svf(&mut self.svf[0], (x * drive).clamp(-1., 1.), hz, rate, k)
                .low
                .tanh(),
            9 | 10 => {
                let width = 0.04 + 2. * b;
                let gain = if kind == 9 { 5. * a } else { -a };
                x + gain * width * svf(&mut self.svf[0], x, hz, rate, width).band
            }
            11 => {
                let mut coeff = [0.; 6];
                let mut offset = 0.;
                let mut slope = 1.;
                for (i, c) in coeff.iter_mut().enumerate() {
                    let g = (PI * (hz / rate * ((i as f64 - 2.5) * b).exp2()).min(0.46)).tan();
                    *c = (g - 1.) / (g + 1.);
                    offset = offset * *c + self.phases[i];
                    slope *= *c;
                }
                // Solve the instantaneous inverted feedback around six all-pass sections.
                let amount = a * 0.94;
                let mut y = (x - amount * offset) / (1. + amount * slope);
                for (s, c) in self.phases.iter_mut().zip(coeff) {
                    let v = c * y + *s;
                    *s = y - c * v;
                    y = v;
                }
                (x + y) * 0.5
            }
            12 => {
                if self.clock <= 0. {
                    let steps = (15. - 14. * a).exp2();
                    self.hold = (x * steps).round() / steps;
                    self.clock += (rate / hz).max(1.);
                }
                self.clock -= 1.;
                let filtered = svf(
                    &mut self.svf[0],
                    self.hold,
                    hz * 0.45,
                    rate,
                    std::f64::consts::SQRT_2,
                )
                .low;
                filtered + (self.hold - filtered) * b
            }
            13 => {
                let vowels = [
                    [800., 1150., 2900.],
                    [400., 1700., 2600.],
                    [300., 2200., 3000.],
                    [500., 850., 2500.],
                    [350., 650., 2300.],
                ];
                let i = ((b * 4.) as usize).min(3);
                let mut sum = 0.;
                for (j, s) in self.svf.iter_mut().enumerate() {
                    let f = vowels[i][j] + (vowels[i + 1][j] - vowels[i][j]) * (b * 4. - i as f64);
                    sum += svf(s, x, f * hz / 1000., rate, 0.05 + 0.45 * (1. - a)).band
                        / (1. + j as f64);
                }
                sum
            }
            14 | 15 => {
                let period = rate / hz;
                let stride = (period / 510.).ceil().max(1.) as usize;
                let lag = (period / stride as f64).clamp(1., 510.);
                let i = (self.cursor + 512 - lag as usize) % 512;
                let ring = self.delay.as_flattened_mut();
                let v = f64::from(ring[i]) * (1. - lag.fract())
                    + f64::from(ring[(i + 511) % 512]) * lag.fract();
                self.feedback += (v - self.feedback) * (1. - 0.99 * b);
                let y = x + if kind == 14 {
                    a * self.feedback
                } else {
                    -0.985 * a * self.feedback
                };
                if self.count == 0 {
                    ring[self.cursor] = if kind == 14 { x } else { y.clamp(-4., 4.) } as f32;
                    self.cursor = (self.cursor + 1) % 512;
                }
                self.count = (self.count + 1) % stride;
                y
            }
            16 | 17 => self.resonate(x, p, rate, table),
            _ => return x,
        };
        y.clamp(-4., 4.)
    }
    fn resonate(&mut self, x: f64, p: Filter, rate: f64, table: &[f64; 128]) -> f64 {
        // Limit coefficient work under audio-rate modulation to once per 32 frames.
        self.refresh = self.refresh.saturating_sub(1);
        if self.refresh == 0 && self.cached != Some(p) {
            self.refresh = 32;
            let mut notes = *table;
            if p.scale && !notes.is_sorted() {
                notes.sort_unstable_by(f64::total_cmp);
            }
            let table = &notes;
            self.cached = Some(p);
            let ratios = if p.kind == 16 {
                plate(p.b)
            } else {
                ROOTS.map(|r| r / ROOTS[0])
            };
            for (mode, ratio) in self.modes.iter_mut().zip(ratios) {
                let mut hz = p.hz * ratio;
                if p.scale {
                    let index = table.partition_point(|f| *f < hz).min(127);
                    let lo = table[index.saturating_sub(1)];
                    let hi = table[index];
                    hz = if hz * hz < lo * hi { lo } else { hi };
                }
                let damp = if p.kind == 17 { p.b * (ratio - 1.) } else { 0. };
                let decay = if hz >= rate * 0.48 {
                    0.
                } else {
                    (-(1. + damp * 8.) / (rate * (0.002 + 2. * p.a.powi(3)))).exp()
                };
                let (sin, cos) = (TAU * (hz / rate).min(0.5)).sin_cos();
                mode.sin = sin * decay;
                mode.cos = cos * decay;
            }
        }
        let mut sum = 0.;
        for mode in &mut self.modes {
            let re = mode.re * mode.cos - mode.im * mode.sin + x;
            mode.im = mode.im * mode.cos + mode.re * mode.sin;
            mode.re = re;
            sum += mode.im;
        }
        sum * 0.0125
    }
}
// Simply supported plate with aspect ratio between one and two.
fn plate(shape: f64) -> [f64; 32] {
    let aspect = (1. + shape).powi(2);
    let mut values = [0.; 128];
    for (i, v) in values.iter_mut().enumerate() {
        let a = (i % 16 + 1) as f64;
        let b = (i / 16 + 1) as f64;
        *v = (a * a + aspect * b * b) / (1. + aspect);
    }
    values.sort_unstable_by(f64::total_cmp);
    std::array::from_fn(|i| values[i])
}
// First distinct positive zeros of integer-order Bessel J, in ascending order.
const ROOTS: [f64; 32] = [
    2.4048256, 3.831706, 5.1356223, 5.5200781, 6.3801619, 7.0155867, 7.5883424, 8.4172441,
    8.6537279, 8.7714838, 9.7610231, 9.9361095, 10.1734681, 11.0647095, 11.08637, 11.6198412,
    11.7915344, 12.2250923, 12.3386042, 13.0152007, 13.3236919, 13.3543005, 13.5892902, 14.3725367,
    14.4755007, 14.7959518, 14.8212687, 14.9309177, 15.5898479, 15.7001741, 16.0377742, 16.2234662,
];
#[cfg(test)]
mod tests {
    use super::*;
    fn render(kind: u8, hz: f64, a: f64, b: f64, scale: bool) -> Vec<f64> {
        let mut state = State::default();
        let table = std::array::from_fn(|i| 440. * ((i as f64 - 69.) / 12.).exp2());
        (0..1024)
            .map(|i| {
                state.process(
                    if i == 0 {
                        0.6
                    } else if i < 4 {
                        0.06
                    } else {
                        0.
                    },
                    Filter {
                        kind,
                        hz,
                        a,
                        b,
                        scale,
                    },
                    48000.,
                    &table,
                )
            })
            .collect()
    }
    #[test]
    fn filters_shape_impulses_and_respond_to_both_axes() {
        for k in 1..=17 {
            let y = render(k, 375., 0.4, 0.5, false);
            for alt in [
                render(0, 375., 0.4, 0.5, false),
                render(k, 375., 0.8, 0.5, false),
                render(k, 375., 0.4, 0.9, false),
                render(k, 750., 0.4, 0.5, false),
            ] {
                assert!(
                    y.iter().zip(&alt).any(|(x, b)| (x - b).abs() > 1e-6),
                    "mode {k}"
                );
            }
        }
    }
    #[test]
    fn modal_banks_snap_to_project_pitches() {
        for k in [16, 17] {
            assert_ne!(
                render(k, 302., 0.9, 0.3, true),
                render(k, 302., 0.9, 0.3, false)
            );
        }
    }
    #[test]
    fn rapid_sweeps_stay_bounded_at_extreme_rates() {
        for rate in [8000., 44100., 192000., 384000.] {
            let mut state = State::default();
            for kind in 1..=17 {
                for i in 0..512 {
                    let t = (i % 64) as f64 / 63.;
                    let p = Filter {
                        kind,
                        hz: 20. * (10. * t).exp2(),
                        a: 1.,
                        b: t,
                        scale: false,
                    };
                    let x = state.process((i as f64).sin(), p, rate, &[440.; 128]);
                    assert!(x.is_finite() && x.abs() <= 4.);
                }
            }
        }
    }
    #[test]
    fn comb_echo_spacing_tracks_cutoff() {
        for k in [14, 15] {
            let y = render(k, 375., 0.8, 0., false);
            assert!(y[4..128].iter().all(|v| v.abs() < 1e-9));
            assert!(y[128].abs() > 0.05);
        }
    }
}
