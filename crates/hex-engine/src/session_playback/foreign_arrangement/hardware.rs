//! Ordered hardware MIDI at one event per rendered sample. A quantum carries
//! at most 32 hardware events, in addition to its authored and physical keys.
//! The render transaction advances only the prefix that it staged.
use super::{Input, next_note_id, note_pitch_bend};
use crate::live_keyboard_runtime::{LiveNoteActivation, LiveNoteBatch, LiveNoteEvent};
use crate::midi_capture::{AcceptedMidiNote, CaptureStorage, MidiCaptureEvent, MidiCaptureSource};
use crate::mutable_instrument::MutableInstrumentRuntimeError;
use hex_lattice::{foreign::ForeignNote, foreign::ForeignNoteKind};
use std::num::NonZeroU32;

pub(super) const NOTE_BUDGET: usize = 32;

#[derive(Default)]
pub(super) struct Batch {
    notes: Option<LiveNoteBatch>,
    consumed: usize,
}

impl Batch {
    pub(super) fn has_notes(&self) -> bool {
        self.notes.is_some()
    }

    pub(super) fn begin(&mut self, input: Option<&Input>) {
        if input.is_none() && self.notes.is_none() {
            self.consumed = 0;
            return;
        }
        self.notes = input
            .filter(|input| !input.detached)
            .and_then(|input| input.root.live_monitor_input())
            .and_then(|input| input.snapshot().ok());
        self.consumed = 0;
    }

    pub(super) fn has_events(&self) -> bool {
        self.notes
            .as_ref()
            .is_some_and(|notes| self.consumed < notes.len)
    }

    pub(super) fn activation(&self) -> Option<LiveNoteActivation> {
        self.notes.as_ref().map(|notes| notes.activation)
    }

    pub(super) fn commit(&self, input: Option<&Input>) {
        if self.consumed != 0
            && let Some((queue, notes)) = input
                .and_then(|input| input.root.live_monitor_input())
                .zip(self.notes.as_ref())
        {
            let _ = queue.commit(notes, self.consumed);
        }
    }
}

#[derive(Clone, Copy)]
struct Gate {
    channel: u8,
    pitch: u8,
    id: NonZeroU32,
    sustained: bool,
}

