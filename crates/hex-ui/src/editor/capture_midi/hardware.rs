//! Lifetime of one controller activation on the control and MIDI input threads.
use super::{Arc, CaptureMidiEventKind, CaptureMidiIngress, TrackId};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Idle,
    Used,
    Closed,
}

pub(in crate::editor) struct HardwareCapture {
    ingress: Arc<CaptureMidiIngress>,
    generation: u64,
    track: TrackId,
    // The ordered MIDI producer only tries this lock. Retirement serializes
    // the final release with any event already entering the capture queue.
    state: Mutex<State>,
}

impl HardwareCapture {
    pub(in crate::editor) fn new(
        ingress: Arc<CaptureMidiIngress>,
        generation: u64,
        track: TrackId,
    ) -> Arc<Self> {
        Arc::new(Self {
            ingress,
            generation,
            track,
            state: Mutex::new(State::Idle),
        })
    }

    pub(in crate::editor) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::replace(&mut *state, State::Closed) != State::Used {
            return;
        }
        let Some(mut context) = self.ingress.snapshot() else {
            self.ingress.report_loss();
            return;
        };
        if context.generation != self.generation {
            return;
        }
        context.track = Some(self.track);
        context.recording_midi = false;
        self.ingress
            .push_in_context(CaptureMidiEventKind::AllNotesOff, context);
    }

    pub(in crate::editor) fn hardware_input_lost(&self) {
        let Ok(state) = self.state.try_lock() else {
            return;
        };
        if *state != State::Closed
            && self.ingress.snapshot().is_none_or(|s| {
                s.generation == self.generation
                    && (*state == State::Used || (s.track == Some(self.track) && !s.recording_midi))
            })
        {
            self.ingress.report_loss();
        }
    }

    /// Map a decoded hardware MIDI wire event into a Capture MIDI event.
    pub(in crate::editor) fn push_hardware_note_event(&self, event: hex_midi::NoteEvent) {
        let kind = match event {
            hex_midi::NoteEvent::On {
                channel,
                pitch,
                velocity,
            } => CaptureMidiEventKind::NoteOn {
                channel,
                pitch,
                velocity,
            },
            hex_midi::NoteEvent::Off { channel, pitch, .. } => {
                CaptureMidiEventKind::NoteOff { channel, pitch }
            }
            hex_midi::NoteEvent::ControlChange {
                channel,
                cc: 64,
                value,
            } => CaptureMidiEventKind::Sustain {
                channel,
                down: value >= 64,
            },
            hex_midi::NoteEvent::PolyPressure {
                channel,
                pitch,
                value,
            } => CaptureMidiEventKind::PolyPressure {
                channel,
                pitch,
                value,
            },
            hex_midi::NoteEvent::NotePitchBend {
                channel,
                pitch,
                cents,
            } => CaptureMidiEventKind::NotePitchBend {
                channel,
                pitch,
                cents,
            },
            hex_midi::NoteEvent::NoteTimbre {
                channel,
                pitch,
                value,
            } => CaptureMidiEventKind::NoteTimbre {
                channel,
                pitch,
                value,
            },
            hex_midi::NoteEvent::AllNotesOff => CaptureMidiEventKind::AllNotesOff,
            hex_midi::NoteEvent::ControlChange { .. } | hex_midi::NoteEvent::InputLost(_) => {
                return;
            }
        };
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        if *state == State::Closed {
            return;
        }
        let Some(mut context) = self.ingress.snapshot() else {
            self.ingress.report_loss();
            return;
        };
        if context.generation != self.generation {
            return;
        }
        if context.track != Some(self.track) || context.recording_midi {
            // Releases for previously admitted notes still belong to this
            // activation when selection changes or recording begins.
            if *state != State::Used
                || !matches!(
                    kind,
                    CaptureMidiEventKind::AllNotesOff
                        | CaptureMidiEventKind::NoteOff { .. }
                        | CaptureMidiEventKind::NoteOn { velocity: 0, .. }
                        | CaptureMidiEventKind::Sustain { down: false, .. }
                )
            {
                return;
            }
            context.track = Some(self.track);
            context.recording_midi = false;
        }
        *state = State::Used;
        self.ingress.push_in_context(kind, context);
    }
}
