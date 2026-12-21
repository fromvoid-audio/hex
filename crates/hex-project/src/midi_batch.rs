//! Shared atomic admission, compaction and append logic for MIDI batch edits.
use crate::{
    BeatTime, ClipId, Created, Invalid, MidiNote, MidiNoteInsert, NoteId, Project,
    midi::note_count, midi_note_capacity,
};

pub(crate) fn edit(
    project: &mut Project,
    clip_id: ClipId,
    remove: Vec<NoteId>,
    insert: Vec<MidiNoteInsert>,
) -> Result<Created, Invalid> {
    edit_bounded(project, clip_id, remove, insert, None)
}

pub(crate) fn edit_with_source_extent(
    project: &mut Project,
    clip_id: ClipId,
    remove: Vec<NoteId>,
    insert: Vec<MidiNoteInsert>,
) -> Result<Created, Invalid> {
    let target = project
        .midi_source(clip_id)
        .ok_or(Invalid("midi clip no longer exists"))?;
    let length = extended_source_length(target.source_length(), &insert)?;
    edit_bounded(project, clip_id, remove, insert, Some(length))
}

/// Range authoring retains silent destination time as well as note ends and
/// per-note MPE expression. The caller has checked the complete extent before
/// entering atomic batch admission. Empty growth changes only extent;
/// empty/no-growth remains a true no-op.
pub(crate) fn edit_range_expressive(
    project: &mut Project,
    clip_id: ClipId,
    insert: Vec<crate::MidiExpressiveNoteInsert>,
    length: BeatTime,
) -> Result<Created, Invalid> {
    let old = project
        .midi_source(clip_id)
        .ok_or(Invalid("midi clip no longer exists"))?;
    if length < old.source_length() {
        return Err(Invalid("midi range cannot shrink its source"));
    }
    if insert.is_empty() {
        if length != old.source_length() {
            project.midi_source_mut(clip_id)?.source_length = length;
        }
        return Ok(Created::None);
    }
    if insert.len() > midi_note_capacity() {
        return Err(Invalid("midi note batch exceeds note limit"));
    }
    for note in &insert {
        note.expression.validate()?;
        crate::midi::validate_note_expression_points(&note.expression_points, note.duration)?;
    }
    apply_notes(
        project,
        clip_id,
        Vec::new(),
        insert,
        Some(length),
        |note| MidiNoteInsert {
            active: note.active,
            start: note.start,
            duration: note.duration,
            pitch: note.pitch,
            channel: note.channel,
            velocity: note.velocity,
        },
        |mut note, duration| {
            if duration < note.duration {
                note.expression_points.truncate(
                    note.expression_points
                        .partition_point(|p| p.offset <= duration),
                );
            }
            (note.expression, note.expression_points)
        },
    )
}

/// Checked extent calculation shared with the closed MIDI history proof.
pub(crate) fn extended_source_length(
    length: BeatTime,
    insert: &[MidiNoteInsert],
) -> Result<BeatTime, Invalid> {
    if insert.len() > midi_note_capacity() {
        return Err(Invalid("midi note batch exceeds note limit"));
    }
    insert.iter().try_fold(length, |length, note| {
        let end = note
            .start
            .raw()
            .checked_add(note.duration.raw())
            .ok_or(Invalid("midi note end overflow"))?;
        Ok(BeatTime::from_raw(length.raw().max(end)))
    })
}

fn edit_bounded(
    project: &mut Project,
    clip_id: ClipId,
    remove: Vec<NoteId>,
    insert: Vec<MidiNoteInsert>,
    source_length: Option<BeatTime>,
) -> Result<Created, Invalid> {
    apply_notes(
        project,
        clip_id,
        remove,
        insert,
        source_length,
        |note| *note,
        |_, _| Default::default(),
    )
}

