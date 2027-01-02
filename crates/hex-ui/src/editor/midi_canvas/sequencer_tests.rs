use super::creation_tests::{fixture, pump};
use crate::editor::EditorMode;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point};
use hex_project::{BeatTime, ClipCommand};
use hex_session::service::Request;

fn click(visual: &mut VisualTestContext, label: &'static str) {
    let center = visual
        .debug_bounds(label)
        .unwrap_or_else(|| panic!("missing {label}"))
        .center();
    visual.simulate_click(center, Modifiers::default());
    visual.run_until_parked();
}

fn open_console(
    editor: &gpui::Entity<super::EditorView>,
    visual: &mut VisualTestContext,
    cx: &mut TestAppContext,
) {
    editor.update(cx, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                ClipCommand::AddScene {
                    name: "steps".into()
                }
                .into()
            ))
        )
    });
    pump(editor, visual);
    let (track, scene) = editor.read_with(cx, |v, _| {
        (
            v.selected_track.unwrap(),
            v.state.as_ref().unwrap().project.scenes()[0].id(),
        )
    });
    editor.update(cx, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "kit".into(),
                    source_length: BeatTime::from_quarters(4).unwrap()
                }
                .into()
            ))
        )
    });
    pump(editor, visual);
    editor.update(cx, |v, cx| {
        let hex_project::SessionCellContent::Midi(source) = v
            .state
            .as_ref()
            .unwrap()
            .project
            .session_cell(track, scene)
            .unwrap()
        else {
            panic!()
        };
        v.select_session_midi(track, scene, source.id());
        v.mode = EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
}

#[gpui::test]
fn steps_share_notes_selection_and_history_between_both_editors(cx: &mut TestAppContext) {
    for console in [false, true] {
        let cx = &mut cx.new_app();
        let (mut visual, editor, _env, arrangement) = fixture(cx);
        if console {
            open_console(&editor, &mut visual, cx);
        }
        let before = editor.read_with(cx, |v, _| {
            (
                v.state.as_ref().unwrap().revision,
                v.midi_editor.marker,
                v.detail_clip_id(),
            )
        });
        click(&mut visual, "show step sequencer");
        assert!(visual.debug_bounds("midi-step-cell").is_some());
        editor.read_with(cx, |v, _| {
            assert_eq!(
                (
                    v.state.as_ref().unwrap().revision,
                    v.midi_editor.marker,
                    v.detail_clip_id()
                ),
                before
            )
        });
        let roll = visual.debug_bounds("midi-note-roll").unwrap();
        let key = visual.debug_bounds("midi-piano-key-60").unwrap();
        let at = |i: f32| {
            point(
                roll.left() + roll.size.width * ((i + 0.5) / 16.),
                key.center().y,
            )
        };
        visual.simulate_mouse_down(at(1.), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(at(4.), Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(at(4.), MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(cx, |v, _| {
            let notes = v.midi_clip().unwrap().notes();
            assert_eq!(notes.len(), 4, "console={console}");
            for (i, n) in notes.iter().enumerate() {
                assert_eq!(
                    (n.pitch(), n.start().raw(), n.duration().raw()),
                    (
                        60,
                        (i as u64 + 1) * BeatTime::ONE.raw() / 4,
                        BeatTime::ONE.raw() / 4
                    )
                );
            }
            if console {
                assert!(
                    v.state
                        .as_ref()
                        .unwrap()
                        .project
                        .midi_source(arrangement)
                        .unwrap()
                        .notes()
                        .is_empty()
                );
            }
        });
        visual.simulate_click(at(2.), Modifiers::default());
        pump(&editor, &mut visual);
        editor.update(cx, |v, _| {
            assert_eq!(v.midi_clip().unwrap().notes().len(), 3);
            assert!(v.enqueue(Request::Undo));
        });
        pump(&editor, &mut visual);
        click(&mut visual, "edit step timing and gate");
        visual.simulate_click(at(1.), Modifiers::default());
        visual.run_until_parked();
        let selected = editor.read_with(cx, |v, _| v.midi_clip().unwrap().notes()[0].id());
        click(&mut visual, "show piano roll");
        assert!(visual.debug_bounds("midi-step-cell").is_none());
        editor.update(cx, |v, _| {
            assert!(v.midi_editor.selection.contains(selected));
            assert_eq!(v.midi_clip().unwrap().notes().len(), 4);
            assert!(!v.midi_editor.draw_mode);
            assert!(v.enqueue(Request::Undo));
        });
        pump(&editor, &mut visual);
        editor.read_with(cx, |v, _| {
            assert!(v.midi_clip().unwrap().notes().is_empty())
        });
    }
}

#[gpui::test]
fn steps_preserve_off_grid_notes_and_edit_their_gate_and_velocity(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, clip) = fixture(cx);
    let start = BeatTime::from_raw(BeatTime::ONE.raw() / 3);
    editor.update(cx, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 5,
                    velocity: 79,
                }
                .into()
            ))
        )
    });
    pump(&editor, &mut visual);
    let old = editor.read_with(cx, |v, _| v.state.as_ref().unwrap().project.snapshot());
    click(&mut visual, "show step sequencer");
    click(&mut visual, "cycle step division · 1/4, 1/8, 1/16, 1/32");
    click(&mut visual, "edit step timing and gate");
    editor.read_with(cx, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), old)
    });
    let roll = visual.debug_bounds("midi-note-roll").unwrap();
    let key = visual.debug_bounds("midi-piano-key-60").unwrap();
    visual.simulate_click(
        point(roll.left() + roll.size.width * 0.2, key.center().y),
        Modifiers::default(),
    );
    visual.run_until_parked();
    click(&mut visual, "lengthen selected note one grid");
    pump(&editor, &mut visual);
    click(&mut visual, "selected note velocity up 8");
    pump(&editor, &mut visual);
    click(&mut visual, "show piano roll");
    editor.read_with(cx, |v, _| {
        let n = &v.midi_clip().unwrap().notes()[0];
        assert_eq!((n.start(), n.channel(), n.velocity()), (start, 5, 87));
        assert_eq!(
            n.duration().raw(),
            BeatTime::ONE.raw() + BeatTime::ONE.raw() / 8
        );
        assert_eq!(
            v.midi_editor.snap_grid,
            super::midi_drag::MidiGrid::Sixteenth
        );
    });
}

