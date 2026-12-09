//! Rendered source-marker capture and canonical worker/history/current-format proof.
use super::*;
use crate::editor::{
    midi_canvas::creation_tests::{fixture, pump},
    midi_drag::MidiGrid,
    test_environment::Environment,
};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, Command, MidiNoteInsert};
use hex_session::service::{Event, Service};
use std::sync::Arc;
fn beat(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).unwrap()
}
// Test coordinates and paint expectations use the completed content box,
// including the shared strip's actual border rather than the old one-point frame.
pub(super) fn content_bounds(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> gpui::Bounds<gpui::Pixels> {
    let bounds = visual.debug_bounds(selector).unwrap();
    let (_, border, _) = visual.rendered_border(selector).unwrap();
    let scale = gpui::ScaledPixels::from(visual.update(|window, _| window.scale_factor()));
    gpui::Bounds::new(
        point(
            bounds.left() + px(border.left / scale),
            bounds.top() + px(border.top / scale),
        ),
        gpui::size(
            bounds.size.width - px((border.left + border.right) / scale),
            bounds.size.height - px((border.top + border.bottom) / scale),
        ),
    )
}
fn marker_at(visual: &mut VisualTestContext, fraction: f32) -> gpui::Point<gpui::Pixels> {
    let b = content_bounds(visual, "midi-source-ruler");
    point(b.origin.x + b.size.width * fraction, b.origin.y + px(13.0))
}
fn assert_marker(visual: &mut VisualTestContext, fraction: f32) {
    let bounds = content_bounds(visual, "midi-source-ruler");
    let scale = gpui::ScaledPixels::from(visual.update(|window, _| window.scale_factor()));
    let primary: gpui::Background =
        rgb(theme::color_in(&*visual, theme::PaletteRole::Primary)).into();
    let highlighted: gpui::Background =
        rgb(theme::color_in(&*visual, theme::PaletteRole::Text)).into();
    let quads: Vec<_> = visual
        .rendered_filled_quads("midi-source-ruler")
        .into_iter()
        .filter(|(b, c)| {
            (c == &primary || c == &highlighted)
                && (b.size.width / scale - 1.0).abs() < 0.01
                && b.size.height / scale > 10.0
        })
        .collect();
    assert_eq!(
        quads.len(),
        1,
        "one persisted/preview playback-start witness"
    );
    let expected = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * fraction;
    assert!((quads[0].0.origin.x / scale - expected).abs() < 0.05);
}
fn drag(visual: &mut VisualTestContext, from: f32, to: f32) {
    let down = marker_at(visual, from);
    let up = marker_at(visual, to);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
}
pub(super) fn next(service: &Service) -> Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(
            std::time::Instant::now() < until,
            "next: hang guard expired"
        );
        std::thread::yield_now();
    }
}
pub(super) struct FileCustody {
    pub(super) environment: Arc<Environment>,
    pub(super) acknowledged: bool,
}
impl Drop for FileCustody {
    fn drop(&mut self) {
        if !self.acknowledged {
            self.environment.retain_for_unacknowledged_setup_failure();
        }
    }
}
pub(in crate::editor) fn roundtrip(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
    environment: &Arc<Environment>,
) -> Arc<hex_project::Project> {
    let path = environment.root().join("source-start.hex");
    let mut custody = FileCustody {
        environment: Arc::clone(environment),
        acknowledged: false,
    };
    editor.update(&mut *visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(editor, visual);
    custody.acknowledged = true;
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    custody.acknowledged = false;
    service.submit(Request::Open(path)).unwrap();
    let event = next(&service);
    custody.acknowledged = true;
    event.state.project.clone()
}
#[gpui::test]
fn midi_start_drag_submits_held_marker_before_mouse_up(cx: &mut TestAppContext) {
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    use hex_session::service::PlayStartEdit;
    use std::sync::atomic::Ordering::Release;

    let _output_guard = status_fixture_guard();
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let (mut output, _callback) = headless_status_output();
    let control = output.take_client().unwrap();
    control.status().unwrap().playing.store(true, Release);
    editor.update(&mut visual, |v, _| {
        v.audio = Some(crate::editor_backend::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "play-start audition fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
    });
    let down = marker_at(&mut visual, 0.0);
    let up = marker_at(&mut visual, 0.5);
    let revision = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().revision);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        let target = v
            .service
            .held_arrangement_play_start_audition_for_test()
            .unwrap();
        assert_eq!(target.context.editor_revision, revision);
        assert_eq!(
            target.edit,
            PlayStartEdit::MidiRegion {
                clip,
                source_start: beat(2)
            }
        );
    });
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.service
                .held_arrangement_play_start_audition_for_test()
                .is_none()
        );
        assert_eq!(v.state.as_ref().unwrap().revision, revision + 1);
    });
    assert_marker(&mut visual, 0.5);
}

