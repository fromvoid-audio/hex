//! Explicit selection and edit input share audition preparation on the worker.
use super::creation_tests::{fixture, pump};
use gpui::{
    Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point,
};
use hex_project::{BeatTime, Command, MidiNoteInsert};
use hex_session::service::Request;
use std::sync::Arc;
const AUDITION: &str =
    "toggle note audition · selection plays up to 17 notes · live midi stays connected";
fn authored(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<super::EditorView>,
    Arc<super::super::test_environment::Environment>,
    hex_project::ClipId,
) {
    let (mut visual, editor, environment, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: v.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))))
    });
    pump(&editor, &mut visual);
    for (beat, pitch, velocity) in [(1, 60, 37), (3, 64, 93)] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::from_quarters(beat).unwrap(),
                    duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
                    pitch,
                    channel: 0,
                    velocity,
                }
            ))))
        });
        pump(&editor, &mut visual);
    }
    (visual, editor, environment, clip)
}
fn position(
    visual: &mut VisualTestContext,
    editor: &Entity<super::EditorView>,
    beat: f64,
    pitch: u8,
) -> gpui::Point<gpui::Pixels> {
    let bounds = visual.debug_bounds("midi-note-roll").unwrap();
    editor.read_with(visual, |v, _| {
        point(
            bounds.origin.x
                + bounds.size.width
                    * (((beat * BeatTime::ONE.raw() as f64)
                        - v.midi_editor.piano_beat_start as f64)
                        / v.midi_editor.piano_beat_span.raw() as f64) as f32,
            bounds.origin.y
                + bounds.size.height
                    * ((f32::from(
                        v.midi_editor.piano_pitch.first_test_pitch()
                            + v.midi_editor.piano_pitch.test_row_count()
                            - 1
                            - pitch,
                    ) + 0.5)
                        / f32::from(v.midi_editor.piano_pitch.test_row_count())),
        )
    })
}
fn toggle(visual: &mut VisualTestContext) {
    let button = visual.debug_bounds(AUDITION).unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn paint_drag_and_keyboard_move_audition_the_result_once(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    visual.simulate_keystrokes("b");
    let silent = position(&mut visual, &editor, 0.55, 62);
    visual.simulate_click(silent, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.midi_clip()
                .unwrap()
                .notes()
                .iter()
                .any(|note| note.pitch() == 62)
        );
        assert!(v.recording.computer_keyboard.input.is_none());
    });

    toggle(&mut visual);
    let paint = position(&mut visual, &editor, 1.78, 63);
    visual.simulate_click(paint, Modifiers::default());
    // The edit receipt installs the notes. The next poll prepares their bank.
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    let painted = editor.read_with(&visual, |v, _| {
        let note = v
            .midi_clip()
            .unwrap()
            .notes()
            .iter()
            .find(|note| note.pitch() == 63)
            .unwrap();
        (note.pitch(), note.velocity())
    });
    assert_audition_bank(&editor, &visual, &[painted]);

    visual.simulate_keystrokes("b");
    let old = position(&mut visual, &editor, 1.125, 60);
    let target = position(&mut visual, &editor, 2.125, 65);
    visual.simulate_mouse_down(old, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    assert_audition_bank(&editor, &visual, &[(65, 37)]);
    visual.simulate_keystrokes("up");
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    let active = assert_audition_bank(&editor, &visual, &[(66, 37)]);
    let active_id = active.live_audition_id();
    assert_ne!(active_id, 0);
    for (shortcut, pitch) in [("cmd-z", 65), ("cmd-shift-z", 66)] {
        visual.simulate_keystrokes(shortcut);
        pump(&editor, &mut visual);
        pump(&editor, &mut visual);
        assert_audition_silent(&editor, &visual);
        editor.read_with(&visual, |v, _| {
            assert!(
                v.midi_clip()
                    .unwrap()
                    .notes()
                    .iter()
                    .any(|note| note.pitch() == pitch && note.velocity() == 37)
            );
        });
    }
    assert_eq!(active.live_audition_id(), 0);
    let before = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap()
            .notes()
            .to_vec()
    });
    let note = position(&mut visual, &editor, 2.125, 66);
    visual.simulate_mouse_down(note, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(old, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(old, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    assert_audition_silent(&editor, &visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_clip().unwrap().notes(), before);
    });
}

