//! Stateless selected-note capture, parameter edits, nudges, and shared bounds.

use crate::midi_drag::HitKind;
use hex_project::{BeatTime, MidiNoteUpdate, NoteId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupNote {
    pub id: NoteId,
    pub active: bool,
    pub start: u64,
    pub duration: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
}

/// Capture the selected members from one clip snapshot. IDs are expected to be
/// sorted and unique, as provided by `MidiSelection`.
pub fn capture_selected_notes(
    notes: impl Iterator<Item = GroupNote>,
    selected: &[NoteId],
) -> Result<Vec<GroupNote>, &'static str> {
    if selected.is_empty()
        || selected.len() > hex_project::midi_note_capacity()
        || selected.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err("invalid selected midi note ids");
    }
    let mut originals = Vec::new();
    originals
        .try_reserve_exact(selected.len())
        .map_err(|_| "could not reserve selected midi notes")?;
    for note in notes {
        if selected.binary_search(&note.id).is_ok() {
            originals.push(note);
        }
    }
    if originals.len() != selected.len() {
        return Err("selected midi notes changed · edit canceled");
    }
    Ok(originals)
}

#[derive(Clone, Copy)]
pub enum GroupParameter {
    Pitch(i16),
    Duration(i8),
    Velocity(i16),
}

/// Build one all-or-nothing parameter update while keeping each note's other
/// fields intact. Parameter buttons refuse the whole edit at a boundary.
pub fn parameter_updates(
    originals: &[GroupNote],
    clip_length: u64,
    parameter: GroupParameter,
    grid_step: u64,
) -> Result<Option<Vec<MidiNoteUpdate>>, &'static str> {
    if originals.is_empty()
        || originals.len() > hex_project::midi_note_capacity()
        || clip_length == 0
    {
        return Err("invalid selected midi note set");
    }
    if grid_step == 0 {
        return Err("invalid midi grid step");
    }
    let mut updates = Vec::new();
    updates
        .try_reserve_exact(originals.len())
        .map_err(|_| "could not reserve group midi parameter edit")?;
    let mut changed = false;
    for note in originals {
        note.start
            .checked_add(note.duration)
            .filter(|end| note.duration > 0 && *end <= clip_length)
            .ok_or("selected midi note exceeds clip bounds")?;
        if note.pitch > 127 || note.channel > 15 || !(1..=127).contains(&note.velocity) {
            return Err("invalid selected midi note");
        }
        let (duration, pitch, velocity) = match parameter {
            GroupParameter::Pitch(delta) => {
                let pitch = i32::from(note.pitch) + i32::from(delta);
                if !(0..=127).contains(&pitch) {
                    return Err("group pitch edit exceeds midi range");
                }
                (note.duration, pitch as u8, note.velocity)
            }
            GroupParameter::Duration(delta) => {
                let delta = i128::from(delta) * i128::from(grid_step);
                let duration = u64::try_from(i128::from(note.duration) + delta)
                    .ok()
                    .filter(|duration| *duration > 0)
                    .ok_or("group length edit exceeds note range")?;
                if note.start.checked_add(duration).is_none() {
                    return Err("group length edit exceeds note range");
                }
                (duration, note.pitch, note.velocity)
            }
            GroupParameter::Velocity(delta) => {
                let velocity = i32::from(note.velocity) + i32::from(delta);
                if !(1..=127).contains(&velocity) {
                    return Err("group velocity edit exceeds midi range");
                }
                (note.duration, note.pitch, velocity as u8)
            }
        };
        changed |= duration != note.duration || pitch != note.pitch || velocity != note.velocity;
        updates.push(MidiNoteUpdate {
            note: note.id,
            start: BeatTime::from_raw(note.start),
            duration: BeatTime::from_raw(duration),
            pitch,
            channel: note.channel,
            velocity,
        });
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(updates))
}