impl Gate {
    fn event(self, kind: ForeignNoteKind, value: u8) -> ForeignNote {
        ForeignNote {
            frame: 0,
            channel: self.channel,
            pitch: self.pitch,
            value,
            kind,
            note_id: Some(self.id),
            is_live: true,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Gates {
    activation: Option<LiveNoteActivation>,
    notes: [Option<Gate>; NOTE_BUDGET],
    held: usize,
    remaining: usize,
    sustain_channels: u16,
}

impl Default for Gates {
    fn default() -> Self {
        Self {
            activation: None,
            notes: [None; NOTE_BUDGET],
            held: 0,
            remaining: NOTE_BUDGET,
            sustain_channels: 0,
        }
    }
}

impl Gates {
    pub(super) fn held(&self) -> bool {
        self.held != 0
    }

    pub(super) fn disconnect(&mut self) {
        self.activation = None;
    }

    pub(super) fn reset_budget(&mut self) {
        self.remaining = NOTE_BUDGET;
    }

    pub(super) fn inherit_budget(&mut self, old: &Self) {
        self.remaining = old.remaining;
    }

    fn record_gate(
        capture: &mut Option<(&mut CaptureStorage, u64)>,
        gate: Gate,
        event: MidiCaptureEvent,
    ) {
        let Some((capture, performance_frame)) = capture.as_mut() else {
            return;
        };
        if !capture.is_active() {
            return;
        }
        let occurrence_id = u64::from(gate.id.get());
        if occurrence_id <= capture.first_occurrence {
            return;
        }
        let Some(activation) = capture.binding.and_then(|binding| binding.hardware) else {
            return;
        };
        let _ = capture.push(AcceptedMidiNote {
            source: MidiCaptureSource::Hardware {
                activation,
                channel: gate.channel,
            },
            occurrence_id,
            performance_frame: *performance_frame,
            event,
        });
    }

    fn release_all(
        &mut self,
        events: &mut Vec<ForeignNote>,
        capture: &mut Option<(&mut CaptureStorage, u64)>,
    ) -> bool {
        if self.held > self.remaining {
            return false;
        }
        self.sustain_channels = 0;
        self.remaining -= self.held;
        self.held = 0;
        for gate in &mut self.notes {
            if let Some(gate) = gate.take() {
                events.push(gate.event(ForeignNoteKind::Off, 0));
                Self::record_gate(capture, gate, MidiCaptureEvent::Off);
            }
        }
        true
    }

    fn stage_expression(
        &mut self,
        (channel, pitch): (u8, u8),
        batch: &mut Batch,
        events: &mut Vec<ForeignNote>,
        capture: &mut Option<(&mut CaptureStorage, u64)>,
        capture_event: Option<MidiCaptureEvent>,
        event: impl FnOnce(Gate) -> ForeignNote,
    ) {
        if let Some(gate) = self
            .notes
            .iter()
            .flatten()
            .find(|gate| gate.channel == channel && gate.pitch == pitch)
            .copied()
        {
            if self.remaining == 0 {
                return;
            }
            events.push(event(gate));
            if let Some(capture_event) = capture_event {
                Self::record_gate(capture, gate, capture_event);
            }
            self.remaining -= 1;
        }
        // Orphan expression belongs to no active occurrence on this input.
        batch.consumed += 1;
    }

    pub(super) fn stage(
        &mut self,
        input: Option<&Input>,
        batch: &mut Batch,
        next_id: &mut u64,
        events: &mut Vec<ForeignNote>,
        mut capture: Option<(&mut CaptureStorage, u64)>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let current = input
            .and_then(|input| input.root.live_monitor_input())
            .zip(batch.notes.as_ref())
            .filter(|(queue, notes)| queue.same_current_activation(notes.activation));
        let activation = current.map(|(_, notes)| notes.activation);
        if self.activation != activation || (activation.is_none() && self.held()) {
            if !self.release_all(events, &mut capture) {
                return Ok(());
            }
            self.activation = activation;
        }
        let Some((queue, notes)) = current else {
            return Ok(());
        };
        let Some(event) = notes.events().get(batch.consumed).copied() else {
            return Ok(());
        };

        let (channel, pitch, value, kind) = match event {
            LiveNoteEvent::NoteOn {
                channel,
                pitch,
                velocity,
            } => (channel, pitch, velocity, ForeignNoteKind::On),
            LiveNoteEvent::NoteOff {
                channel,
                pitch,
                velocity,
            } => (channel, pitch, velocity, ForeignNoteKind::Off),
            LiveNoteEvent::PolyPressure {
                channel,
                pitch,
                value,
            } => {
                self.stage_expression(
                    (channel, pitch),
                    batch,
                    events,
                    &mut capture,
                    (value <= 127).then_some(MidiCaptureEvent::Pressure { value }),
                    |gate| gate.event(ForeignNoteKind::PolyPressure, value),
                );
                return Ok(());
            }
            LiveNoteEvent::ControlChange { channel, cc, value } => {
                if cc == 64 && value >= 64 {
                    self.sustain_channels |= 1_u16 << channel;
                    batch.consumed += 1;
                    return Ok(());
                }
                if (cc == 64 && value < 64) || cc == 121 {
                    let sustained_count = self
                        .notes
                        .iter()
                        .flatten()
                        .filter(|gate| gate.channel == channel && gate.sustained)
                        .count();
                    if sustained_count > self.remaining {
                        return Ok(());
                    }
                    self.sustain_channels &= !(1_u16 << channel);
                    self.remaining -= sustained_count;
                    self.held -= sustained_count;
                    for slot in &mut self.notes {
                        if slot.is_some_and(|gate| gate.channel == channel && gate.sustained)
                            && let Some(gate) = slot.take()
                        {
                            events.push(gate.event(ForeignNoteKind::Off, 0));
                            Self::record_gate(&mut capture, gate, MidiCaptureEvent::Off);
                        }
                    }
                    batch.consumed += 1;
                    return Ok(());
                }
                if self.remaining == 0 {
                    return Ok(());
                }
                events.push(ForeignNote::control_change(
                    0, channel, cc, value, None, true,
                ));
                self.remaining -= 1;
                batch.consumed += 1;
                return Ok(());
            }
            LiveNoteEvent::NotePitchBend {
                channel,
                pitch,
                cents,
            } => {
                let capture_event = (hex_project::MIN_NOTE_PITCH_OFFSET_CENTS
                    ..=hex_project::MAX_NOTE_PITCH_OFFSET_CENTS)
                    .contains(&cents)
                    .then_some(MidiCaptureEvent::PitchBend { cents });
                self.stage_expression(
                    (channel, pitch),
                    batch,
                    events,
                    &mut capture,
                    capture_event,
                    |gate| {
                        ForeignNote::pitch_bend(
                            0,
                            channel,
                            note_pitch_bend(cents),
                            Some(gate.id),
                            true,
                        )
                    },
                );
                return Ok(());
            }
            LiveNoteEvent::NoteTimbre {
                channel,
                pitch,
                value,
            } => {
                self.stage_expression(
                    (channel, pitch),
                    batch,
                    events,
                    &mut capture,
                    (value <= 127).then_some(MidiCaptureEvent::Timbre { value }),
                    |gate| ForeignNote::control_change(0, channel, 74, value, Some(gate.id), true),
                );
                return Ok(());
            }
            LiveNoteEvent::AllNotesOff => {
                if self.release_all(events, &mut capture) {
                    batch.consumed += 1;
                }
                return Ok(());
            }
        };
        let previous = self.notes.iter().position(|gate| {
            gate.is_some_and(|gate| gate.channel == channel && gate.pitch == pitch)
        });
        let on = kind == ForeignNoteKind::On;
        if !on && (self.sustain_channels & (1_u16 << channel)) != 0 {
            if let Some(gate) = previous.and_then(|index| self.notes[index].as_mut()) {
                gate.sustained = true;
            }
            batch.consumed += 1;
            return Ok(());
        }
        let cost = usize::from(previous.is_some()) + usize::from(on);
        if cost > self.remaining {
            return Ok(());
        }
        if let Some(gate) = previous.and_then(|index| self.notes[index].take()) {
            events.push(gate.event(ForeignNoteKind::Off, if on { 0 } else { value }));
            Self::record_gate(&mut capture, gate, MidiCaptureEvent::Off);
            self.held -= 1;
        }
        if on {
            let Some(slot) = self.notes.iter_mut().find(|slot| slot.is_none()) else {
                // A bounded refusal faults only this hardware activation. Its
                // existing gates are released now or at the next quantum.
                let _ = queue.fail_activation(notes.activation);
                self.release_all(events, &mut capture);
                return Ok(());
            };
            let gate = Gate {
                channel,
                pitch,
                id: next_note_id(next_id)?,
                sustained: false,
            };
            *slot = Some(gate);
            self.held += 1;
            events.push(gate.event(ForeignNoteKind::On, value));
            Self::record_gate(
                &mut capture,
                gate,
                MidiCaptureEvent::On {
                    pitch,
                    velocity: value,
                },
            );
        }
        self.remaining -= cost;
        batch.consumed += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_keyboard_runtime::ComputerKeyboardInput;
    use std::sync::Arc;

    #[test]
    fn a_full_quantum_defers_pressure_and_releases_without_acknowledging_them() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "midi".into(),
                },
            ))
            .unwrap()
        else {
            panic!("expected a MIDI track");
        };
        let input = Input {
            track,
            root: Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap()),
            detached: false,
        };
        let queue = input.root.live_notes().unwrap();
        let activation = input.root.begin_live_notes_activation_on_control().unwrap();
        for pitch in 0..NOTE_BUDGET as u8 {
            queue
                .publish(
                    activation,
                    LiveNoteEvent::NoteOn {
                        channel: 0,
                        pitch,
                        velocity: 90,
                    },
                )
                .unwrap();
        }
        let off = LiveNoteEvent::NoteOff {
            channel: 0,
            pitch: 0,
            velocity: 11,
        };
        let pressure = LiveNoteEvent::PolyPressure {
            channel: 0,
            pitch: 0,
            value: 37,
        };
        let bend = LiveNoteEvent::NotePitchBend {
            channel: 0,
            pitch: 0,
            cents: -4800,
        };
        let slide = LiveNoteEvent::NoteTimbre {
            channel: 0,
            pitch: 0,
            value: 64,
        };
        queue.publish(activation, bend).unwrap();
        queue.publish(activation, pressure).unwrap();
        queue.publish(activation, slide).unwrap();
        queue.publish(activation, off).unwrap();
        queue
            .publish(activation, LiveNoteEvent::AllNotesOff)
            .unwrap();
        let mut gates = Gates::default();
        let mut batch = Batch::default();
        let mut events = Vec::with_capacity(NOTE_BUDGET);
        let mut id = 0;
        batch.begin(Some(&input));
        for _ in 0..(NOTE_BUDGET + 2) {
            gates
                .stage(Some(&input), &mut batch, &mut id, &mut events, None)
                .unwrap();
        }
        batch.commit(Some(&input));
        assert_eq!(events.len(), NOTE_BUDGET);
        assert!(
            events
                .iter()
                .all(|event| event.kind == ForeignNoteKind::On && event.is_live)
        );
        assert_eq!(
            queue.snapshot().unwrap().events(),
            &[bend, pressure, slide, off, LiveNoteEvent::AllNotesOff]
        );

