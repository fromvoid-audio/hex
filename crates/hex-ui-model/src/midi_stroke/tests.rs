use super::*;
use hex_project::{BeatTime, Created, Editor, Project};

fn beat(value: u64) -> u64 {
    BeatTime::from_quarters(value).unwrap().raw()
}

fn context(clip: ClipId, length: u64, grid: MidiGrid, locked: bool) -> StrokeContext {
    StrokeContext {
        generation: 4,
        revision: 9,
        clip,
        clip_length: length,
        minimum_gate: 1,
        grid,
        effective_grid: grid,
        grid_origin: 0,
        snap_modifier: false,
        pitch_modifier: false,
        view_start: 0,
        view_span: length,
        pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        bounds: CanvasBounds {
            x: 0.0,
            y: 0.0,
            width: 880.0,
            height: 320.0,
        },
        pitch_locked: locked,
        draw_mode: true,
    }
}

fn fixture(length: u64) -> (Editor, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "stroke".into(),
        }))
        .unwrap()
    else {
        panic!("track expected")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_raw(length),
        }))
        .unwrap()
    else {
        panic!("clip expected")
    };
    (editor, clip)
}

fn baseline(editor: &Editor, clip: ClipId) -> Arc<[BaselineNote]> {
    editor
        .project()
        .midi_clip(clip)
        .unwrap()
        .notes()
        .iter()
        .map(|note| BaselineNote {
            id: note.id(),
            start: note.start().raw(),
            duration: note.duration().raw(),
            pitch: note.pitch(),
            channel: note.channel(),
            velocity: note.velocity(),
        })
        .collect::<Vec<_>>()
        .into()
}

fn stroke(
    editor: &Editor,
    clip: ClipId,
    length: u64,
    grid: MidiGrid,
    locked: bool,
    down: StrokePoint,
) -> MidiStroke {
    MidiStroke::begin(
        context(clip, length, grid, locked),
        length,
        baseline(editor, clip),
        down,
    )
    .unwrap()
}

fn command_parts(command: Command) -> (ClipId, Vec<NoteId>, Vec<MidiNoteInsert>) {
    let Command::Midi(midi_cmd) = command else {
        panic!("mixed edit expected")
    };
    let hex_project::MidiCommand::EditMidiNotes {
        clip,
        remove,
        insert,
    } = *midi_cmd
    else {
        panic!("mixed edit expected")
    };
    (clip, remove, insert)
}

#[test]
fn sparse_and_dense_melodic_straight_paths_resolve_identically() {
    let (editor, clip) = fixture(beat(8));
    let down = StrokePoint {
        beat_raw: 0,
        pitch: 60,
    };
    let mut sparse = stroke(&editor, clip, beat(8), MidiGrid::Sixteenth, false, down);
    sparse
        .update(
            context(clip, beat(8), MidiGrid::Sixteenth, false),
            false,
            StrokePoint {
                beat_raw: beat(4),
                pitch: 64,
            },
        )
        .unwrap();
    let sparse_command = sparse
        .finish(context(clip, beat(8), MidiGrid::Sixteenth, false), false)
        .unwrap()
        .unwrap();

    let mut dense = stroke(&editor, clip, beat(8), MidiGrid::Sixteenth, false, down);
    for step in 1..=16 {
        dense
            .update(
                context(clip, beat(8), MidiGrid::Sixteenth, false),
                false,
                StrokePoint {
                    beat_raw: step * beat(1) / 4,
                    pitch: 60 + ((step + 2) / 4) as u8,
                },
            )
            .unwrap();
    }
    let dense_command = dense
        .finish(context(clip, beat(8), MidiGrid::Sixteenth, false), false)
        .unwrap()
        .unwrap();
    let sparse_parts = command_parts(sparse_command);
    let dense_parts = command_parts(dense_command);
    assert_eq!(sparse_parts, dense_parts);
    let (_, remove, insert) = dense_parts;
    assert!(remove.is_empty());
    assert_eq!(insert.first().unwrap().start.raw(), 0);
    assert_eq!(insert.last().unwrap().start.raw(), beat(4));
}

