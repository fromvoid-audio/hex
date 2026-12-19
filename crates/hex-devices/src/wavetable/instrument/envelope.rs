//! Voice-relative envelopes use frame counts throughout. Repeats restart the
//! attack from sustain. Note-off captures the exact instantaneous level.
use super::{ENVELOPES, PreparedWavetableInstrumentRuntime as Prepared};

#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    pub attack: u64,
    pub decay: u64,
    pub sustain: f64,
    pub release: u64,
    pub curve: f64,
    pub looping: bool,
}

impl Envelope {
    fn ramp(self, t: f64) -> f64 {
        if self.curve == 0. {
            t
        } else {
            let exponent = (self.curve.abs() * 3.).exp2();
            if self.curve > 0. {
                t.powf(exponent)
            } else {
                1. - (1. - t).powf(exponent)
            }
        }
    }
    pub fn held(self, age: u64) -> f64 {
        let cycle = self.attack.saturating_add(self.decay);
        let repeat = self.looping && cycle > 0 && age >= cycle;
        let t = if repeat { age % cycle } else { age };
        if t < self.attack {
            let from = if repeat { self.sustain } else { 0. };
            from + (1. - from) * self.ramp(t as f64 / self.attack as f64)
        } else if t < cycle {
            1. - (1. - self.sustain) * self.ramp((t - self.attack) as f64 / self.decay as f64)
        } else {
            self.sustain
        }
    }
    pub fn released(self, from: f64, elapsed: u64) -> f64 {
        if elapsed >= self.release {
            0.
        } else {
            from * (1. - self.ramp(elapsed as f64 / self.release as f64))
        }
    }
    pub(super) fn level(self, age: u64, gate: Option<u64>, start: f64) -> f64 {
        match gate {
            None => self.held(age),
            Some(g) => self.released(start, age.saturating_sub(g)),
        }
    }
}

impl Prepared {
    pub(super) fn contour(&self, index: usize) -> Envelope {
        let rate = f64::from(self.output_sample_rate);
        let val = |id| f64::from(self.mix.setting(id));
        let time = |id| (val(id) * rate).round() as u64;
        let [a, d, s, r, c, l] = ENVELOPES[index];
        Envelope {
            attack: if index == 0 {
                self.attack_frames
            } else {
                time(a)
            },
            decay: time(d),
            sustain: val(s),
            release: if index == 0 {
                self.release_frames
            } else {
                time(r)
            },
            curve: val(c),
            looping: val(l) == 1.,
        }
    }
}
