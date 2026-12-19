//! Per-note contours and modulation. LFO phase is in cycles, envelope times
//! in frames. Both processors run in order, preserving the unprocessed tap.
use std::f64::consts::TAU;

#[derive(Clone, Copy)]
pub struct Envelope {
    pub decay: u32,
    pub sustain: f64,
    pub slopes: [f64; 3],
    pub mode: u8,
    pub levels: [f64; 3],
}
impl Default for Envelope {
    fn default() -> Self {
        Self {
            decay: 0,
            sustain: 1.,
            slopes: [0.; 3],
            mode: 0,
            levels: [0., 1., 0.],
        }
    }
}
fn segment(a: f64, b: f64, t: u64, len: u64, slope: f64) -> f64 {
    if t >= len {
        return b;
    }
    let x = t as f64 / len as f64;
    let x = if slope == 0. {
        x
    } else {
        x.powf((slope * 4.).exp2())
    };
    a + (b - a) * x
}
impl Envelope {
    pub(super) fn at(self, age: u64, off: Option<u64>, attack: u32, release: u32) -> f64 {
        let [initial, peak, end] = self.levels;
        let [a, d, r] = [attack, self.decay, release].map(u64::from);
        let [up, down, tail] = self.slopes;
        let mut t = off.unwrap_or(age);
        let ad = a + d;
        match self.mode {
            1 => {
                let middle = (peak + end) * 0.5;
                return if age < a {
                    segment(initial, peak, age, a, up)
                } else if age < ad {
                    segment(peak, middle, age - a, d, down)
                } else {
                    segment(middle, end, age - ad, r, tail)
                };
            }
            2 => t %= (ad + r).max(1),
            3 => t %= ad.max(1),
            _ => {}
        }
        let held = if t < a {
            segment(initial, peak, t, a, up)
        } else if t < ad {
            segment(peak, self.sustain, t - a, d, down)
        } else if self.mode == 2 {
            segment(self.sustain, end, t - ad, r, tail)
        } else {
            self.sustain
        };
        if let Some(at) = off {
            segment(held, end, age - at, r, tail)
        } else {
            held
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct Lfo {
    pub shape: u8,
    pub hz: f64,
    pub beats: f64,
    pub offset: f64,
    pub restart: bool,
}
impl Lfo {
    pub(super) fn step(self, rate: f64, bps: f64) -> f64 {
        if self.beats > 0. {
            bps / self.beats / rate
        } else {
            self.hz / rate
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct Motion {
    pub amp: Envelope,
    pub modulation: Envelope,
    pub attack: u32,
    pub release: u32,
    pub lfos: [Lfo; 2],
    pub macros: [f64; 2],
    pub fx: [(u8, f64); 2],
    pub depths: [f64; 4],
}
pub(super) fn noise(k: u64) -> f64 {
    let x = (k ^ 0x8723da47).wrapping_mul(0x9e3779b97f4a7c15);
    let z = (x ^ (x >> 31)).wrapping_mul(0xbf58476d1ce4e5b9);
    (z >> 32) as f64 / 2147483648. - 1.
}
fn classic(shape: u8, t: f64) -> f64 {
    let x = t.fract();
    match shape {
        0 => (x * TAU).sin(),
        1 => 1. - 4. * (x - 0.5).abs(),
        2 => 2. * x - 1.,
        3 => 1. - 2. * x,
        4 => {
            if x < 0.5 {
                1.
            } else {
                -1.
            }
        }
        _ => noise(t as u64),
    }
}
fn generator(shape: u8, t: f64, [a, b]: [f64; 2]) -> f64 {
    let x = t.fract();
    let steps = 2. + (a * 30.).round();
    let i = (x * steps).floor();
    match shape {
        0 => {
            let y = if x < 0.05 + 0.9 * b { 1. } else { -1. };
            let u = classic(0, t);
            let v = classic(2, t);
            if a < 0.5 {
                u + (v - u) * a * 2.
            } else {
                v + (y - v) * (2. * a - 1.)
            }
        }
        1 => {
            let crest = 0.01 + 0.98 * b;
            let ramp = if x < crest {
                x / crest
            } else {
                (1. - x) / (1. - crest)
            };
            2. * ramp.powf((a * 6. - 3.).exp2()) - 1.
        }
        2 => {
            let p = t * steps;
            let k = p as u64;
            let f = p.fract();
            noise(k) + (noise(k + 1) - noise(k)) * f.powf(1. + 6. * b)
        }
        3 => {
            if i % 2. == 0. {
                1. - 2. * b * (x * steps).fract()
            } else {
                -1. + 2. * b * (x * steps).fract()
            }
        }
        4 => {
            let pulses = (1. + b * (steps - 1.)).round();
            if (i * pulses) % steps < pulses && (x * steps).fract() < 0.5 {
                1.
            } else {
                -1.
            }
        }
        _ => (TAU * steps * x).sin() * (1. - b + b * (TAU * x).sin().abs()),
    }
}
#[derive(Clone, Copy, Default)]
struct Processor {
    last: f64,
    value: f64,
    index: Option<u64>,
}
impl Processor {
    fn apply(&mut self, (kind, m): (u8, f64), x: f64, phase: f64, time: f64, rate: f64) -> f64 {
        let units = 2. * m - 1.;
        let rising = x > 0. && self.last <= 0.;
        let y = match kind {
            1 => x + units,
            2 => x * units,
            3 => {
                if x > units {
                    x
                } else {
                    0.
                }
            }
            4 => 2. * ((x + 1.) * 0.5).powf((4. * units).exp2()) - 1.,
            5 => x.signum() * x.abs().powf((4. * units).exp2()),
            6 => x + (1. - x) * m * 0.5,
            7 => {
                let n = 1. + (31. * (1. - m)).round();
                (x * n).round() / n
            }
            8 | 9 | 18 => {
                let k = if kind == 9 {
                    (time * (0.1 + 60. * m)) as u64
                } else {
                    (phase * (1. + (31. * m).round())) as u64
                };
                if self.index != Some(k) {
                    self.index = Some(k);
                    if kind == 18 { noise(k) * x } else { x }
                } else {
                    self.value
                }
            }
            10 => x.clamp(m - 1., 1. - m),
            11 | 12 => {
                let fade = (time / (0.001 + 10. * m * m)).min(1.);
                x * if kind == 11 { fade } else { 1. - fade }
            }
            13..=15 => {
                let delta = 1. / (1. + rate * m * m);
                let up = if kind == 13 { 2. } else { delta };
                let down = if kind == 14 { 2. } else { delta };
                self.value + (x - self.value).clamp(-down, up)
            }
            16 => {
                if rising {
                    1.
                } else {
                    (self.value - 1. / (1. + rate * m)).max(0.)
                }
            }
            17 => {
                if x >= units {
                    1.
                } else {
                    -1.
                }
            }
            _ => x,
        };
        self.last = x;
        self.value = y.clamp(-1., 1.);
        self.value
    }
}
#[derive(Clone, Copy, Default)]
pub(super) struct State {
    phase: [f64; 2],
    restarted: [bool; 2],
    processors: [Processor; 2],
}
impl State {
    pub(super) fn tick(
        &mut self,
        p: &Motion,
        age: u64,
        off: Option<u64>,
        free: [f64; 2],
        rate: f64,
        bps: f64,
    ) -> [f64; 4] {
        let mut t = [0.; 2];
        for (i, lfo) in p.lfos.iter().enumerate() {
            if (age == 0 || self.restarted[i]) && !lfo.restart {
                self.phase[i] = free[i];
            }
            self.restarted[i] = lfo.restart;
            t[i] = lfo.offset + self.phase[i];
            self.phase[i] += lfo.step(rate, bps);
        }
        let raw = generator(p.lfos[0].shape, t[0], p.macros);
        let mut wet = raw;
        for (fx, setting) in self.processors.iter_mut().zip(p.fx) {
            wet = fx.apply(setting, wet, t[0], age as f64 / rate, rate);
        }
        [
            p.modulation.at(age, off, p.attack, p.release),
            raw,
            wet,
            classic(p.lfos[1].shape, t[1]),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trigger_finishes_after_short_gate_and_loops_release_from_current_level() {
        let mut env = Envelope {
            mode: 1,
            decay: 4,
            sustain: 0.3,
            ..Default::default()
        };
        assert_eq!(env.at(4, Some(1), 4, 2), 1.);
        assert_eq!(env.at(10, None, 4, 2), 0.);
        for (mode, period) in [(2, 10), (3, 8)] {
            env.mode = mode;
            assert_eq!(env.at(period + 2, None, 4, 2), 0.5);
            assert_eq!(env.at(period + 3, Some(period + 2), 4, 2), 0.25);
            assert_eq!(env.at(period + 4, Some(period + 2), 4, 2), 0.);
        }
    }
    #[test]
    fn synced_rate_offset_retrigger_and_free_phase_are_distinct() {
        let mut p = Motion::default();
        p.lfos[1] = Lfo {
            beats: 1.,
            offset: 0.25,
            restart: true,
            ..Default::default()
        };
        let mut s = State::default();
        for age in 0..=2 {
            let y = s.tick(&p, age, None, [0., 0.5], 8., 2.)[3];
            assert!((y - (1. - age as f64)).abs() < 1e-10);
        }
        p.lfos[1].restart = false;
        assert_eq!(s.tick(&p, 3, None, [0., 0.5], 8., 2.)[3], -1.);
    }
    #[test]
    fn processors_change_the_wet_tap_and_preserve_the_dry_tap() {
        let render = |fx| {
            let mut state = State::default();
            let mut p = Motion {
                fx,
                ..Default::default()
            };
            p.lfos[0].hz = 3.;
            (0..512)
                .map(|i| {
                    let [_, dry, wet, _] =
                        state.tick(&p, i, None, [i as f64 * 3. / 256., 0.], 256., 2.);
                    assert!((dry - (i as f64 * 3. / 256. * TAU).sin()).abs() < 1e-10);
                    assert!(wet.abs() <= 1.);
                    wet
                })
                .collect::<Vec<_>>()
        };
        let bypass = (0, 0.);
        let dry = render([bypass; 2]);
        for kind in 1..=18 {
            let wet = render([(kind, 0.73), bypass]);
            assert!(
                wet.iter().zip(&dry).any(|(x, y)| (x - y).abs() > 1e-4),
                "fx {kind}"
            );
        }
        assert_ne!(
            render([(1, 0.75), (10, 0.6)]),
            render([(10, 0.6), (1, 0.75)])
        );
    }

    #[test]
    fn every_wave_moves_at_default_macro_positions() {
        for shape in 0..6 {
            let moving = |wave: &dyn Fn(f64) -> f64| {
                (1..128).any(|i| (wave(i as f64 / 32.) - wave(0.)).abs() > 0.01)
            };
            assert!(
                moving(&|t| generator(shape, t, [0., 0.5])),
                "generator {shape}"
            );
            assert!(moving(&|t| classic(shape, t)), "classic {shape}");
        }
    }
}