/// A held arrow repeats its action without a key-up. Only the first press and
/// a changed final pitch sound; every separate press sounds.
#[gpui::test]
fn held_arrow_moves_audition_the_press_and_final_pitch_without_a_burst(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    let release = |visual: &mut VisualTestContext, key: &str| {
        visual.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
        pump(&editor, visual);
        pump(&editor, visual);
    };
    let press = |visual: &mut VisualTestContext, key: &str| {
        visual.simulate_keystrokes(key);
        pump(&editor, visual);
        pump(&editor, visual);
    };
    toggle(&mut visual);
    let note = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_click(note, Modifiers::default());
    pump(&editor, &mut visual);
    assert_audition_bank(&editor, &visual, &[(60, 37)]);

    press(&mut visual, "up");
    let first = assert_audition_bank(&editor, &visual, &[(61, 37)]);
    let first_id = first.live_audition_id();
    for _ in 0..5 {
        press(&mut visual, "up");
        let held = assert_audition_bank(&editor, &visual, &[(61, 37)]);
        assert!(Arc::ptr_eq(&first, &held));
        assert_eq!(held.live_audition_id(), first_id, "key repeat replayed");
    }
    release(&mut visual, "up");
    let settled = assert_audition_bank(&editor, &visual, &[(66, 37)]);
    let settled_id = settled.live_audition_id();

    press(&mut visual, "right");
    let moved = assert_audition_bank(&editor, &visual, &[(66, 37)]);
    let moved_id = moved.live_audition_id();
    assert!(!Arc::ptr_eq(&settled, &moved) || moved_id != settled_id);
    for _ in 0..5 {
        press(&mut visual, "right");
        let held = assert_audition_bank(&editor, &visual, &[(66, 37)]);
        assert!(Arc::ptr_eq(&moved, &held));
        assert_eq!(held.live_audition_id(), moved_id, "key repeat replayed");
    }
    release(&mut visual, "right");
    let still = assert_audition_bank(&editor, &visual, &[(66, 37)]);
    assert!(Arc::ptr_eq(&moved, &still));
    assert_eq!(
        still.live_audition_id(),
        moved_id,
        "unchanged pitch replayed"
    );

    // Switching windows can swallow the key-up. The next press still sounds.
    press(&mut visual, "down");
    assert_audition_bank(&editor, &visual, &[(65, 37)]);
    visual.deactivate_window();
    pump(&editor, &mut visual);
    visual.update(|window, _| window.activate_window());
    pump(&editor, &mut visual);
    press(&mut visual, "up");
    assert_audition_bank(&editor, &visual, &[(66, 37)]);
    release(&mut visual, "up");

    toggle(&mut visual);
    pump(&editor, &mut visual);
    for key in ["up", "up", "right", "right"] {
        press(&mut visual, key);
        assert_audition_silent(&editor, &visual);
    }
    release(&mut visual, "right");
    assert_audition_silent(&editor, &visual);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.midi_clip()
                .unwrap()
                .notes()
                .iter()
                .any(|note| note.pitch() == 68)
        );
    });
}

#[gpui::test]
fn moving_a_selected_chord_auditions_all_of_its_new_pitches(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    let first = position(&mut visual, &editor, 1.125, 60);
    let second = position(&mut visual, &editor, 3.125, 64);
    visual.simulate_click(first, Modifiers::default());
    pump(&editor, &mut visual);
    visual.simulate_click(
        second,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    pump(&editor, &mut visual);
    assert_audition_bank(&editor, &visual, &[(60, 37), (64, 93)]);

    let target = position(&mut visual, &editor, 1.125, 61);
    visual.simulate_mouse_down(first, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    assert_audition_bank(&editor, &visual, &[(61, 37), (65, 93)]);
}

#[gpui::test]
fn an_inflight_note_edit_does_not_audition_after_the_speaker_is_reenabled(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    let at = position(&mut visual, &editor, 0.55, 62);
    super::creation_tests::double_down(&mut visual, at, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_editor.pending_drag.is_some())
    });
    toggle(&mut visual);
    toggle(&mut visual);
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_editor.audition.enabled);
        assert!(
            v.midi_clip()
                .unwrap()
                .notes()
                .iter()
                .any(|note| note.pitch() == 62)
        );
    });
    assert_audition_silent(&editor, &visual);
}