#[gpui::test]
fn generator_window_layers_ghosts_and_bakes_one_ordinary_phrase(cx: &mut TestAppContext) {
    for console in [false, true] {
        let cx = &mut cx.new_app();
        let (mut visual, editor, _env, _clip) = fixture(cx);
        if console {
            open_console(&editor, &mut visual, cx);
        }
        let initial = cx.windows();
        click(&mut visual, "open midi generators");
        let handle = cx
            .windows()
            .into_iter()
            .find(|h| !initial.contains(h))
            .expect("floating generator");
        let mut panel = VisualTestContext::from_window(handle, cx);
        for (selector, kind) in [
            ("generator-rail", hex_project::generator::Kind::Rail),
            ("generator-orbit", hex_project::generator::Kind::Orbit),
            ("generator-drift", hex_project::generator::Kind::Drift),
        ] {
            click(&mut panel, selector);
            pump(&editor, &mut visual);
            panel.run_until_parked();
            editor.read_with(cx, |v, _| {
                let source = v.midi_clip().unwrap();
                assert!(source.notes().is_empty());
                assert_eq!(source.generator().unwrap().kind, kind);
                assert!(!source.generated_notes().unwrap().is_empty());
            });
            assert!(
                visual.debug_bounds("midi-generator-ghost").is_some(),
                "{kind:?}"
            );
            if kind == hex_project::generator::Kind::Rail {
                click(&mut panel, "generator-step-1");
                pump(&editor, &mut visual);
                editor.read_with(cx, |v, _| {
                    assert!(v.midi_clip().unwrap().generator().unwrap().steps[1] > 0)
                });
            }
        }
        assert!(visual.debug_bounds("midi-generator-ghost").is_some());
        let count = editor.read_with(cx, |v, _| {
            v.midi_clip().unwrap().generated_notes().unwrap().len()
        });
        click(&mut panel, "generator-bake");
        pump(&editor, &mut visual);
        editor.read_with(cx, |v, _| {
            let source = v.midi_clip().unwrap();
            assert!(source.generator().is_none());
            assert_eq!(source.notes().len(), count);
        });
        assert!(visual.debug_bounds("midi-generator-ghost").is_none());

        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("midi-generator-ghost").is_some());
        click(&mut panel, "generator-remove");
        pump(&editor, &mut visual);
        editor.read_with(cx, |v, _| {
            let source = v.midi_clip().unwrap();
            assert!(source.generator().is_none() && source.notes().is_empty());
        });
    }
}