/// Resolve one common time/pitch offset against every admitted member.
/// Callers validate unique IDs when admitting the immutable selection.
pub fn resolve_common_delta(
    originals: &[GroupNote],
    clip_length: u64,
    requested_time: i128,
    requested_pitch: i16,
) -> Result<(i128, i16), &'static str> {
    Ok(GroupLimits::new(originals, clip_length)?.movement(requested_time, requested_pitch))
}

/// Extrema of an immutable selection. Only the shortest note constrains
/// shrinking, even when the snap modifier changes the minimum gate mid-drag.
#[derive(Clone, Copy)]
pub(super) struct GroupLimits {
    pub(super) min_start: u64,
    room_after: u64,
    shortest: u64,
    min_pitch: u8,
    max_pitch: u8,
}

impl GroupLimits {
    fn new(originals: &[GroupNote], clip_length: u64) -> Result<Self, &'static str> {
        if originals.is_empty()
            || originals.len() > hex_project::midi_note_capacity()
            || clip_length == 0
        {
            return Err("invalid selected midi note set");
        }
        let mut min_start = u64::MAX;
        let mut max_end = 0_u64;
        let mut min_pitch = 127_u8;
        let mut max_pitch = 0_u8;
        let mut shortest = u64::MAX;
        for note in originals {
            if note.duration == 0
                || note.pitch > 127
                || note.channel > 15
                || !(1..=127).contains(&note.velocity)
            {
                return Err("invalid selected midi note");
            }
            let end = note
                .start
                .checked_add(note.duration)
                .filter(|end| *end <= clip_length)
                .ok_or("selected midi note exceeds clip bounds")?;
            shortest = shortest.min(note.duration);
            min_start = min_start.min(note.start);
            max_end = max_end.max(end);
            min_pitch = min_pitch.min(note.pitch);
            max_pitch = max_pitch.max(note.pitch);
        }
        Ok(Self {
            min_start,
            room_after: clip_length - max_end,
            shortest,
            min_pitch,
            max_pitch,
        })
    }

    /// Validate against the captured clip, then allow pointer edits to grow it.
    pub(super) fn for_drag(
        originals: &[GroupNote],
        clip_length: u64,
    ) -> Result<Self, &'static str> {
        let mut limits = Self::new(originals, clip_length)?;
        limits.room_after += u64::MAX - clip_length;
        Ok(limits)
    }

    pub(super) fn movement(self, requested_time: i128, requested_pitch: i16) -> (i128, i16) {
        let time = requested_time.clamp(-i128::from(self.min_start), i128::from(self.room_after));
        let pitch =
            requested_pitch.clamp(-i16::from(self.min_pitch), i16::from(127 - self.max_pitch));
        (time, pitch)
    }

    pub(super) fn resize_delta(
        self,
        kind: HitKind,
        requested: i128,
        minimum: u64,
        source_prefix: u64,
    ) -> Result<i128, &'static str> {
        if minimum == 0 {
            return Err("invalid group resize");
        }
        let shrink = i128::from(self.shortest.saturating_sub(minimum));
        Ok(match kind {
            HitKind::Move => return Err("invalid group resize"),
            HitKind::ResizeLeading => requested.clamp(
                -i128::from(self.min_start) - i128::from(source_prefix),
                shrink,
            ),
            HitKind::ResizeTrailing => requested.clamp(-shrink, i128::from(self.room_after)),
        })
    }
}

/// Build one validated batch for a keyboard nudge. A common zero delta is a
/// no-op and deliberately returns no command payload.
pub fn nudge_updates(
    originals: &[GroupNote],
    clip_length: u64,
    requested_time: i128,
    requested_pitch: i16,
) -> Result<Option<Vec<MidiNoteUpdate>>, &'static str> {
    let (time, pitch) =
        resolve_common_delta(originals, clip_length, requested_time, requested_pitch)?;
    if time == 0 && pitch == 0 {
        return Ok(None);
    }
    let mut updates = Vec::new();
    updates
        .try_reserve_exact(originals.len())
        .map_err(|_| "could not reserve group midi nudge")?;
    for note in originals {
        let start = u64::try_from(i128::from(note.start) + time)
            .map_err(|_| "group midi nudge exceeds beat range")?;
        let pitch = u8::try_from(i16::from(note.pitch) + pitch)
            .map_err(|_| "group midi nudge exceeds pitch range")?;
        updates.push(MidiNoteUpdate {
            note: note.id,
            start: BeatTime::from_raw(start),
            duration: BeatTime::from_raw(note.duration),
            pitch,
            channel: note.channel,
            velocity: note.velocity,
        });
    }
    Ok(Some(updates))
}