#[gpui::test]
fn click_chord_and_marquee_prepare_once_with_exact_velocities_but_disabled_paint_and_ack_do_not(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = authored(cx);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let button_bounds = visual.debug_bounds(AUDITION).unwrap();
    assert!(visual.debug_bounds("midi-audition-speaker").is_some());
    let disabled_fill = visual.rendered_background(AUDITION).unwrap();
    let a = position(&mut visual, &editor, 1.125, 60);
    let b = position(&mut visual, &editor, 3.125, 64);
    visual.simulate_click(a, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.recording.computer_keyboard.input.is_none())
    });
    toggle(&mut visual);
    assert_eq!(visual.debug_bounds(AUDITION), Some(button_bounds));
    assert_ne!(visual.rendered_background(AUDITION), Some(disabled_fill));
    assert!(visual.debug_bounds("midi-audition-speaker").is_some());
    editor.read_with(&visual, |v, _| assert!(v.midi_editor.audition.enabled));
    pump(&editor, &mut visual);
    assert_audition_silent(&editor, &visual);
    // A note click from Arrangement focus must retain the new piano intent.
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.run_until_parked();
    visual.simulate_click(b, Modifiers::default());
    pump(&editor, &mut visual);
    let (single, request, single_id) = editor.read_with(&visual, |v, _| {
        let input = v.recording.computer_keyboard.input.as_ref().unwrap();
        assert!(input.has_live_audition());
        assert_eq!((input.live_audition_word(0).unwrap() >> 8) & 255, 93);
        (
            Arc::clone(input),
            v.recording.computer_keyboard.request_id,
            input.live_audition_id(),
        )
    });
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, request);
        assert!(Arc::ptr_eq(
            &single,
            v.recording.computer_keyboard.input.as_ref().unwrap()
        ));
        assert_eq!(single.live_audition_id(), single_id);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    visual.simulate_click(a, shift);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let input = v.recording.computer_keyboard.input.as_ref().unwrap();
        assert!(Arc::ptr_eq(&single, input));
        assert_eq!(v.recording.computer_keyboard.request_id, request);
        assert_eq!((input.live_audition_word(0).unwrap() >> 8) & 255, 37);
        assert_eq!((input.live_audition_word(1).unwrap() >> 8) & 255, 93);
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_click(b, Modifiers::default());
    pump(&editor, &mut visual);
    let (request, before_marquee_id) = editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.selection.len(), 1);
        (
            v.recording.computer_keyboard.request_id,
            v.recording
                .computer_keyboard
                .input
                .as_ref()
                .unwrap()
                .live_audition_id(),
        )
    });
    let start = position(&mut visual, &editor, 0.5, 65);
    let end = position(&mut visual, &editor, 3.5, 59);
    let shift = Modifiers {
        platform: true,
        control: true,
        ..shift
    };
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), shift);
    visual.run_until_parked();
    let marquee_id = editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, request);
        let id = v
            .recording
            .computer_keyboard
            .input
            .as_ref()
            .unwrap()
            .live_audition_id();
        assert!(id > before_marquee_id, "live marquee auditions immediately");
        id
    });
    visual.simulate_mouse_up(end, MouseButton::Left, shift);
    pump(&editor, &mut visual);
    let chord = editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, request);
        assert_eq!(v.midi_editor.selection.len(), 2);
        let input = v.recording.computer_keyboard.input.as_ref().unwrap();
        assert_eq!(
            input.live_audition_id(),
            marquee_id,
            "release does not retrigger"
        );
        Arc::clone(input)
    });
    // Explicitly committing the same marquee is one new intent, never a paint trigger.
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), shift);
    visual.simulate_mouse_up(end, MouseButton::Left, shift);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, request);
        assert!(
            v.recording
                .computer_keyboard
                .input
                .as_ref()
                .unwrap()
                .live_audition_id()
                > marquee_id
        );
    });
    toggle(&mut visual);
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds(AUDITION), Some(button_bounds));
    editor.read_with(&visual, |v, _| assert!(!v.midi_editor.audition.enabled));
    assert!(chord.is_cancelled());
    editor.read_with(&visual, |v, _| {
        assert!(v.recording.computer_keyboard.input.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}
#[gpui::test]
fn physical_keys_defer_the_latest_selection_and_stale_preparation_or_focus_cannot_trigger(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = authored(cx);
    visual.simulate_keystrokes("m");
    pump(&editor, &mut visual);
    toggle(&mut visual);
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("a").unwrap(),
        is_held: false,
    });
    pump(&editor, &mut visual);
    let performance = editor.read_with(&visual, |v, _| {
        Arc::clone(v.recording.computer_keyboard.input.as_ref().unwrap())
    });
    let b = position(&mut visual, &editor, 3.125, 64);
    visual.simulate_click(b, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(Arc::ptr_eq(
            &performance,
            v.recording.computer_keyboard.input.as_ref().unwrap()
        ));
        assert_eq!(v.recording.computer_keyboard.physical_notes().count(), 1);
    });
    let [start, one, both] = marquee_points(&mut visual, &editor, false);
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    for destination in [one, both] {
        visual.simulate_mouse_move(destination, Some(MouseButton::Left), shift);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(Arc::ptr_eq(
                &performance,
                v.recording.computer_keyboard.input.as_ref().unwrap()
            ))
        });
    }
    visual.simulate_mouse_up(both, MouseButton::Left, shift);
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("a").unwrap(),
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.recording
                .computer_keyboard
                .input
                .as_ref()
                .unwrap()
                .has_live_audition()
        )
    });
    assert_audition_bank(&editor, &visual, &[(64, 93)]);
    // Hold a physical key while changing selection, so preparation cannot race
    // the focus-loss boundary before this test takes custody of its real event.
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("a").unwrap(),
        is_held: false,
    });
    pump(&editor, &mut visual);
    let a = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_click(a, Modifiers::default());
    pump(&editor, &mut visual);
    let old = editor.update(&mut visual, |v, _| {
        assert!(v.computer_keyboard_up("a"));
        Arc::clone(v.recording.computer_keyboard.input.as_ref().unwrap())
    });
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.run_until_parked();
    assert!(old.is_cancelled());
    assert_eq!(old.live_audition_id(), 0);
    pump(&editor, &mut visual);
    assert_eq!(old.live_audition_id(), 0);
    editor.read_with(&visual, |v, _| {
        assert!(v.recording.computer_keyboard.input.is_none())
    });
}
#[gpui::test]
fn over_capacity_selection_refuses_the_whole_chord_without_project_changes(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::EditMidiNotesWithSourceExtent {
                    clip,
                    remove: Vec::new(),
                    insert: (0..18)
                        .map(|index| MidiNoteInsert {
                            active: true,
                            start: BeatTime::ZERO,
                            duration: BeatTime::ONE,
                            pitch: 48 + index,
                            channel: 0,
                            velocity: 37,
                        })
                        .collect(),
                }
            )))
        )
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    toggle(&mut visual);
    visual.simulate_keystrokes("cmd-a");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_editor.selection.len() > 17);
        assert!(v.error.as_deref().unwrap().contains("17"));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    assert_audition_silent(&editor, &visual);
}

