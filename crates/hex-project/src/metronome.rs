//! The metronome sound and level travel with the project. Enabling playback is transient.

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

/// Project listening settings. A volume of 100 preserves the original knock.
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
