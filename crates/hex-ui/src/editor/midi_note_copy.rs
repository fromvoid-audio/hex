//! Copied and split notes retain musical geometry; the project allocates fresh identities.
//! Canonical overwrite, source growth and history remain in the existing edit.
use super::{
    EditorView,
    midi_group_drag::{GroupNote, capture_selected_notes},
};
use hex_project::{
    BeatTime, ClipId, Command, MidiCommand, MidiExpressiveNoteInsert, MidiNote, MidiNoteInsert,
    NoteExpression, NoteExpressionPoint,
};
use hex_session::service::Request;

pub(super) fn insertions(
    notes: &[GroupNote],
    delta: u64,
) -> Result<Vec<MidiNoteInsert>, &'static str> {
    if notes.is_empty() || notes.len() > hex_project::midi_note_capacity() {
        return Err("invalid midi copy selection");
    }
    let mut result = Vec::new();
    result
        .try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve midi copies")?;
    for note in notes {
        let start = note
            .start
            .checked_add(delta)
            .ok_or("midi copy exceeds beat range")?;
        start
            .checked_add(note.duration)
            .filter(|_| note.duration > 0)
            .ok_or("midi copy exceeds beat range")?;
        if note.pitch > 127 || note.channel > 15 || !(1..=127).contains(&note.velocity) {
            return Err("invalid midi copy note");
        }
        result.push(MidiNoteInsert {
            active: note.active,
            start: BeatTime::from_raw(start),
            duration: BeatTime::from_raw(note.duration),
            pitch: note.pitch,
            channel: note.channel,
            velocity: note.velocity,
        });
    }
    Ok(result)
}

fn keyboard_delta(notes: &[GroupNote], step: Option<u64>) -> Result<u64, &'static str> {
    let start = notes
        .iter()
        .map(|n| n.start)
        .min()
        .ok_or("select notes to duplicate")?;
    let end = notes
        .iter()
        .try_fold(0_u64, |end, note| {
            note.start
                .checked_add(note.duration)
                .map(|next| end.max(next))
        })
        .ok_or("midi copy exceeds beat range")?;
    let (start, end) = if let Some(step) = step {
        if step == 0 {
            return Err("invalid midi copy grid");
        }
        let end = end
            .checked_add(step - 1)
            .and_then(|n| (n / step).checked_mul(step))
            .ok_or("midi copy exceeds beat range")?;
        (start / step * step, end)
    } else {
        (start, end)
    };
    end.checked_sub(start)
        .filter(|delta| *delta > 0)
        .ok_or("invalid midi copy span")
}

/// Paste the complete notes, including any parts outside the dragged interval.
/// The first onset lands on the cursor, just as for a rectangular selection.
fn paste_notes(
    notes: &[MidiNote],
    clip: ClipId,
    cursor: u64,
    length: u64,
) -> Result<MidiCommand, &'static str> {
    let first = notes
        .iter()
        .map(|n| n.start().raw())
        .min()
        .ok_or("copy midi notes first")?;
    let mut insert = Vec::new();
    insert
        .try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve pasted midi notes")?;
    let mut grow = false;
    for note in notes {
        let start = cursor
            .checked_add(note.start().raw() - first)
            .ok_or("midi paste exceeds beat range")?;
        let end = start
            .checked_add(note.duration().raw())
            .ok_or("midi paste exceeds beat range")?;
        grow |= end > length;
        insert.push(MidiExpressiveNoteInsert {
            active: note.active(),
            start: BeatTime::from_raw(start),
            duration: note.duration(),
            pitch: note.pitch(),
            channel: note.channel(),
            velocity: note.velocity(),
            expression: note.expression(),
            expression_points: note.expression_points().to_vec(),
        });
    }
    if !grow {
        return Ok(MidiCommand::AddMidiNotesWithExpression {
            clip,
            notes: insert,
        });
    }
    // The existing source growth command carries plain notes only.
    if insert
        .iter()
        .any(|note| !note.expression.is_default() || !note.expression_points.is_empty())
    {
        return Err("extend the midi source before pasting notes with expression here");
    }
    Ok(MidiCommand::EditMidiNotesWithSourceExtent {
        clip,
        remove: Vec::new(),
        insert: insert
            .into_iter()
            .map(|note| MidiNoteInsert {
                active: note.active,
                start: note.start,
                duration: note.duration,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            })
            .collect(),
    })
}

// Curves use note-relative offsets. Keep the interpolated value on both
// sides of a crossing segment without duplicating an existing point.
fn split_expression(
    initial: NoteExpression,
    points: &[NoteExpressionPoint],
    at: BeatTime,
) -> (
    Vec<NoteExpressionPoint>,
    NoteExpression,
    Vec<NoteExpressionPoint>,
) {
    let value = super::midi_expression_ui::evaluate_note_expression_curve(initial, points, at);
    let (before, after) = points.split_at(points.partition_point(|p| p.offset < at));
    let mut left = before.to_vec();
    let mut right = after.to_vec();
    if let Some(first) = after.first() {
        let boundary = NoteExpressionPoint {
            offset: at,
            pitch_offset_cents: value.pitch_offset_cents,
            timbre: value.timbre,
            pressure: value.pressure,
        };
        left.push(boundary);
        if !before.is_empty() && first.offset > at {
            right.insert(0, boundary);
        }
    }
    for point in &mut right {
        point.offset = BeatTime::from_raw(point.offset.raw() - at.raw());
    }
    (left, value, right)
}

