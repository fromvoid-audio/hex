//! Unit tests for retained MIDI metadata, copy-on-write identities, and expression splits.

use super::*;
use crate::{Command, Created};
use std::sync::Arc;

#[test]
fn source_quote_keeps_unused_note_capacity_and_shared_clone_backing() {
    let mut source = MidiSource::defaults(BeatTime::ONE);
    let empty = MidiSourceIdentity(Arc::new(source.clone()))
        .retained_control_metadata_bytes()
        .unwrap();
    source.notes.reserve_exact(16);
    assert!(source.notes.is_empty());
    let expected_extra = source.notes.capacity() * std::mem::size_of::<MidiNote>();
    let identity = MidiSourceIdentity(Arc::new(source));
    assert_eq!(
        identity.retained_control_metadata_bytes().unwrap() - empty,
        expected_extra
    );
    assert_eq!(
        identity.clone().retained_control_metadata_bytes(),
        identity.retained_control_metadata_bytes()
    );
}

#[test]
fn clip_cc_pitch_bend_and_note_expression_validate_and_undo_redo_cleanly() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected midi clip");
    };
    let Created::Note(note) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(2).unwrap(),
            pitch: 60,
            channel: 1,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("expected midi note");
    };

    // Set CC1 and PitchBend lanes (out-of-order input gets canonically sorted).
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
            clip,
            kind: MidiLaneKind::ControlChange(1),
            points: vec![
                MidiLanePoint {
                    beat: BeatTime::from_quarters(2).unwrap(),
                    channel: 0,
                    value: 100,
                },
                MidiLanePoint {
                    beat: BeatTime::ZERO,
                    channel: 0,
                    value: 32,
                },
            ],
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
            clip,
            kind: MidiLaneKind::PitchBend,
            points: vec![MidiLanePoint {
                beat: BeatTime::ONE,
                channel: 0,
                value: 4096,
            }],
        }))
        .unwrap();
    // Set per-note MPE expression + time-varying point.
    let expr = NoteExpression {
        pitch_offset_cents: 200,
        timbre: 90,
        pressure: 75,
    };
    let curve = vec![NoteExpressionPoint {
        offset: BeatTime::ONE,
        pitch_offset_cents: 350,
        timbre: 110,
        pressure: 100,
    }];
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiNoteExpression {
            clip,
            note,
            expression: expr,
            points: curve.clone(),
        }))
        .unwrap();

    let source = editor.project().midi_source(clip).unwrap();
    assert_eq!(source.expression_lanes().len(), 2);
    let cc1 = source
        .expression_lane(MidiLaneKind::ControlChange(1))
        .unwrap();
    assert_eq!(cc1.points[0].beat, BeatTime::ZERO);
    assert_eq!(cc1.points[0].value, 32);
    assert_eq!(cc1.points[1].value, 100);
    let bend = source.expression_lane(MidiLaneKind::PitchBend).unwrap();
    assert_eq!(bend.points[0].value, 4096);
    assert_eq!(source.notes()[0].expression(), expr);
    assert_eq!(source.notes()[0].expression_points(), curve.as_slice());

    // Strict validation refuses out-of-range CC, bend, channel, beat, and note-expression values.
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: MidiLaneKind::ControlChange(128),
                points: vec![MidiLanePoint {
                    beat: BeatTime::ZERO,
                    channel: 0,
                    value: 10,
                }],
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: MidiLaneKind::ControlChange(1),
                points: vec![MidiLanePoint {
                    beat: BeatTime::ZERO,
                    channel: 0,
                    value: 128,
                }],
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: MidiLaneKind::PitchBend,
                points: vec![MidiLanePoint {
                    beat: BeatTime::from_quarters(4).unwrap(),
                    channel: 0,
                    value: 0,
                }],
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiNoteExpression {
                clip,
                note,
                expression: NoteExpression {
                    pitch_offset_cents: 5000,
                    timbre: 0,
                    pressure: 0,
                },
                points: Vec::new(),
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiNoteExpression {
                clip,
                note,
                expression: NoteExpression::default(),
                points: vec![NoteExpressionPoint {
                    offset: BeatTime::from_quarters(3).unwrap(),
                    pitch_offset_cents: 0,
                    timbre: 64,
                    pressure: 0,
                }],
            }))
            .is_err()
    );

    // Snapshot round-trip preserves everything.
    let restored = Project::from_snapshot(editor.project().snapshot()).unwrap();
    assert_eq!(restored, *editor.project());

    // Undo & Redo preserve exact expression state.
    assert!(editor.undo());
    assert_eq!(
        editor.project().midi_source(clip).unwrap().notes()[0].expression(),
        NoteExpression::default()
    );
    assert!(editor.redo());
    assert_eq!(
        editor.project().midi_source(clip).unwrap().notes()[0].expression(),
        expr
    );
}

