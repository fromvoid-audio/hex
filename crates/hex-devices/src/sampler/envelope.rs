//! Original linear ADSR law in output-frame units.
use super::{Invalid, finite_range};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Envelope {
    pub attack_seconds: f64,
    pub decay_seconds: f64,
    pub sustain: f64,
    pub release_seconds: f64,
}

pub(super) const FIRST_LOAD: Envelope = Envelope {
    attack_seconds: 0.0,
    decay_seconds: 0.1,
    sustain: 1.0,
    release_seconds: 0.05,
};

impl Default for Envelope {
    fn default() -> Self {
        Self {
            attack_seconds: 0.0,
            decay_seconds: 0.0,
            sustain: 1.0,
            release_seconds: 0.0,
        }
    }
}

/// Prepared release floor: about 2 ms at the output rate, at least one frame.
///
/// A gated note-off ramps linearly from its held level to zero over at least
/// this many frames, so the largest per-frame step at release is
/// `held / release_frames` (at most 1/96 of full scale at 48 kHz) and note-off
/// never hard-cuts. Only the prepared value changes; authored
/// `release_seconds` is kept, so saved state is unaffected. The declared
/// runtime tail and voice lifetimes follow through `release_frames()`.
pub(super) const RELEASE_FLOOR_SECONDS: f64 = 0.002;

pub(super) fn release_floor_frames(rate: u32) -> u64 {
    ((RELEASE_FLOOR_SECONDS * f64::from(rate)).round() as u64).max(1)
}

impl Envelope {
    pub(super) fn prepare(self, rate: u32) -> Result<PreparedEnvelope, Invalid> {
        self.prepare_with_v4(rate, 0.0, 0.0)
    }

    pub(super) fn prepare_with_v4(
        self,
        rate: u32,
        hold_seconds: f64,
        curve: f64,
    ) -> Result<PreparedEnvelope, Invalid> {
        if !finite_range(self.attack_seconds, 0.0, 60.0)
            || !finite_range(hold_seconds, 0.0, 60.0)
            || !finite_range(self.decay_seconds, 0.0, 60.0)
            || !finite_range(self.sustain, 0.0, 1.0)
            || !finite_range(self.release_seconds, 0.0, 60.0)
            || !finite_range(curve, -1.0, 1.0)
        {
            return Err(Invalid("sample envelope is outside its finite domain"));
        }
        let frames = |seconds: f64| (seconds * f64::from(rate)).round() as u64;
        Ok(PreparedEnvelope {
            attack: frames(self.attack_seconds),
            hold: frames(hold_seconds),
            decay: frames(self.decay_seconds),
            sustain: self.sustain,
            release: frames(self.release_seconds).max(release_floor_frames(rate)),
            curve,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PreparedEnvelope {
    attack: u64,
    hold: u64,
    decay: u64,
    sustain: f64,
    release: u64,
    curve: f64,
}

impl PreparedEnvelope {
    pub(super) const fn release_frames(self) -> u64 {
        self.release
    }

    #[inline]
    pub(super) const fn sustain_level(self) -> f64 {
        self.sustain
    }

    /// True when the envelope stays at constant `self.sustain` across every frame
    /// in `start_age..start_age + count`.
    #[inline]
    pub(super) fn is_steady_sustain(
        self,
        start_age: u64,
        count: usize,
        gate: u64,
        is_trigger: bool,
    ) -> bool {
        let Some(sustain_start) = self
            .attack
            .checked_add(self.hold)
            .and_then(|v| v.checked_add(self.decay))
        else {
            return false;
        };
        if start_age < sustain_start {
            return false;
        }
        if is_trigger || count == 0 {
            return true;
        }
        start_age
            .checked_add((count - 1) as u64)
            .is_some_and(|last_age| last_age < gate)
    }

    pub(super) fn clamp_release_frames(mut self, max_frames: u64) -> Self {
        self.release = self.release.min(max_frames.max(1));
        self
    }

    pub(super) fn held(self, age: u64) -> f64 {
        if age < self.attack {
            let t = age as f64 / self.attack as f64;
            return if self.curve == 0.0 {
                t
            } else {
                t.powf(2.0_f64.powf(-self.curve * 2.0))
            };
        }
        let age = age - self.attack;
        if age < self.hold {
            return 1.0;
        }
        let age = age - self.hold;
        if age < self.decay {
            let t = age as f64 / self.decay as f64;
            return if self.curve == 0.0 {
                1.0 + (self.sustain - 1.0) * t
            } else {
                let rem = (1.0 - t).powf(2.0_f64.powf(self.curve * 2.0));
                self.sustain + (1.0 - self.sustain) * rem
            };
        }
        self.sustain
    }

    pub(super) fn sample(self, age: u64, gate: u64) -> f64 {
        self.sample_with_release_level(age, gate, None)
    }

    #[inline]
    pub(super) fn sample_with_release_level(
        self,
        age: u64,
        gate: u64,
        released_level: Option<f64>,
    ) -> f64 {
        if age < gate {
            return self.held(age);
        }
        let release_age = age - gate;
        if release_age >= self.release {
            return 0.0;
        }
        let start_level = released_level.unwrap_or_else(|| self.held(gate));
        let rem = 1.0 - release_age as f64 / self.release as f64;
        if self.curve == 0.0 {
            start_level * rem
        } else {
            start_level * rem.powf(2.0_f64.powf(self.curve * 2.0))
        }
    }
}
