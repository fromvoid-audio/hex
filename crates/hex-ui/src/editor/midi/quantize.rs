//! Grid-aligned onset edits use the same validated MIDI batch as note dragging.
use super::super::{
    EditorView,
    midi_drag::{last_grid_at_or_before, snap_raw_aligned},
    musical_time::SnapGrid,
    viewport::Viewport,
};
use hex_project::{
    BeatTime, ClipId, Command, Invalid, MidiClip, MidiCommand, MidiNote, MidiNoteInsert,
    MidiNoteOccurrence, MidiNoteUpdate, MidiSource, MidiSourcePlayback, Project,
};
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
        self.apply_quantization(clip, self.quantized_note_updates(grid_step));
    }

    pub(in crate::editor) fn quantize_arrangement_clip(&mut self) {
        if self.edit_pending() || self.selected_clip_count() != 1 {
            return;
        }
        let Some((track, id)) = self.selected() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let project = &state.project;
        let Some(clip) = project
            .track(track)
            .and_then(|track| track.midi_clips().iter().find(|clip| clip.id() == id))
        else {
            return;
        };
        let Some((grid, viewport, width)) = self.nudge_grid_context(false) else {
            return;
        };
        if grid.is_off() {
            return;
        }
        let result = arrangement_updates(project, clip, grid, viewport, width);
        self.apply_quantization(id, result);
    }

    fn apply_quantization(&mut self, clip: ClipId, result: Result<Vec<MidiNoteUpdate>, Invalid>) {
        match result {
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
        quantized_updates(source, target_count, |note| {
            if !all_notes && !selection.contains(note.id()) {
                return Ok(None);
            }
            let last_start = source
                .source_length()
                .raw()
                .checked_sub(note.duration().raw())
                .ok_or(Invalid("midi note duration exceeds its source"))?;
            let Some(last_line) = last_grid_at_or_before(last_start, grid_step, origin) else {
                return Ok(None);
            };
            let start = snap_raw_aligned(note.start().raw(), grid, origin).min(last_line);
            Ok(Some(BeatTime::from_raw(start)))
        })
    }
}

fn arrangement_updates(
    project: &Project,
    clip: &MidiClip,
    grid: SnapGrid,
    viewport: Viewport,
    width: f32,
) -> Result<Vec<MidiNoteUpdate>, Invalid> {
    let resolved = grid
        .freeze_input_grid(project, viewport, width)
        .map_err(Invalid)?;
    let playback = clip.source_playback()?;
    quantized_updates(clip.source(), clip.notes().len(), |note| {
        let Some(onset) = first_onset(playback, note.start(), note.duration())? else {
            return Ok(None);
        };
        let absolute = clip
            .start()
            .raw()
            .checked_add(onset.timeline_start().raw())
            .ok_or(Invalid("midi onset overflow"))?;
        let snapped = resolved.snap_beat(project.tempo_map(), BeatTime::from_raw(absolute))?;
        if snapped.raw() == absolute {
            return Ok(None);
        }
        let candidate = |line: BeatTime| {
            shifted_note_start(
                playback,
                note,
                onset,
                i128::from(line.raw()) - i128::from(absolute),
            )
        };
        if let Some(start) = candidate(snapped)? {
            return Ok(Some(start));
        }
        // The nearest line may be outside the clip or truncate the gate.
        match grid.adjacent_beat(project, snapped, viewport, width, snapped.raw() < absolute) {
            Some(other) => candidate(other),
            None => Ok(None),
        }
    })
}

// One authored note can play many times. Use its first real onset, skipping
// a gate chased at the trim boundary, without expanding repeated clips.
pub(super) fn first_onset(
    playback: MidiSourcePlayback,
    start: BeatTime,
    duration: BeatTime,
) -> Result<Option<MidiNoteOccurrence>, Invalid> {
    Ok(playback
        .note_occurrences(start, duration)?
        .iter()
        .take(2)
        .find(|hit| !hit.starts_inside_gate()))
}

pub(super) fn shifted_note_start(
    playback: MidiSourcePlayback,
    note: &MidiNote,
    onset: MidiNoteOccurrence,
    delta: i128,
) -> Result<Option<BeatTime>, Invalid> {
    let source_delta = if playback.playback_reversed() {
        -delta
    } else {
        delta
    };
    let Ok(raw) = u64::try_from(i128::from(note.start().raw()) + source_delta) else {
        return Ok(None);
    };
    if raw
        .checked_add(note.duration().raw())
        .is_none_or(|end| end > playback.source_length().raw())
    {
        return Ok(None);
    }
    let start = BeatTime::from_raw(raw);
    let valid = first_onset(playback, start, note.duration())?.is_some_and(|hit| {
        hit.iteration() == onset.iteration()
            && hit.gate_duration() >= onset.gate_duration()
            && i128::from(hit.timeline_start().raw())
                == i128::from(onset.timeline_start().raw()) + delta
    });
    Ok(valid.then_some(start))
}

fn quantized_updates(
    source: &MidiSource,
    target_count: usize,
    snap: impl Fn(&MidiNote) -> Result<Option<BeatTime>, Invalid>,
) -> Result<Vec<MidiNoteUpdate>, Invalid> {
    let mut updates = Vec::new();
    updates
        .try_reserve_exact(target_count)
        .map_err(|_| Invalid("could not reserve quantized notes"))?;
    for note in source.notes() {
        if let Some(start) = snap(note)?
            && start != note.start()
        {
            updates.push(MidiNoteUpdate {
                note: note.id(),
                start,
                duration: note.duration(),
                pitch: note.pitch(),
                channel: note.channel(),
                velocity: note.velocity(),
            });
        }
    }
    preserve_gates(
        source,
        updates,
        "quantizing would overlap notes on the same pitch",
    )
}

pub(super) fn preserve_gates(
    source: &MidiSource,
    updates: Vec<MidiNoteUpdate>,
    conflict: &'static str,
) -> Result<Vec<MidiNoteUpdate>, Invalid> {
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
            moved.binary_search(&note.id()).is_err() && preview.existing_change(note.id()).is_some()
        })
    {
        return Err(Invalid(conflict));
    }
    Ok(updates)
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
