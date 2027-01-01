//! Insertion navigation is local view state, separate from notes and transport.
use super::creation_tests::{fixture, pump};
use gpui::{Modifiers, MouseButton, TestAppContext, point};
use hex_project::{BeatTime, Command};
use hex_session::service::Request;

#[gpui::test]
fn empty_roll_arrows_move_the_snapped_cursor_without_editing(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = fixture(cx);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let roll = visual.debug_bounds("midi-note-roll").unwrap();
    visual.simulate_click(
        point(roll.origin.x + roll.size.width * 0.4, roll.center().y),
        Modifiers::default(),
    );
    visual.run_until_parked();
    let (cursor, step) = editor.read_with(&visual, |v, _| {
        (
            v.midi_editor.marker.unwrap(),
            v.midi_editor.snap_grid.movement_step(),
        )
    });
    assert_eq!(cursor % step, 0);
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.marker, Some(cursor + step));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!v.edit_pending());
    });
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.marker, Some(cursor))
    });
    // Clicking again owns the cursor and remains independent of vertical zoom.
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.piano_pitch = crate::editor::PitchViewport::from_rows(
            v.midi_editor.piano_pitch.first_test_pitch(),
            12,
        )
        .unwrap();
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_mouse_down(
        roll.origin + point(gpui::px(1.0), gpui::px(20.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        roll.origin + point(gpui::px(1.0), gpui::px(20.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.marker, Some(BeatTime::ZERO.raw()));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn cursor_navigation_keeps_note_nudging_and_resets_on_a_new_clip(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ONE,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (cursor, note, step) = editor.read_with(&visual, |v, _| {
        (
            v.midi_editor.marker,
            v.midi_editor.selection.primary().unwrap(),
            v.midi_editor.snap_grid.movement_step(),
        )
    });
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.midi_editor.marker, cursor,
            "selected notes retain arrow editing"
        );
        let source = v.state.as_ref().unwrap().project.midi_source(clip).unwrap();
        assert_eq!(
            source
                .notes()
                .iter()
                .find(|n| n.id() == note)
                .unwrap()
                .start()
                .raw(),
            BeatTime::ONE.raw() + step
        );
    });
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.selection.clear();
        v.midi_editor.marker = Some(4 * BeatTime::ONE.raw() - step);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        let cursor = v.midi_editor.marker.unwrap();
        assert!(i128::from(cursor) >= v.midi_editor.piano_beat_start);
        assert!(
            i128::from(cursor)
                < v.midi_editor.piano_beat_start + i128::from(v.midi_editor.piano_beat_span.raw())
        );
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .source_length(),
            BeatTime::from_quarters(4).unwrap()
        );
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: v.selected_track.unwrap(),
                start: BeatTime::from_quarters(8).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        let track = v
            .state
            .as_ref()
            .unwrap()
            .project
            .track(v.selected_track.unwrap())
            .unwrap();
        v.selected_clip = Some(
            track
                .midi_clips()
                .iter()
                .find(|c| c.id() != clip)
                .unwrap()
                .id(),
        );
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| assert_eq!(v.midi_editor.marker, Some(0)));
}

