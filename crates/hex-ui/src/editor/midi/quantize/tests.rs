use super::*;
use crate::editor::{
    midi_canvas::creation_tests::{fixture, pump},
    midi_drag::MidiGrid,
};
use gpui::TestAppContext;

fn tick(sixteenths_of_quarter: u64) -> BeatTime {
    BeatTime::from_raw(BeatTime::ONE.raw() / 16 * sixteenths_of_quarter)
}

fn note(start: u64, duration: u64, pitch: u8) -> MidiNoteInsert {
    MidiNoteInsert {
        active: pitch != 62,
        start: tick(start),
        duration: tick(duration),
        pitch,
        channel: 2,
        velocity: pitch,
    }
}

#[gpui::test]
fn q_quantizes_selected_onsets_to_the_source_grid_in_one_history_step(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            MidiCommand::SetMidiClipSource {
                clip,
                source_length: tick(64),
                source_start: tick(1),
                loop_start: tick(0),
                loop_end: tick(64),
                looping: true,
                length: tick(64),
            }
        ))));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::AddMidiNotes {
                clip,
                notes: vec![
                    note(4, 3, 60),
                    note(11, 3, 61),
                    note(14, 3, 63),
                    note(60, 4, 62)
                ],
            })))
        );
    });
    pump(&editor, &mut visual);

    let original = editor.update(&mut visual, |view, cx| {
        let notes = view.midi_clip().unwrap().notes().to_vec();
        let selection = &mut view.midi_editor.selection;
        selection.set_single(notes[0].id());
        selection.toggle(notes[1].id()).unwrap();
        selection.toggle(notes[3].id()).unwrap();
        view.midi_editor.snap_grid = MidiGrid::Sixteenth;
        cx.notify();
        notes
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("q");
    pump(&editor, &mut visual);
    let quantized = editor.read_with(&visual, |view, _| {
        let notes = view.midi_clip().unwrap().notes();
        for (old, start) in original.iter().zip([5, 13, 14, 57]) {
            let new = notes.iter().find(|note| note.id() == old.id()).unwrap();
            assert_eq!(new.start(), tick(start));
            assert_eq!(new.duration(), old.duration());
            assert_eq!(new.active(), old.active());
            assert_eq!(new.pitch(), old.pitch());
            assert_eq!(new.channel(), old.channel());
            assert_eq!(new.velocity(), old.velocity());
        }
        // The shortcut retains the selection and remains safe to press again.
        assert_eq!(view.midi_editor.selection.len(), 3);
        notes.to_vec()
    });
    visual.simulate_keystrokes("q cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_clip().unwrap().notes(), original);
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_clip().unwrap().notes(), quantized);
    });
}

#[gpui::test]
fn q_keeps_notes_when_grid_is_off_or_snapping_would_overwrite(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::AddMidiNotes {
                clip,
                notes: vec![note(3, 2, 60), note(5, 2, 60)],
            })))
        );
    });
    pump(&editor, &mut visual);
    let original = editor.update(&mut visual, |view, cx| {
        let notes = view.midi_clip().unwrap().notes().to_vec();
        assert_eq!(notes.len(), 2);
        view.midi_editor.selection.set_single(notes[0].id());
        view.midi_editor.snap_grid = MidiGrid::Off;
        cx.notify();
        notes
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("q");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(view.midi_clip().unwrap().notes(), original);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(!view.persistence.automation_close_preflight.frozen());
        view.midi_editor.snap_grid = MidiGrid::Sixteenth;
        cx.notify();
    });
    visual.simulate_keystrokes("q");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_clip().unwrap().notes(), original);
        assert_eq!(
            view.error.as_deref(),
            Some("quantizing would overlap notes on the same pitch")
        );
    });

    visual.simulate_keystrokes("cmd-q");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.persistence.automation_close_preflight.frozen(),
            "command-q requests quit even while the piano roll is focused"
        );
    });
}

#[gpui::test]
fn q_quantizes_all_notes_only_with_piano_roll_focus(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::AddMidiNotes {
                clip,
                notes: vec![note(3, 2, 60), note(11, 2, 62)],
            })))
        );
    });
    pump(&editor, &mut visual);
    let (arrangement_focus, piano_focus, original) = editor.update(&mut visual, |view, cx| {
        view.midi_editor.selection.clear();
        view.midi_editor.snap_grid = MidiGrid::Sixteenth;
        cx.notify();
        (
            view.focus.clone(),
            view.midi_editor.focus.clone(),
            view.midi_clip().unwrap().notes().to_vec(),
        )
    });

    visual.update(|window, _| arrangement_focus.focus(window));
    visual.run_until_parked();
    visual.simulate_keystrokes("q");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_clip().unwrap().notes(), original);
    });

    visual.update(|window, _| piano_focus.focus(window));
    visual.run_until_parked();
    visual.simulate_keystrokes("q");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let notes = view.midi_clip().unwrap().notes();
        assert_eq!(notes.len(), original.len());
        for (old, start) in original.iter().zip([4, 12]) {
            let new = notes.iter().find(|note| note.id() == old.id()).unwrap();
            assert_eq!(new.start(), tick(start));
            assert_eq!(new.duration(), old.duration());
            assert_eq!(new.active(), old.active());
        }
        assert!(view.midi_editor.selection.is_empty());
    });
}
