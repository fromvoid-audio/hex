//! Grid-aligned onset edits use the same validated MIDI batch as note dragging.
use super::super::{
    EditorView,
    midi_drag::{last_grid_at_or_before, snap_raw_aligned},
};
use hex_project::{BeatTime, Command, Invalid, MidiCommand, MidiNoteInsert, MidiNoteUpdate};
use hex_session::service::Request;

impl EditorView {
    pub(in crate::editor) fn quantize_midi_notes(&mut self) {
        if self.edit_pending() {
            return;
        }
        let Some(clip) = self.detail_midi_clip_data() else {
            return;
        };
        let Some(grid_step) = self.midi_editor.snap_grid.step_raw() else {
            return;
        };
        self.finish_live_midi_marquees();
        self.cancel_midi_note_gesture();
        match self.quantized_note_updates(grid_step) {
            Ok(notes) if !notes.is_empty() => {
                self.enqueue(Request::Edit(Command::from(MidiCommand::UpdateMidiNotes {
                    clip,
                    notes,
                })));
            }
            Ok(_) => {}
            Err(error) => self.error = Some(error.0.into()),
        }
    }

    fn quantized_note_updates(&self, grid_step: u64) -> Result<Vec<MidiNoteUpdate>, Invalid> {
        let source = self
            .midi_clip()
            .ok_or(Invalid("selected midi source is unavailable"))?;
        let selection = &self.midi_editor.selection;
        let all_notes = selection.is_empty();
        let target_count = if all_notes {
            source.notes().len()
        } else {
            selection.len()
        };
        let origin = source.source_start().raw();
        let grid = self.midi_editor.snap_grid;
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(target_count)
            .map_err(|_| Invalid("could not reserve quantized notes"))?;
        for note in source
            .notes()
            .iter()
            .filter(|note| all_notes || selection.contains(note.id()))
        {
            let last_start = source
                .source_length()
                .raw()
                .checked_sub(note.duration().raw())
                .ok_or(Invalid("midi note duration exceeds its source"))?;
            let Some(last_line) = last_grid_at_or_before(last_start, grid_step, origin) else {
                continue;
            };
            let start = snap_raw_aligned(note.start().raw(), grid, origin).min(last_line);
            if start != note.start().raw() {
                updates.push(MidiNoteUpdate {
                    note: note.id(),
                    start: BeatTime::from_raw(start),
                    duration: note.duration(),
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                });
            }
        }
        if updates.is_empty() {
            return Ok(updates);
        }

        // The regular editing command can overwrite notes on the same pitch.
        // Check the canonical preview before applying this length-preserving edit.
        let mut moved = Vec::new();
        let mut authored = Vec::new();
        moved
            .try_reserve_exact(updates.len())
            .map_err(|_| Invalid("could not reserve quantized note ids"))?;
        authored
            .try_reserve_exact(updates.len())
            .map_err(|_| Invalid("could not reserve quantization preview"))?;
        for update in &updates {
            moved.push(update.note);
            authored.push(MidiNoteInsert {
                active: true,
                start: update.start,
                duration: update.duration,
                pitch: update.pitch,
                channel: update.channel,
                velocity: update.velocity,
            });
        }
        let preview = source.preview_note_overwrite(&moved, &authored)?;
        moved.sort_unstable();
        if updates
            .iter()
            .enumerate()
            .any(|(index, update)| preview.authored_duration(index) != Some(update.duration))
            || source.notes().iter().any(|note| {
                moved.binary_search(&note.id()).is_err()
                    && preview.existing_change(note.id()).is_some()
            })
        {
            return Err(Invalid("quantizing would overlap notes on the same pitch"));
        }
        Ok(updates)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
