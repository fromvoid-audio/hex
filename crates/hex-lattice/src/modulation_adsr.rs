//! Linear ADSR over the receiving instrument's aggregate note gate.
//! Attack restarts from the previous output. Release starts on the last
//! note-off sample and retains the last output as its starting value.
use crate::modulation_note_gate::GateFrame;
use hex_lattice_contract::DeviceContractError as Error;

/// Beat delays count the sum of micro-BPM across frames. No floating
/// point beat accumulation or host tempo-map lookups are needed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdsrDelay {
    Frames(u32),
    Beats {
        microbeats: u32,
        fallback_micro_bpm: u32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Delay {
    units: u64,
    fallback_micro_bpm: Option<std::num::NonZeroU32>,
}

impl Delay {
    fn new(delay: AdsrDelay, sample_rate: u32) -> Result<Self, Error> {
        match delay {
            AdsrDelay::Frames(frames) if frames <= sample_rate * 60 => Ok(Self {
                units: u64::from(frames),
                fallback_micro_bpm: None,
            }),
            AdsrDelay::Beats {
                microbeats,
                fallback_micro_bpm,
            } if (1..=64_000_000).contains(&microbeats) => Ok(Self {
                units: u64::from(sample_rate) * 60 * u64::from(microbeats),
                fallback_micro_bpm: Some(
                    std::num::NonZeroU32::new(fallback_micro_bpm)
                        .ok_or(Error::InvalidParameterValue)?,
                ),
            }),
            _ => Err(Error::InvalidParameterValue),
        }
    }

    fn advance(self, tempo: impl FnOnce() -> u32) -> u64 {
        match self.fallback_micro_bpm {
            None => 1,
            Some(fallback) => match tempo() {
                0 => u64::from(fallback.get()),
                current => u64::from(current),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Segment {
    Idle,
    Delay(u64),
    Attack { from: f32, age: u32 },
    Decay(u32),
    Sustain,
    Release { from: f32, age: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Adsr {
    delay: Delay,
    attack: u32,
    decay: u32,
    release: u32,
    sustain: f32,
    single_trigger: bool,
    segment: Segment,
    last_segment: Segment,
    level: f32,
}

impl Adsr {
    pub(crate) fn new(durations: [u32; 3], sustain: f32, single_trigger: bool) -> Self {
        let [attack, decay, release] = durations;
        Self {
            delay: Delay::default(),
            attack,
            decay,
            release,
            sustain,
            single_trigger,
            segment: Segment::Idle,
            last_segment: Segment::Idle,
            level: 0.0,
        }
    }

    pub(crate) fn configure_delay(
        &mut self,
        delay: AdsrDelay,
        sample_rate: u32,
    ) -> Result<(), Error> {
        self.delay = Delay::new(delay, sample_rate)?;
        Ok(())
    }

    pub(crate) fn follows_tempo(self) -> bool {
        self.delay.fallback_micro_bpm.is_some()
    }

    pub(crate) fn position(&self) -> Option<crate::ModulationPosition> {
        use crate::ModulationPosition::*;
        match self.last_segment {
            Segment::Idle => None,
            Segment::Delay(elapsed) => Some(PreDelay(elapsed as f32 / self.delay.units as f32)),
            Segment::Attack { age, .. } => Some(Attack(age as f32 / self.attack as f32)),
            Segment::Decay(age) => Some(Decay(age as f32 / self.decay as f32)),
            Segment::Sustain => Some(Sustain),
            Segment::Release { age, .. } => Some(Release(age as f32 / self.release as f32)),
        }
    }

    fn start_attack(self) -> Segment {
        if self.attack == 0 {
            self.start_decay()
        } else {
            Segment::Attack {
                from: self.level,
                age: 0,
            }
        }
    }

    fn start_decay(self) -> Segment {
        if self.decay == 0 {
            Segment::Sustain
        } else {
            Segment::Decay(0)
        }
    }

    pub(crate) fn inherit(&mut self, previous: Self) {
        self.level = previous.level;
        self.segment = match previous.segment {
            Segment::Delay(elapsed) => {
                let elapsed = if self.follows_tempo() == previous.follows_tempo() {
                    elapsed
                } else {
                    // Carry progress over a units change. A pending delay always
                    // has nonzero duration and elapsed is less than that duration.
                    (u128::from(elapsed) * u128::from(self.delay.units)
                        / u128::from(previous.delay.units)) as u64
                };
                if elapsed >= self.delay.units {
                    self.start_attack()
                } else {
                    Segment::Delay(elapsed)
                }
            }
            Segment::Attack { age, .. } if age >= self.attack => self.start_decay(),
            Segment::Decay(age) if age >= self.decay => Segment::Sustain,
            Segment::Release { age, .. } if age >= self.release => Segment::Idle,
            segment => segment,
        };
    }

    pub(crate) fn render(
        &mut self,
        gate: &[GateFrame],
        output: &mut [f32],
        tempo: impl Fn(usize) -> u32,
    ) {
        for (frame, (gate, sample)) in gate.iter().zip(output).enumerate() {
            if gate.held {
                if gate.opened || (gate.onset && !self.single_trigger) {
                    self.segment = if self.delay.units == 0 {
                        self.start_attack()
                    } else {
                        Segment::Delay(0)
                    };
                }
            } else if matches!(
                self.segment,
                Segment::Delay(_) | Segment::Attack { .. } | Segment::Decay(_) | Segment::Sustain
            ) {
                self.segment = if self.release == 0
                    || (matches!(self.segment, Segment::Delay(_)) && self.level == 0.)
                {
                    Segment::Idle
                } else {
                    Segment::Release {
                        from: self.level,
                        age: 0,
                    }
                };
            }
            self.last_segment = self.segment;
            let (value, next) = match self.segment {
                Segment::Idle => (0.0, Segment::Idle),
                Segment::Delay(elapsed) => {
                    let elapsed = elapsed + self.delay.advance(|| tempo(frame));
                    let next = if elapsed >= self.delay.units {
                        self.start_attack()
                    } else {
                        Segment::Delay(elapsed)
                    };
                    (self.level, next)
                }
                Segment::Attack { from, age } => {
                    let value = from + (1.0 - from) * (age as f32 / self.attack as f32);
                    let next = if age + 1 == self.attack {
                        self.start_decay()
                    } else {
                        Segment::Attack { from, age: age + 1 }
                    };
                    (value, next)
                }
                Segment::Decay(age) => {
                    let value = 1.0 - (1.0 - self.sustain) * (age as f32 / self.decay as f32);
                    let next = if age + 1 == self.decay {
                        Segment::Sustain
                    } else {
                        Segment::Decay(age + 1)
                    };
                    (value, next)
                }
                Segment::Sustain => (self.sustain, Segment::Sustain),
                Segment::Release { from, age } => {
                    let value = from * (1.0 - age as f32 / self.release as f32);
                    let next = if age + 1 == self.release {
                        Segment::Idle
                    } else {
                        Segment::Release { from, age: age + 1 }
                    };
                    (value, next)
                }
            };
            self.level = value;
            self.segment = next;
            *sample = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_durations_use_the_sustain_while_held_and_clear_on_release() {
        let mut envelope = Adsr::new([0; 3], 0.75, true);
        let gate = [
            GateFrame::default(),
            GateFrame {
                held: true,
                opened: true,
                onset: true,
            },
            GateFrame {
                held: true,
                ..GateFrame::default()
            },
            GateFrame::default(),
        ];
        let mut output = [0.0; 4];
        envelope.render(&gate, &mut output, |_| 0);
        assert_eq!(output, [0.0, 0.75, 0.75, 0.0]);
    }
}