#[test]
fn lattice_aligned_negative_vertical_and_steep_paths_are_density_invariant() {
    let (editor, clip) = fixture(beat(8));
    let cases = [
        (
            StrokePoint {
                beat_raw: beat(1),
                pitch: 64,
            },
            StrokePoint {
                beat_raw: 0,
                pitch: 60,
            },
            vec![
                StrokePoint {
                    beat_raw: beat(3) / 4,
                    pitch: 63,
                },
                StrokePoint {
                    beat_raw: beat(2) / 4,
                    pitch: 62,
                },
                StrokePoint {
                    beat_raw: beat(1) / 4,
                    pitch: 61,
                },
                StrokePoint {
                    beat_raw: 0,
                    pitch: 60,
                },
            ],
        ),
        (
            StrokePoint {
                beat_raw: beat(2),
                pitch: 60,
            },
            StrokePoint {
                beat_raw: beat(2),
                pitch: 65,
            },
            (61..=65)
                .map(|pitch| StrokePoint {
                    beat_raw: beat(2),
                    pitch,
                })
                .collect(),
        ),
        (
            StrokePoint {
                beat_raw: beat(2),
                pitch: 60,
            },
            StrokePoint {
                beat_raw: beat(1),
                pitch: 65,
            },
            vec![
                StrokePoint {
                    beat_raw: beat(7) / 4,
                    pitch: 61,
                },
                StrokePoint {
                    beat_raw: beat(6) / 4,
                    pitch: 62,
                },
                StrokePoint {
                    beat_raw: beat(6) / 4,
                    pitch: 63,
                },
                StrokePoint {
                    beat_raw: beat(5) / 4,
                    pitch: 64,
                },
                StrokePoint {
                    beat_raw: beat(1),
                    pitch: 65,
                },
            ],
        ),
    ];

    for (down, endpoint, dense_points) in cases {
        let grid = MidiGrid::Sixteenth;
        let mut sparse = stroke(&editor, clip, beat(8), grid, false, down);
        sparse
            .update(context(clip, beat(8), grid, false), false, endpoint)
            .unwrap();
        let sparse = command_parts(
            sparse
                .finish(context(clip, beat(8), grid, false), false)
                .unwrap()
                .unwrap(),
        );

        let mut dense = stroke(&editor, clip, beat(8), grid, false, down);
        for point in dense_points {
            dense
                .update(context(clip, beat(8), grid, false), false, point)
                .unwrap();
        }
        let dense = command_parts(
            dense
                .finish(context(clip, beat(8), grid, false), false)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(dense, sparse);
    }
}

#[test]
fn fixed_and_free_grid_keep_distinct_first_click_anchor_and_gate() {
    let (editor, clip) = fixture(beat(4));
    let down = StrokePoint {
        beat_raw: beat(1) / 8,
        pitch: 60,
    };
    let mut fixed = stroke(&editor, clip, beat(4), MidiGrid::Sixteenth, false, down);
    let fixed_command = fixed
        .finish(context(clip, beat(4), MidiGrid::Sixteenth, false), false)
        .unwrap()
        .unwrap();
    let (_, _, fixed_insert) = command_parts(fixed_command);
    assert_eq!(fixed_insert[0].start.raw(), 0);
    assert_eq!(fixed_insert[0].duration.raw(), beat(1) / 4);

    let mut free = stroke(&editor, clip, beat(4), MidiGrid::Off, false, down);
    let free_command = free
        .finish(context(clip, beat(4), MidiGrid::Off, false), false)
        .unwrap()
        .unwrap();
    let (_, _, free_insert) = command_parts(free_command);
    assert_eq!(free_insert[0].start.raw(), down.beat_raw);
    assert_eq!(
        free_insert[0].duration.raw(),
        (beat(4) as f64 / 880.0).ceil() as u64
    );

    let mut free_path_stroke = stroke(&editor, clip, beat(4), MidiGrid::Off, false, down);
    free_path_stroke
        .update(
            context(clip, beat(4), MidiGrid::Off, false),
            false,
            StrokePoint {
                beat_raw: down.beat_raw + beat(1) / 4,
                pitch: down.pitch,
            },
        )
        .unwrap();
    let free_path = free_path_stroke
        .finish(context(clip, beat(4), MidiGrid::Off, false), false)
        .unwrap()
        .unwrap();
    let (_, _, free_path_insert) = command_parts(free_path);
    assert_eq!(free_path_insert.len(), 2);
    assert_eq!(free_path_insert[0].start.raw(), down.beat_raw);
    assert_eq!(free_path_insert[1].start.raw(), down.beat_raw + beat(1) / 4);
}

#[test]
fn clicked_short_off_grid_note_uses_scene_hit_but_empty_down_inserts() {
    let (mut editor, clip) = fixture(beat(4));
    let note_start = BeatTime::ONE.raw() / 5;
    let note_duration = BeatTime::ONE.raw() / 100;
    let Created::Note(note_id) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_raw(note_start),
            duration: BeatTime::from_raw(note_duration),
            pitch: 60,
            channel: 3,
            velocity: 77,
        }))
        .unwrap()
    else {
        panic!("note expected")
    };
    let down = StrokePoint {
        beat_raw: note_start + note_duration / 2,
        pitch: 60,
    };
    let context = context(clip, beat(4), MidiGrid::Sixteenth, false);
    let baseline = baseline(&editor, clip);
    let clicked =
        MidiStroke::begin_with_hit(context, beat(4), Arc::clone(&baseline), down, Some(note_id))
            .unwrap();
    let clicked_preview = clicked.shared_preview();
    assert_eq!(clicked_preview.removed, [note_id]);
    assert!(clicked_preview.inserted.is_empty());

    let empty = MidiStroke::begin_with_hit(context, beat(4), baseline, down, None).unwrap();
    let empty_preview = empty.shared_preview();
    assert!(empty_preview.removed.is_empty());
    assert_eq!(empty_preview.inserted.len(), 1);
    assert_eq!(empty_preview.inserted[0].start.raw(), 0);
}

