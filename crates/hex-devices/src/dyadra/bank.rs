//! Original macro algorithms. Each oscillator uses four auxiliary phase
//! accumulators and bounded scalar noise/filter history. No sample assets.
use super::{TAU, blep, morph};
use hex_lattice::TuningTable;

macro_rules! models {
 ($($kind:ident => ($label:literal,$x:literal,$y:literal)),+ $(,)?)=>{
 #[derive(Clone,Copy,Debug,PartialEq,Eq)]
 pub enum Algorithm {$($kind),+}
 pub const LABELS:&[&str]=&["morph","dual",$($label),+];
 pub const MACROS:&[(&str,&str)]=&[("shape","width"),("shape","detune"),$(($x,$y)),+];
 pub const ALGORITHMS:&[Algorithm]=&[$(Algorithm::$kind),+];
 };
}
models! {
 Rough=>("fray","shape","roughness"),
 Sync=>("pulse sync","master","slave"),
 Fifth=>("fifth","blend","width"),
 Sub=>("undertow","tone","sub"),
 Sines=>("sine flock","motion","spacing"),
 Triangles=>("triangle flock","motion","spacing"),
 Saws=>("saw flock","motion","spacing"),
 Pulses=>("pulse flock","motion","spacing"),
 Harmonic=>("harmonic fm","depth","ratio"),
 Fold=>("fold fm","depth","fold"),
 Feedback=>("squelch","depth","feedback"),
 Fm=>("free fm","depth","ratio"),
 Chip=>("chip","tone","rate"),
 Endless=>("helix","drift","width"),
 Pluck=>("tine","decay","tone"),
 Burst=>("overclock","pitch","envelope"),
 Loop=>("noise loop","rate","fade"),
 Band=>("noise band","center","width"),
 Grit=>("bit crush","clock","divisions"),
 Crackle=>("embers","density","intensity"),
 Rain=>("rain","tone","rate"),
 Bubbles=>("bubbles","density","scatter"),
 Chord=>("chord","shape","inversion"),
}
#[derive(Clone, Copy)]
pub(super) struct Scale<'a> {
    pub tuning: &'a TuningTable,
    pub key: u8,
    pub mode: u8,
    pub root: u8,
}
impl Scale<'_> {
    pub fn ratio(self, steps: usize) -> f64 {
        let root = usize::from(self.key);
        let table = self.tuning.frequencies();
        let mut key = root + steps;
        let notes = super::voices::scale_notes(self.mode);
        if !notes.is_empty() {
            while key > root
                && !notes.contains(&((key as i16 - i16::from(self.root)).rem_euclid(12)))
            {
                key -= 1;
            }
        }
        table.get(key).map_or(0., |hz| hz / table[root])
    }
}
#[derive(Default, Clone, Copy)]
pub(super) struct Bank {
    phases: [f64; 4],
    clock: f64,
    seed: u32,
    low: f64,
    band: f64,
    env: f64,
    value: f64,
    last: Option<Algorithm>,
}
fn sine(p: f64) -> f64 {
    (TAU * p).sin()
}
fn random(mut n: u32) -> f64 {
    n ^= n >> 16;
    n = n.wrapping_mul(0x7feb352d);
    n ^= n >> 15;
    n = n.wrapping_mul(0x846ca68b);
    n ^= n >> 16;
    f64::from(n) * 2. / f64::from(u32::MAX) - 1.
}
fn tick(phase: &mut f64, step: f64) -> f64 {
    let old = *phase;
    *phase = (old + step).fract();
    old
}
fn pulse(phase: f64, step: f64, width: f64) -> f64 {
    if !(step > 0. && step < 0.5) {
        return 0.;
    }
    let sign = if phase < width { 1. } else { -1. };
    sign + blep(phase, step) - blep((phase - width).rem_euclid(1.), step)
}
#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub step: f64,
    pub rate: f64,
    pub phase: f64,
    pub scale: Option<Scale<'a>>,
}
impl Bank {
    fn ensemble(&mut self, kind: Algorithm, x: f64, y: f64, input: Input<'_>) -> f64 {
        use Algorithm::*;
        let Input {
            step, rate, scale, ..
        } = input;
        let t = tick(&mut self.clock, (0.1 + 4. * x) / rate);
        let mut sum = 0.;
        let mut weight = 0.;
        let shape = match kind {
            Sines => 0.,
            Triangles => 1. / 3.,
            Pulses => 1.,
            _ => 2. / 3.,
        };
        let chords = [
            [0, 4, 7, 12],
            [0, 3, 7, 10],
            [0, 5, 7, 12],
            [0, 4, 7, 11],
            [0, 3, 6, 9],
            [0, 7, 14, 21],
        ];
        for i in 0..4 {
            let (interval, level) = if kind == Chord {
                let group = (x * 5.).round() as usize;
                let raised = usize::from(i < (y * 3.).round() as usize);
                let semis = chords[group][i] + 12 * raised;
                let degree = [
                    [0, 2, 4, 7],
                    [0, 2, 4, 6],
                    [0, 3, 4, 7],
                    [0, 2, 4, 8],
                    [0, 1, 3, 5],
                    [0, 4, 8, 12],
                ][group][i]
                    + 7 * raised;
                (
                    scale.map_or_else(|| (semis as f64 / 12.).exp2(), |s| s.ratio(degree)),
                    1.,
                )
            } else {
                let detune = (i as f64 - 1.5) * 0.0015 + x * 0.012 * sine(t + i as f64 * 0.23);
                let span = [0, 7, 12, 16][i];
                let ratio =
                    scale.map_or_else(|| (span as f64 / 12.).exp2(), |s| s.ratio([0, 4, 7, 9][i]));
                (
                    ratio * (1. + detune),
                    if i == 0 {
                        1.
                    } else {
                        (y * 3. - (i - 1) as f64).clamp(0., 1.)
                    },
                )
            };
            let delta = step * interval;
            if delta > 0. && delta < 0.5 {
                sum += level * morph(tick(&mut self.phases[i], delta), delta, shape, 0.5);
                weight += level;
            }
        }
        sum / weight.max(1.)
    }
    fn droplets(&mut self, kind: Algorithm, x: f64, y: f64, input: Input<'_>, noise: f64) -> f64 {
        use Algorithm::*;
        let density = if kind == Rain { y } else { x };
        let chance = (8. + density * density * 1200.) / input.rate;
        if self.seed == 1 || noise < 2. * chance - 1. {
            self.env = 1.;
            self.value = random(self.seed.wrapping_add(7123));
            self.phases[0] = 0.;
        }
        let decay = match kind {
            Crackle => 0.0004 + 0.006 * y,
            Rain => 0.003 + 0.04 * x,
            _ => 0.035,
        };
        self.env *= (-1. / (input.rate * decay)).exp();
        if kind == Crackle {
            return self.env * (noise * (1. - y) + self.value * y);
        }
        let ratio = if kind == Rain {
            1. + 0.5 * self.value
        } else {
            (self.value * y * 2.).exp2() * (1.9 - self.env)
        };
        let p = tick(&mut self.phases[0], (input.step * ratio).min(0.49));
        if kind == Rain {
            self.low += 0.08 * (noise - self.low);
            self.env * (x * sine(p) + (1. - x) * noise) + 0.25 * self.low
        } else {
            self.env * sine(p)
        }
    }
    pub fn sample(&mut self, kind: Algorithm, x: f64, y: f64, input: Input<'_>) -> f64 {
        use Algorithm::*;
        if self.last != Some(kind) {
            *self = Self {
                last: Some(kind),
                env: 1.,
                ..Self::default()
            };
        }
        let Input {
            step,
            rate,
            phase: p,
            scale,
        } = input;
        self.seed = self.seed.wrapping_add(1);
        let noise = random(self.seed);
        let out = match kind {
            Rough => morph(p, step, x, 0.5) * (1. + noise * y) * 0.5,
            Sync => {
                let a = step * (1. + 3. * x);
                let b = step * (1. + 11. * y);
                let master = tick(&mut self.phases[0], a);
                let slave = tick(&mut self.phases[1], b);
                if self.phases[0] < master {
                    self.phases[1] = 0.;
                }
                0.4 * pulse(master, a, 0.5) + 0.6 * pulse(slave, b, 0.5)
            }
            Fifth => {
                let width = 0.1 + 0.8 * y;
                let d = step * 1.5;
                (1. - x) * pulse(p, step, width) + x * pulse(tick(&mut self.phases[0], d), d, width)
            }
            Sub => {
                ((1. - x) * sine(p)
                    + x * pulse(p, step, 0.5)
                    + y * sine(tick(&mut self.phases[0], step * 0.5)))
                    / (1. + y)
            }
            Sines | Triangles | Saws | Pulses | Chord => self.ensemble(kind, x, y, input),
            Harmonic | Fm | Fold | Feedback => {
                let ratio = match kind {
                    Harmonic => 1. + (15. * y).round(),
                    Fm => 0.25 * (64_f64).powf(y),
                    Fold => 2.,
                    _ => 1.,
                };
                let modulator = sine(tick(&mut self.phases[0], step * ratio));
                let fb = if kind == Feedback {
                    self.value * y * 0.7
                } else {
                    0.
                };
                let carrier = sine(p + x * modulator + fb);
                self.value = carrier;
                if kind == Fold {
                    (carrier * (1. + 8. * y)).sin()
                } else {
                    carrier
                }
            }
            Chip => {
                let t = tick(&mut self.clock, (1. + 62. * y) / rate);
                let n = if t < 0.5 {
                    0
                } else {
                    (x * 12.).round() as usize
                };
                let d = step * scale.map_or_else(|| (n as f64 / 12.).exp2(), |s| s.ratio(n));
                if !(d > 0. && d < 0.5) {
                    return 0.;
                }
                pulse(tick(&mut self.phases[0], d), d, 0.5 - 0.44 * x)
            }
            Endless => {
                let t = self.clock;
                self.clock = (t + (x - 0.5) * 4. / rate).rem_euclid(1.);
                let mut sum = 0.;
                for i in 0..4 {
                    let pos = (t + 0.25 * i as f64).fract();
                    let d = step * ((pos - 0.5) * 4.).exp2();
                    let amp = (std::f64::consts::PI * pos).sin().powf(1. + 10. * (1. - y));
                    sum += amp * sine(tick(&mut self.phases[i], d));
                }
                sum * 0.4
            }
            Pluck => {
                self.env *= (-1. / (rate * (0.003 + 2. * x * x))).exp();
                self.env
                    * sine(p + 0.36 * y * self.env * sine(tick(&mut self.phases[0], step * 3.71)))
            }
            Burst => {
                let cycle = tick(&mut self.clock, step * 0.25);
                let d = step * (1. + 8. * x);
                sine(tick(&mut self.phases[0], d)) * (-cycle * y * 12.).exp()
            }
            Loop => {
                let period = (rate * 0.1 * (1. - x).powi(3)) as u32 + 2;
                if period == 2 {
                    return noise;
                }
                let index = self.seed % period;
                let window = (std::f64::consts::PI * f64::from(index) / f64::from(period)).sin();
                random(index) * (1. - y + y * window)
            }
            Band => {
                let g = (std::f64::consts::PI * (step * (8. * x - 4.).exp2()).min(0.45)).tan();
                let damping = 0.04 + 1.9 * y;
                let band = (self.band + g * (noise - self.low)) / (1. + g * (g + damping));
                let low = self.low + g * band;
                self.band = 2. * band - self.band;
                self.low = 2. * low - self.low;
                band
            }
            Grit => {
                let subdivisions = 1_u32 << (6. - 6. * y).round() as u32;
                let d = step * (1. + 31. * x) / f64::from(subdivisions);
                let t = tick(&mut self.clock, d);
                0.5 * pulse(t, d, 0.5)
                    + 0.5
                        * pulse(
                            (t * f64::from(subdivisions)).fract(),
                            d * f64::from(subdivisions),
                            0.5,
                        )
            }
            Crackle | Rain | Bubbles => self.droplets(kind, x, y, input, noise),
        };
        out.clamp(-1., 1.)
    }
}