#[gpui::test]
fn clip_owner_wins_over_track_selection_and_stop_or_source_loss_cannot_retrigger(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    let owner = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "other".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.selected_track = v
            .state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|t| t.id() != owner)
            .map(|t| t.id());
        cx.notify();
    });
    visual.run_until_parked();
    toggle(&mut visual);
    let a = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_click(a, Modifiers::default());
    pump(&editor, &mut visual);
    let input = editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.target.unwrap().2, owner);
        let input = v.recording.computer_keyboard.input.as_ref().unwrap();
        assert_ne!(input.live_audition_word(0), Some(0));
        Arc::clone(input)
    });
    editor.update(&mut visual, |v, _| v.stop_computer_keyboard());
    assert!(input.is_cancelled());
    editor.read_with(&visual, |v, _| {
        assert!(v.recording.computer_keyboard.input.is_none())
    });
    visual.simulate_click(a, Modifiers::default());
    let pending = editor.update(&mut visual, |v, cx| {
        v.tick(cx);
        let input = Arc::clone(v.recording.computer_keyboard.input.as_ref().unwrap());
        v.project_generation += 1;
        input
    });
    pump(&editor, &mut visual);
    assert!(pending.is_cancelled());
    assert!(
        pending
            .trigger_live_note_audition_on_control(&[(60, 100)], 64)
            .is_err()
    );
    assert_audition_silent(&editor, &visual);
}

fn marquee_points(
    visual: &mut VisualTestContext,
    editor: &Entity<super::EditorView>,
    velocity: bool,
) -> [gpui::Point<gpui::Pixels>; 3] {
    if velocity {
        let b = visual.debug_bounds("midi-velocity-lane").unwrap();
        [
            point(b.left() + b.size.width * 0.125, b.top() + gpui::px(2.0)),
            point(b.left() + b.size.width * 0.375, b.top() + gpui::px(54.0)),
            point(b.left() + b.size.width * 0.875, b.top() + gpui::px(54.0)),
        ]
    } else {
        [
            position(visual, editor, 0.5, 65),
            position(visual, editor, 1.5, 59),
            position(visual, editor, 3.5, 59),
        ]
    }
}
#[gpui::test]
fn configured_controller_keeps_its_root_during_note_and_marquee_audition(cx: &mut TestAppContext) {
    use hex_devices::SineTable;
    use hex_engine::{PreparedRevision, playback::Playback};
    use hex_live_input::{ComputerKeyboardInput, LiveNoteEvent};

    let (mut visual, editor, _environment, _) = authored(cx);
    // Settle the Arrangement-to-detail focus handoff before admitting input.
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.midi_editor.focus.focus(window)));
    visual.run_until_parked();
    let input = Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap());
    let mut playback = editor.update(&mut visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let track = v.selected_track.unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare(
                &state.project,
                &Default::default(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
        playback
            .prepare_computer_keyboard(&state.project, track, Arc::clone(&input))
            .unwrap();
        v.recording.computer_keyboard.target = Some((v.project_generation, state.revision, track));
        v.recording.computer_keyboard.input = Some(Arc::clone(&input));
        v.recording.computer_keyboard.prepared = true;
        v.recording.computer_keyboard.suspended = false;
        v.set_test_audition_port();
        playback
    });
    let live = input.live_notes().unwrap();
    let activation = input.begin_live_notes_activation_on_control().unwrap();
    let mut render = || {
        let mut frames = [[0.0; 2]; 128];
        playback.render(&mut frames).unwrap();
        frames
    };
    let assert_route = |visual: &VisualTestContext, step| {
        editor.read_with(visual, |v, _| {
            assert!(
                v.controller_wants_live_notes(),
                "{step}: controller deselected, {:?}",
                v.error
            );
            assert!(
                !input.is_cancelled(),
                "{step}: input cancelled, {:?}",
                v.error
            );
            assert!(
                v.recording.computer_keyboard.prepared,
                "{step}: input no longer prepared, {:?}",
                v.error
            );
            assert!(
                v.recording
                    .computer_keyboard
                    .input
                    .as_ref()
                    .is_some_and(|root| Arc::ptr_eq(root, &input)),
                "{step}: input replaced"
            );
        })
    };
    let a = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_click(a, Modifiers::default());
    pump(&editor, &mut visual);
    assert_route(&visual, "disabled note");
    assert_eq!(render(), [[0.0; 2]; 128]);

    toggle(&mut visual);
    assert_route(&visual, "enabled toggle");
    let b = position(&mut visual, &editor, 3.125, 64);
    visual.simulate_click(b, Modifiers::default());
    pump(&editor, &mut visual);
    assert_route(&visual, "enabled note");
    assert!(render().iter().flatten().any(|sample| *sample != 0.0));

    for _ in 0..128 {
        render();
    }
    assert_eq!(render(), [[0.0; 2]; 128]);

    let [start, _, both] = marquee_points(&mut visual, &editor, false);
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    visual.simulate_mouse_move(both, Some(MouseButton::Left), shift);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(Arc::ptr_eq(
            v.recording.computer_keyboard.input.as_ref().unwrap(),
            &input
        ));
        assert!(v.midi_editor.selection.len() >= 2);
    });
    assert!(
        render().iter().flatten().any(|sample| *sample != 0.0),
        "marquee preview"
    );
    live.publish(
        activation,
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch: 67,
            velocity: 91,
        },
    )
    .unwrap();
    assert!(render().iter().flatten().any(|sample| *sample != 0.0));
    visual.simulate_mouse_up(both, MouseButton::Left, shift);
    toggle(&mut visual);
    for _ in 0..64 {
        render();
    }
    assert!(
        render().iter().flatten().any(|sample| *sample != 0.0),
        "held hardware note"
    );
    live.publish(
        activation,
        LiveNoteEvent::NoteOff {
            channel: 2,
            pitch: 67,
            velocity: 0,
        },
    )
    .unwrap();
    for _ in 0..64 {
        render();
    }
    assert_eq!(render(), [[0.0; 2]; 128]);
    assert!(live.same_current_activation(activation));
    assert!(!input.is_cancelled());

    // The authored clip reserves one of the 64 source voices. Fill the live
    // remainder with held controller notes. The declined click must
    // reach the editor without disconnecting the controller or selecting another root.
    for pitch in 32..95 {
        live.publish(
            activation,
            LiveNoteEvent::NoteOn {
                channel: 2,
                pitch,
                velocity: 64,
            },
        )
        .unwrap();
    }
    render();
    assert!(
        live.same_current_activation(activation),
        "held controller notes fit"
    );
    toggle(&mut visual);
    visual.simulate_click(a, Modifiers::default());
    pump(&editor, &mut visual);
    let trigger = input.live_audition_id();
    assert_ne!(trigger, 0);
    render();
    assert!(input.live_note_audition_refused(trigger));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.error.as_deref(),
            Some("instrument could not play the complete audition chord")
        );
    });
    assert_route(&visual, "refused preview");
    assert!(live.same_current_activation(activation));
}

