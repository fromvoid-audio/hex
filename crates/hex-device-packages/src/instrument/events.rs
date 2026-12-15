//! Event preflighting and C ABI v1 note/expressive event translation.

use super::runtime::InstalledInstrumentRuntime;
use crate::*;
use hex_lattice_contract::package_abi::{CAP_NOTE_PITCH_TIMBRE, CAP_NOTE_SLOTS, NOTE_SLOT_COUNT};

impl<const N: usize, const R: usize> InstalledInstrumentRuntime<N, R> {
    fn held_note(&self, occurrence: u64) -> Option<(usize, u8)> {
        self.active_occurrences
            .iter()
            .enumerate()
            .find_map(|(slot, entry)| {
                entry
                    .filter(|(id, _)| *id == occurrence)
                    .map(|(_, pitch)| (slot, pitch))
            })
    }

    pub(super) fn translate_event(
        &mut self,
        ev: NativeInstrumentEvent,
        local_offset: u32,
    ) -> Option<AbiNoteEvent> {
        let slotted = self.capabilities & CAP_NOTE_SLOTS != 0;
        // The identity lane overrides legacy slots. Keep channel zero (16
        // for per-note timbre) so ordinary v1 event validation still applies.
        let use_slots = slotted
            && self.capabilities & hex_lattice_contract::package_abi::CAP_VOICE_IDENTITIES == 0;
        let channel = |slot: usize| if use_slots { slot as u8 } else { 0 };
        match ev {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                let slot = self.active_occurrences[..self.voice_limit]
                    .iter()
                    .position(Option::is_none)?;
                self.active_occurrences[slot] = Some((occurrence_id, pitch));
                let detune_cents = self.note_detune_cents[usize::from(pitch.min(127))];
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_ON,
                    note: pitch,
                    channel: channel(slot),
                    reserved0: 0,
                    velocity: f32::from(velocity) / 127.0,
                    detune_cents,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                let (slot, pitch) = self.held_note(occurrence_id)?;
                self.active_occurrences[slot] = None;
                if self.max_release_tail_frames > 0 {
                    self.tail_frames_remaining = self.max_release_tail_frames;
                }
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_OFF,
                    note: pitch,
                    channel: channel(slot),
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NotePressure {
                occurrence_id,
                value,
                ..
            } => {
                let (slot, pitch) = self.held_note(occurrence_id.get())?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PRESSURE,
                    note: pitch,
                    channel: channel(slot),
                    reserved0: 0,
                    velocity: f32::from(value) / 127.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                let (slot, pitch) = self.held_note(occurrence_id.get())?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: pitch,
                    channel: channel(slot),
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: f32::from(cents),
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                let (slot, pitch) = self.held_note(occurrence_id.get())?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_CC,
                    note: NOTE_EVENT_CC_TIMBRE,
                    channel: if slotted {
                        NOTE_SLOT_COUNT + channel(slot)
                    } else {
                        pitch
                    },
                    reserved0: 0,
                    velocity: f32::from(value) / 127.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                let norm = NativeInstrumentExpression::PitchBend(value).normalized();
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: norm * 200.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => Some(AbiNoteEvent {
                sample_offset: local_offset,
                kind: NOTE_EVENT_CC,
                note: cc,
                channel: 0,
                reserved0: 0,
                velocity: f32::from(value) / 127.0,
                detune_cents: 0.0,
                reserved1: 0,
            }),
            NativeInstrumentEvent::Expression { expression, .. } => match expression {
                NativeInstrumentExpression::PitchBend(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: expression.normalized() * 200.0,
                    reserved1: 0,
                }),
                NativeInstrumentExpression::ChannelPressure(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PRESSURE,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: expression.normalized(),
                    detune_cents: 0.0,
                    reserved1: 0,
                }),
                NativeInstrumentExpression::ModWheel(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_CC,
                    note: 1,
                    channel: 0,
                    reserved0: 0,
                    velocity: expression.normalized(),
                    detune_cents: 0.0,
                    reserved1: 0,
                }),
            },
        }
    }

    pub(super) fn preflight_event_slice(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if self.instance.is_none() {
            return Err(NativeInstrumentRuntimeError::RuntimeBudgetExceeded);
        }
        if !self.bindings.matches(resources) {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        if resources.len() < self.bindings.len {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        if events.len() > PACKAGE_ABI_MAX_NOTE_EVENTS as usize {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let deferred_reset = self.deferred_reset_event_count();
        if deferred_reset > 0 {
            let sample_zero_events = events
                .iter()
                .take_while(|ev| ev.frame_offset() == 0)
                .count();
            if sample_zero_events.saturating_add(deferred_reset)
                > PACKAGE_ABI_MAX_NOTE_EVENTS as usize
            {
                return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
            }
        }
        if self.faulted {
            let mut last_offset = 0usize;
            for &ev in events {
                let offset = ev.frame_offset();
                if offset >= frame_count || offset < last_offset {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                last_offset = offset;
            }
            return Ok(());
        }
        let mut held = self.active_occurrences;
        let active = &mut held[..self.voice_limit];
        let mut last_offset = 0usize;
        for &ev in events {
            let offset = ev.frame_offset();
            if offset >= frame_count || offset < last_offset {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            last_offset = offset;
            match ev {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    velocity,
                    ..
                } => {
                    if occurrence_id == 0 || pitch > 127 || velocity == 0 || velocity > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if active
                        .iter()
                        .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let Some(slot) = active.iter_mut().find(|s| s.is_none()) else {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    };
                    *slot = Some((occurrence_id, pitch));
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if occurrence_id == 0 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let Some(slot) = active
                        .iter_mut()
                        .find(|s| matches!(s, Some((id, _)) if *id == occurrence_id))
                    else {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    };
                    *slot = None;
                }
                NativeInstrumentEvent::NotePressure {
                    occurrence_id,
                    value,
                    ..
                } => {
                    if !self.supports_note_expression() {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if value > 127
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NotePitchBend {
                    occurrence_id,
                    cents,
                    ..
                } => {
                    if self.capabilities & (CAP_NOTE_EXPRESSION | CAP_NOTE_PITCH_TIMBRE) == 0 {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if !(-9600..=9600).contains(&cents)
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NoteTimbre {
                    occurrence_id,
                    value,
                    ..
                } => {
                    if self.capabilities & (CAP_NOTE_EXPRESSION | CAP_NOTE_PITCH_TIMBRE) == 0 {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if value > 127
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::Expression { expression, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if !expression.is_valid() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if cc > 127 || value > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::PitchBend { value, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if !(-8192..=8191).contains(&value) {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
            }
        }
        Ok(())
    }
}