impl EditorView {
    fn piano_note_edit_ready(&self) -> bool {
        let editor = &self.midi_editor;
        self.audio_detail.clip_view_open
            && !self.device_panel.active
            && !self.edit_pending()
            && !self.has_blocking_overlay()
            && editor.note_gesture.is_none()
            && editor.group_gesture.is_none()
            && editor.time_selection.gesture.is_none()
            && !editor.ruler.held()
            && editor.active_trim_drag.is_none()
            && editor.pan.gesture.is_none()
            && editor.marquee.is_none()
            && !self.velocity_marquee_active()
            && editor.velocity.gesture.is_none()
            && editor.creation.is_none()
            && editor.stroke.is_none()
    }

    pub(super) fn split_piano_notes(&mut self) {
        if !self.piano_note_edit_ready() || self.midi_canvas_edit_blocked() {
            return;
        }
        let (Some(clip), Some(source), Some(cursor)) = (
            self.detail_midi_clip_data(),
            self.midi_clip(),
            self.midi_editor.marker,
        ) else {
            return;
        };
        let mut remove = Vec::new();
        let mut insert = Vec::new();
        for note in source.notes() {
            let offset = cursor.saturating_sub(note.start().raw());
            if offset == 0 || offset >= note.duration().raw() {
                continue;
            }
            let at = BeatTime::from_raw(offset);
            let (left_points, value, right_points) =
                split_expression(note.expression(), note.expression_points(), at);
            let left = MidiExpressiveNoteInsert {
                active: note.active(),
                start: note.start(),
                duration: at,
                pitch: note.pitch(),
                channel: note.channel(),
                velocity: note.velocity(),
                expression: note.expression(),
                expression_points: left_points,
            };
            let right = MidiExpressiveNoteInsert {
                start: BeatTime::from_raw(cursor),
                duration: BeatTime::from_raw(note.duration().raw() - offset),
                expression: value,
                expression_points: right_points,
                ..left
            };
            remove.push(note.id());
            insert.extend([left, right]);
        }
        if !remove.is_empty() {
            self.enqueue(Request::Edit(Command::from(
                MidiCommand::EditMidiNotesWithExpression {
                    clip,
                    remove,
                    insert,
                },
            )));
        }
    }

    pub(super) fn copy_piano_notes(&mut self) {
        if !self.piano_note_edit_ready() {
            return;
        }
        let Some(source) = self.midi_clip() else {
            return;
        };
        let selection = &self.midi_editor.selection;
        if selection.is_empty() {
            self.error = Some("select notes to copy".into());
            return;
        }
        let mut notes = Vec::new();
        if notes.try_reserve_exact(selection.len()).is_err() {
            self.error = Some("could not reserve copied midi notes".into());
            return;
        }
        notes.extend(
            source
                .notes()
                .iter()
                .filter(|n| selection.contains(n.id()))
                .cloned(),
        );
        if notes.len() != selection.len() {
            self.error = Some("midi selection changed · select the notes again".into());
            return;
        }
        self.midi_editor.copied_notes = notes;
        self.error = None;
        self.status = "copied midi notes".into();
    }

    pub(super) fn paste_piano_notes(&mut self) {
        if !self.piano_note_edit_ready() {
            return;
        }
        let (Some(clip), Some(source)) = (self.detail_midi_clip_data(), self.midi_clip()) else {
            return;
        };
        match paste_notes(
            &self.midi_editor.copied_notes,
            clip,
            self.midi_editor.marker.unwrap_or(0),
            source.source_length().raw(),
        ) {
            Ok(command) => {
                self.enqueue(Request::Edit(Command::from(command)));
            }
            Err(error) => self.error = Some(error.into()),
        }
    }

    pub(super) fn duplicate_piano_notes(&mut self) {
        if self.edit_pending() {
            return;
        }
        if self.midi_editor.selection.is_empty() {
            self.error = Some("select notes to duplicate".into());
            return;
        }
        let Some(clip) = self.detail_midi_clip_data() else {
            return;
        };
        let result = self
            .state
            .as_ref()
            .and_then(|state| state.project.midi_source(clip))
            .ok_or("midi copy source is unavailable")
            .and_then(|source| {
                let mut notes = capture_selected_notes(
                    source.notes().iter().map(|note| GroupNote {
                        id: note.id(),
                        active: note.active(),
                        start: note.start().raw(),
                        duration: note.duration().raw(),
                        pitch: note.pitch(),
                        channel: note.channel(),
                        velocity: note.velocity(),
                    }),
                    self.midi_editor.selection.ids(),
                )?;
                notes.sort_unstable_by_key(|note| note.id);
                let delta = keyboard_delta(&notes, self.midi_editor.snap_grid.step_raw())?;
                insertions(&notes, delta)
            });
        match result {
            Ok(insert) => {
                self.finish_live_midi_marquees();
                self.cancel_midi_note_gesture();
                self.enqueue(Request::Edit(Command::from(
                    hex_project::MidiCommand::EditMidiNotesWithSourceExtent {
                        clip,
                        remove: Vec::new(),
                        insert,
                    },
                )));
            }
            Err(error) => self.error = Some(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_on_an_expression_point_keeps_one_endpoint_in_each_half() {
        let point = |ticks, pressure| NoteExpressionPoint {
            offset: BeatTime::from_raw(ticks),
            pitch_offset_cents: -23,
            timbre: 45,
            pressure,
        };
        let points = [point(0, 5), point(3, 80), point(8, 15)];
        let (left, value, right) =
            split_expression(NoteExpression::default(), &points, BeatTime::from_raw(3));
        assert_eq!(left, points[..2]);
        assert_eq!(
            (value.pitch_offset_cents, value.timbre, value.pressure),
            (-23, 45, 80)
        );
        assert_eq!(right, [point(0, 80), point(5, 15)]);
    }
}