fn assert_audition_silent(editor: &Entity<super::EditorView>, visual: &VisualTestContext) {
    editor.read_with(visual, |v, _| {
        if let Some(input) = v.recording.computer_keyboard.input.as_ref() {
            assert_eq!(
                input.live_audition_id(),
                0,
                "expected silent audition, error={:?}",
                v.error
            );
        }
    });
}

fn assert_audition_bank(
    editor: &Entity<super::EditorView>,
    visual: &VisualTestContext,
    expected: &[(u8, u8)],
) -> Arc<hex_live_input::ComputerKeyboardInput> {
    editor.read_with(visual, |v, _| {
        let input = v
            .recording
            .computer_keyboard
            .input
            .as_ref()
            .unwrap_or_else(|| panic!("no worker audition for {expected:?}, error={:?}", v.error));
        assert!(input.has_live_audition());
        assert_ne!(
            input.live_audition_id(),
            0,
            "live audition was not triggered for {expected:?}, error={:?}",
            v.error
        );
        let bank = (0..hex_live_input::MAX_NOTE_AUDITION_NOTES)
            .filter_map(|slot| {
                let word = input.live_audition_word(slot).unwrap();
                if word == 0 {
                    None
                } else {
                    assert!((1..=128).contains(&(word & 255)) && word >> 16 != 0);
                    assert!((1..=127).contains(&((word >> 8) as u8)));
                    Some(((word as u8) - 1, (word >> 8) as u8))
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(bank, expected);
        Arc::clone(input)
    })
}
#[gpui::test]
fn held_marquees_select_and_audition_only_new_contacts_without_release_or_repaint_retrigger(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    let (baseline, first, before) = editor.read_with(&visual, |v, _| {
        let source = v.state.as_ref().unwrap().project.midi_source(clip).unwrap();
        (
            source.notes()[1].id(),
            source.notes()[0].id(),
            v.state.as_ref().unwrap().project.snapshot(),
        )
    });
    toggle(&mut visual);
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Modifiers::default()
    };
    for velocity in [false, true] {
        editor.update(&mut visual, |v, cx| {
            v.midi_editor.selection.set_single(baseline);
            cx.notify();
        });
        visual.run_until_parked();
        let [start, one, both] = marquee_points(&mut visual, &editor, velocity);
        visual.simulate_mouse_down(start, MouseButton::Left, shift);
        visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.midi_editor.selection.ids(), [first, baseline]);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        pump(&editor, &mut visual); // Real preparation completes while capture stays held.
        let first_input = assert_audition_bank(&editor, &visual, &[(60, 37)]);
        let first_id = first_input.live_audition_id();
        let request = editor.read_with(&visual, |v, _| v.recording.computer_keyboard.request_id);
        for _ in 0..3 {
            visual.simulate_mouse_move(
                one + point(gpui::px(1.0), gpui::px(0.0)),
                Some(MouseButton::Left),
                shift,
            );
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.recording.computer_keyboard.request_id, request);
            assert!(v.midi_editor.marquee.is_some() || v.velocity_marquee_active());
            assert!(Arc::ptr_eq(
                &first_input,
                v.recording.computer_keyboard.input.as_ref().unwrap()
            ));
            assert_eq!(first_input.live_audition_id(), first_id);
        });
        visual.simulate_mouse_move(both, Some(MouseButton::Left), shift);
        pump(&editor, &mut visual);
        let second_input = assert_audition_bank(&editor, &visual, &[(64, 93)]);
        assert!(Arc::ptr_eq(&first_input, &second_input));
        let second_id = second_input.live_audition_id();
        assert!(second_id > first_id);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.recording.computer_keyboard.request_id, request)
        });
        visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
        pump(&editor, &mut visual);
        assert_eq!(
            second_input.live_audition_id(),
            0,
            "leaving revokes the finite chord even when that pitch belongs to the additive baseline"
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.recording.computer_keyboard.request_id, request)
        });
        visual.simulate_mouse_move(both, Some(MouseButton::Left), shift);
        pump(&editor, &mut visual);
        let reentered = assert_audition_bank(&editor, &visual, &[(64, 93)]);
        let reentered_id = reentered.live_audition_id();
        assert!(reentered_id > second_id);
        visual.simulate_mouse_up(both, MouseButton::Left, shift);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.recording.computer_keyboard.request_id, request);
            assert!(Arc::ptr_eq(
                &reentered,
                v.recording.computer_keyboard.input.as_ref().unwrap()
            ));
            assert_eq!(reentered.live_audition_id(), reentered_id);
            assert_eq!(v.midi_editor.selection.ids(), [first, baseline]);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
    }
}
#[gpui::test]
fn canceling_held_marquee_revokes_unreceived_real_preparation_and_restores_baseline(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = authored(cx);
    let baseline = editor.read_with(&visual, |v, _| v.midi_editor.selection.shared_ids());
    toggle(&mut visual);
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Modifiers::default()
    };
    for velocity in [false, true] {
        editor.update(&mut visual, |v, _| v.retire_computer_keyboard_audio());
        let [start, one, both] = marquee_points(&mut visual, &editor, velocity);
        visual.simulate_mouse_down(start, MouseButton::Left, shift);
        visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
        visual.run_until_parked();
        let input = editor.update(&mut visual, |v, _| {
            assert_eq!(v.tick_midi_audition(), Some(true));
            assert!(v.edit_pending());
            Arc::clone(v.recording.computer_keyboard.input.as_ref().unwrap())
        });
        visual.simulate_mouse_move(both, Some(MouseButton::Left), shift);
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.edit_pending());
            assert!(
                v.midi_editor.marquee.is_some() || v.velocity_marquee_active(),
                "its own pending preparation must not cancel live capture"
            );
        });
        // Deliberately leave the actual Service terminal unreceived until after cancel.
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert_eq!(input.live_audition_id(), 0);
        pump(&editor, &mut visual);
        visual.simulate_mouse_up(one, MouseButton::Left, shift);
        visual.run_until_parked();
        assert_audition_silent(&editor, &visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.midi_editor.selection.ids(), baseline.as_ref());
            assert!(!v.velocity_marquee_active());
            assert!(v.midi_editor.marquee.is_none());
        });
    }
}
#[gpui::test]
fn marquee_audition_off_is_silent_and_new_contact_overflow_refuses_whole_batch(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Modifiers::default()
    };
    let [start, one, _] = marquee_points(&mut visual, &editor, false);
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.selection.len(), 2);
        assert!(v.recording.computer_keyboard.input.is_none());
        assert_eq!(v.recording.computer_keyboard.request_id, 0);
    });
    visual.simulate_mouse_up(one, MouseButton::Left, shift);
    visual.run_until_parked();
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNotes {
                    clip,
                    notes: (36..54)
                        .map(|pitch| MidiNoteInsert {
                            active: true,
                            start: BeatTime::ONE,
                            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
                            pitch,
                            channel: 0,
                            velocity: 100
                        })
                        .collect()
                }
            )))
        )
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.piano_pitch = crate::editor::PitchViewport::from_rows(24, 72).unwrap();
        cx.notify();
    });
    visual.run_until_parked();
    toggle(&mut visual);
    let start = position(&mut visual, &editor, 0.5, 54);
    let end = position(&mut visual, &editor, 1.5, 35);
    visual.simulate_mouse_down(start, MouseButton::Left, shift);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), shift);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.midi_editor.selection.len(), 18);
        assert!(v.error.as_deref().unwrap().contains("at most 17"));
    });
    assert_audition_silent(&editor, &visual);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(end, MouseButton::Left, shift);
    visual.run_until_parked();
}