        let expected = events.iter().map(|event| event.note_id).collect::<Vec<_>>();
        events.clear();
        gates.reset_budget();
        batch.begin(Some(&input));
        for _ in 0..5 {
            gates
                .stage(Some(&input), &mut batch, &mut id, &mut events, None)
                .unwrap();
        }
        batch.commit(Some(&input));
        assert_eq!(
            queue.snapshot().unwrap().events(),
            &[LiveNoteEvent::AllNotesOff]
        );
        let [tuned, pressed, bright, released] = events.as_slice() else {
            panic!("expected the three expressions and release");
        };
        assert_eq!(
            (pressed.kind, pressed.value, pressed.note_id),
            (ForeignNoteKind::PolyPressure, 37, expected[0])
        );
        assert_eq!(
            *tuned,
            ForeignNote::pitch_bend(0, 0, -8192, expected[0], true)
        );
        assert_eq!(
            *bright,
            ForeignNote::control_change(0, 0, 74, 64, expected[0], true)
        );
        assert!(pressed.is_live);
        assert_eq!(
            (released.kind, released.value, released.note_id),
            (ForeignNoteKind::Off, 11, expected[0])
        );
        assert!(released.is_live);
        events.clear();
        gates.reset_budget();
        batch.begin(Some(&input));
        gates
            .stage(Some(&input), &mut batch, &mut id, &mut events, None)
            .unwrap();
        batch.commit(Some(&input));
        assert!(queue.snapshot().unwrap().is_empty());
        assert!(!gates.held());
        assert!(
            events
                .iter()
                .all(|event| event.kind == ForeignNoteKind::Off && event.is_live)
        );
        assert_eq!(
            events.iter().map(|event| event.note_id).collect::<Vec<_>>(),
            expected[1..]
        );
    }

    #[test]
    fn sustain_pedal_holds_hosted_vst3_gates_across_note_off_until_pedal_release() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "vst3-sustain".into(),
                },
            ))
            .unwrap()
        else {
            panic!("expected a MIDI track");
        };
        let input = Input {
            track,
            root: Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap()),
            detached: false,
        };
        let queue = input.root.live_notes().unwrap();
        let activation = input.root.begin_live_notes_activation_on_control().unwrap();

        // Hold pitch 60 and 64 on ch 0, press CC64 sustain, release pitch 60, send CC11 expression.
        queue
            .publish_at(
                activation,
                LiveNoteEvent::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
                1_000,
            )
            .unwrap();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::NoteOn {
                    channel: 0,
                    pitch: 64,
                    velocity: 90,
                },
                2_000,
            )
            .unwrap();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::ControlChange {
                    channel: 0,
                    cc: 64,
                    value: 127,
                },
                3_000,
            )
            .unwrap();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::NoteOff {
                    channel: 0,
                    pitch: 60,
                    velocity: 0,
                },
                4_000,
            )
            .unwrap();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::ControlChange {
                    channel: 0,
                    cc: 11,
                    value: 80,
                },
                5_000,
            )
            .unwrap();

        let mut gates = Gates::default();
        let mut batch = Batch::default();
        let mut events = Vec::with_capacity(NOTE_BUDGET);
        let mut id = 0;
        batch.begin(Some(&input));
        for _ in 0..5 {
            gates
                .stage(Some(&input), &mut batch, &mut id, &mut events, None)
                .unwrap();
        }
        batch.commit(Some(&input));

        // The two NoteOns and non-sustain CC11 should have fired; NoteOff for 60 is held by CC64.
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].kind, ForeignNoteKind::On);
        assert_eq!(events[1].kind, ForeignNoteKind::On);
        assert_eq!(
            (
                events[2].kind,
                events[2].channel,
                events[2].pitch,
                events[2].value
            ),
            (ForeignNoteKind::ControlChange, 0, 11, 80)
        );
        let id_60 = events[0].note_id;
        let id_64 = events[1].note_id;
        assert!(gates.held());

        // Release CC64 sustain pedal: pitch 60 releases, while still-held pitch 64 stays sounding.
        events.clear();
        gates.reset_budget();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::ControlChange {
                    channel: 0,
                    cc: 64,
                    value: 0,
                },
                6_000,
            )
            .unwrap();
        batch.begin(Some(&input));
        gates
            .stage(Some(&input), &mut batch, &mut id, &mut events, None)
            .unwrap();
        batch.commit(Some(&input));
        assert_eq!(events.len(), 1);
        assert_eq!(
            (events[0].kind, events[0].pitch, events[0].note_id),
            (ForeignNoteKind::Off, 60, id_60)
        );
        assert!(gates.held());

        // Now release pitch 64 normally without sustain.
        events.clear();
        gates.reset_budget();
        queue
            .publish_at(
                activation,
                LiveNoteEvent::NoteOff {
                    channel: 0,
                    pitch: 64,
                    velocity: 32,
                },
                7_000,
            )
            .unwrap();
        batch.begin(Some(&input));
        gates
            .stage(Some(&input), &mut batch, &mut id, &mut events, None)
            .unwrap();
        batch.commit(Some(&input));
        assert_eq!(events.len(), 1);
        assert_eq!(
            (
                events[0].kind,
                events[0].pitch,
                events[0].value,
                events[0].note_id
            ),
            (ForeignNoteKind::Off, 64, 32, id_64)
        );
        assert!(!gates.held());
    }
}