#[gpui::test]
fn marker_drag_at_nonzero_arrangement_placement_acks_once_and_preserves_other_state(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::MoveMidiClip {
                clip,
                track: v.selected_track.unwrap(),
                start: beat(8)
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNotes {
                clip,
                notes: vec![
                    MidiNoteInsert {
                        active: true,
                        start: beat(0),
                        duration: beat(1),
                        pitch: 60,
                        channel: 2,
                        velocity: 37
                    },
                    MidiNoteInsert {
                        active: true,
                        start: beat(2),
                        duration: beat(1),
                        pitch: 64,
                        channel: 2,
                        velocity: 93
                    },
                ]
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: beat(4),
                source_start: beat(0),
                loop_start: beat(1),
                loop_end: beat(3),
                looping: true,
                length: beat(4)
            }
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| {
        (
            v.state.as_ref().unwrap().project.snapshot(),
            v.state.as_ref().unwrap().revision,
            v.midi_editor.marker,
            v.audio_pub.offline_cursor,
        )
    });
    let down = marker_at(&mut visual, 0.0);
    let up = marker_at(&mut visual, 0.5);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before.0);
        assert_eq!(
            v.midi_editor.ruler.gesture.unwrap().preview.source_start,
            beat(2).raw()
        );
        assert!(!v.edit_pending());
    });
    assert_marker(&mut visual, 0.5);
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let source = state.project.midi_source(clip).unwrap();
        assert_eq!(state.revision, before.1 + 1);
        assert_eq!(source.source_start(), beat(2));
        assert_eq!(source.source_length(), beat(4));
        assert_eq!(
            (source.loop_start(), source.loop_end(), source.looping()),
            (beat(1), beat(3), true)
        );
        assert_eq!(state.project.midi_clip(clip).unwrap().start(), beat(8));
        assert_eq!(
            state.project.midi_clip(clip).unwrap().arrangement_length(),
            beat(4)
        );
        assert_eq!(
            source
                .notes()
                .iter()
                .map(|n| (n.pitch(), n.channel(), n.velocity()))
                .collect::<Vec<_>>(),
            vec![(60, 2, 37), (64, 2, 93)]
        );
        assert_eq!(
            (v.midi_editor.marker, v.audio_pub.offline_cursor),
            (before.2, before.3)
        );
        assert!(v.test_probes.last_transport_command.is_none());
        let events = hex_engine::midi_compile::midi_events(&state.project).unwrap();
        assert_eq!(events[0].pitch, 64);
        assert_eq!(
            events[0].frame,
            state.project.tempo_map().beat_to_frame(beat(8)).unwrap()
        );
        state.project.snapshot()
    });
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
    });
    assert_marker(&mut visual, 0.5);
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before.0)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
    });
    assert_eq!(
        roundtrip(&editor, &mut visual, &environment).snapshot(),
        after
    );
}
#[gpui::test]
fn one_shot_marker_drag_slips_playback_start_and_keeps_arrangement_start_fixed(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, clip) = fixture(cx);
    for command in [
        Command::from(hex_project::MidiCommand::MoveMidiClip {
            clip,
            track: editor.read_with(&visual, |v, _| v.selected_track.unwrap()),
            start: beat(8),
        }),
        Command::from(hex_project::MidiCommand::AddMidiNotes {
            clip,
            notes: [(0, 60), (2, 64)]
                .map(|(start, pitch)| MidiNoteInsert {
                    active: true,
                    start: beat(start),
                    duration: beat(1),
                    pitch,
                    channel: 0,
                    velocity: 90,
                })
                .to_vec(),
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    let song_frame = |v: &EditorView, pitch: u8| {
        let project = &v.state.as_ref().unwrap().project;
        hex_engine::midi_compile::midi_events(project)
            .unwrap()
            .iter()
            .find(|event| event.pitch == pitch)
            .map(|event| event.frame)
    };
    let (before, clip_start_frame) = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        (
            project.snapshot(),
            Some(project.tempo_map().beat_to_frame(beat(8)).unwrap()),
        )
    });
    drag(&mut visual, 0.0, 0.5);
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let arrangement = state.project.midi_clip(clip).unwrap();
        assert_eq!(arrangement.source_start(), beat(2));
        assert_eq!(
            (arrangement.start(), arrangement.arrangement_length()),
            (beat(8), beat(2)),
            "slip keeps Arrangement clip start fixed and plays play_start..clip_end"
        );
        assert_eq!(arrangement.clip_end(), Some(beat(4)));
        assert_eq!(
            song_frame(v, 64),
            clip_start_frame,
            "the note at play_start now lands on Arrangement clip.start"
        );
        assert_eq!(
            song_frame(v, 60),
            None,
            "material before the marker is outside"
        );
        assert!(matches!(
            (v.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_midi())
                .cloned(),
            Some(hex_project::MidiCommand::ResizeMidiClipView {
                operation: hex_project::MidiViewResizeOperation::PlayStart { .. },
                ..
            })
        ));
        state.project.snapshot()
    });
    assert_marker(&mut visual, 0.5);
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
    });
    assert_eq!(
        roundtrip(&editor, &mut visual, &environment).snapshot(),
        after
    );
}
#[gpui::test]
fn session_marker_uses_its_own_source_and_blank_click_and_unchanged_drag_are_noops(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, arrangement) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "start scene".into()
            }
        ))))
    });
    pump(&editor, &mut visual);
    let scene = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.scenes()[0].id()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::CopyArrangementMidiToSession {
                source: arrangement,
                scene
            }
        ))))
    });
    pump(&editor, &mut visual);
    let clip = editor.update(&mut visual, |v, cx| {
        let track = v.selected_track.unwrap();
        let hex_project::SessionCellContent::Midi(cell) = v
            .state
            .as_ref()
            .unwrap()
            .project
            .session_cell(track, scene)
            .unwrap()
        else {
            panic!("midi")
        };
        let clip = cell.id();
        v.mode = crate::editor::EditorMode::Session;
        v.session_grid.selected_scene = Some(scene);
        v.session_grid.selected_cell = Some((track, scene));
        v.selected_clip = Some(clip);
        v.midi_editor.piano_view_clip = None;
        cx.notify();
        clip
    });
    visual.run_until_parked();
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let blank = marker_at(&mut visual, 0.5);
    visual.simulate_click(blank, Modifiers::default());
    let same = marker_at(&mut visual, 0.0);
    visual.simulate_click(same, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    drag(&mut visual, 0.0, 0.25);
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.midi_source(clip).unwrap().source_start(), beat(1));
        assert_eq!(p.midi_source(arrangement).unwrap().source_start(), beat(0));
        assert!(v.test_probes.last_transport_command.is_none());
        p.snapshot()
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    assert_eq!(
        roundtrip(&editor, &mut visual, &environment).snapshot(),
        after
    );
}
#[gpui::test]
fn marker_cancels_on_escape_focus_viewport_competing_ack_and_clip_retirement(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    for cancel in 0..5 {
        editor.update(&mut visual, |v, cx| {
            v.midi_editor.piano_beat_start = 0;
            v.midi_editor.piano_beat_span = beat(4);
            cx.notify();
        });
        visual.run_until_parked();
        let down = marker_at(&mut visual, 0.0);
        let up = marker_at(&mut visual, 0.5);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(v.midi_editor.ruler.gesture.is_some())
        });
        match cancel {
            0 => visual.simulate_keystrokes("escape"),
            1 => visual.update(|window, cx| editor.update(cx, |v, _| v.focus.focus(window))),
            2 => {
                editor.update(&mut visual, |v, cx| {
                    assert!(v.zoom_piano_wheel_at([0.0, 0.0, 400.0, 180.0], 200.0, -80.0));
                    cx.notify();
                });
            }
            3 => {
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::RenameTrack {
                            track: v.selected_track.unwrap(),
                            name: "new context".into()
                        }
                    ))))
                });
                pump(&editor, &mut visual);
            }
            _ => {
                editor.update(&mut visual, |v, cx| {
                    v.selected_clip = None;
                    cx.notify();
                });
            }
        };
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.midi_editor.ruler.gesture.is_none())
        });
        if matches!(cancel, 0 | 1 | 3) {
            assert_marker(&mut visual, 0.0);
        }
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            if cancel < 3 {
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            }
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_source(clip)
                    .unwrap()
                    .source_start(),
                beat(0)
            )
        });
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .source_length(),
            beat(4)
        );
        assert_eq!(v.midi_editor.marker, Some(0));
    });
}

