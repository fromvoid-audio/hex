//! GPUI integration tests for hardware MIDI step-entry chord capture and discontinuity guards.
use super::*;

#[gpui::test]
fn hardware_chord_step_uses_native_decoder_velocities_channel_ack_and_history(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let input = Arc::new(hex_midi::HeldNoteInput::default());
    editor.update(&mut visual, |view, cx| {
        view.midi_editor.step.enabled = true;
        view.recording.controller_input.channel = 2;
        view.recording.controller_input.held_notes = Some(Arc::clone(&input));
        view.recording.controller_input.target = view.controller_target();
        cx.notify();
    });
    visual.run_until_parked();
    let mut decoder = hex_midi::Decoder::default();
    let mut send = |bytes: &[u8]| {
        hex_midi::deliver_packets(
            &mut decoder,
            2,
            hex_midi::Controllers::default(),
            [bytes],
            &input,
            &|_| {},
        );
    };
    send(&[0x92, 60, 37, 64, 93]);
    for step in 0..2 {
        editor.update(&mut visual, |view, _| {
            view.tick_computer_keyboard();
        });
        visual.simulate_keystrokes("right");
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.midi_editor.marker,
                Some(step * hex_project::BeatTime::ONE.raw() / 4)
            )
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let source = view
                .state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap();
            assert_eq!(source.notes().len(), (step as usize + 1) * 2);
            let latest = &source.notes()[step as usize * 2..];
            assert_eq!(
                latest
                    .iter()
                    .map(|n| (n.pitch(), n.velocity(), n.channel()))
                    .collect::<Vec<_>>(),
                [(60, 37, 2), (64, 93, 2)]
            );
            assert_eq!(
                view.midi_editor.marker,
                Some((step + 1) * hex_project::BeatTime::ONE.raw() / 4)
            );
        });
    }
    send(&[0x82, 60, 0, 64, 0]);
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.midi_editor.marker,
            Some(3 * hex_project::BeatTime::ONE.raw() / 4)
        );
        assert!(!view.edit_pending());
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Undo))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .notes()
                .len(),
            2
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Redo))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .notes()
                .len(),
            4
        )
    });
}

#[gpui::test]
fn hardware_step_discontinuity_excludes_old_keys_and_cancel_refuses_false_rest(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let input = Arc::new(hex_midi::HeldNoteInput::default());
    editor.update(&mut visual, |view, cx| {
        view.midi_editor.step.enabled = true;
        view.recording.controller_input.held_notes = Some(Arc::clone(&input));
        view.recording.controller_input.target = view.controller_target();
        cx.notify();
    });
    visual.run_until_parked();
    let mut decoder = hex_midi::Decoder::default();
    let mut send = |bytes: &[u8]| {
        hex_midi::deliver_packets(
            &mut decoder,
            0,
            hex_midi::Controllers::default(),
            [bytes],
            &input,
            &|_| {},
        );
    };
    send(&[0x90, 60, 37]);
    editor.update(&mut visual, |view, _| view.stop_computer_keyboard());
    send(&[64, 93]);
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let source = view
            .state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap();
        assert_eq!(
            source.notes().iter().map(|n| n.pitch()).collect::<Vec<_>>(),
            [64]
        );
    });
    // A key pressed while unfocused cannot become a step after refocusing.
    visual.update(|window, cx| editor.update(cx, |view, _| view.focus.focus(window)));
    visual.run_until_parked();
    send(&[67, 70]);
    visual.update(|window, cx| editor.update(cx, |view, _| view.midi_editor.focus.focus(window)));
    visual.run_until_parked();
    send(&[69, 80]);
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let source = view
            .state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap();
        assert_eq!(
            source.notes().iter().map(|n| n.pitch()).collect::<Vec<_>>(),
            [64, 69]
        );
    });
    let marker = editor.read_with(&visual, |view, _| view.midi_editor.marker);
    input.cancel();
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_editor.marker, marker);
        assert!(!view.edit_pending());
        assert!(view.error.is_some());
    });
    editor.update(&mut visual, |view, cx| {
        assert!(view.tick_controller_input(cx))
    });
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.midi_editor.marker, marker,
            "retiring the failed endpoint must not turn its chord into a rest"
        );
        assert!(!view.edit_pending());
    });
}

#[gpui::test]
fn hardware_step_full_pitch_bank_combines_computer_priority_and_grows_once(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::{KeyDownEvent, Keystroke};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let input = Arc::new(hex_midi::HeldNoteInput::default());
    editor.update(&mut visual, |view, cx| {
        view.midi_editor.step.enabled = true;
        view.recording.controller_input.channel = 2;
        view.recording.controller_input.held_notes = Some(Arc::clone(&input));
        view.recording.controller_input.target = view.controller_target();
        view.midi_editor.marker = Some(8 * hex_project::BeatTime::ONE.raw());
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("m");
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("a").unwrap(),
        is_held: false,
    });
    let bytes: Vec<_> = (0..128_u8).flat_map(|pitch| [0x92, pitch, 93]).collect();
    hex_midi::deliver_packets(
        &mut hex_midi::Decoder::default(),
        2,
        hex_midi::Controllers::default(),
        [bytes.as_slice()],
        &input,
        &|_| {},
    );
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let source = view
            .state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap();
        assert_eq!(source.notes().len(), 128);
        for note in source.notes() {
            assert_eq!(note.start().raw(), 8 * hex_project::BeatTime::ONE.raw());
            assert_eq!(
                (note.velocity(), note.channel()),
                if note.pitch() == 60 {
                    (100, 0)
                } else {
                    (93, 2)
                }
            );
        }
        assert_eq!(
            source.source_length().raw(),
            8 * hex_project::BeatTime::ONE.raw() + hex_project::BeatTime::ONE.raw() / 4
        );
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Undo))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .notes()
                .is_empty()
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Redo))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .notes()
                .len(),
            128
        )
    });
}

#[gpui::test]
fn hardware_step_refuses_old_instrument_before_port_reconciliation(cx: &mut gpui::TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::default_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.midi_editor.step.enabled = true;
        view.recording.controller_input.held_notes = Some(Arc::default());
        view.recording.controller_input.target = view.controller_target();
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        assert!(view.hardware_step_notes().is_ok());
        let device = view.recording.controller_input.target.unwrap().2;
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true
            })
        )));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.hardware_step_notes().is_err(),
            "a stale device lease cannot supply even an empty rest snapshot"
        );
    });
    let marker = editor.read_with(&visual, |view, _| view.midi_editor.marker);
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.midi_editor.marker, marker);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .notes()
                .is_empty()
        );
    });
}