fn apply_notes<N>(
    project: &mut Project,
    clip_id: ClipId,
    remove: Vec<NoteId>,
    insert: Vec<N>,
    source_length: Option<BeatTime>,
    plain: impl Fn(&N) -> MidiNoteInsert,
    expression: impl Fn(N, BeatTime) -> (crate::NoteExpression, Vec<crate::NoteExpressionPoint>),
) -> Result<Created, Invalid> {
    if remove.is_empty() && insert.is_empty() {
        return Err(Invalid("midi note edit batch must not be empty"));
    }
    if remove.len() > midi_note_capacity() || insert.len() > midi_note_capacity() {
        return Err(Invalid("midi note batch exceeds note limit"));
    }

    let target = project
        .midi_source(clip_id)
        .ok_or(Invalid("midi clip no longer exists"))?;
    let length = source_length.unwrap_or_else(|| target.source_length());
    let geometry = crate::MidiNoteOverwriteGeometry::for_source(insert.iter().map(&plain), length)?;
    let plan = target.overwrite_gates(&target.sorted_removals(&remove)?, geometry)?;
    let authored_count = plan.authored.iter().filter(|gate| gate.is_some()).count();
    let final_clip_len = plan
        .retained
        .iter()
        .filter(|gate| gate.is_some())
        .count()
        .checked_add(authored_count)
        .ok_or(Invalid("midi clip note count overflow"))?;
    let final_count = note_count(project)
        .checked_sub(target.notes().len())
        .ok_or(Invalid("note count underflow"))?
        .checked_add(final_clip_len)
        .ok_or(Invalid("note count overflow"))?;
    if final_count > midi_note_capacity() {
        return Err(Invalid("note limit reached"));
    }

    let additional_capacity = final_clip_len.saturating_sub(target.notes().len());
    let target = project.midi_source_mut(clip_id)?;
    target
        .notes
        .try_reserve(additional_capacity)
        .map_err(|_| Invalid("could not reserve midi note storage"))?;

    let id_range = if authored_count == 0 {
        None
    } else {
        Some(project.allocate_id_range(authored_count)?)
    };

    let target = project.midi_source_mut(clip_id)?;
    target.source_length = length;
    crate::midi_note_overwrite::retain_gates(target, &plan.retained)?;

    if let Some((first, last)) = id_range {
        let surviving = insert
            .into_iter()
            .zip(plan.authored)
            .filter_map(|(note, gate)| gate.map(|duration| (note, duration)));
        for (id, (input, duration)) in (first..=last).zip(surviving) {
            let note = plain(&input);
            let (expression, expression_points) = expression(input, duration);
            target.notes.push(MidiNote {
                id: NoteId(id),
                active: note.active,
                start: note.start,
                duration,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
                expression,
                expression_points,
            });
        }
        Ok(Created::Notes {
            clip: clip_id,
            first: NoteId(first),
            last: NoteId(last),
        })
    } else {
        Ok(Created::None)
    }
}