#[cfg(test)]
mod tests {
    use super::{
        GroupLimits, GroupNote, GroupParameter, HitKind, capture_selected_notes, nudge_updates,
        parameter_updates,
    };
    use crate::midi_group_drag::test_support::{CLIP, fixture};
    use hex_project::{BeatTime, Command};

    #[test]
    fn resize_delta_clamps_bounds_and_rejects_invalid_inputs() {
        let beat = BeatTime::ONE.raw();
        let f = fixture(&[(beat / 2, beat, 60), (2 * beat, beat / 8, 64)]);
        let limits = GroupLimits::new(&f.notes, CLIP).unwrap();
        assert_eq!(
            limits
                .resize_delta(HitKind::ResizeLeading, i128::MIN, beat / 4, 0)
                .unwrap(),
            -i128::from(beat / 2)
        );
        assert_eq!(
            limits
                .resize_delta(HitKind::ResizeLeading, i128::MAX, beat / 4, 0)
                .unwrap(),
            0
        );
        assert_eq!(
            limits
                .resize_delta(HitKind::ResizeTrailing, i128::MIN, beat / 4, 0)
                .unwrap(),
            0
        );
        assert_eq!(
            GroupLimits::for_drag(&f.notes, CLIP)
                .unwrap()
                .resize_delta(HitKind::ResizeTrailing, i128::MAX, beat / 4, 0)
                .unwrap(),
            i128::from(u64::MAX - 2 * beat - beat / 8)
        );
        assert!(
            limits
                .resize_delta(HitKind::ResizeLeading, 0, 0, 0)
                .is_err()
        );
        assert!(GroupLimits::new(&[], CLIP).is_err());
        assert!(
            GroupLimits::new(
                &[GroupNote {
                    start: u64::MAX,
                    ..f.notes[0]
                }],
                CLIP
            )
            .is_err()
        );
    }

    #[test]
    fn drag_limits_follow_the_earliest_shortest_and_latest_notes_independently() {
        let f = fixture(&[(80, 5, 65), (10, 20, 100), (90, 30, 2)]);
        let limits = GroupLimits::for_drag(&f.notes, CLIP).unwrap();
        assert_eq!(limits.movement(i128::MIN, i16::MAX), (-10, 27));
        assert_eq!(
            limits.movement(i128::MAX, i16::MIN),
            (i128::from(u64::MAX - 120), -2)
        );
        assert_eq!(
            limits.resize_delta(HitKind::ResizeLeading, -50, 2, 7),
            Ok(-17)
        );
        assert_eq!(limits.resize_delta(HitKind::ResizeLeading, 50, 2, 0), Ok(3));
        assert_eq!(
            limits.resize_delta(HitKind::ResizeTrailing, -50, 2, 0),
            Ok(-3)
        );
        assert_eq!(
            limits.resize_delta(HitKind::ResizeTrailing, -50, 8, 0),
            Ok(0)
        );
    }

