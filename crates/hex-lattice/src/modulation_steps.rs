//! Bounded sample-clock step source with an inline, signed pattern.
//! Free steps own a fixed number of frames. Ping-pong reverses
//! at the endpoints without repeating them. Handoff retains cursor and age,
//! clamped to the successor's length and step duration.
use crate::{NativeInstrumentClock, NativeInstrumentEvent};
use hex_lattice_contract::DeviceContractError as Error;
use std::num::{NonZeroU32, NonZeroU64};

pub const MAX_MODULATION_STEPS: usize = 16;

/// Events are read only for a local owner that supplies an ordered note list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepTrigger {
    #[default]
    Free,
    Restart,
    Random,
    Advance,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepOptions {
    /// Offset in tenths of a degree over a complete traversal.
    pub phase_tenths: u16,
    pub positive: bool,
    /// Delay alternate song steps by zero to half their duration.
    pub swing_percent: u8,
    pub trigger: StepTrigger,
}

impl StepOptions {
    pub fn validate(self, song: bool) -> Result<(), Error> {
        if self.phase_tenths >= 3600
            || self.swing_percent > 100
            || (!song && self.swing_percent != 0)
            || (song && self.trigger != StepTrigger::Free)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }

    pub fn level(self, value: i16) -> f32 {
        let signed = f32::from(value) / f32::from(i16::MAX);
        if self.positive {
            (signed + 1.) * 0.5
        } else {
            signed
        }
    }
}

/// Traversal of the prepared steps on the admitted render clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulationStepDirection {
    Forward,
    Backward,
    PingPong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Steps {
    pattern: Pattern,
    direction: ModulationStepDirection,
    duration: NonZeroU32,
    step: u8,
    pub(crate) options: StepOptions,
    age: u32,
    last_step: u8,
}

impl Steps {
    pub(crate) fn new(
        pattern: &[i16],
        duration: NonZeroU32,
        direction: ModulationStepDirection,
    ) -> Result<Self, Error> {
        let pattern = Pattern::new(pattern)?;
        let cursor = pattern.index(direction, 0, 0, 0.);
        Ok(Self {
            pattern,
            direction,
            duration,
            step: 0,
            options: StepOptions::default(),
            age: 0,
            last_step: cursor,
        })
    }

    pub(crate) fn inherit(&mut self, previous: Self) {
        let index = previous
            .pattern
            .index(previous.direction, u64::from(previous.step), 0, 0.)
            .min(self.pattern.count - 1);
        self.step = match self.direction {
            ModulationStepDirection::Backward => self.pattern.count - 1 - index,
            ModulationStepDirection::PingPong
                if previous.direction == self.direction
                    && previous.step >= previous.pattern.count
                    && index != 0 =>
            {
                self.pattern.period(self.direction) - index
            }
            _ => index,
        };
        self.age = if self.options.trigger == StepTrigger::Advance {
            0
        } else {
            previous.age.min(self.duration.get() - 1)
        };
    }

