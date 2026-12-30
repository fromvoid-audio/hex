//! A drawn, cyclic signal. The base phase excludes the editable offset, so a
//! handoff can move the offset exactly once without interrupting the clock.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveUnit {
    Beats,
    Hertz,
    Kilohertz,
    Pitch,
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurveOptions {
    pub unit: CurveUnit,
    pub trigger: LfoTrigger,
    /// Millihertz in Hz mode, hertz in kHz mode, otherwise 1000 means 1x.
    pub rate_milli: u32,
    pub phase_tenths: u16,
    pub positive: bool,
    pub swing_percent: u8,
    /// Zero bypasses smoothing. Otherwise this is the one-pole time constant.
    pub smoothing_micros: u32,
}

impl Default for CurveOptions {
    fn default() -> Self {
        Self {
            unit: CurveUnit::Beats,
            trigger: LfoTrigger::Song,
            rate_milli: 1000,
            phase_tenths: 0,
            positive: false,
            swing_percent: 0,
            smoothing_micros: 0,
        }
    }
}

impl CurveOptions {
    pub fn needs_notes(self) -> bool {
        self.unit == CurveUnit::Pitch || self.trigger.needs_notes()
    }

    pub fn validate(self) -> Result<(), Error> {
        if !(1..=50_000).contains(&self.rate_milli)
            || self.phase_tenths >= 3600
            || self.swing_percent > 100
            || self.smoothing_micros > 10_000_000
            || (self.swing_percent != 0
                && (self.trigger != LfoTrigger::Song || self.unit != CurveUnit::Beats))
            || (self.unit == CurveUnit::Hold && self.trigger != LfoTrigger::Free)
            || (self.unit == CurveUnit::Pitch && self.trigger == LfoTrigger::Song)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }

    pub fn level(self, signed: f32) -> f32 {
        if self.positive {
            (signed + 1.) * 0.5
        } else {
            signed
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Curve {
    points: [i8; CURVE_POINTS],
    period: u64,
    pub(super) options: CurveOptions,
    pub(super) tempo: Option<Timing>,
    phase: f64,
    pub(super) last_phase: f32,
    increment: f64,
    pitch_hz: f64,
    coefficient: f64,
    filtered: Option<f64>,
}

impl Curve {
    pub(super) fn new(points: [i8; CURVE_POINTS], sixteenths: u8) -> Self {
        Self {
            points,
            period: u64::from(sixteenths) << 30,
            options: CurveOptions::default(),
            tempo: None,
            phase: 0.,
            last_phase: 0.,
            increment: 0.,
            pitch_hz: 0.,
            coefficient: 1.,
            filtered: None,
        }
    }

    pub(super) fn configure(
        &mut self,
        options: CurveOptions,
        sample_rate: f64,
        fallback_bpm: f64,
        maximum_bpm: f64,
    ) -> Result<(), Error> {
        options.validate()?;
        self.options = options;
        let rate = f64::from(options.rate_milli) / 1000.;
        let invalid = |_| Error::InvalidParameterValue;
        self.tempo = if options.unit == CurveUnit::Beats && options.trigger != LfoTrigger::Song {
            let beats_per_cycle = self.period as f64 / 4294967296. / rate;
            LfoRate::tempo(sample_rate, maximum_bpm, beats_per_cycle).map_err(invalid)?;
            Some(Timing::Tempo {
                beats_per_cycle,
                fallback: LfoRate::tempo(sample_rate, fallback_bpm, beats_per_cycle)
                    .map_err(invalid)?,
            })
        } else {
            None
        };
        self.increment = match options.unit {
            CurveUnit::Hertz => LfoRate::free(sample_rate, rate)
                .map_err(invalid)?
                .cycles_per_frame(),
            CurveUnit::Kilohertz => LfoRate::free(sample_rate, rate * 1000.)
                .map_err(invalid)?
                .cycles_per_frame(),
            CurveUnit::Pitch => rate / sample_rate,
            CurveUnit::Beats | CurveUnit::Hold => 0.,
        };
        self.coefficient = if options.smoothing_micros == 0 {
            1.
        } else {
            -(-1_000_000. / (sample_rate * f64::from(options.smoothing_micros))).exp_m1()
        };
        Ok(())
    }

    pub(super) fn inherit(&mut self, old: Self) {
        self.phase = if self.options.unit == CurveUnit::Hold {
            0.
        } else {
            old.phase
        };
        self.pitch_hz = old.pitch_hz;
        self.filtered = old.filtered;
    }

    fn song_phase(&self, clock: &dyn NativeInstrumentClock, frame: usize) -> Option<f64> {
        if self.options.unit != CurveUnit::Beats {
            return Some(
                (clock.arrangement_frame_at_offset(frame)? as f64 * self.increment).fract(),
            );
        }
        let beat = clock.arrangement_beat_at_offset(frame)?;
        // Reduce the absolute integer position before converting to floating
        // point. At 1x this retains the original power-of-two interpolation.
        let rate = u64::from(self.options.rate_milli);
        let within = (beat & (self.period - 1)) as f64 / self.period as f64;
        let phase = if rate == 1000 {
            within
        } else {
            let whole = (beat / self.period * rate) % 1000;
            ((whole as f64 + within * rate as f64) / 1000.).fract()
        };
        let swing = f64::from(self.options.swing_percent) / 200.;
        if swing == 0. {
            return Some(phase);
        }
        let split = 0.5 * (1. + swing);
        Some(if phase < split {
            phase / (1. + swing)
        } else {
            0.5 + (phase - split) / (1. - swing)
        })
    }

    fn sample(&mut self) -> f32 {
        let phase = (self.phase + f64::from(self.options.phase_tenths) / 3600.).fract();
        self.last_phase = phase as f32;
        let position = phase * 64.;
        let index = position as usize;
        let a = f32::from(self.points[index]);
        let b = f32::from(self.points[index + 1]);
        let signed = (a + (b - a) * position.fract() as f32) / 127.;
        let target = f64::from(signed);
        let level = if self.coefficient < 1.
            && let Some(previous) = self.filtered
        {
            previous + (target - previous) * self.coefficient
        } else {
            target
        };
        self.filtered = Some(level);
        self.options.level(level as f32)
    }

    pub(super) fn render(
        &mut self,
        input: LfoInput<'_>,
        output: &mut [f32],
        mut tempo_step: impl FnMut(usize) -> Result<f64, Error>,
    ) -> Result<(), Error> {
        let mut events = if self.options.needs_notes() {
            input.events.ok_or(Error::InvalidParameterValue)?
        } else {
            &[]
        }
        .iter()
        .peekable();
        for (frame, sample) in output.iter_mut().enumerate() {
            while let Some(event) = events.next_if(|e| e.frame_offset() == frame) {
                if let NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    ..
                } = event
                {
                    if self.options.unit == CurveUnit::Pitch {
                        self.pitch_hz = 440. * ((f64::from(*pitch) - 69.) / 12.).exp2();
                    }
                    match self.options.trigger {
                        LfoTrigger::Note => self.phase = 0.,
                        LfoTrigger::RandomNote => {
                            let draw = occurrence_id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
                            self.phase = draw as f64 / 4294967296.;
                        }
                        _ => {}
                    }
                }
            }
            if self.options.trigger == LfoTrigger::Song {
                if let Some(phase) = input.clock.and_then(|clock| self.song_phase(clock, frame)) {
                    self.phase = phase;
                }
                *sample = self.sample();
            } else {
                *sample = self.sample();
                let step = match self.options.unit {
                    CurveUnit::Beats => tempo_step(frame)?,
                    CurveUnit::Pitch => (self.pitch_hz * self.increment).min(0.5),
                    _ => self.increment,
                };
                self.phase = (self.phase + step).fract();
            }
        }
        Ok(())
    }
}
