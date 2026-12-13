//! Clip-local time is project-rate source frames or raw Q32.32 beats.
//! Keep incoming MIDI limits intact when editing around a discontinuity.
use hex_project::{
    BeatTime, ClipCommand, ClipId, Command, Invalid, MidiClipGain, MidiClipVolume,
    MidiClipVolumePoint, MidiCommand, Project, SOURCE_GAIN_UNITY, SourceGainPoint,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Knot {
    pub time: u64,
    pub before: f64,
    pub gain: f64,
}

impl Knot {
    pub fn linear(time: u64, gain: f64) -> Self {
        Self {
            time,
            before: gain,
            gain,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Clock {
    Audio(u32),
    Midi,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Domain {
    pub clip: ClipId,
    pub clock: Clock,
    pub length: u64,
}

impl Domain {
    pub fn resolve(project: &Project, clip: ClipId) -> Option<Self> {
        let (clock, length) = if let Some(midi) = project.midi_clip(clip) {
            (Clock::Midi, midi.source_length().raw())
        } else {
            let audio = project.clip(clip)?;
            if audio
                .audio_edit()
                .and_then(|edit| edit.domain.events.as_ref())
                .is_some_and(|events| !events.sources.is_empty())
            {
                return None;
            }
            (
                Clock::Audio(project.sample_rate()),
                project.asset(audio.asset())?.playback_frames(),
            )
        };
        (length > 0).then_some(Self {
            clip,
            clock,
            length,
        })
    }

    pub fn knots(self, project: &Project) -> Vec<Knot> {
        match self.clock {
            Clock::Midi => project
                .midi_clip_volume(self.clip)
                .into_iter()
                .flat_map(|v| v.points())
                .map(|p| Knot {
                    time: p.beat.raw(),
                    before: p.incoming.linear(),
                    gain: p.value.linear(),
                })
                .collect(),
            Clock::Audio(_) => project
                .clip(self.clip)
                .and_then(|c| c.audio_edit())
                .into_iter()
                .flat_map(|e| &e.domain.source_gain)
                .map(|p| {
                    Knot::linear(
                        p.frame,
                        f64::from(p.gain_q16) / f64::from(SOURCE_GAIN_UNITY),
                    )
                })
                .collect(),
        }
    }

    pub fn command(self, knots: &[Knot]) -> Result<Command, Invalid> {
        let clip = self.clip;
        match self.clock {
            Clock::Midi => {
                let points = knots
                    .iter()
                    .map(|p| {
                        Ok(MidiClipVolumePoint {
                            beat: BeatTime::from_raw(p.time),
                            incoming: MidiClipGain::new(p.before)?,
                            value: MidiClipGain::new(p.gain)?,
                        })
                    })
                    .collect::<Result<Vec<_>, Invalid>>()?;
                let volume = MidiClipVolume::new(points, BeatTime::from_raw(self.length))?;
                Ok(Command::from(MidiCommand::ReplaceMidiClipVolume {
                    clip,
                    volume,
                }))
            }
            Clock::Audio(_) => {
                let points = knots
                    .iter()
                    .map(|p| SourceGainPoint {
                        frame: p.time,
                        gain_q16: (p.gain * f64::from(SOURCE_GAIN_UNITY)).round() as u32,
                    })
                    .collect();
                Ok(Command::from(ClipCommand::SetAudioClipSourceGain {
                    clip,
                    points,
                }))
            }
        }
    }

    pub fn label(self, time: u64) -> String {
        match self.clock {
            Clock::Audio(rate) => format!("{:.3} s", time as f64 / f64::from(rate)),
            Clock::Midi => format!("{:.3} beats", time as f64 / BeatTime::ONE.raw() as f64),
        }
    }
}

pub(super) fn insert(knots: &mut Vec<Knot>, knot: Knot) -> usize {
    match knots.binary_search_by_key(&knot.time, |k| k.time) {
        Ok(i) => {
            move_knot(knots, i, knot);
            i
        }
        Err(i) => {
            knots.insert(i, knot);
            i
        }
    }
}

pub(super) fn move_knot(knots: &mut [Knot], i: usize, mut knot: Knot) {
    if i > 0 {
        knot.time = knot.time.max(knots[i - 1].time + 1);
    }
    if let Some(next) = knots.get(i + 1) {
        knot.time = knot.time.min(next.time - 1);
    }
    if knots[i].before != knots[i].gain {
        knot.before = knots[i].before;
    }
    knots[i] = knot;
}