    #[test]
    fn keyboard_nudge_preserves_mixed_off_grid_timing_gate_and_expression() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat / 3, beat / 8, 60), (beat + beat / 7, beat / 512, 63)]);
        let before = fixture.notes.clone();
        let updates = nudge_updates(&before, CLIP, i128::from(beat / 4), 1)
            .unwrap()
            .unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].start.raw(), before[0].start + beat / 4);
        assert_eq!(updates[1].start.raw(), before[1].start + beat / 4);
        for (update, original) in updates.iter().zip(&before) {
            assert_eq!(update.duration.raw(), original.duration);
            assert_eq!(update.pitch, original.pitch + 1);
            assert_eq!(update.channel, original.channel);
            assert_eq!(update.velocity, original.velocity);
        }
    }

    #[test]
    fn octave_nudge_preserves_pitch_intervals_and_note_metadata() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat / 3, beat / 8, 60), (beat + beat / 7, beat / 512, 65)]);
        let before = fixture.notes;
        let updates = nudge_updates(&before, CLIP, 0, 12).unwrap().unwrap();
        assert_eq!(updates[0].pitch, 72);
        assert_eq!(updates[1].pitch, 77);
        assert_eq!(i16::from(updates[1].pitch) - i16::from(updates[0].pitch), 5);
        for (update, original) in updates.iter().zip(&before) {
            assert_eq!(update.start.raw(), original.start);
            assert_eq!(update.duration.raw(), original.duration);
            assert_eq!(update.channel, original.channel);
            assert_eq!(update.velocity, original.velocity);
        }
    }

    #[test]
    fn octave_nudge_uses_one_common_edge_delta_and_noops_when_blocked() {
        let beat = BeatTime::ONE.raw();
        let near_edge = fixture(&[(beat, beat / 8, 115), (2 * beat, beat / 8, 120)]);
        let updates = nudge_updates(&near_edge.notes, CLIP, 0, 12)
            .unwrap()
            .unwrap();
        assert_eq!(updates[0].pitch, 122);
        assert_eq!(updates[1].pitch, 127);
        assert_eq!(i16::from(updates[1].pitch) - i16::from(updates[0].pitch), 5);

        let blocked = fixture(&[(beat, beat / 8, 121), (2 * beat, beat / 8, 127)]);
        assert!(
            nudge_updates(&blocked.notes, CLIP, 0, 12)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn group_parameter_edits_change_only_the_requested_field_and_preserve_expression() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat / 3, beat / 8, 60), (beat + beat / 7, beat / 512, 63)]);
        let before = fixture.notes;

        let pitch = parameter_updates(&before, CLIP, GroupParameter::Pitch(1), beat / 16)
            .unwrap()
            .unwrap();
        let length = parameter_updates(&before, CLIP, GroupParameter::Duration(1), beat / 16)
            .unwrap()
            .unwrap();
        let velocity = parameter_updates(&before, CLIP, GroupParameter::Velocity(-8), beat / 16)
            .unwrap()
            .unwrap();

        for (index, original) in before.iter().enumerate() {
            for update in [&pitch[index], &length[index], &velocity[index]] {
                assert_eq!(update.note, original.id);
                assert_eq!(update.start.raw(), original.start);
                assert_eq!(update.channel, original.channel);
            }
            assert_eq!(pitch[index].duration.raw(), original.duration);
            assert_eq!(pitch[index].pitch, original.pitch + 1);
            assert_eq!(pitch[index].velocity, original.velocity);
            assert_eq!(length[index].duration.raw(), original.duration + beat / 16);
            assert_eq!(length[index].pitch, original.pitch);
            assert_eq!(length[index].velocity, original.velocity);
            assert_eq!(velocity[index].duration.raw(), original.duration);
            assert_eq!(velocity[index].pitch, original.pitch);
            assert_eq!(velocity[index].velocity, original.velocity - 8);
        }
    }

    #[test]
    fn group_parameter_edits_refuse_the_whole_batch_at_any_member_boundary() {
        let beat = BeatTime::ONE.raw();
        let pitch_edge = fixture(&[(beat, beat / 8, 126), (2 * beat, beat / 8, 127)]);
        assert_eq!(
            parameter_updates(&pitch_edge.notes, CLIP, GroupParameter::Pitch(1), beat / 16,),
            Err("group pitch edit exceeds midi range")
        );

        let short_edge = fixture(&[(beat, beat / 32, 60), (2 * beat, beat / 8, 62)]);
        assert_eq!(
            parameter_updates(
                &short_edge.notes,
                CLIP,
                GroupParameter::Duration(-1),
                beat / 16,
            ),
            Err("group length edit exceeds note range")
        );

        let end_edge = fixture(&[(beat, beat / 8, 60), (CLIP - beat / 16, beat / 16, 62)]);
        let extended = parameter_updates(
            &end_edge.notes,
            CLIP,
            GroupParameter::Duration(1),
            beat / 16,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            extended[1].start.raw() + extended[1].duration.raw(),
            CLIP + beat / 16
        );

        let mut overflow_notes = end_edge.notes;
        overflow_notes[1].start = u64::MAX - beat / 16;
        overflow_notes[1].duration = beat / 16;
        assert_eq!(
            parameter_updates(
                &overflow_notes,
                u64::MAX,
                GroupParameter::Duration(1),
                beat / 16,
            ),
            Err("group length edit exceeds note range")
        );

        let velocity_edge = fixture(&[(beat, beat / 8, 60), (2 * beat, beat / 8, 62)]);
        let mut notes = velocity_edge.notes;
        notes[1].velocity = 4;
        assert_eq!(
            parameter_updates(&notes, CLIP, GroupParameter::Velocity(-8), beat / 16),
            Err("group velocity edit exceeds midi range")
        );

        let velocity_high_edge = fixture(&[(beat, beat / 8, 60), (2 * beat, beat / 8, 62)]);
        let mut notes = velocity_high_edge.notes;
        notes[1].velocity = 120;
        assert_eq!(
            parameter_updates(&notes, CLIP, GroupParameter::Velocity(8), beat / 16),
            Err("group velocity edit exceeds midi range")
        );
    }

    #[test]
    fn group_parameter_noop_returns_no_batch() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat, beat / 8, 60), (2 * beat, beat / 8, 62)]);
        assert!(
            parameter_updates(&fixture.notes, CLIP, GroupParameter::Pitch(0), beat / 16,)
                .unwrap()
                .is_none()
        );
        assert!(
            parameter_updates(&fixture.notes, CLIP, GroupParameter::Duration(0), beat / 16,)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn selected_group_capture_rejects_missing_or_stale_ids() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat, beat / 8, 60), (2 * beat, beat / 8, 62)]);
        let selected = [fixture.notes[0].id, fixture.notes[1].id];
        let captured =
            capture_selected_notes(fixture.notes.clone().into_iter(), &selected).unwrap();
        assert_eq!(captured, fixture.notes);

        assert_eq!(
            capture_selected_notes(
                fixture.notes[..1].iter().copied(),
                &[selected[0], selected[1]],
            ),
            Err("selected midi notes changed · edit canceled")
        );
        assert_eq!(
            capture_selected_notes(fixture.notes.into_iter(), &[selected[1], selected[0]]),
            Err("invalid selected midi note ids")
        );
    }

    #[test]
    fn keyboard_nudge_clamps_common_onset_and_pitch_deltas_at_every_boundary() {
        let beat = BeatTime::ONE.raw();
        let at_start = fixture(&[(0, beat / 8, 0), (beat / 3, beat / 512, 2)]);
        assert!(
            nudge_updates(&at_start.notes, CLIP, -i128::from(beat / 4), -1)
                .unwrap()
                .is_none()
        );

        let at_end = fixture(&[
            (CLIP - beat / 4, beat / 4, 125),
            (CLIP - beat / 8, beat / 8, 127),
        ]);
        assert!(
            nudge_updates(&at_end.notes, CLIP, i128::from(beat / 4), 1)
                .unwrap()
                .is_none()
        );

        let mixed = fixture(&[(beat, beat / 8, 0), (2 * beat, beat / 8, 127)]);
        let updates = nudge_updates(&mixed.notes, CLIP, i128::from(beat / 4), 1)
            .unwrap()
            .unwrap();
        assert!(updates.iter().all(|update| update.start.raw() > 0));
        assert_eq!(updates[0].pitch, 0);
        assert_eq!(updates[1].pitch, 127);
    }

    #[test]
    fn one_group_keyboard_batch_is_one_undo_redo_step_and_noop_keeps_redo() {
        let beat = BeatTime::ONE.raw();
        let mut project_fixture =
            fixture(&[(beat / 3, beat / 8, 60), (beat + beat / 7, beat / 512, 63)]);
        let before = project_fixture.editor.project().clone();
        let updates = nudge_updates(&project_fixture.notes, CLIP, i128::from(beat / 4), 1)
            .unwrap()
            .unwrap();
        project_fixture
            .editor
            .execute(Command::from(hex_project::MidiCommand::UpdateMidiNotes {
                clip: project_fixture.clip,
                notes: updates,
            }))
            .unwrap();
        let after = project_fixture.editor.project().clone();
        assert_ne!(after, before);
        assert!(project_fixture.editor.undo());
        assert_eq!(project_fixture.editor.project(), &before);
        assert!(project_fixture.editor.redo());
        assert_eq!(project_fixture.editor.project(), &after);
        assert!(project_fixture.editor.undo());
        assert!(project_fixture.editor.can_redo());
        let boundary = fixture(&[(0, beat / 4, 60), (beat, beat / 8, 63)]);
        assert!(
            nudge_updates(&boundary.notes, CLIP, -i128::from(beat), 0)
                .unwrap()
                .is_none()
        );
        assert!(project_fixture.editor.can_redo());
    }

    #[test]
    fn one_group_parameter_batch_is_one_undo_redo_step_and_leaves_unselected_notes_unchanged() {
        let beat = BeatTime::ONE.raw();
        let mut project_fixture = fixture(&[
            (beat / 3, beat / 8, 60),
            (beat + beat / 7, beat / 512, 63),
            (3 * beat, beat / 4, 71),
        ]);
        let before = project_fixture.editor.project().clone();
        let updates = parameter_updates(
            &project_fixture.notes[..2],
            CLIP,
            GroupParameter::Velocity(8),
            beat / 16,
        )
        .unwrap()
        .unwrap();
        project_fixture
            .editor
            .execute(Command::from(hex_project::MidiCommand::UpdateMidiNotes {
                clip: project_fixture.clip,
                notes: updates,
            }))
            .unwrap();
        let after = project_fixture.editor.project().clone();
        assert_ne!(after, before);
        assert_eq!(
            after.midi_note(project_fixture.notes[2].id).unwrap(),
            before.midi_note(project_fixture.notes[2].id).unwrap()
        );
        assert!(project_fixture.editor.undo());
        assert_eq!(project_fixture.editor.project(), &before);
        assert!(project_fixture.editor.redo());
        assert_eq!(project_fixture.editor.project(), &after);
    }

    #[test]
    fn one_octave_group_edit_is_one_history_step_and_preserves_unselected_metadata() {
        let beat = BeatTime::ONE.raw();
        let mut project_fixture = fixture(&[
            (beat / 3, beat / 8, 60),
            (beat + beat / 7, beat / 512, 65),
            (3 * beat, beat / 4, 71),
        ]);
        let before = project_fixture.editor.project().clone();
        let selected = &project_fixture.notes[..2];
        let updates = nudge_updates(selected, CLIP, 0, 12).unwrap().unwrap();
        project_fixture
            .editor
            .execute(Command::from(hex_project::MidiCommand::UpdateMidiNotes {
                clip: project_fixture.clip,
                notes: updates,
            }))
            .unwrap();
        let after = project_fixture.editor.project().clone();
        assert_ne!(after, before);
        for note in selected {
            let changed = after.midi_note(note.id).unwrap();
            assert_eq!(changed.pitch(), note.pitch + 12);
            assert_eq!(changed.start().raw(), note.start);
            assert_eq!(changed.duration().raw(), note.duration);
            assert_eq!(changed.channel(), note.channel);
            assert_eq!(changed.velocity(), note.velocity);
        }
        let unselected = project_fixture.notes[2];
        assert_eq!(
            after.midi_note(unselected.id).unwrap(),
            before.midi_note(unselected.id).unwrap()
        );
        assert!(project_fixture.editor.undo());
        assert_eq!(project_fixture.editor.project(), &before);
        assert!(project_fixture.editor.redo());
        assert_eq!(project_fixture.editor.project(), &after);
    }
}
