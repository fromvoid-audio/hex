//! A mode is a damped rotation of two quadratures. The second body
//! exchanges energy with the first through an orthogonal rotation, so
//! no tuning, coupling strength or block size can introduce loop gain.
use super::{MAX_DECAY, PI, Settings, TAU};

mod preview;
pub use preview::{ModeResponse, strike_response};

const SECONDARY_GAIN: f64 = 0.65;
const MODES: usize = 16;
const MEMBRANE: [f64; MODES] = [
    1., 1.5933, 2.1355, 2.2954, 2.6531, 2.9173, 3.1555, 3.5001, 3.5985, 3.6526, 4.0589, 4.2304,
    4.3761, 4.601, 4.8319, 5.015,
];
const PLATE: [(u8, u8); MODES] = [
    (1, 1),
    (2, 1),
    (1, 2),
    (2, 2),
    (3, 1),
    (1, 3),
    (3, 2),
    (2, 3),
    (4, 1),
    (1, 4),
    (3, 3),
    (4, 2),
    (2, 4),
    (4, 3),
    (3, 4),
    (5, 1),
];

/// Frequency relative to the fundamental, shared with the modal display.
pub fn partial_ratio(p: &Settings, index: usize) -> Option<f64> {
    if index >= MODES {
        return None;
    }
    let n = (index + 1) as f64;
    let shape = f64::from(p.geometry);
    let material = f64::from(p.material);
    let ratio = match p.body {
        // Flexural modes of a free bar, with a variable end correction.
        0 => ((n + 0.35 + 0.3 * shape) / (1.35 + 0.3 * shape)).powi(2),
        // A relieved bar has a deliberately tuned second bending mode.
        1 => match index {
            0 => 1.,
            1 => 3. + 2. * shape,
            _ => (n - 0.1).powi(2) * (1. + 0.25 * shape),
        },
        2 => {
            let stiffness = 0.005 * material * shape;
            n * ((1. + stiffness * n * n) / (1. + stiffness)).sqrt()
        }
        3 => MEMBRANE[index] * (1. + 0.08 * (shape - 0.5) * (n - 1.) / n),
        4 => {
            let (x, y) = PLATE[index];
            let aspect = (0.5 + 1.5 * shape).powi(2);
            (f64::from(x).powi(2) + aspect * f64::from(y).powi(2)) / (1. + aspect)
        }
        // Continuously open the far end of a stopped bore. A wider
        // radius lowers the upper modes by increasing the end correction.
        5 => (n + (n - 1.) * (1. - shape)) / (1. + 0.003 * material * (n - 1.)),
        _ => n / (1. + 0.002 * material * (0.25 + 1.5 * shape) * (n - 1.)),
    };
    Some(ratio.powf(1. + 0.16 * f64::from(p.dispersion)))
}

#[derive(Clone, Copy, Debug, Default)]
struct Wave {
    x: f64,
    y: f64,
}
impl Wave {
    #[inline]
    fn rotate(&mut self, rotor: Self) {
        let x = self.x * rotor.x - self.y * rotor.y;
        self.y = hex_dsp::flush_quiet(self.x * rotor.y + self.y * rotor.x);
        self.x = hex_dsp::flush_quiet(x);
    }
    fn rotor(hz: f64, rate: f64, decay: f64) -> Self {
        if hz >= rate * 0.49 {
            return Self::default();
        }
        let (s, c) = (TAU * hz / rate).sin_cos();
        // 60 dB of amplitude loss over the specified decay time.
        let attenuation = (-std::f64::consts::LN_10 * 3. / (rate * decay)).exp();
        Self {
            x: c * attenuation,
            y: s * attenuation,
        }
    }
    fn scale(&mut self, factor: f64) {
        self.x *= factor;
        self.y *= factor;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Mode {
    primary: Wave,
    secondary: Wave,
    a: Wave,
    b: Wave,
    excitation: f64,
    pickup: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Bank {
    modes: [Mode; MODES],
    count: usize,
    exchange: Wave,
}

impl Bank {
    pub(super) fn tune(&mut self, p: &Settings, hz: f64, rate: f64, channel: usize) {
        let count = match p.quality {
            0 => 4,
            1 => 8,
            _ => 16,
        };
        if count < self.count {
            self.modes[count..self.count].fill(Mode::default());
        }
        self.count = count;
        let second = 2f64.powf(f64::from(p.interval) / 12.);
        let (s, c) = (TAU * 32. * f64::from(p.coupling).powi(2) / rate).sin_cos();
        self.exchange = Wave { x: c, y: s };
        let position = (f64::from(p.pickup) + (channel as f64 - 0.5) * f64::from(p.width) * 0.065)
            .clamp(0.005, 0.995);
        for (i, m) in self.modes[..count].iter_mut().enumerate() {
            let ratio = partial_ratio(p, i).unwrap_or(1.);
            let freq = ratio * hz;
            let order = 1. + i as f64;
            let slope = match p.body {
                5 | 6 => 0.1 + 0.35 * (1. - f64::from(p.material)),
                _ => 0.015 + 0.45 * f64::from(p.material),
            };
            let decay = f64::from(p.decay).clamp(0.02, MAX_DECAY) / (1. + slope * (ratio - 1.));
            m.a = Wave::rotor(freq, rate, decay);
            m.b = Wave::rotor(freq * second, rate, decay * 0.93);
            if p.coupling == 0. {
                m.secondary = Wave::default();
            }
            let spatial = match p.body {
                4 => f64::from(PLATE[i].0),
                5 => ratio,
                _ => order,
            };
            let bore = if p.body == 6 {
                0.65 + 0.7 * f64::from(p.geometry)
            } else {
                1.
            };
            let strike = (PI * spatial * f64::from(p.strike)).sin();
            let rolloff = ratio.powf(0.9 * f64::from(p.brightness) - 1.12);
            let nyquist_fade = ((0.49 - freq / rate) * 25.).clamp(0., 1.);
            m.excitation = 0.026 * strike * rolloff * bore * nyquist_fade;
            m.pickup = (PI * position * spatial).sin();
        }
    }

    pub(super) fn damp(&mut self, gain: f64) {
        for m in &mut self.modes[..self.count] {
            m.primary.scale(gain);
            m.secondary.scale(gain);
        }
    }

    pub(super) fn step(&mut self, drive: f64) -> f64 {
        let mut out = 0.;
        let coupled = self.exchange.y != 0.;
        for m in &mut self.modes[..self.count] {
            m.primary.x += drive * m.excitation;
            m.primary.rotate(m.a);
            if coupled {
                m.secondary.rotate(m.b);
                let a = m.primary;
                let b = m.secondary;
                let Wave { x: c, y: s } = self.exchange;
                m.primary = Wave {
                    x: c * a.x - s * b.x,
                    y: c * a.y - s * b.y,
                };
                m.secondary = Wave {
                    x: s * a.x + c * b.x,
                    y: s * a.y + c * b.y,
                };
            }
            out += (m.primary.y + SECONDARY_GAIN * m.secondary.y) * m.pickup;
        }
        out
    }
}