#[test]
fn fixed_grid_anchor_clamps_to_last_grid_line_inside_clip() {
    let length = beat(1) + beat(1) * 3 / 5;
    let (editor, clip) = fixture(length);
    let stroke = stroke(
        &editor,
        clip,
        length,
        MidiGrid::Quarter,
        false,
        StrokePoint {
            beat_raw: length - 1,
            pitch: 60,
        },
    );
    let preview = stroke.shared_preview();
    assert_eq!(preview.inserted[0].start.raw(), beat(1));
}

#[test]
fn erasing_multiple_cells_of_one_note_has_unique_valid_preview_and_command() {
    let (mut editor, clip) = fixture(beat(4));
    let Created::Note(note) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(2).unwrap(),
            pitch: 60,
            channel: 2,
            velocity: 93,
        }))
        .unwrap()
    else {
        panic!("note expected");
    };
    let c = context(clip, beat(4), MidiGrid::Sixteenth, false);
    let mut stroke = MidiStroke::begin_with_hit(
        c,
        beat(4),
        baseline(&editor, clip),
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
        Some(note),
    )
    .unwrap();
    stroke
        .update(
            c,
            false,
            StrokePoint {
                beat_raw: beat(1),
                pitch: 60,
            },
        )
        .unwrap();
    let preview = stroke.shared_preview();
    assert_eq!(preview.removed, [note]);
    assert!(preview.inserted.is_empty());
    assert!(
        editor
            .project()
            .midi_source(clip)
            .unwrap()
            .preview_note_overwrite(&preview.removed, &preview.inserted)
            .is_ok()
    );
    let command = stroke.finish(c, false).unwrap().unwrap();
    let (_, remove, insert) = command_parts(command.clone());
    assert_eq!(remove, preview.removed);
    assert!(insert.is_empty());
    editor.execute(command).unwrap();
    assert!(
        editor
            .project()
            .midi_source(clip)
            .unwrap()
            .notes()
            .is_empty()
    );
}

