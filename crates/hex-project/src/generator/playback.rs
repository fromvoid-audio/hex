//! Control-side gates. Never persist synthetic identities or allocate them on
//! the audio thread. The compiler scopes each note key to its source clip.
use crate::{Invalid, MidiNote, MidiSource, NoteId};

pub struct PlaybackNotes<'a> {
    authored: &'a [MidiNote],
    generated: Vec<MidiNote>,
}

impl PlaybackNotes<'_> {
    pub fn iter(&self) -> impl Iterator<Item = &MidiNote> {
        self.authored.iter().chain(&self.generated)
    }

    pub fn len(&self) -> usize {
        self.authored.len() + self.generated.len()
    }

    pub fn is_empty(&self) -> bool {
        self.authored.is_empty() && self.generated.is_empty()
    }
}

impl MidiSource {
    /// Borrow authored notes including expression. Only allocate for live gates.
    pub fn playback_notes(&self) -> Result<PlaybackNotes<'_>, Invalid> {
        let authored = self.notes();
        let mut generated = Vec::new();
        if let Some(generator) = self.generator() {
            let gates = self.generated_notes()?;
            // Use one stable key per clock tick even when earlier ticks rest.
            // In the rare case of imported high IDs, find an unused key range.
            let span = super::Generator::MAX_STEPS as u64;
            let mut top = u64::MAX;
            if authored.iter().any(|note| note.id().0 > top - span) {
                let mut ids: Vec<_> = authored.iter().map(|note| note.id().0).collect();
                ids.sort_unstable();
                for id in ids.into_iter().rev() {
                    if id <= top - span {
                        break;
                    }
                    top = id - 1;
                }
            }
            generated.reserve_exact(gates.len());
            for n in gates {
                generated.push(MidiNote {
                    id: NoteId(top - n.start.raw() / generator.interval()),
                    active: true,
                    start: n.start,
                    duration: n.duration,
                    pitch: n.pitch,
                    channel: n.channel,
                    velocity: n.velocity,
                    expression: Default::default(),
                    expression_points: Vec::new(),
                });
            }
        }
        Ok(PlaybackNotes {
            authored,
            generated,
        })
    }

    pub(crate) fn materialize_generator(&mut self) -> Result<(), Invalid> {
        if self.generator.is_some() {
            let generated = self.playback_notes()?.generated;
            self.notes.extend(generated);
            self.generator = None;
        }
        Ok(())
    }
}