#[gpui::test]
fn stale_rendered_generation_cannot_capture_a_start_marker(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _clip) = fixture(cx);
    let down = marker_at(&mut visual, 0.0);
    // Dispatch against the completed frame and inspect before repaint can retire
    // the context. A later clean frame alone cannot prove input admission.
    visual.update(|window, cx| {
        editor.update(cx, |v, _| v.project_generation += 1);
        window.dispatch_input(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: down,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Modifiers::default(),
                first_mouse: false,
            }),
            cx,
        );
        assert!(
            editor.read(cx).midi_editor.ruler.gesture.is_none(),
            "old rendered marker cannot capture a new generation"
        );
        assert!(!editor.read(cx).edit_pending());
    });
    visual.run_until_parked();
}

#[gpui::test]
fn saved_start_marker_lights_up_only_at_its_grab_target_without_editing(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _clip) = fixture(cx);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let marker = marker_at(&mut visual, 0.0);
    visual.simulate_mouse_move(marker, None, Modifiers::default());
    visual.run_until_parked();
    let text: gpui::Background = rgb(theme::color_in(&visual, theme::PaletteRole::Text)).into();
    let scale = gpui::ScaledPixels::from(visual.update(|window, _| window.scale_factor()));
    assert!(
        visual
            .rendered_filled_quads("midi-source-ruler")
            .into_iter()
            .any(|(bounds, color)| color == text
                && (bounds.size.width / scale - 1.0).abs() < 0.01
                && bounds.size.height / scale > 10.0),
        "hover must visibly light up the saved start marker"
    );
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::ResizeLeftRight)
    );
    let away = marker_at(&mut visual, 0.75);
    visual.simulate_mouse_move(away, None, Modifiers::default());
    visual.run_until_parked();
    assert_marker(&mut visual, 0.0);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}