#[test]
fn preview_snapshots_are_shared_until_a_cell_action_changes() {
    let (editor, clip) = fixture(beat(4));
    let grid = MidiGrid::Sixteenth;
    let mut stroke = stroke(
        &editor,
        clip,
        beat(4),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    let initial = stroke.shared_preview();
    assert_eq!(initial.inserted.len(), 1);
    assert!(
        !stroke
            .update(
                context(clip, beat(4), grid, false),
                false,
                StrokePoint {
                    beat_raw: 1,
                    pitch: 60,
                },
            )
            .unwrap()
    );
    assert!(Arc::ptr_eq(&initial, &stroke.shared_preview()));
    assert!(
        stroke
            .update(
                context(clip, beat(4), grid, false),
                false,
                StrokePoint {
                    beat_raw: beat(1) / 4,
                    pitch: 60,
                },
            )
            .unwrap()
    );
    let updated = stroke.shared_preview();
    assert!(!Arc::ptr_eq(&initial, &updated));
    assert_eq!(initial.inserted.len(), 1);
    assert_eq!(updated.inserted.len(), 2);
}

#[test]
fn locked_backtracking_retracts_and_direction_reversal_rebuilds_path() {
    let (editor, clip) = fixture(beat(8));
    let grid = MidiGrid::Quarter;
    let mut stroke = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        true,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    for time in [beat(4), beat(2), beat(5), beat(1)] {
        stroke
            .update(
                context(clip, beat(8), grid, true),
                false,
                StrokePoint {
                    beat_raw: time,
                    pitch: 100,
                },
            )
            .unwrap();
    }
    let command = stroke
        .finish(context(clip, beat(8), grid, true), false)
        .unwrap()
        .unwrap();
    let (_, _, insert) = command_parts(command);
    assert_eq!(insert.len(), 2);
    assert!(insert.iter().all(|note| note.pitch == 60));
    assert_eq!(insert[0].start.raw(), 0);
    assert_eq!(insert[1].start.raw(), beat(1));
}

#[test]
fn melodic_vertical_traversal_revisit_and_expression_preservation_are_deterministic() {
    let (mut editor, clip) = fixture(beat(4));
    let Created::Note(existing) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 2).unwrap(),
            pitch: 60,
            channel: 9,
            velocity: 23,
        }))
        .unwrap()
    else {
        panic!("note expected")
    };
    let grid = MidiGrid::Off;
    let mut stroke = MidiStroke::begin_with_hit(
        context(clip, beat(4), grid, false),
        beat(4),
        baseline(&editor, clip),
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
        Some(existing),
    )
    .unwrap();
    for point in [
        StrokePoint {
            beat_raw: 0,
            pitch: 64,
        },
        StrokePoint {
            beat_raw: 0,
            pitch: 64,
        },
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    ] {
        stroke
            .update(context(clip, beat(4), grid, false), false, point)
            .unwrap();
    }
    let command = stroke
        .finish(context(clip, beat(4), grid, false), false)
        .unwrap()
        .unwrap();
    let (command_clip, remove, insert) = command_parts(command);
    assert_eq!(command_clip, clip);
    assert_eq!(remove, [existing]);
    assert_eq!(
        insert.iter().map(|note| note.pitch).collect::<Vec<_>>(),
        [61, 62, 63, 64]
    );
    assert!(insert.iter().all(|note| note.start.raw() == 0));

    let before = editor.project().clone();
    editor
        .execute(Command::from(hex_project::MidiCommand::EditMidiNotes {
            clip,
            remove,
            insert,
        }))
        .unwrap();
    let after = editor.project().clone();
    assert!(editor.project().midi_note(existing).is_none());
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn baseline_cell_overlap_chooses_lowest_id_and_free_gate_clamps_at_clip_end() {
    let (mut editor, clip) = fixture(beat(2));
    let Created::Note(first) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(3, 8).unwrap(),
            pitch: 60,
            channel: 1,
            velocity: 12,
        }))
        .unwrap()
    else {
        panic!("note expected")
    };
    let Created::Note(second) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(3, 8).unwrap(),
            duration: BeatTime::from_ratio(1, 8).unwrap(),
            pitch: 60,
            channel: 2,
            velocity: 99,
        }))
        .unwrap()
    else {
        panic!("note expected")
    };
    let grid = MidiGrid::Off;
    let mut erase = MidiStroke::begin_with_hit(
        context(clip, beat(2), grid, false),
        beat(2),
        baseline(&editor, clip),
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
        Some(first),
    )
    .unwrap();
    erase
        .update(
            context(clip, beat(2), grid, false),
            false,
            StrokePoint {
                beat_raw: beat(1) / 4,
                pitch: 60,
            },
        )
        .unwrap();
    let command = erase
        .finish(context(clip, beat(2), grid, false), false)
        .unwrap()
        .unwrap();
    let (_, remove, insert) = command_parts(command);
    assert_eq!(remove, [first]);
    assert!(insert.is_empty());
    editor
        .execute(Command::from(hex_project::MidiCommand::EditMidiNotes {
            clip,
            remove,
            insert,
        }))
        .unwrap();
    assert!(editor.project().midi_note(first).is_none());
    let retained = editor.project().midi_note(second).unwrap();
    assert_eq!(retained.channel(), 2);
    assert_eq!(retained.velocity(), 99);

    let short_length = beat(1) / 8;
    let (editor, short_clip) = fixture(short_length);
    let down = StrokePoint {
        beat_raw: short_length - 1,
        pitch: 67,
    };
    let mut short = stroke(
        &editor,
        short_clip,
        short_length,
        MidiGrid::Off,
        false,
        down,
    );
    let command = short
        .finish(
            context(short_clip, short_length, MidiGrid::Off, false),
            false,
        )
        .unwrap()
        .unwrap();
    let (_, _, insert) = command_parts(command);
    assert_eq!(insert[0].start.raw(), short_length - 1);
    assert_eq!(insert[0].duration.raw(), 1);
}

