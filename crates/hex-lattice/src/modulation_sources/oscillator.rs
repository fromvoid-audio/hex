//! Shared rendering for the ordinary and rate-modulated oscillator paths.
use super::*;

/// How a shared oscillator obtains its phase. Free is the historical default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LfoTrigger {
    #[default]
    Free,
    Song,
    Note,
    RandomNote,
}

impl LfoTrigger {
    pub fn needs_notes(self) -> bool {
        matches!(self, Self::Note | Self::RandomNote)
    }
}

#[derive(Clone, Copy)]
pub(super) struct LfoInput<'a> {
    pub(super) clock: Option<&'a dyn NativeInstrumentClock>,
    pub(super) events: Option<&'a [NativeInstrumentEvent]>,
}

impl LfoInput<'_> {
    pub(super) fn render_random(
        self,
        timing: Timing,
        trigger: RandomTrigger,
        random: &mut RandomHold,
        output: &mut [f32],
        rate_at: impl Fn(usize) -> Result<LfoRate, Error>,
    ) -> Result<(), Error> {
        let mut events = if trigger == RandomTrigger::Note {
            self.events.ok_or(Error::InvalidParameterValue)?
        } else {
            &[]
        }
        .iter()
        .peekable();
        for (frame, sample) in output.iter_mut().enumerate() {
            let rate = rate_at(frame)?;
            random.set_rate(rate);
            if trigger == RandomTrigger::Song
                && let Some(position) = self.song_cycles(timing, frame, rate, rate)
            {
                random
                    .align(position)
                    .map_err(|_| Error::InvalidParameterValue)?;
            }
            while let Some(event) = events.next_if(|e| e.frame_offset() == frame) {
                if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                    random.note_on(*occurrence_id);
                }
            }
            *sample = random.next_sample();
        }
        Ok(())
    }

    fn song_cycles(
        self,
        timing: Timing,
        frame: usize,
        base: LfoRate,
        actual: LfoRate,
    ) -> Option<f64> {
        let clock = self.clock?;
        match timing {
            Timing::Free(_) => {
                Some(clock.arrangement_frame_at_offset(frame)? as f64 * actual.cycles_per_frame())
            }
            Timing::Tempo {
                beats_per_cycle, ..
            } => {
                let beat = clock.arrangement_beat_at_offset(frame)? as f64 / 4_294_967_296.;
                let ratio = if actual == base {
                    1.
                } else {
                    actual.cycles_per_frame() / base.cycles_per_frame()
                };
                Some(beat / beats_per_cycle * ratio)
            }
        }
    }
}

pub(super) fn render_lfo(
    input: LfoInput<'_>,
    timing: Timing,
    trigger: LfoTrigger,
    oscillator: &mut ModulationLfo,
    output: &mut [f32],
    base_rate: impl Fn(usize) -> Result<LfoRate, Error>,
    contribution: impl Fn(usize) -> f64,
) -> Result<(), Error> {
    let mut events = if trigger.needs_notes() {
        input.events.ok_or(Error::InvalidParameterValue)?
    } else {
        &[]
    }
    .iter()
    .peekable();
    let mut last_depth: Option<f64> = None;
    let mut last_scale = 1.0_f64;
    for (frame, sample) in output.iter_mut().enumerate() {
        let base_rate = base_rate(frame)?;
        let raw = contribution(frame);
        let depth = if raw.is_finite() {
            raw.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let rate = if depth == 0.0 {
            base_rate
        } else {
            let scale = if last_depth == Some(depth) {
                last_scale
            } else {
                let computed = (4.0 * depth).exp2();
                last_depth = Some(depth);
                last_scale = computed;
                computed
            };
            base_rate
                .scaled(scale)
                .map_err(|_| Error::InvalidParameterValue)?
        };
        oscillator.set_rate(rate);
        match trigger {
            LfoTrigger::Free => {}
            LfoTrigger::Song => {
                // Warmup has no song position. Let the oscillator advance until a clock is available.
                if let Some(position) = input.song_cycles(timing, frame, base_rate, rate) {
                    oscillator
                        .align(position)
                        .map_err(|_| Error::InvalidParameterValue)?;
                }
            }
            LfoTrigger::Note | LfoTrigger::RandomNote => {
                while let Some(event) = events.next_if(|e| e.frame_offset() == frame) {
                    if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                        oscillator
                            .note_on((trigger == LfoTrigger::RandomNote).then_some(*occurrence_id));
                    }
                }
            }
        }
        *sample = oscillator.next_sample();
    }
    Ok(())
}