    pub(crate) fn render(
        &mut self,
        events: Option<&[NativeInstrumentEvent]>,
        output: &mut [f32],
    ) -> Result<(), Error> {
        let trigger = self.options.trigger;
        let mut events = if trigger == StepTrigger::Free {
            &[][..]
        } else {
            events.ok_or(Error::InvalidParameterValue)?
        }
        .iter()
        .peekable();
        for (frame, sample) in output.iter_mut().enumerate() {
            while let Some(event) = events.next_if(|e| e.frame_offset() == frame) {
                if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                    self.age = 0;
                    match trigger {
                        StepTrigger::Advance => self.advance(),
                        StepTrigger::Restart => self.step = 0,
                        StepTrigger::Random => {
                            // Multiply by an odd full-width increment and take the high
                            // bits so adjacent occurrence identities spread across steps.
                            let draw = occurrence_id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
                            self.step = ((draw * u64::from(self.pattern.period(self.direction)))
                                >> 32) as u8;
                        }
                        StepTrigger::Free => {}
                    }
                }
            }
            self.last_step = self.pattern.index(
                self.direction,
                u64::from(self.step),
                self.options.phase_tenths,
                f64::from(self.age) / f64::from(self.duration.get()),
            );
            *sample = self
                .options
                .level(self.pattern.values[self.last_step as usize]);
            if trigger != StepTrigger::Advance {
                self.age += 1;
                if self.age == self.duration.get() {
                    self.age = 0;
                    self.advance();
                }
            }
        }
        Ok(())
    }

    pub(crate) fn last_step(&self) -> u8 {
        self.last_step
    }

    fn advance(&mut self) {
        self.step += 1;
        if self.step >= self.pattern.period(self.direction) {
            self.step = 0;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pattern {
    values: [i16; MAX_MODULATION_STEPS],
    count: u8,
}

impl Pattern {
    fn new(pattern: &[i16]) -> Result<Self, Error> {
        if pattern.is_empty() || pattern.len() > MAX_MODULATION_STEPS || pattern.contains(&i16::MIN)
        {
            return Err(Error::InvalidParameterValue);
        }
        let mut values = [0; MAX_MODULATION_STEPS];
        values[..pattern.len()].copy_from_slice(pattern);
        Ok(Self {
            values,
            count: pattern.len() as u8,
        })
    }

    fn period(&self, direction: ModulationStepDirection) -> u8 {
        if direction == ModulationStepDirection::PingPong && self.count > 1 {
            2 * (self.count - 1)
        } else {
            self.count
        }
    }

    fn index(
        &self,
        direction: ModulationStepDirection,
        step: u64,
        phase: u16,
        fraction: f64,
    ) -> u8 {
        let period = self.period(direction);
        let offset = if phase == 0 {
            0
        } else {
            (f64::from(phase) * f64::from(period) / 3600. + fraction) as u8
        };
        // A running cursor already lies in the current period. Only an
        // absolute song step may need reducing before the phase is added.
        let mut index = if step < u64::from(period) {
            step as u8
        } else {
            (step % u64::from(period)) as u8
        };
        index += offset;
        if index >= period {
            index -= period;
        }
        match direction {
            ModulationStepDirection::Forward => index,
            ModulationStepDirection::Backward => self.count - 1 - index,
            ModulationStepDirection::PingPong => index.min(period - index),
        }
    }
}

/// A supplied Arrangement beat selects a step directly, including after
/// loops and seeks. A missing beat holds the last selected step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TransportSteps {
    pattern: Pattern,
    duration: NonZeroU64,
    options: StepOptions,
    direction: ModulationStepDirection,
    cursor: u8,
}

impl TransportSteps {
    pub(crate) fn configure(&mut self, options: StepOptions) {
        self.options = options;
        self.cursor = self
            .pattern
            .index(self.direction, 0, options.phase_tenths, 0.);
    }
    pub(crate) fn last_step(&self) -> u8 {
        self.cursor
    }

    pub(crate) fn new(
        pattern: &[i16],
        duration: NonZeroU64,
        direction: ModulationStepDirection,
    ) -> Result<Self, Error> {
        let pattern = Pattern::new(pattern)?;
        Ok(Self {
            pattern,
            duration,
            direction,
            cursor: pattern.index(direction, 0, 0, 0.),
            options: StepOptions::default(),
        })
    }

    pub(crate) fn inherit(&mut self, previous: Self) {
        self.cursor = previous.cursor.min(self.pattern.count - 1);
    }

    pub(crate) fn render(&mut self, clock: Option<&dyn NativeInstrumentClock>, output: &mut [f32]) {
        let span = self.duration.get();
        let swing = f64::from(self.options.swing_percent) / 200.;
        for (offset, sample) in output.iter_mut().enumerate() {
            if let Some(beat) = clock.and_then(|c| c.arrangement_beat_at_offset(offset)) {
                let mut step = beat / span;
                let mut fraction = if swing == 0. && self.options.phase_tenths == 0 {
                    0.
                } else {
                    (beat % span) as f64 / span as f64
                };
                if swing > 0. {
                    // Stretch the even step and shorten the odd step by exactly
                    // the same amount. The next pair remains on the beat grid.
                    let within_pair = fraction + (step & 1) as f64;
                    step &= !1;
                    if within_pair < 1. + swing {
                        fraction = within_pair / (1. + swing);
                    } else {
                        step += 1;
                        fraction = (within_pair - 1. - swing) / (1. - swing);
                    }
                }
                self.cursor =
                    self.pattern
                        .index(self.direction, step, self.options.phase_tenths, fraction);
            }
            *sample = self
                .options
                .level(self.pattern.values[self.cursor as usize]);
        }
    }
}