#[gpui::test]
fn explicit_note_actions_adopt_live_membership_and_retire_both_pointer_owners(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = authored(cx);
    let (baseline, before) = editor.read_with(&visual, |v, _| {
        (
            v.midi_editor.selection.primary().unwrap(),
            v.state.as_ref().unwrap().project.snapshot(),
        )
    });
    let shift = Modifiers {
        shift: true,
        platform: true,
        control: true,
        ..Modifiers::default()
    };
    for group in [false, true] {
        for velocity in [false, true] {
            editor.update(&mut visual, |v, cx| {
                if group {
                    v.midi_editor.selection.set_single(baseline);
                } else {
                    v.midi_editor.selection.clear();
                }
                cx.notify();
            });
            visual.run_until_parked();
            let [start, one, _] = marquee_points(&mut visual, &editor, velocity);
            visual.simulate_mouse_down(start, MouseButton::Left, shift);
            visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
            visual.run_until_parked();
            visual.simulate_keystrokes("right");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.midi_editor.selection.len(), if group { 2 } else { 1 });
                assert!(v.midi_editor.marquee.is_none());
                assert!(!v.velocity_marquee_active());
                let notes = v
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_source(clip)
                    .unwrap()
                    .notes();
                assert_eq!(
                    notes.iter().map(|n| n.start().raw()).collect::<Vec<_>>(),
                    [
                        5 * BeatTime::ONE.raw() / 4,
                        if group {
                            13 * BeatTime::ONE.raw() / 4
                        } else {
                            3 * BeatTime::ONE.raw()
                        }
                    ]
                );
            });
            visual.simulate_mouse_up(one, MouseButton::Left, shift);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
            });
            // Even a selection action that keeps identical IDs/primary retires capture.
            visual.simulate_keystrokes("cmd-a");
            visual.run_until_parked();
            visual.simulate_mouse_down(start, MouseButton::Left, shift);
            visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
            visual.run_until_parked();
            visual.simulate_keystrokes("cmd-a");
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(v.midi_editor.marquee.is_none());
                assert!(!v.velocity_marquee_active());
                assert_eq!(v.midi_editor.selection.len(), 2);
            });
            visual.simulate_mouse_up(one, MouseButton::Left, shift);
            visual.run_until_parked();
        }
    }
}

