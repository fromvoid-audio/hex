//! Monophonic last-note-wins parameter snapshot channel with optional glide.
//!
//! Each channel maps up to `MAX_NOTE_SNAPSHOT_NOTES` sorted MIDI pitches
//! (`0..=127`) to signed normalized parameter offsets (`-i16::MAX..=i16::MAX`,
//! scaling linearly to `-1.0..=1.0`). Mapped Note On events recall the note's
//! relative offset without accumulating on previous snapshots. Note Off never
//! resets the latched offset, and unmapped pitches leave the active or gliding
//! output untouched. When `glide_frames > 0`, a newly triggered mapped note
//! linearly interpolates from the currently effective output sample to the new
//! target so successive triggers never jump back to an earlier snapshot.
use crate::NativeInstrumentEvent;
use hex_lattice_contract::DeviceContractError as Error;

/// Maximum distinct MIDI pitches stored in one note-snapshot modulator.
pub const MAX_NOTE_SNAPSHOT_NOTES: usize = 128;

// Authored offsets range from -32767 to 32767, so zero remains a
// distinct, mapped target. The table is built once on the control thread.
const UNMAPPED: i16 = i16::MIN;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NoteSnapshotChannel {
    values: [i16; MAX_NOTE_SNAPSHOT_NOTES],
    glide_frames: u32,
    current: f32,
    start: f32,
    target: f32,
    elapsed: u32,
    gliding: bool,
    latched_pitch: Option<u8>,
}

impl NoteSnapshotChannel {
    pub(crate) fn note(&self) -> Option<u8> {
        self.latched_pitch
    }

    pub(crate) fn new(entries: &[(u8, i16)], glide_frames: u32) -> Result<Self, Error> {
        if entries.len() > MAX_NOTE_SNAPSHOT_NOTES {
            return Err(Error::InvalidParameterValue);
        }
        let mut values = [UNMAPPED; MAX_NOTE_SNAPSHOT_NOTES];
        for (index, &(pitch, value)) in entries.iter().enumerate() {
            if pitch > 127 || value == UNMAPPED {
                return Err(Error::InvalidParameterValue);
            }
            if index > 0 && entries[index - 1].0 >= pitch {
                return Err(Error::InvalidParameterValue);
            }
            values[usize::from(pitch)] = value;
        }
        Ok(Self {
            values,
            glide_frames,
            current: 0.0,
            start: 0.0,
            target: 0.0,
            elapsed: 0,
            gliding: false,
            latched_pitch: None,
        })
    }

    fn lookup(&self, pitch: u8) -> Option<f32> {
        let value = *self.values.get(usize::from(pitch))?;
        (value != UNMAPPED).then(|| f32::from(value) / f32::from(i16::MAX))
    }

    fn trigger(&mut self, pitch: u8) {
        let Some(target) = self.lookup(pitch) else {
            return;
        };
        self.latched_pitch = Some(pitch);
        if self.glide_frames == 0 {
            self.current = target;
            self.start = target;
            self.target = target;
            self.elapsed = 0;
            self.gliding = false;
        } else {
            self.start = self.current;
            self.target = target;
            self.elapsed = 0;
            self.gliding = true;
        }
    }

    pub(crate) fn inherit(&mut self, previous: Self) {
        self.current = previous.current;
        self.latched_pitch = previous.latched_pitch;
        if let Some(pitch) = previous.latched_pitch
            && let Some(new_target) = self.lookup(pitch)
        {
            if self.glide_frames == 0 {
                self.current = new_target;
                self.start = new_target;
                self.target = new_target;
                self.elapsed = 0;
                self.gliding = false;
            } else if (self.current - new_target).abs() > f32::EPSILON {
                self.start = self.current;
                self.target = new_target;
                self.elapsed = 0;
                self.gliding = true;
            } else {
                self.start = new_target;
                self.target = new_target;
                self.elapsed = 0;
                self.gliding = false;
            }
        } else {
            self.start = self.current;
            self.target = self.current;
            self.elapsed = 0;
            self.gliding = false;
        }
    }