#[test]
fn midi_expression_invariants_survive_source_shrink_note_edit_overwrite_stretch_prefix_and_split() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "mpe-edits".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(8).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    let Created::Note(note_a) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_quarters(1).unwrap(),
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("note a");
    };
    let curve = vec![
        NoteExpressionPoint {
            offset: BeatTime::from_quarters(1).unwrap(),
            pitch_offset_cents: 50,
            timbre: 40,
            pressure: 30,
        },
        NoteExpressionPoint {
            offset: BeatTime::from_quarters(3).unwrap(),
            pitch_offset_cents: 100,
            timbre: 80,
            pressure: 60,
        },
    ];
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiNoteExpression {
            clip,
            note: note_a,
            expression: NoteExpression {
                pitch_offset_cents: 12,
                timbre: 20,
                pressure: 10,
            },
            points: curve,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
            clip,
            kind: MidiLaneKind::ControlChange(1),
            points: vec![
                MidiLanePoint {
                    beat: BeatTime::from_quarters(1).unwrap(),
                    channel: 0,
                    value: 32,
                },
                MidiLanePoint {
                    beat: BeatTime::from_quarters(6).unwrap(),
                    channel: 0,
                    value: 96,
                },
            ],
        }))
        .unwrap();

    // 1. SetMidiClipSource must refuse shrinking source_length below an expression lane point.
    assert!(
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
                clip,
                source_length: BeatTime::from_quarters(6).unwrap(),
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: BeatTime::from_quarters(6).unwrap(),
                looping: false,
                length: BeatTime::from_quarters(6).unwrap(),
            }))
            .is_err()
    );
    // Shrinking to 7 quarters keeps the beat-6 point valid and round-trips through snapshot.
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip,
            source_length: BeatTime::from_quarters(7).unwrap(),
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::from_quarters(7).unwrap(),
            looping: false,
            length: BeatTime::from_quarters(7).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );

    // 2. Shortening note_a via UpdateMidiNotes clips out-of-range expression points.
    editor
        .execute(Command::from(crate::MidiCommand::UpdateMidiNotes {
            clip,
            notes: vec![MidiNoteUpdate {
                note: note_a,
                start: BeatTime::from_quarters(1).unwrap(),
                duration: BeatTime::from_quarters(2).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            }],
        }))
        .unwrap();
    let points_after_shorten = editor.project().midi_source(clip).unwrap().notes()[0]
        .expression_points()
        .to_vec();
    assert_eq!(points_after_shorten.len(), 1);
    assert_eq!(
        points_after_shorten[0].offset,
        BeatTime::from_quarters(1).unwrap()
    );
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );

    // 3. Same-pitch overwrite (retain_gates) clips expression points on the trimmed earlier note.
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiNoteExpression {
            clip,
            note: note_a,
            expression: NoteExpression::default(),
            points: vec![
                NoteExpressionPoint {
                    offset: BeatTime::from_raw(BeatTime::from_quarters(1).unwrap().raw() / 2),
                    pitch_offset_cents: 25,
                    timbre: 10,
                    pressure: 10,
                },
                NoteExpressionPoint {
                    offset: BeatTime::from_quarters(2).unwrap(),
                    pitch_offset_cents: 50,
                    timbre: 20,
                    pressure: 20,
                },
            ],
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_quarters(2).unwrap(),
            duration: BeatTime::from_quarters(2).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 90,
        }))
        .unwrap();
    let trimmed = editor
        .project()
        .midi_source(clip)
        .unwrap()
        .notes()
        .iter()
        .find(|n| n.id() == note_a)
        .unwrap();
    assert_eq!(trimmed.duration(), BeatTime::from_quarters(1).unwrap());
    assert_eq!(trimmed.expression_points().len(), 1);
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );

    // 4. Stretching the clip scales expression lanes and note expression points.
    editor
        .execute(Command::from(crate::MidiCommand::StretchMidiClipEdge {
            clip,
            edge: crate::TrimEdge::Right,
            beat: BeatTime::from_quarters(14).unwrap(),
        }))
        .unwrap();
    let stretched = editor.project().midi_source(clip).unwrap();
    let cc1 = stretched
        .expression_lane(MidiLaneKind::ControlChange(1))
        .unwrap();
    assert_eq!(cc1.points[0].beat, BeatTime::from_quarters(2).unwrap());
    assert_eq!(cc1.points[1].beat, BeatTime::from_quarters(12).unwrap());
    let stretched_note = stretched.notes().iter().find(|n| n.id() == note_a).unwrap();
    assert_eq!(
        stretched_note.expression_points()[0].offset,
        BeatTime::from_quarters(1).unwrap()
    );
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );

    // 5. Prefix-shifted negative authoring shifts expression lanes consistently.
    editor
        .execute(Command::from(
            crate::MidiCommand::UpdateMidiNotesWithSourcePrefix {
                clip,
                prefix: BeatTime::from_quarters(2).unwrap(),
                notes: vec![MidiNoteUpdate {
                    note: note_a,
                    start: BeatTime::from_quarters(1).unwrap(),
                    duration: BeatTime::from_quarters(2).unwrap(),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }],
            },
        ))
        .unwrap();
    let prefixed = editor.project().midi_source(clip).unwrap();
    let cc1 = prefixed
        .expression_lane(MidiLaneKind::ControlChange(1))
        .unwrap();
    assert_eq!(cc1.points[0].beat, BeatTime::from_quarters(4).unwrap());
    assert_eq!(cc1.points[1].beat, BeatTime::from_quarters(14).unwrap());
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );

    // 6. Splitting the clip preserves in-range note expression points and lane points on right.
    let Created::Clip(right_clip) = editor
        .execute(Command::from(crate::MidiCommand::SplitMidiClip {
            clip,
            beat: BeatTime::from_quarters(3).unwrap(),
        }))
        .unwrap()
    else {
        panic!("right split clip");
    };
    let right = editor.project().midi_source(right_clip).unwrap();
    let right_cc1 = right
        .expression_lane(MidiLaneKind::ControlChange(1))
        .expect("right split clip preserves in-range expression lane");
    assert_eq!(right_cc1.points.len(), 1);
    assert_eq!(
        right_cc1.points[0].beat,
        BeatTime::from_quarters(9).unwrap()
    );
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn long_controller_only_split_uses_one_new_clip_id_and_one_authored_point() {
    let mut project = Project::new(48_000).unwrap();
    let Created::Track(track) = project
        .apply(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let length = BeatTime::from_quarters(MAX_MIDI_EXPRESSION_POINTS as u64 + 2).unwrap();
    let Created::Clip(clip) = project
        .apply(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    project
        .apply(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip,
            length,
            source_start: BeatTime::ZERO,
            source_length: BeatTime::ONE,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::ONE,
            looping: true,
        }))
        .unwrap();
    project
        .apply(Command::from(crate::MidiCommand::SetMidiExpressionLane {
            clip,
            kind: MidiLaneKind::PitchBend,
            points: vec![MidiLanePoint {
                beat: BeatTime::ZERO,
                channel: 0,
                value: 100,
            }],
        }))
        .unwrap();
    let next = project.snapshot().next_id;
    let Created::Clip(right) = project
        .apply(Command::from(crate::MidiCommand::SplitMidiClip {
            clip,
            beat: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("right clip")
    };
    assert_eq!(project.snapshot().next_id, next + 1);
    let tail = project.midi_clip(right).unwrap();
    assert_eq!(tail.playback_offset(), BeatTime::ONE);
    assert_eq!(
        tail.expression_lanes(),
        project.midi_clip(clip).unwrap().expression_lanes()
    );
    assert_eq!(
        tail.expression_lane(MidiLaneKind::PitchBend)
            .unwrap()
            .points
            .len(),
        1
    );
}