#[gpui::test]
fn held_two_at_saved_start_selects_time_without_moving_midi_start(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, _clip) = fixture(cx);
    visual.update(|window, cx| editor.read(cx).midi_editor.focus.focus(window));
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = marker_at(&mut visual, 0.0);
    let up = marker_at(&mut visual, 0.25);
    let key = gpui::Keystroke::parse("2").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: key.clone(),
        is_held: false,
    });
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(
            !v.midi_editor.ruler.held(),
            "held 2 owns time selection at the marker"
        )
    });
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.simulate_event(gpui::KeyUpEvent { keystroke: key });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_time_selection_bounds().is_some_and(|(a, b)| a < b));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn midi_play_start_realigns_roll_grid_and_snapping_through_delayed_ack_and_history(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: beat(4),
                source_start: beat(0),
                loop_start: beat(0),
                loop_end: beat(4),
                looping: true,
                length: beat(4),
            }
        ))));
    });
    pump(&editor, &mut visual);

    let roll_grid = |visual: &mut VisualTestContext| -> Vec<(f32, bool)> {
        let roll = visual.debug_bounds("midi-note-roll").unwrap();
        let scale = gpui::ScaledPixels::from(visual.update(|window, _| window.scale_factor()));
        let grid_color: gpui::Background =
            rgb(theme::color_in(&*visual, theme::PaletteRole::Grid)).into();
        let accent_color: gpui::Background =
            rgb(theme::color_in(&*visual, theme::PaletteRole::Border)).into();
        let mut lines: Vec<(f32, bool)> = visual
            .rendered_filled_quads("midi-note-roll")
            .into_iter()
            .filter(|(b, c)| {
                (*c == grid_color || *c == accent_color)
                    && (b.size.width / scale - 1.0).abs() < 0.01
                    && (b.size.height / scale - (f32::from(roll.size.height) - 2.0)).abs() < 0.01
            })
            .map(|(b, c)| {
                (
                    b.origin.x / scale - (f32::from(roll.origin.x) + 1.0),
                    c == accent_color,
                )
            })
            .collect();
        lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        lines
    };

    let roll_width = f32::from(visual.debug_bounds("midi-note-roll").unwrap().size.width) - 2.0;
    let initial_lines = roll_grid(&mut visual);
    let initial_accents: Vec<f32> = initial_lines
        .iter()
        .filter(|(_, accent)| *accent)
        .map(|(x, _)| *x)
        .collect();
    assert!(
        initial_accents.iter().any(|x| x.abs() < 1.0),
        "initial bar accent sits at beat 0: {initial_accents:?}",
    );

    // Drag play start off-grid (0.15 of the 4-beat clip = 0.60b, off 1/16 grid).
    let free = Modifiers {
        platform: true,
        ..Default::default()
    };
    let down = marker_at(&mut visual, 0.0);
    let up = marker_at(&mut visual, 0.15);
    visual.simulate_mouse_down(down, MouseButton::Left, free);
    visual.simulate_mouse_move(up, Some(MouseButton::Left), free);
    visual.run_until_parked();

    let held_lines = roll_grid(&mut visual);
    let expected_accent = roll_width * 0.15;
    let held_accents: Vec<f32> = held_lines
        .iter()
        .filter(|(_, accent)| *accent)
        .map(|(x, _)| *x)
        .collect();
    assert_eq!(
        held_accents.len(),
        1,
        "one 4-beat accent visible in 4-beat span"
    );
    assert!(
        (held_accents[0] - expected_accent).abs() < 1.5,
        "held play-start drag shifts bar accent to the marker: got {}, expected {expected_accent}",
        held_accents[0],
    );

    // Release mouse and verify delayed-ACK repaints keep the realigned grid with zero flicker.
    visual.simulate_mouse_up(up, MouseButton::Left, free);
    let event = editor.read_with(&visual, |v, _| next(&v.service));
    for _ in 0..2 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let pending_lines = roll_grid(&mut visual);
        assert_eq!(pending_lines.len(), held_lines.len());
        for ((px, pa), (hx, ha)) in pending_lines.iter().zip(&held_lines) {
            assert_eq!(pa, ha);
            assert!(
                (px - hx).abs() < 0.5,
                "pending play-start receipt must not flicker grid lines: {px} vs {hx}",
            );
        }
    }

    // Deliver worker ACK and verify grid + snapping both use the realigned origin.
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let acked_lines = roll_grid(&mut visual);
    assert_eq!(acked_lines.len(), held_lines.len());
    for ((ax, aa), (hx, ha)) in acked_lines.iter().zip(&held_lines) {
        assert_eq!(aa, ha);
        assert!((ax - hx).abs() < 0.5);
    }

    let source_start = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap()
            .source_start()
            .raw()
    });
    let step = MidiGrid::Sixteenth.step_raw().unwrap();
    assert_ne!(
        source_start % step,
        0,
        "play start must be strictly off the original 1/16 grid",
    );

    // Double-clicking inside the piano roll snaps note creation to the realigned grid.
    let roll = visual.debug_bounds("midi-note-roll").unwrap();
    let click = point(roll.left() + roll.size.width * 0.5, roll.center().y);
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.simulate_event(gpui::MouseDownEvent {
        position: click,
        button: MouseButton::Left,
        click_count: 2,
        modifiers: Modifiers::default(),
        first_mouse: false,
    });
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let notes = v
            .state
            .as_ref()
            .unwrap()
            .project
            .midi_source(clip)
            .unwrap()
            .notes();
        assert_eq!(notes.len(), 1);
        let note_start = notes[0].start().raw();
        assert_eq!(
            (i128::from(note_start) - i128::from(source_start)).rem_euclid(i128::from(step)),
            0,
            "created note start {note_start} must snap to the realigned grid anchored at {source_start}",
        );
        assert_ne!(
            note_start % step,
            0,
            "created note must not snap to the old 0-anchored grid",
        );
    });

    // Undo note creation, then undo play-start edit and verify grid reverts and redoes.
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    let undone_accents: Vec<f32> = roll_grid(&mut visual)
        .into_iter()
        .filter(|(_, accent)| *accent)
        .map(|(x, _)| x)
        .collect();
    assert!(
        undone_accents.iter().any(|x| x.abs() < 1.0),
        "undo restores the original 0-anchored bar accent: {undone_accents:?}",
    );
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    let redone_accents: Vec<f32> = roll_grid(&mut visual)
        .into_iter()
        .filter(|(_, accent)| *accent)
        .map(|(x, _)| x)
        .collect();
    assert_eq!(redone_accents.len(), 1);
    assert!((redone_accents[0] - expected_accent).abs() < 1.5);
}
