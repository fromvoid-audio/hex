//! Lossless processor event conversion. Ordering and block length are
//! validated by the surrounding MIDI batch owner.
use super::{NativeMidiProcessorError as Error, valid_payload};
use crate::{NativeInstrumentEvent as Event, NativeInstrumentExpression as Expression};
use hex_lattice_contract::package_abi::*;
use std::num::NonZeroU64;

impl TryFrom<Event> for AbiMidiEvent {
    type Error = Error;
    fn try_from(event: Event) -> Result<Self, Error> {
        if !valid_payload(event) {
            return Err(Error::InvalidEventPayload);
        }
        let frame_offset =
            u32::try_from(event.frame_offset()).map_err(|_| Error::InvalidEventPayload)?;
        let (kind, occurrence_id, key, value) = match event {
            Event::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => (MIDI_ON, occurrence_id, pitch, i32::from(velocity)),
            Event::NoteOff { occurrence_id, .. } => (MIDI_OFF, occurrence_id, 0, 0),
            Event::NotePressure {
                occurrence_id,
                value,
                ..
            } => (MIDI_PRESSURE, occurrence_id.get(), 0, i32::from(value)),
            Event::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => (MIDI_TIMBRE, occurrence_id.get(), 0, i32::from(value)),
            Event::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => (MIDI_NOTE_BEND, occurrence_id.get(), 0, i32::from(cents)),
            Event::ControlChange { cc, value, .. } => (MIDI_CC, 0, cc, i32::from(value)),
            Event::PitchBend { value, .. } => (MIDI_BEND, 0, 0, i32::from(value)),
            Event::Expression { expression, .. } => match expression {
                Expression::PitchBend(v) => (MIDI_EXPRESSION_BEND, 0, 0, i32::from(v)),
                Expression::ModWheel(v) => (MIDI_WHEEL, 0, 0, i32::from(v)),
                Expression::ChannelPressure(v) => (MIDI_CHANNEL_PRESSURE, 0, 0, i32::from(v)),
            },
        };
        Ok(Self {
            frame_offset,
            kind,
            occurrence_id,
            key: u32::from(key),
            value,
        })
    }
}

impl TryFrom<AbiMidiEvent> for Event {
    type Error = Error;
    fn try_from(raw: AbiMidiEvent) -> Result<Self, Error> {
        let AbiMidiEvent {
            frame_offset,
            kind,
            occurrence_id,
            key,
            value,
        } = raw;
        let frame_offset = frame_offset as usize;
        let invalid = Error::InvalidEventPayload;
        let note = || NonZeroU64::new(occurrence_id).ok_or(invalid);
        let byte = || u8::try_from(value).map_err(|_| invalid);
        let signed = || i16::try_from(value).map_err(|_| invalid);
        let key = u8::try_from(key).map_err(|_| invalid)?;
        let event = match (kind, occurrence_id, key) {
            (MIDI_ON, _, _) => Self::NoteOn {
                frame_offset,
                occurrence_id,
                pitch: key,
                velocity: byte()?,
            },
            (MIDI_OFF, _, 0) if value == 0 => Self::NoteOff {
                frame_offset,
                occurrence_id,
            },
            (MIDI_PRESSURE, _, 0) => Self::NotePressure {
                frame_offset,
                occurrence_id: note()?,
                value: byte()?,
            },
            (MIDI_TIMBRE, _, 0) => Self::NoteTimbre {
                frame_offset,
                occurrence_id: note()?,
                value: byte()?,
            },
            (MIDI_NOTE_BEND, _, 0) => Self::NotePitchBend {
                frame_offset,
                occurrence_id: note()?,
                cents: signed()?,
            },
            (MIDI_CC, 0, _) => Self::ControlChange {
                frame_offset,
                cc: key,
                value: byte()?,
            },
            (MIDI_BEND, 0, 0) => Self::PitchBend {
                frame_offset,
                value: signed()?,
            },
            (_, 0, 0) => Self::Expression {
                frame_offset,
                expression: match kind {
                    MIDI_EXPRESSION_BEND => Expression::PitchBend(signed()?),
                    MIDI_WHEEL => Expression::ModWheel(byte()?),
                    MIDI_CHANNEL_PRESSURE => Expression::ChannelPressure(byte()?),
                    _ => return Err(invalid),
                },
            },
            _ => return Err(invalid),
        };
        valid_payload(event).then_some(event).ok_or(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_processor_records_preserve_identity_and_expression() {
        let id = u64::MAX;
        for (kind, occurrence_id, key, value) in [
            (MIDI_ON, id, 127, 99),
            (MIDI_OFF, id, 0, 0),
            (MIDI_PRESSURE, id, 0, 127),
            (MIDI_TIMBRE, id, 0, 0),
            (MIDI_NOTE_BEND, id, 0, -9600),
            (MIDI_CC, 0, 64, 127),
            (MIDI_BEND, 0, 0, -8192),
            (MIDI_EXPRESSION_BEND, 0, 0, 8191),
            (MIDI_WHEEL, 0, 0, 71),
            (MIDI_CHANNEL_PRESSURE, 0, 0, 2),
        ] {
            let record = AbiMidiEvent {
                kind,
                occurrence_id,
                key,
                value,
                frame_offset: u32::MAX,
            };
            let event = Event::try_from(record).unwrap();
            assert_eq!(AbiMidiEvent::try_from(event), Ok(record));
        }
    }
    #[test]
    fn refuse_noncanonical_or_truncated_payloads() {
        for (kind, occurrence_id, key, value) in [
            (0, 0, 0, 0),
            (MIDI_ON, 0, 63, 90),
            (MIDI_ON, 2, 63, 0),
            (MIDI_OFF, 1, 0, 1),
            (MIDI_PRESSURE, 0, 0, 1),
            (MIDI_TIMBRE, 1, 0, 257),
            (MIDI_NOTE_BEND, 1, 0, 9601),
            (MIDI_CC, 1, 64, 127),
            (MIDI_CC, 0, 128, 127),
            (MIDI_BEND, 0, 0, -8193),
            (MIDI_EXPRESSION_BEND, 0, 0, 65536),
            (MIDI_WHEEL, 0, 1, 2),
            (MIDI_CHANNEL_PRESSURE, 0, 0, 128),
        ] {
            assert_eq!(
                Event::try_from(AbiMidiEvent {
                    kind,
                    occurrence_id,
                    key,
                    value,
                    frame_offset: 0
                }),
                Err(Error::InvalidEventPayload)
            );
        }
        #[cfg(target_pointer_width = "64")]
        assert!(
            AbiMidiEvent::try_from(Event::NoteOff {
                occurrence_id: 1,
                frame_offset: usize::MAX
            })
            .is_err()
        );
    }
}
