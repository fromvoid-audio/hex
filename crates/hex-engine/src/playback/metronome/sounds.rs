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
    /// Low on each meter beat and high halfway to the next beat.
    LowHigh,
    Pattern(MetronomePattern),
}

/// Two independent step masks, with the first step in the least significant bit.
/// The active steps divide the full cycle evenly. Shortening it keeps hidden notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetronomePattern {
    bars: u8,
    steps: u8,
    pub low: u16,
    pub high: u16,
}

impl MetronomePattern {
    pub const MAX_BARS: u8 = 4;
    pub const MAX_STEPS: u8 = 16;

    pub fn new(bars: u8, steps: u8, low: u16, high: u16) -> Self {
        Self {
            bars: bars.clamp(1, Self::MAX_BARS),
            steps: steps.clamp(1, Self::MAX_STEPS),
            low,
            high,
        }
    }

    pub fn bars(self) -> u8 {
        self.bars
    }

    pub fn steps(self) -> u8 {
        self.steps
    }
}

impl Default for MetronomePattern {
    fn default() -> Self {
        Self::new(1, 16, 0x1111, 0x4444)
    }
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
pub(super) enum Hit {
    Wood,
    Accent,
    Click,
    Kick,
    Hat,
    Low,
    High,
    Both,
}

impl MetronomeSound {
    pub(super) fn hit(self, index: u16) -> Option<(Hit, f32)> {
        let accent = index == 0;
        Some(match self {
            Self::Custom => return None,
            Self::Wood => (if accent { Hit::Accent } else { Hit::Wood }, 1.0),
            Self::Click => (Hit::Click, if accent { 0.18 } else { 0.12 }),
            Self::KickHat if index % 2 == 1 => (Hit::Hat, 0.105),
            Self::KickHat => (Hit::Kick, if accent { 0.18 } else { 0.14 }),
            Self::LowHigh if index % 2 == 1 => (Hit::High, 1.0),
            Self::LowHigh => (Hit::Low, 1.0),
            Self::Pattern(pattern) => {
                let bit = 1u16.checked_shl(u32::from(index))?;
                let hit = match (pattern.low & bit != 0, pattern.high & bit != 0) {
                    (true, true) => Hit::Both,
                    (true, false) => Hit::Low,
                    (false, true) => Hit::High,
                    (false, false) => return None,
                };
                (hit, 1.0)
            }
        })
    }
}

pub(super) struct Sounds {
    pub(super) wood: Vec<f32>,
    pub(super) accent: Vec<f32>,
    pub(super) click: Vec<f32>,
    pub(super) kick: Vec<f32>,
    pub(super) hat: Vec<f32>,
    pub(super) low: Vec<f32>,
    pub(super) high: Vec<f32>,
    pub(super) both: Vec<f32>,
}

impl Sounds {
    pub(super) fn samples(&self, hit: Hit) -> &[f32] {
        match hit {
            Hit::Wood => &self.wood,
            Hit::Accent => &self.accent,
            Hit::Click => &self.click,
            Hit::Kick => &self.kick,
            Hit::Hat => &self.hat,
            Hit::Low => &self.low,
            Hit::High => &self.high,
            Hit::Both => &self.both,
        }
    }

    pub(super) fn prepare(rate: u32) -> Result<Self, Invalid> {
        let mut seed = 0x37ad_84e1_u32;
        let mut previous = 0.0;
        // A short midrange knock and a higher, faster-decaying tick. The second
        // partial gives each attack definition without a low-frequency tail.
        let low = |t: f64, tail: f64| {
            0.18 * tail.powi(2)
                * (0.72 * (TAU * 810.0 * t).cos() + 0.28 * (TAU * 1_940.0 * t).cos())
        };
        let high = |t: f64, tail: f64| {
            0.15 * tail.powi(4)
                * (0.70 * (TAU * 2_550.0 * t).cos() + 0.30 * (TAU * 3_580.0 * t).cos())
        };
        Ok(Self {
            low: prepare_hit(rate, 18, low)?,
            high: prepare_hit(rate, 18, high)?,
            // A stacked step uses the same single-voice callback as every other hit.
            both: prepare_hit(rate, 18, |t, tail| low(t, tail) + high(t, tail))?,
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