#[gpui::test]
fn real_project_replacement_cancels_live_marquee_without_reviving_old_selection_or_input(
    cx: &mut TestAppContext,
) {
    for velocity in [false, true] {
        let (mut visual, editor, _environment, _) = authored(cx);
        toggle(&mut visual);
        let [start, one, _] = marquee_points(&mut visual, &editor, velocity);
        let shift = Modifiers {
            shift: true,
            platform: true,
            control: true,
            ..Modifiers::default()
        };
        visual.simulate_mouse_down(start, MouseButton::Left, shift);
        visual.simulate_mouse_move(one, Some(MouseButton::Left), shift);
        pump(&editor, &mut visual);
        let input = assert_audition_bank(&editor, &visual, &[(60, 37)]);
        let generation = editor.update(&mut visual, |v, _| {
            let generation = v.project_generation;
            assert!(v.enqueue(Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None
            }));
            generation
        });
        pump(&editor, &mut visual);
        assert!(input.is_cancelled());
        visual.simulate_mouse_up(one, MouseButton::Left, shift);
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert!(v.project_generation > generation);
            assert!(v.state.as_ref().unwrap().project.tracks().is_empty());
            assert!(v.midi_editor.selection.is_empty());
            assert!(v.midi_editor.marquee.is_none());
            assert!(!v.velocity_marquee_active());
            assert!(v.recording.computer_keyboard.input.is_none());
        });
    }
}

#[gpui::test]
fn mouse_down_click_and_vertical_drag_audition_immediately_without_waiting_for_release(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    pump(&editor, &mut visual);
    assert_audition_silent(&editor, &visual);
    let prepared_request = editor.read_with(&visual, |v, _| {
        assert!(v.recording.computer_keyboard.prepared);
        assert!(
            v.recording
                .computer_keyboard
                .input
                .as_ref()
                .is_some_and(|input| input.has_live_audition())
        );
        v.recording.computer_keyboard.request_id
    });

    // Clicking a note auditions immediately on mouse-down (before mouse-up) with zero worker roundtrips.
    let first = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_mouse_down(first, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let click_input = assert_audition_bank(&editor, &visual, &[(60, 37)]);
    let down_id = click_input.live_audition_id();
    editor.read_with(&visual, |v, _| {
        assert!(
            v.midi_editor.note_gesture.is_some(),
            "drag gesture stays active"
        );
        assert_eq!(
            v.recording.computer_keyboard.request_id, prepared_request,
            "no extra PrepareComputerKeyboard on mouse-down"
        );
        assert!(!v.edit_pending());
    });

    // Dragging vertically auditions each new pitch immediately during mouse-move (still before mouse-up).
    let moved_up = position(&mut visual, &editor, 1.125, 65);
    visual.simulate_mouse_move(moved_up, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let drag_input = assert_audition_bank(&editor, &visual, &[(65, 37)]);
    assert!(Arc::ptr_eq(&click_input, &drag_input));
    let moved_id = drag_input.live_audition_id();
    assert!(moved_id > down_id);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, prepared_request);
    });

    // Horizontal move at the same pitch does not spam-retrigger.
    let moved_right = position(&mut visual, &editor, 2.125, 65);
    visual.simulate_mouse_move(moved_right, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(drag_input.live_audition_id(), moved_id);

    // Releasing commits the edit without double-playing the already-heard pitch.
    visual.simulate_mouse_up(moved_right, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    assert_eq!(drag_input.live_audition_id(), moved_id);

    // Prepare root at the new revision (headless mode) and test chord vertical drag on mouse-move.
    let second = position(&mut visual, &editor, 3.125, 64);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    visual.simulate_click(second, shift);
    pump(&editor, &mut visual);
    let chord_input = assert_audition_bank(&editor, &visual, &[(65, 37), (64, 93)]);
    let chord_request = editor.read_with(&visual, |v, _| v.recording.computer_keyboard.request_id);
    let chord_select_id = chord_input.live_audition_id();

    visual.simulate_mouse_down(second, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let chord_down_id = chord_input.live_audition_id();
    assert!(chord_down_id > chord_select_id);
    let chord_up = position(&mut visual, &editor, 3.125, 66);
    visual.simulate_mouse_move(chord_up, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert_audition_bank(&editor, &visual, &[(67, 37), (66, 93)]);
    assert!(chord_input.live_audition_id() > chord_down_id);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, chord_request);
    });
    visual.simulate_mouse_up(chord_up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
}

#[gpui::test]
fn releasing_creation_after_the_preview_expires_does_not_replay_it(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    pump(&editor, &mut visual);
    let at = position(&mut visual, &editor, 0.55, 62);
    super::creation_tests::double_down(&mut visual, at, Modifiers::default());
    let input = assert_audition_bank(&editor, &visual, &[(62, 100)]);
    let mut gate = hex_live_input::AuditionGate::default();
    let mut words = [0; hex_live_input::MAX_NOTE_AUDITION_NOTES];
    gate.observe(input.audition_snapshot(&mut words, 0), Some(&input));
    gate.finish();
    gate.commit(&input);
    assert_audition_silent(&editor, &visual);
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    assert_audition_silent(&editor, &visual);
}

#[gpui::test]
fn paint_release_commits_the_final_cell_without_another_audition(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    pump(&editor, &mut visual);
    visual.simulate_keystrokes("b");
    let down = position(&mut visual, &editor, 0.55, 63);
    let up = position(&mut visual, &editor, 1.78, 63);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    let input = assert_audition_bank(&editor, &visual, &[(63, 100)]);
    let first = input.live_audition_id();
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    assert_eq!(input.live_audition_id(), first);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.midi_clip()
                .unwrap()
                .notes()
                .iter()
                .filter(|n| n.pitch() == 63)
                .count()
                > 1
        );
    });
}

