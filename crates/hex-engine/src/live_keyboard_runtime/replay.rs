//! The current loop is a read-only projection of confirmed input. Instrument
//! state stays in the keyboard's transactional primary and scratch voices.
//! Re-project every deadline from its absolute beat to avoid accumulating
//! a rounded frame period across successive wraps.
use super::*;
use crate::{
    MidiTiming,
    midi_capture::replay::{Gate, Scheduled, Window},
};
use hex_project::{BeatTime, NoteExpressionPoint};
use std::num::NonZeroU64;

const CLOCK: Invalid = Invalid("console midi replay timing is unavailable");
const FULL: Invalid = Invalid("console midi replay event capacity exceeded");

#[derive(Clone, Copy)]
pub(crate) enum Change {
    Release(u64),
    Express(u64, NoteExpressionPoint),
    Attack {
        index: usize,
        pitch: u8,
        velocity: u8,
        channel: u8,
        expression: Option<NoteExpressionPoint>,
    },
}

/// At a single frame each voice can release or change expression and be
/// replaced once. Kept in the preallocated recording storage, never queued.
pub(crate) struct ReplayFrame {
    serial: u64,
    changes: [Change; VOICES * 2],
    len: usize,
}

impl Default for ReplayFrame {
    fn default() -> Self {
        Self {
            serial: 0,
            changes: [Change::Release(0); VOICES * 2],
            len: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Held {
    pub id: u64,
    pub token: u64,
    pub key: usize,
    pub onset: u64,
}

impl ReplayFrame {
    pub(crate) fn drain(&mut self) -> (u64, &[Change]) {
        let n = std::mem::take(&mut self.len);
        (self.serial, &self.changes[..n])
    }

    pub(crate) fn stage(
        &mut self,
        scheduled: Option<Scheduled<'_>>,
        timing: &dyn MidiTiming,
        frame: u64,
        held: impl Iterator<Item = Held>,
    ) -> Result<u64, Invalid> {
        self.len = 0;
        let active = scheduled.filter(|s| frame >= s.launch_frame && frame < s.stop_frame);
        self.serial = active.map_or(0, |s| s.serial);
        let mut cycle = active.map(|s| Cycle::at(s, timing, frame)).transpose()?;
        let mut available = VOICES;
        for voice in held {
            if let Some(c) = cycle.as_mut()
                && voice.token == self.serial
                && voice.onset >= c.first
                && let Some(gate) = c.window.gate(voice.key)
                && gate.end >= c.upper
            {
                available = available.saturating_sub(1);
                if let Some(p) = c.expression(gate, timing)? {
                    self.push(Change::Express(voice.id, p))?;
                }
            } else {
                self.push(Change::Release(voice.id))?;
            }
        }
        let Some(mut c) = cycle else {
            return Ok(scheduled
                .filter(|s| frame < s.launch_frame)
                .map_or(u64::MAX, |s| s.launch_frame));
        };
        // Release and expression changes have priority. Only new attacks
        // compete for remaining slots. Never fill the hosted ledger twice
        // for a gate carried through this frame.
        for gate in c.window.attacks(c.lower..c.upper) {
            if available == 0 {
                if let Some(source) = active {
                    source.replay.report_voice_pressure();
                }
                break;
            }
            available -= 1;
            let expression = c.expression(gate, timing)?;
            if gate.end < c.upper {
                c.next = c.next.min(frame.saturating_add(1));
            }
            self.push(Change::Attack {
                index: gate.index,
                pitch: gate.pitch,
                velocity: gate.velocity,
                channel: gate.channel,
                expression,
            })?;
        }
        // A very short gate can collapse to one output sample at a faster tempo.
        Ok(c.next.max(frame.saturating_add(1)))
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
    }
    fn push(&mut self, change: Change) -> Result<(), Invalid> {
        *self.changes.get_mut(self.len).ok_or(FULL)? = change;
        self.len += 1;
        Ok(())
    }
}

struct Cycle<'a> {
    window: Window<'a>,
    origin: u64,
    first: u64,
    lower: u64,
    upper: u64,
    next: u64,
}

fn frame_at(timing: &dyn MidiTiming, beat: u64) -> Result<u64, Invalid> {
    timing
        .beat_to_frame(BeatTime::from_raw(beat))
        .map_err(|_| CLOCK)
}

impl<'a> Cycle<'a> {
    fn at(s: Scheduled<'a>, timing: &dyn MidiTiming, frame: u64) -> Result<Self, Invalid> {
        let lower = |at| {
            timing
                .beat_lower_bound_for_frame(at)
                .map(|raw| raw.min(u128::from(u64::MAX)) as u64)
                .map_err(|_| CLOCK)
        };
        let edge = lower(frame.checked_add(1).ok_or(CLOCK)?)?;
        let period = s
            .launch_beat
            .checked_sub(s.start_beat)
            .filter(|p| *p > 0)
            .ok_or(CLOCK)?;
        let elapsed = edge.saturating_sub(1).saturating_sub(s.launch_beat);
        let origin = s.launch_beat + (elapsed / period) * period;
        let first = frame_at(timing, origin)?;
        let next = frame_at(timing, origin.checked_add(period).ok_or(CLOCK)?)?.min(s.stop_frame);
        if first > frame || next <= frame {
            return Err(CLOCK);
        }
        let upper = edge.saturating_sub(origin).min(period);
        let window = s.window()?;
        let mut cycle = Self {
            window,
            origin,
            first,
            lower: lower(frame)?.saturating_sub(origin),
            upper,
            next,
        };
        if let Some(gate) = window.attacks(upper..period).next() {
            cycle.deadline(timing, gate.start)?;
        }
        Ok(cycle)
    }

    fn deadline(&mut self, timing: &dyn MidiTiming, offset: u64) -> Result<(), Invalid> {
        self.next = self.next.min(frame_at(
            timing,
            self.origin.checked_add(offset).ok_or(CLOCK)?,
        )?);
        Ok(())
    }

    fn expression(
        &mut self,
        gate: Gate<'_>,
        timing: &dyn MidiTiming,
    ) -> Result<Option<NoteExpressionPoint>, Invalid> {
        if gate.end >= self.upper {
            self.deadline(timing, gate.end)?;
        }
        let offset = |point: &NoteExpressionPoint| gate.start.saturating_add(point.offset.raw());
        let index = gate.points.partition_point(|p| offset(p) < self.upper);
        if let Some(p) = gate.points.get(index).filter(|p| offset(p) < gate.end) {
            self.deadline(timing, offset(p))?;
        }
        Ok(gate.points[..index]
            .last()
            .copied()
            .filter(|p| offset(p) >= self.lower && offset(p) < gate.end))
    }
}

impl ComputerKeyboardRuntime {
    /// An analytic clip reconstructs every still-audible sample from the
    /// original anchor, including release tails. There must be a single owner.
    pub(crate) fn join_recorded_clip(&mut self, serial: u64) {
        if self.mutable.is_none() && !self.requires_source_event_frames() {
            for voice in &mut self.primary {
                if voice.is_some_and(|v| v.source == VoiceSource::Recording && v.token == serial) {
                    *voice = None;
                }
            }
        }
    }

    /// Stateful instruments cannot reconstruct an in-flight gate by chasing
    /// it again. Keep the current occurrence until the next complete cycle.
    pub(crate) fn holds_recorded_gate(&self, serial: u64) -> bool {
        (self.mutable.is_some() || self.requires_source_event_frames())
            && self.primary.iter().flatten().any(|v| {
                v.source == VoiceSource::Recording && v.token == serial && v.gate.is_none()
            })
    }

    /// Resolve only the next change. A cancelled take, new route or different
    /// serial releases just the voices that belonged to the previous loop.
    pub(crate) fn stage_recorded_midi(
        &mut self,
        scheduled: Option<Scheduled<'_>>,
        timing: &dyn MidiTiming,
        frame: u64,
    ) -> Result<u64, Invalid> {
        let Some(capture) = self.capture.as_mut() else {
            return Ok(u64::MAX);
        };
        let held = self
            .scratch
            .iter()
            .flatten()
            .filter(|v| v.source == VoiceSource::Recording && v.gate.is_none())
            .map(|v| Held {
                id: v.id,
                token: v.token,
                key: v.key,
                onset: frame.saturating_sub(v.age),
            });
        capture.replay.stage(scheduled, timing, frame, held)
    }

    pub(super) fn apply_recorded_midi(
        &mut self,
        events: &mut [NativeInstrumentEvent; 259],
        len: &mut usize,
    ) -> Result<(), Invalid> {
        let Some(capture) = self.capture.as_mut() else {
            return Ok(());
        };
        let count = std::mem::take(&mut capture.replay.len);
        if count == 0 {
            return Ok(());
        }
        let serial = capture.replay.serial;
        let max = self
            .mutable
            .as_ref()
            .map_or(
                events.len(),
                NativeInstrumentRuntimePair::max_events_per_block,
            )
            .min(events.len());
        let mut push = |event| {
            *events[..max].get_mut(*len).ok_or(FULL)? = event;
            *len += 1;
            Ok::<_, Invalid>(())
        };
        for i in 0..count {
            let change = self.capture.as_ref().ok_or(FULL)?.replay.changes[i];
            let (id, point) = match change {
                Change::Release(id) => {
                    if let Some(voice) = self
                        .scratch
                        .iter_mut()
                        .flatten()
                        .find(|v| v.id == id && v.gate.is_none())
                    {
                        voice.gate = Some(voice.age);
                        push(NativeInstrumentEvent::NoteOff {
                            frame_offset: 0,
                            occurrence_id: id,
                        })?;
                    }
                    continue;
                }
                Change::Express(id, p) => (id, Some(p)),
                Change::Attack {
                    index,
                    pitch,
                    velocity,
                    expression,
                    ..
                } => {
                    let sampler = self.input.sampler_index(0, pitch, velocity)?;
                    if !self.supported.get(sampler).copied().unwrap_or(false)
                        || !self.reserve_voice()
                    {
                        self.input.reject();
                        continue;
                    }
                    let id = self.scratch_next_id.checked_add(1).ok_or(FULL)?;
                    let slot = self.scratch.iter_mut().find(|s| s.is_none()).ok_or(FULL)?;
                    *slot = Some(Voice {
                        source: VoiceSource::Recording,
                        inline_override: None,
                        key: index,
                        token: serial,
                        sampler,
                        age: 0,
                        gate: None,
                        id,
                        muted_source_onset: false,
                        sustained: false,
                    });
                    self.scratch_next_id = id;
                    push(NativeInstrumentEvent::NoteOn {
                        frame_offset: 0,
                        occurrence_id: id,
                        pitch,
                        velocity,
                    })?;
                    (id, expression)
                }
            };
            if let Some(point) = point {
                let occurrence_id = NonZeroU64::new(id).ok_or(FULL)?;
                push(NativeInstrumentEvent::NotePitchBend {
                    frame_offset: 0,
                    occurrence_id,
                    cents: point.pitch_offset_cents,
                })?;
                push(NativeInstrumentEvent::NoteTimbre {
                    frame_offset: 0,
                    occurrence_id,
                    value: point.timbre,
                })?;
                push(NativeInstrumentEvent::NotePressure {
                    frame_offset: 0,
                    occurrence_id,
                    value: point.pressure,
                })?;
            }
        }
        Ok(())
    }
}

#[test]
fn native_replay_releases_every_admitted_gate_when_a_burst_overflows() {
    use crate::midi_capture::{
        AcceptedMidiNote, MidiCaptureEvent, MidiCaptureSource, replay::Replay,
    };
    let (project, track) = super::tests::fixture();
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::new(KeyboardActivationClock::default()))
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let source = MidiCaptureSource::Hardware {
        activation: input.begin_live_notes_activation_on_control().unwrap(),
        channel: 3,
    };
    let mut keys = ComputerKeyboardRuntime::prepare(&project, track, input).unwrap();
    let tempo = project.tempo_map();
    let timing = crate::PreparedTempoMap::prepare(tempo.clone(), 48_000).unwrap();
    let mut tape =
        Replay::prepare(tempo.clone(), None, hex_project::ResolvedInputGrid::off()).unwrap();
    for occurrence_id in 1..=66 {
        let frame = if occurrence_id == 1 { 0 } else { 16 };
        tape.record(
            AcceptedMidiNote {
                source,
                occurrence_id,
                performance_frame: frame,
                event: MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            },
            frame,
            false,
        )
        .unwrap();
    }
    let pressure = tape.voice_pressure();
    let schedule = Scheduled {
        serial: 1,
        replay: &tape,
        start_beat: 0,
        launch_frame: 64,
        launch_beat: tempo.frame_to_beat(64).unwrap().raw(),
        stop_frame: 96,
    };
    let mut events = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 0,
    }; 259];
    let mut admitted = [false; VOICES + 1];
    for (frame, expected) in [(64, 1), (80, VOICES - 1), (96, VOICES)] {
        let mut len = 0;
        keys.stage_recorded_midi(Some(schedule), &timing, frame)
            .unwrap();
        keys.apply_recorded_midi(&mut events, &mut len).unwrap();
        assert_eq!(len, expected);
        for event in &events[..len] {
            match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } if frame < 96 => {
                    assert!(!std::mem::replace(
                        &mut admitted[*occurrence_id as usize],
                        true
                    ));
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } if frame == 96 => {
                    assert!(std::mem::take(&mut admitted[*occurrence_id as usize]));
                }
                _ => panic!("unexpected replay event"),
            }
        }
        for voice in keys.scratch.iter_mut().flatten() {
            voice.age += 16;
        }
    }
    assert!(pressure.exceeded());
    assert!(admitted.iter().all(|held| !held));
}
