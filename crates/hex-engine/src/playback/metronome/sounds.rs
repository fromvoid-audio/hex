//! Finite mono hits prepared on control. No synthesis in the callback.
use crate::Invalid;
use std::f64::consts::TAU;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MetronomeSound {
    #[default]
    Wood,
    Click,
    KickHat,
    /// An independent scene print mixed on the audible output clock.
    Custom,
}

/// Transient monitor choices. A volume of 100 preserves the original knock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetronomeSettings {
    pub sound: MetronomeSound,
    volume_percent: u16,
}

impl MetronomeSettings {
    pub const MAX_VOLUME: u16 = 400;

    pub fn new(sound: MetronomeSound, volume_percent: u16) -> Self {
        Self {
            sound,
            volume_percent: volume_percent.min(Self::MAX_VOLUME),
        }
    }

    pub fn volume_percent(self) -> u16 {
        self.volume_percent
    }

    pub fn gain(self) -> f32 {
        f32::from(self.volume_percent) / 100.0
    }
}

impl Default for MetronomeSettings {
    fn default() -> Self {
        Self::new(MetronomeSound::Wood, 100)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pulse {
    Downbeat,
    Beat,
    Offbeat,
}

#[derive(Clone, Copy)]
pub(super) enum Hit {
    Wood,
    Accent,
    Click,
    Kick,
    Hat,
}

impl MetronomeSound {
    pub(super) fn hit(self, pulse: Pulse) -> (Hit, f32) {
        let accent = matches!(pulse, Pulse::Downbeat);
        match self {
            Self::Custom => (Hit::Wood, 0.0),
            Self::Wood => (if accent { Hit::Accent } else { Hit::Wood }, 1.0),
            Self::Click => (Hit::Click, if accent { 0.18 } else { 0.12 }),
            Self::KickHat if matches!(pulse, Pulse::Offbeat) => (Hit::Hat, 0.105),
            Self::KickHat => (Hit::Kick, if accent { 0.18 } else { 0.14 }),
        }
    }
}

pub(super) struct Sounds {
    pub(super) wood: Vec<f32>,
    pub(super) accent: Vec<f32>,
    pub(super) click: Vec<f32>,
    pub(super) kick: Vec<f32>,
    pub(super) hat: Vec<f32>,
}

impl Sounds {
    pub(super) fn samples(&self, hit: Hit) -> &[f32] {
        match hit {
            Hit::Wood => &self.wood,
            Hit::Accent => &self.accent,
            Hit::Click => &self.click,
            Hit::Kick => &self.kick,
            Hit::Hat => &self.hat,
        }
    }

    pub(super) fn prepare(rate: u32) -> Result<Self, Invalid> {
        let mut seed = 0x37ad_84e1_u32;
        let mut previous = 0.0;
        Ok(Self {
            wood: prepare_hit(rate, 20, |t, tail| {
                0.10 * tail.powi(3) * (TAU * 1_000.0 * t).cos()
            })?,
            accent: prepare_hit(rate, 20, |t, tail| {
                0.16 * tail.powi(3) * (TAU * 1_500.0 * t).cos()
            })?,
            click: prepare_hit(rate, 8, |t, tail| {
                tail * tail * (0.65 * (TAU * 2_400.0 * t).cos() + 0.35 * (TAU * 3_400.0 * t).cos())
            })?,
            // Integrate an exponential pitch drop from 185 Hz to 52 Hz.
            kick: prepare_hit(rate, 115, |t, tail| {
                let cycles = 52.0 * t + 133.0 * 0.012 * (1.0 - (-t / 0.012).exp());
                tail * tail * (TAU * cycles).cos()
            })?,
            // First-difference noise gives a bright, repeatable closed hat.
            hat: prepare_hit(rate, 65, |_, tail| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = f64::from(seed) / f64::from(u32::MAX);
                let high = noise - previous;
                previous = noise;
                high * tail.powi(3)
            })?,
        })
    }
}

fn prepare_hit(
    rate: u32,
    millis: u32,
    mut sample: impl FnMut(f64, f64) -> f64,
) -> Result<Vec<f32>, Invalid> {
    let length = rate * millis / 1_000;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(length as usize)
        .map_err(|_| Invalid("metronome sample allocation refused"))?;
    for index in 0..length {
        let time = f64::from(index) / f64::from(rate);
        let tail = 1.0 - f64::from(index) / f64::from(length);
        samples.push(sample(time, tail) as f32);
    }
    Ok(samples)
}