    pub(crate) fn render(&mut self, events: &[NativeInstrumentEvent], output: &mut [f32]) {
        let mut cursor = 0usize;
        for (offset, sample) in output.iter_mut().enumerate() {
            while let Some(event) = events.get(cursor) {
                if event.frame_offset() > offset {
                    break;
                }
                if event.frame_offset() == offset
                    && let NativeInstrumentEvent::NoteOn { pitch, .. } = *event
                {
                    self.trigger(pitch);
                }
                cursor += 1;
            }
            if self.gliding {
                self.elapsed = self.elapsed.saturating_add(1);
                if self.elapsed >= self.glide_frames {
                    self.current = self.target;
                    self.gliding = false;
                } else {
                    let progress = f64::from(self.elapsed) / f64::from(self.glide_frames);
                    let start = f64::from(self.start);
                    let target = f64::from(self.target);
                    self.current = (start + (target - start) * progress) as f32;
                }
            }
            *sample = self.current;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note_on(frame_offset: usize, occurrence_id: u64, pitch: u8) -> NativeInstrumentEvent {
        NativeInstrumentEvent::NoteOn {
            frame_offset,
            occurrence_id,
            pitch,
            velocity: 100,
        }
    }

    fn note_off(frame_offset: usize, occurrence_id: u64) -> NativeInstrumentEvent {
        NativeInstrumentEvent::NoteOff {
            frame_offset,
            occurrence_id,
        }
    }

    #[test]
    fn full_keyboard_recalls_every_pitch_and_glides_across_block_boundaries() {
        let entries: Vec<_> = (0u8..=127)
            .map(|p| (p, (i16::from(p) - 64) * 500))
            .collect();
        let play = |frames, glide| {
            let mut channel = NoteSnapshotChannel::new(&entries, glide).unwrap();
            let mut out = [0.0; 128];
            for (pitches, samples) in entries.chunks(frames).zip(out.chunks_mut(frames)) {
                let events: Vec<_> = pitches
                    .iter()
                    .enumerate()
                    .map(|(i, &(pitch, _))| note_on(i, u64::from(pitch) + 1, pitch))
                    .collect();
                channel.render(&events, samples);
            }
            out
        };
        let instant = play(128, 0);
        for &(pitch, value) in &entries {
            assert_eq!(
                instant[usize::from(pitch)],
                f32::from(value) / f32::from(i16::MAX)
            );
        }
        let gliding = play(128, 16);
        assert_ne!(instant, gliding);
        for chunk in [1, 7, 31, 64] {
            assert_eq!(play(chunk, 0), instant);
            assert_eq!(play(chunk, 16), gliding);
        }
    }

    #[test]
    fn instant_snapshots_latch_across_note_off_ignore_unmapped_and_use_last_note_wins() {
        let mut channel = NoteSnapshotChannel::new(&[(60, i16::MAX), (64, -i16::MAX)], 0).unwrap();
        let mut output = [0.0; 8];
        let events = [
            note_on(1, 1, 60),
            note_off(2, 1),
            note_on(3, 2, 62), // unmapped note: leaves 60 latched
            note_off(4, 2),
            note_on(5, 3, 60), // same offset: last-note-wins selects 64
            note_on(5, 4, 64),
            note_off(6, 4),
        ];
        channel.render(&events, &mut output);
        assert_eq!(output, [0.0, 1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0]);
        assert_eq!(channel.note(), Some(64));
    }

    #[test]
    fn glide_interpolates_and_mid_glide_retrigger_starts_from_current_value() {
        let mut channel = NoteSnapshotChannel::new(&[(60, i16::MAX), (64, -i16::MAX)], 4).unwrap();
        let mut output = [0.0; 10];
        let events = [
            note_on(0, 1, 60), // 0.0 -> 1.0 over 4 samples: 0.25, 0.50, ...
            note_on(2, 2, 64), // mid-glide at 0.50 -> -1.0 over 4 samples (step -0.375)
            note_on(4, 3, 62), // unmapped: does not disturb active glide
        ];
        channel.render(&events, &mut output);
        let expected = [
            0.25, 0.5, 0.125, -0.25, -0.625, -1.0, -1.0, -1.0, -1.0, -1.0,
        ];
        for (actual, expect) in output.iter().zip(expected) {
            assert!(
                (actual - expect).abs() < 1e-6,
                "actual={actual} expected={expect}"
            );
        }
    }

    #[test]
    fn inherit_preserves_latched_state_and_rejects_malformed_tables() {
        assert!(NoteSnapshotChannel::new(&[(128, 0)], 0).is_err());
        assert!(NoteSnapshotChannel::new(&[(60, i16::MIN)], 0).is_err());
        assert!(NoteSnapshotChannel::new(&[(60, 0), (60, 1)], 0).is_err());
        assert!(NoteSnapshotChannel::new(&[(64, 0), (60, 1)], 0).is_err());
        let too_many: Vec<_> = (0..(MAX_NOTE_SNAPSHOT_NOTES as u8 + 1))
            .map(|pitch| (pitch, 0))
            .collect();
        assert!(NoteSnapshotChannel::new(&too_many, 0).is_err());

        let mut old = NoteSnapshotChannel::new(&[(60, i16::MAX)], 0).unwrap();
        let mut out = [0.0; 2];
        old.render(&[note_on(0, 1, 60)], &mut out);
        assert_eq!(out, [1.0, 1.0]);

        let mut updated = NoteSnapshotChannel::new(&[(60, 0)], 2).unwrap();
        updated.inherit(old);
        let mut out = [0.0; 3];
        updated.render(&[], &mut out);
        assert_eq!(out, [0.5, 0.0, 0.0]);
    }
}
