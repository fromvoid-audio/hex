//! Staged host events have distinct occurrence IDs from the physical keys.
//! The existing committed and speculative ledgers own them across retries.
use super::*;
use crate::{
    Invalid, MidiTiming,
    live_keyboard_runtime::replay::{Change, Held, ReplayFrame},
    midi_capture::replay::Scheduled,
};
use hex_lattice::foreign::ForeignNoteKind;

pub(super) const RESERVED: usize = MAX_FOREIGN_NOTES * 5;
const _: () = assert!(crate::midi_capture::replay::MAX_REPLAY_VOICES <= MAX_FOREIGN_NOTES);
#[derive(Clone, Copy)]
struct Key {
    id: NonZeroU32,
    serial: u64,
    index: usize,
    onset: u64,
    pitch: u8,
    channel: u8,
}

impl Key {
    fn note(self, kind: ForeignNoteKind, value: u8) -> ForeignNote {
        ForeignNote {
            frame: 0,
            channel: self.channel,
            pitch: self.pitch,
            value,
            kind,
            note_id: Some(self.id),
            is_live: false,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Gates([Option<Key>; MAX_FOREIGN_NOTES]);
impl Default for Gates {
    fn default() -> Self {
        Self([None; MAX_FOREIGN_NOTES])
    }
}
impl Gates {
    pub(super) fn held(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    pub(super) fn apply(
        &mut self,
        plan: Option<&mut ReplayFrame>,
        next_id: &mut u64,
        events: &mut Vec<ForeignNote>,
        frame: u64,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        // Preflight even if the host combined several sources in this segment.
        let Some(plan) = plan else {
            if self.held() {
                for key in self.0.iter_mut().filter_map(Option::take) {
                    if events.len() >= events.capacity() {
                        return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
                    }
                    events.push(key.note(ForeignNoteKind::Off, 0));
                }
            }
            return Ok(());
        };
        let (serial, changes) = plan.drain();
        if changes.is_empty() {
            return Ok(());
        }
        if events.capacity().saturating_sub(events.len()) < RESERVED {
            return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
        }
        for &change in changes {
            let (key, point) = match change {
                Change::Release(id) => {
                    if let Some(slot) = self
                        .0
                        .iter_mut()
                        .find(|k| k.is_some_and(|k| u64::from(k.id.get()) == id))
                        && let Some(key) = slot.take()
                    {
                        events.push(key.note(ForeignNoteKind::Off, 0));
                    }
                    continue;
                }
                Change::Express(id, point) => {
                    let Some(key) = self
                        .0
                        .iter()
                        .flatten()
                        .find(|k| u64::from(k.id.get()) == id)
                    else {
                        continue;
                    };
                    (*key, Some(point))
                }
                Change::Attack {
                    index,
                    channel,
                    pitch,
                    velocity,
                    expression,
                } => {
                    let slot = self
                        .0
                        .iter_mut()
                        .find(|k| k.is_none())
                        .ok_or(MutableInstrumentRuntimeError::OccurrenceCapacity)?;
                    let key = Key {
                        id: next_note_id(next_id)?,
                        serial,
                        index,
                        onset: frame,
                        pitch,
                        channel,
                    };
                    *slot = Some(key);
                    events.push(key.note(ForeignNoteKind::On, velocity));
                    (key, expression)
                }
            };
            if let Some(p) = point {
                events.push(ForeignNote::pitch_bend(
                    0,
                    key.channel,
                    note_pitch_bend(p.pitch_offset_cents),
                    Some(key.id),
                    false,
                ));
                events.push(ForeignNote::control_change(
                    0,
                    key.channel,
                    74,
                    p.timbre,
                    Some(key.id),
                    false,
                ));
                events.push(key.note(ForeignNoteKind::PolyPressure, p.pressure));
            }
        }
        Ok(())
    }
}

impl ForeignArrangement {
    pub(in crate::session_playback) fn holds_recorded_gate(&self, serial: u64) -> bool {
        self.generators.iter().flatten().any(|g| {
            g.committed
                .replay
                .0
                .iter()
                .flatten()
                .any(|k| k.serial == serial)
        })
    }

    pub(in crate::session_playback) fn stage_recorded_midi(
        &mut self,
        track: Option<u64>,
        scheduled: Option<Scheduled<'_>>,
        timing: &dyn MidiTiming,
        frame: u64,
    ) -> Result<u64, Invalid> {
        let Some((keyboard, capture)) = self.keyboard.as_ref().zip(self.capture.as_mut()) else {
            return Ok(u64::MAX);
        };
        let Some(runtime) = self
            .generators
            .iter()
            .flatten()
            .find(|g| g.track == keyboard.track)
        else {
            return Ok(u64::MAX);
        };
        let held = runtime.scratch.replay.0.iter().flatten().map(|k| Held {
            id: u64::from(k.id.get()),
            token: k.serial,
            key: k.index,
            onset: k.onset,
        });
        capture.replay.stage(
            scheduled.filter(|_| track == Some(keyboard.track.value()) && !keyboard.detached),
            timing,
            frame,
            held,
        )
    }
}
