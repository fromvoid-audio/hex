//! Preserve stock attack, gain quantization, phase and release. Resolve
//! pitch and velocity on control so note-on is one bounded table lookup.
use hex_devices::{PreparedVoice, SineTable};
use hex_lattice_contract::package_abi::*;

#[derive(Clone, Copy)]
struct Voice {
    note: PreparedVoice,
    id: u64,
    age: u64,
    gate: u64,
}

pub struct Bank {
    table: SineTable,
    prepared: Box<[Option<PreparedVoice>]>,
    voices: Vec<Voice>,
}

impl Bank {
    pub fn copy_history(&mut self, old: &Self) {
        // Both banks reserve the 64-voice limit at construction.
        self.voices.clear();
        self.voices.extend_from_slice(&old.voices);
    }

    pub fn new(rate: u32, hz: &[f64; 128]) -> Option<Self> {
        let table = SineTable::new();
        table.prepare_voice(rate, 0, 1).ok()?;
        let prepared = (0..128u8)
            .flat_map(|pitch| (1..=127u8).map(move |velocity| (pitch, velocity)))
            .map(|(pitch, velocity)| {
                table
                    .prepare_voice_frequency(rate, hz[usize::from(pitch)], velocity)
                    .ok()
            })
            .collect();
        Some(Self {
            table,
            prepared,
            voices: Vec::with_capacity(64),
        })
    }

    pub fn active_ids(&self, out: &mut [u64]) -> usize {
        for (dst, voice) in out.iter_mut().zip(&self.voices) {
            *dst = voice.id;
        }
        out[..self.voices.len()].sort_unstable();
        self.voices.len()
    }
    fn event(&mut self, event: &AbiNoteEvent, id: u64) -> Option<()> {
        match event.kind {
            NOTE_EVENT_ON => {
                let velocity = (event.velocity * 127.).round() as u8;
                let index = usize::from(event.note) * 127 + usize::from(velocity.checked_sub(1)?);
                let note = (*self.prepared.get(index)?)?;
                // If release tails fill the rest of the bank,
                // retire the oldest released occurrence before admitting more.
                if self.voices.len() == 64 {
                    let released = self.voices.iter().position(|v| v.gate != u64::MAX)?;
                    self.voices.remove(released);
                }
                self.voices.push(Voice {
                    note,
                    id,
                    age: 0,
                    gate: u64::MAX,
                });
            }
            NOTE_EVENT_OFF => {
                let v = self
                    .voices
                    .iter_mut()
                    .find(|v| v.id == id && v.gate == u64::MAX)?;
                v.gate = v.age;
            }
            _ => return None,
        }
        Some(())
    }

    pub fn render(
        &mut self,
        block: &mut [[f32; 2]],
        mut events: &[AbiNoteEvent],
        mut ids: &[u64],
        gains: &[super::Gain],
        flags: u32,
    ) -> Option<()> {
        if flags & PROCESS_RESET != 0 {
            self.voices.clear();
        }
        for (frame, out) in block.iter_mut().enumerate() {
            while let Some((e, rest)) = events
                .split_first()
                .filter(|(e, _)| e.sample_offset as usize == frame)
            {
                let (&id, tail) = ids.split_first()?;
                ids = tail;
                self.event(e, id)?;
                events = rest;
            }
            let mut sample = 0.;
            self.voices.retain_mut(|v| {
                let value = self.table.sample(v.note, v.age, v.gate);
                sample += match gains.binary_search_by_key(&v.id, |g| g.occurrence_id()) {
                    Ok(i) => (f64::from(value) * gains[i].value_at_offset(frame as u64)) as f32,
                    Err(_) => value,
                };
                v.age = v.age.saturating_add(1);
                v.age < v.gate.saturating_add(v.note.release_frames())
            });
            *out = [sample; 2];
        }
        events.is_empty().then_some(())
    }
}