#[gpui::test]
fn e_splits_every_crossing_note_at_the_roll_cursor_in_one_edit(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    editor.update(&mut visual, |view, _| {
        let notes =
            [(60, 0, 4), (64, 1, 2), (67, 1, 1), (69, 2, 1)].map(|(pitch, start, duration)| {
                hex_project::MidiNoteInsert {
                    start: beat(start),
                    duration: beat(duration),
                    pitch,
                    channel: 3,
                    velocity: 87,
                    active: pitch != 64,
                }
            });
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNotes {
                clip,
                notes: notes.to_vec()
            }
        ))));
    });
    pump(&editor, &mut visual);
    let roll = visual.debug_bounds("midi-note-roll").unwrap();
    visual.simulate_click(
        point(roll.center().x, roll.origin.y + gpui::px(4.0)),
        Modifiers::default(),
    );
    visual.run_until_parked();
    let before = editor.update(&mut visual, |view, cx| {
        let notes = view.midi_clip().unwrap().notes().to_vec();
        view.midi_editor.selection.set_single(notes[0].id());
        assert_eq!(view.midi_editor.marker, Some(beat(2).raw()));
        cx.notify();
        notes
    });
    crate::editor::cut_tool::tap_e(&mut visual);
    pump(&editor, &mut visual);
    let revision = editor.read_with(&visual, |view, _| {
        let source = view
            .state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap();
        let mut actual = source
            .notes()
            .iter()
            .map(|n| {
                assert_eq!(
                    (n.channel(), n.velocity(), n.active()),
                    (3, 87, n.pitch() != 64)
                );
                (n.pitch(), n.start(), n.duration())
            })
            .collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(
            actual,
            [
                (60, 0, 2),
                (60, 2, 2),
                (64, 1, 1),
                (64, 2, 1),
                (67, 1, 1),
                (69, 2, 1)
            ]
            .map(|(pitch, start, length)| (pitch, beat(start), beat(length)))
        );
        assert_eq!(view.midi_editor.marker, Some(beat(2).raw()));
        view.state.as_ref().unwrap().revision
    });
    crate::editor::cut_tool::tap_e(&mut visual);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision)
    });
    visual.simulate_keystrokes("secondary-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_clip().unwrap().notes(), before)
    });
}

#[gpui::test]
fn e_splits_every_crossing_note_in_the_focused_launcher_clip(cx: &mut TestAppContext) {
    use hex_project::{ClipCommand, MidiCommand, MidiExpressiveNoteInsert, NoteExpressionPoint};
    let (mut visual, editor, _environment, arrangement) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(Command::from(ClipCommand::AddScene {
                name: "split".into()
            })))
        )
    });
    pump(&editor, &mut visual);
    let (track, scene) = editor.read_with(&visual, |v, _| {
        (
            v.selected_track.unwrap(),
            v.state.as_ref().unwrap().project.scenes()[0].id(),
        )
    });
    let length = BeatTime::from_quarters(2).unwrap();
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "chord".into(),
                source_length: length
            }
        ))))
    });
    pump(&editor, &mut visual);
    let clip = editor.update(&mut visual, |v, cx| {
        let hex_project::SessionCellContent::Midi(cell) = v
            .state
            .as_ref()
            .unwrap()
            .project
            .session_cell(track, scene)
            .unwrap()
        else {
            panic!("midi cell")
        };
        let clip = cell.id();
        v.select_session_midi(track, scene, clip);
        v.mode = crate::editor::EditorMode::Session;
        cx.notify();
        clip
    });
    let point = |offset, pressure| NoteExpressionPoint {
        offset,
        pressure,
        timbre: 23,
        pitch_offset_cents: 4,
    };
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            MidiCommand::AddMidiNotesWithExpression {
                clip,
                notes: vec![MidiExpressiveNoteInsert {
                    start: BeatTime::ZERO,
                    duration: length,
                    pitch: 61,
                    active: true,
                    velocity: 89,
                    channel: 0,
                    expression: Default::default(),
                    expression_points: vec![point(BeatTime::ZERO, 20), point(length, 100)]
                }]
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        v.midi_editor.selection.clear();
        v.midi_editor.marker = Some(BeatTime::ONE.raw());
    });
    crate::editor::cut_tool::tap_e(&mut visual);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let notes = project.midi_source(clip).unwrap().notes();
        assert_eq!(notes.len(), 2);
        assert_eq!(
            notes[0].expression_points(),
            &[point(BeatTime::ZERO, 20), point(BeatTime::ONE, 60)]
        );
        assert_eq!(notes[1].expression().pressure, 60);
        assert_eq!(
            notes[1].expression_points(),
            &[point(BeatTime::ZERO, 60), point(BeatTime::ONE, 100)]
        );
        assert!(project.midi_source(arrangement).unwrap().notes().is_empty());
    });
}