#[test]
fn stale_pending_invalid_and_over_cap_strokes_cannot_emit_partial_commands() {
    let (mut editor, clip) = fixture(beat(8));
    let Created::Note(baseline_id) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_raw(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("note expected")
    };
    let grid = MidiGrid::Sixteenth;
    let mut stale = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    let mut changed = context(clip, beat(8), grid, false);
    changed.revision += 1;
    assert_eq!(
        stale.update(
            changed,
            false,
            StrokePoint {
                beat_raw: beat(1),
                pitch: 60
            }
        ),
        Err(StrokeError::InvalidContext)
    );
    assert!(
        stale
            .finish(context(clip, beat(8), grid, false), false)
            .unwrap()
            .is_none()
    );

    let mut pending = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    assert_eq!(
        pending.update(
            context(clip, beat(8), grid, false),
            true,
            StrokePoint {
                beat_raw: beat(1),
                pitch: 60
            }
        ),
        Err(StrokeError::InvalidContext)
    );
    assert!(
        pending
            .finish(context(clip, beat(8), grid, false), false)
            .unwrap()
            .is_none()
    );

    let mut invalid = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    assert_eq!(
        invalid.update(
            context(clip, beat(8), grid, false),
            false,
            StrokePoint {
                beat_raw: beat(8),
                pitch: 60
            }
        ),
        Err(StrokeError::InvalidPoint)
    );
    assert!(
        invalid
            .finish(context(clip, beat(8), grid, false), false)
            .unwrap()
            .is_none()
    );

    let mut invalid_pitch = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    assert_eq!(
        invalid_pitch.update(
            context(clip, beat(8), grid, false),
            false,
            StrokePoint {
                beat_raw: beat(1),
                pitch: 128,
            }
        ),
        Err(StrokeError::InvalidPoint)
    );
    assert!(
        invalid_pitch
            .finish(context(clip, beat(8), grid, false), false)
            .unwrap()
            .is_none()
    );

    let mut manually_cancelled = stroke(
        &editor,
        clip,
        beat(8),
        grid,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    manually_cancelled.cancel();
    assert!(
        manually_cancelled
            .finish(context(clip, beat(8), grid, false), false)
            .unwrap()
            .is_none()
    );

    let far_raw = (MAX_STROKE_CELLS as u64 + 1) * MidiGrid::Off.movement_step();
    let long_length = far_raw + beat(2);
    let (long_editor, long_clip) = fixture(long_length);
    let mut overflow = stroke(
        &long_editor,
        long_clip,
        long_length,
        MidiGrid::Off,
        false,
        StrokePoint {
            beat_raw: 0,
            pitch: 60,
        },
    );
    let long_context = context(long_clip, long_length, MidiGrid::Off, false);
    assert_eq!(
        overflow.update(
            long_context,
            false,
            StrokePoint {
                beat_raw: far_raw,
                pitch: 60
            }
        ),
        Err(StrokeError::TooManyCells)
    );
    assert!(overflow.finish(long_context, false).unwrap().is_none());

    let too_many_baseline: Arc<[BaselineNote]> = vec![
        BaselineNote {
            id: baseline_id,
            start: 0,
            duration: 1,
            pitch: 60,
            channel: 0,
            velocity: 100,
        };
        midi_note_capacity() + 1
    ]
    .into();
    assert_eq!(
        MidiStroke::begin(
            context(clip, beat(8), grid, false),
            beat(8),
            too_many_baseline,
            StrokePoint {
                beat_raw: 0,
                pitch: 60,
            },
        )
        .err(),
        Some(StrokeError::TooManyNotes)
    );
}

#[test]
fn blank_view_authoring_is_bounded_and_rejects_overflow_or_malformed_geometry() {
    let (_, clip) = fixture(beat(1));
    let base = context(clip, beat(1), MidiGrid::Sixteenth, false);
    let blank = StrokeContext {
        view_start: i128::from(beat(8)),
        view_span: beat(4),
        ..base
    };
    assert!(blank.is_valid());
    assert_eq!(blank.authoring_length(), Some(beat(12)));
    let distant = StrokeContext {
        view_start: i128::from(beat(1024)),
        ..blank
    };
    assert!(distant.is_valid());
    assert_eq!(distant.authoring_length(), Some(beat(1028)));
    for invalid in [
        StrokeContext {
            view_span: crate::midi_scene::zoom_limit(blank.clip_length) + 1,
            ..blank
        },
        StrokeContext {
            view_start: i128::MAX,
            view_span: 1,
            ..blank
        },
        StrokeContext {
            view_span: 0,
            ..blank
        },
        StrokeContext {
            clip_length: 0,
            ..blank
        },
        StrokeContext {
            bounds: CanvasBounds {
                width: f32::NAN,
                ..blank.bounds
            },
            ..blank
        },
    ] {
        assert!(!invalid.is_valid());
    }
}

#[test]
fn every_editing_context_change_cancels_the_stroke() {
    let (mut editor, clip) = fixture(beat(8));
    let Created::Clip(other_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: editor.project().tracks()[0].id(),
            start: BeatTime::from_quarters(8).unwrap(),
            length: BeatTime::from_quarters(8).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip expected")
    };
    let base = context(clip, beat(8), MidiGrid::Sixteenth, false);
    let mut generation = base;
    generation.generation += 1;
    let mut revision = base;
    revision.revision += 1;
    let mut changed_clip = base;
    changed_clip.clip = other_clip;
    let mut clip_length = base;
    clip_length.clip_length += 1;
    let mut grid = base;
    grid.grid = MidiGrid::Off;
    let mut view_start = base;
    view_start.view_start += 1;
    let mut view_span = base;
    view_span.view_span -= 1;
    let mut pitch_range = base;
    pitch_range.pitch = pitch_range.pitch.scroll_rows(1).0;
    let mut bounds = base;
    bounds.bounds.x += 1.0;
    let mut mode = base;
    mode.draw_mode = false;
    let mut pitch_lock = base;
    pitch_lock.pitch_locked = true;
    let mut snap_modifier = base;
    snap_modifier.snap_modifier = true;
    snap_modifier.effective_grid = MidiGrid::Off;
    let mut pitch_modifier = base;
    pitch_modifier.pitch_modifier = true;
    pitch_modifier.pitch_locked = false;

    for changed in [
        generation,
        revision,
        changed_clip,
        clip_length,
        grid,
        view_start,
        view_span,
        pitch_range,
        bounds,
        mode,
        pitch_lock,
        snap_modifier,
        pitch_modifier,
    ] {
        let mut stroke = MidiStroke::begin(
            base,
            beat(8),
            baseline(&editor, clip),
            StrokePoint {
                beat_raw: 0,
                pitch: 60,
            },
        )
        .unwrap();
        assert_eq!(
            stroke.update(
                changed,
                false,
                StrokePoint {
                    beat_raw: beat(1),
                    pitch: 61,
                }
            ),
            Err(StrokeError::InvalidContext)
        );
        assert!(stroke.finish(base, false).unwrap().is_none());
    }
}

#[test]
fn step_strokes_protect_tails_fill_only_gaps_and_erase_only_starts() {
    let length = beat(4);
    let step = beat(1) / 4;
    let (mut editor, clip) = fixture(length);
    let ctx = context(clip, length, MidiGrid::Sixteenth, true);
    for (start, duration) in [(step + step / 3, step / 5), (3 * step, 3 * step)] {
        editor
            .execute(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::from_raw(start),
                    duration: BeatTime::from_raw(duration),
                    pitch: 60,
                    channel: 3,
                    velocity: 77,
                }
                .into(),
            )
            .unwrap();
    }
    let before = baseline(&editor, clip);
    let cell = |i: u64| StrokePoint {
        beat_raw: i * step + step / 8,
        pitch: 60,
    };
    let paint = |first, last| {
        let mut stroke = MidiStroke::begin_steps(ctx, Arc::clone(&before), cell(first)).unwrap();
        stroke.update(ctx, false, cell(last)).unwrap();
        stroke.finish(ctx, false).unwrap()
    };
    let fill = paint(0, 6).unwrap();
    let (_, removed, inserted) = command_parts(fill.clone());
    assert!(removed.is_empty());
    assert_eq!(
        inserted.iter().map(|n| n.start.raw()).collect::<Vec<_>>(),
        [0, 2 * step, 6 * step]
    );
    editor.execute(fill).unwrap();
    assert_eq!(baseline(&editor, clip).len(), 5);
    assert!(editor.undo());
    assert_eq!(baseline(&editor, clip), before);
    let (_, removed, inserted) = command_parts(paint(1, 6).unwrap());
    assert_eq!(removed, [before[0].id, before[1].id]);
    assert!(inserted.is_empty());
    assert!(paint(5, 5).is_none());
}