pub(crate) fn edit_expressive(
    project: &mut Project,
    clip_id: ClipId,
    remove: Vec<NoteId>,
    insert: Vec<crate::MidiExpressiveNoteInsert>,
) -> Result<Created, Invalid> {
    if insert.len() > midi_note_capacity() || remove.len() > midi_note_capacity() {
        return Err(Invalid("midi note batch exceeds note limit"));
    }
    for note in &insert {
        note.expression.validate()?;
        crate::midi::validate_note_expression_points(&note.expression_points, note.duration)?;
    }
    apply_notes(
        project,
        clip_id,
        remove,
        insert,
        None,
        |note| MidiNoteInsert {
            active: note.active,
            start: note.start,
            duration: note.duration,
            pitch: note.pitch,
            channel: note.channel,
            velocity: note.velocity,
        },
        |mut note, duration| {
            if duration < note.duration {
                note.expression_points.truncate(
                    note.expression_points
                        .partition_point(|p| p.offset <= duration),
                );
            }
            (note.expression, note.expression_points)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(start: u64, duration: u64) -> MidiNoteInsert {
        MidiNoteInsert {
            active: true,
            start: BeatTime::from_quarters(start).unwrap(),
            duration: BeatTime::from_quarters(duration).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }
    }

    #[test]
    fn extended_source_length_grows_to_max_end_and_rejects_overflow() {
        let base = BeatTime::from_quarters(4).unwrap();
        assert_eq!(extended_source_length(base, &[note(1, 2)]).unwrap(), base);
        assert_eq!(
            extended_source_length(base, &[note(3, 4)]).unwrap(),
            BeatTime::from_quarters(7).unwrap()
        );
        let overflow = MidiNoteInsert {
            start: BeatTime::from_raw(u64::MAX),
            duration: BeatTime::from_raw(1),
            ..note(0, 1)
        };
        assert!(extended_source_length(base, &[overflow]).is_err());
    }

    #[test]
    fn expressive_batch_authoring_preserves_distinct_notes_trims_points_and_refuses_invalid() {
        let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(crate::Command::from(crate::MidiCommand::AddMidiTrack {
                name: "mpe".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(crate::Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let before = editor.project().snapshot();
        // A later same-pitch overwrite cannot legitimize an invalid input.
        let invalid = crate::MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(5).unwrap(),
            pitch: 60,
            channel: 1,
            velocity: 100,
            expression: Default::default(),
            expression_points: vec![],
        };
        let valid = crate::MidiExpressiveNoteInsert {
            duration: BeatTime::ONE,
            ..invalid.clone()
        };
        assert!(
            editor
                .execute(crate::Command::from(
                    crate::MidiCommand::AddMidiNotesWithExpression {
                        clip,
                        notes: vec![invalid, valid]
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);

        // Retiring the first author must keep the second author's curve
        // attached without copying its allocation.
        let mut probe = editor.project().clone();
        let first = crate::MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 1,
            velocity: 100,
            expression: Default::default(),
            expression_points: vec![],
        };
        let points = vec![crate::NoteExpressionPoint {
            offset: BeatTime::ONE,
            pitch_offset_cents: 400,
            timbre: 30,
            pressure: 70,
        }];
        let ptr = points.as_ptr();
        let second = crate::MidiExpressiveNoteInsert {
            expression_points: points,
            channel: 2,
            ..first.clone()
        };
        edit_expressive(&mut probe, clip, vec![], vec![first, second]).unwrap();
        let notes = probe.midi_source(clip).unwrap().notes();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].channel(), 2);
        assert_eq!(notes[0].expression_points().as_ptr(), ptr);

        // Invalid pitch bend (> 4800) must refuse without mutating.
        assert!(
            editor
                .execute(crate::Command::from(
                    crate::MidiCommand::AddMidiNotesWithExpression {
                        clip,
                        notes: vec![crate::MidiExpressiveNoteInsert {
                            active: true,
                            start: BeatTime::ZERO,
                            duration: BeatTime::ONE,
                            pitch: 60,
                            channel: 1,
                            velocity: 100,
                            expression: crate::NoteExpression {
                                pitch_offset_cents: 5000,
                                timbre: 0,
                                pressure: 0,
                            },
                            expression_points: Vec::new(),
                        }],
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);

        // Two overlapping notes on different pitches with distinct expression + same-pitch overwrite trimming points.
        editor
            .execute(crate::Command::from(
                crate::MidiCommand::AddMidiNotesWithExpression {
                    clip,
                    notes: vec![
                        crate::MidiExpressiveNoteInsert {
                            active: true,
                            start: BeatTime::ZERO,
                            duration: BeatTime::from_quarters(2).unwrap(),
                            pitch: 60,
                            channel: 1,
                            velocity: 100,
                            expression: crate::NoteExpression {
                                pitch_offset_cents: 200,
                                timbre: 90,
                                pressure: 80,
                            },
                            expression_points: vec![
                                crate::NoteExpressionPoint {
                                    offset: BeatTime::ZERO,
                                    pitch_offset_cents: 200,
                                    timbre: 90,
                                    pressure: 80,
                                },
                                crate::NoteExpressionPoint {
                                    offset: BeatTime::from_ratio(3, 2).unwrap(),
                                    pitch_offset_cents: 400,
                                    timbre: 100,
                                    pressure: 95,
                                },
                            ],
                        },
                        crate::MidiExpressiveNoteInsert {
                            active: true,
                            start: BeatTime::ZERO,
                            duration: BeatTime::from_quarters(2).unwrap(),
                            pitch: 64,
                            channel: 2,
                            velocity: 105,
                            expression: crate::NoteExpression {
                                pitch_offset_cents: -300,
                                timbre: 30,
                                pressure: 110,
                            },
                            expression_points: vec![crate::NoteExpressionPoint {
                                offset: BeatTime::ONE,
                                pitch_offset_cents: -350,
                                timbre: 25,
                                pressure: 115,
                            }],
                        },
                        // Overlaps pitch 60 starting at beat 1 -> trims first pitch 60 to duration 1 and drops its 1.5-beat point!
                        crate::MidiExpressiveNoteInsert {
                            active: true,
                            start: BeatTime::ONE,
                            duration: BeatTime::ONE,
                            pitch: 60,
                            channel: 3,
                            velocity: 110,
                            expression: crate::NoteExpression {
                                pitch_offset_cents: 50,
                                timbre: 60,
                                pressure: 70,
                            },
                            expression_points: Vec::new(),
                        },
                    ],
                },
            ))
            .unwrap();
        let notes = editor.project().midi_clip(clip).unwrap().notes();
        assert_eq!(notes.len(), 3);
        let first_60 = notes
            .iter()
            .find(|n| n.pitch() == 60 && n.start() == BeatTime::ZERO)
            .unwrap();
        assert_eq!(first_60.duration(), BeatTime::ONE);
        assert_eq!(first_60.expression().pitch_offset_cents, 200);
        assert_eq!(first_60.expression_points().len(), 1);
        let note_64 = notes.iter().find(|n| n.pitch() == 64).unwrap();
        assert_eq!(note_64.expression().pitch_offset_cents, -300);
        assert_eq!(note_64.expression_points().len(), 1);
        let id = note_64.id();
        let after = editor.project().snapshot();
        assert!(editor.undo());
        let mut expected_before = before;
        expected_before.next_id = after.next_id;
        assert_eq!(editor.project().snapshot(), expected_before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
        for (duration, count) in [(BeatTime::ONE, 1), (BeatTime::from_ratio(1, 2).unwrap(), 0)] {
            editor
                .execute(crate::Command::from(crate::MidiCommand::UpdateMidiNote {
                    note: id,
                    start: BeatTime::ONE,
                    duration,
                    pitch: 64,
                    channel: 2,
                    velocity: 105,
                }))
                .unwrap();
            let moved = editor
                .project()
                .midi_clip(clip)
                .unwrap()
                .notes()
                .iter()
                .find(|n| n.id() == id)
                .unwrap();
            assert_eq!(moved.duration(), duration);
            assert_eq!(moved.expression_points().len(), count);
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }
}