#[gpui::test]
fn paint_preview_deferred_while_held_does_not_repeat_on_release(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _) = authored(cx);
    visual.simulate_keystrokes("m");
    pump(&editor, &mut visual);
    toggle(&mut visual);
    visual.simulate_keystrokes("b");
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("a").unwrap(),
        is_held: false,
    });
    pump(&editor, &mut visual);
    let at = position(&mut visual, &editor, 0.55, 63);
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    assert_audition_silent(&editor, &visual);
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("a").unwrap(),
    });
    pump(&editor, &mut visual);
    let input = assert_audition_bank(&editor, &visual, &[(63, 100)]);
    let first = input.live_audition_id();
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    pump(&editor, &mut visual);
    let after = assert_audition_bank(&editor, &visual, &[(63, 100)]);
    assert!(Arc::ptr_eq(&input, &after));
    assert_eq!(after.live_audition_id(), first);
}

#[gpui::test]
fn double_click_creation_and_draw_mode_audition_immediately_on_mouse_down_and_drag(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = authored(cx);
    toggle(&mut visual);
    pump(&editor, &mut visual);
    let request = editor.read_with(&visual, |v, _| v.recording.computer_keyboard.request_id);

    // Double-click creation auditions immediately on the second mouse-down before release.
    let create_at = position(&mut visual, &editor, 0.55, 62);
    super::creation_tests::double_down(&mut visual, create_at, Modifiers::default());
    visual.run_until_parked();
    let created_input = assert_audition_bank(&editor, &visual, &[(62, 100)]);
    let create_id = created_input.live_audition_id();
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_editor.creation.is_some());
        assert_eq!(v.recording.computer_keyboard.request_id, request);
    });
    // Canceling creation with Escape silences audition immediately.
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(create_at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_audition_silent(&editor, &visual);

    // Draw mode: mouse-down on an empty cell auditions immediately, dragging to another cell
    // auditions the newly drawn note before release (including melodic pitch change with Alt),
    // and erasing an existing note stays silent.
    visual.simulate_keystrokes("b");
    let draw_start = position(&mut visual, &editor, 0.55, 63);
    let melodic = Modifiers {
        alt: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(draw_start, MouseButton::Left, melodic);
    visual.run_until_parked();
    assert_audition_bank(&editor, &visual, &[(63, 100)]);
    let draw_down_id = created_input.live_audition_id();
    assert!(draw_down_id > create_id);
    let draw_next = position(&mut visual, &editor, 1.78, 67);
    visual.simulate_mouse_move(draw_next, Some(MouseButton::Left), melodic);
    visual.run_until_parked();
    assert_audition_bank(&editor, &visual, &[(67, 100)]);
    assert!(created_input.live_audition_id() > draw_down_id);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.recording.computer_keyboard.request_id, request);
    });
    visual.simulate_mouse_up(draw_next, MouseButton::Left, melodic);
    pump(&editor, &mut visual);

    // Clicking an existing note in draw mode erases it without playing audition.
    editor.update(&mut visual, |v, _| v.cancel_midi_audition());
    pump(&editor, &mut visual);
    let existing = position(&mut visual, &editor, 1.125, 60);
    visual.simulate_mouse_down(existing, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_audition_silent(&editor, &visual);
    visual.simulate_mouse_up(existing, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    assert_audition_silent(&editor, &visual);
}
