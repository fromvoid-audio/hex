//! Real loop-brace input, canonical ACK/history and saved prepared-repeat proof.
use super::tests::{FileCustody, content_bounds, next, roundtrip};
use super::*;
use crate::editor::midi_canvas::creation_tests::{fixture, pump};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, Command};
fn beat(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).unwrap()
}
fn at(v: &mut VisualTestContext, fraction: f32) -> gpui::Point<gpui::Pixels> {
    let b = content_bounds(v, "midi-loop-ruler");
    point(
        (b.origin.x + b.size.width * fraction).min(b.bottom_right().x - px(1.0)),
        b.origin.y + px(11.0),
    )
}
fn assert_scope(v: &mut VisualTestContext, first: f32, last: f32, on: bool, hovered: bool) {
    let b = content_bounds(v, "midi-loop-ruler");
    let scale_factor = v.update(|window, _| window.scale_factor());
    let scale = gpui::ScaledPixels::from(scale_factor);
    let color: gpui::Background = theme::scope_bar_fill(&*v, on, hovered).hsla().into();
    let bars: Vec<_> = v
        .rendered_filled_quads("midi-loop-ruler")
        .into_iter()
        .filter(|(b, c)| {
            c == &color && (b.size.height / scale - 9.0).abs() < 0.01 && b.size.width / scale > 6.0
        })
        .collect();
    assert_eq!(bars.len(), 1);
    let width = f32::from(b.size.width);
    // Both edges are rounded in physical pixels by layout and painting.
    let pixel = 1.0 / scale_factor;
    assert!(
        (bars[0].0.origin.x / scale - (f32::from(b.origin.x) + width * first)).abs() <= pixel,
        "content={b:?} quad={:?} scale={scale:?} first={first}",
        bars[0].0
    );
    assert!((bars[0].0.size.width / scale - width * (last - first)).abs() <= pixel);
}
#[gpui::test]
fn loop_endpoints_and_body_preview_then_ack_once_with_undo_redo_and_saved_repeats(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, clip) = fixture(cx);
    for command in [
        Command::from(hex_project::DeviceCommand::InsertInstrument {
            track: editor.read_with(&visual, |v, _| v.selected_track.unwrap()),
            state: hex_project::test_instrument_state().unwrap(),
        }),
        Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(0),
            loop_start: beat(0),
            loop_end: beat(4),
            looping: true,
            length: beat(12),
        }),
        Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(5, 2).unwrap(),
            duration: BeatTime::from_ratio(1, 4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 93,
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    for (from, to, first, last) in [(0.0, 0.25, 1, 4), (1.0, 0.75, 1, 3), (0.5, 0.75, 2, 4)] {
        let before = editor.read_with(&visual, |v, _| {
            (
                v.state.as_ref().unwrap().project.snapshot(),
                v.state.as_ref().unwrap().revision,
                v.midi_editor.marker,
                v.audio_pub.offline_cursor,
            )
        });
        let down = at(&mut visual, from);
        let up = at(&mut visual, to);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before.0);
            let p = v.midi_editor.ruler.gesture.unwrap().preview;
            assert_eq!(
                (p.loop_start, p.loop_end),
                (beat(first).raw(), beat(last).raw())
            );
            assert!(p.looping);
        });
        assert_scope(
            &mut visual,
            first as f32 / 4.0,
            last as f32 / 4.0,
            true,
            true,
        );
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        let terminal = crate::editor::clip_editor_loop_ui_tests::hold(&editor, &mut visual);
        assert!(
            terminal.request_complete && terminal.error.is_none(),
            "{:?}",
            terminal.error
        );
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            assert_scope(
                &mut visual,
                first as f32 / 4.0,
                last as f32 / 4.0,
                true,
                true,
            );
        }
        editor.update(&mut visual, |v, cx| {
            v.receive(terminal);
            cx.notify();
        });
        pump(&editor, &mut visual);
        let after = editor.read_with(&visual, |v, _| {
            let s = v.state.as_ref().unwrap();
            let c = s.project.midi_clip(clip).unwrap();
            assert_eq!(s.revision, before.1 + 1);
            assert_eq!((c.loop_start(), c.loop_end()), (beat(first), beat(last)));
            assert_eq!(
                (c.source_start(), c.source_length(), c.arrangement_length()),
                (beat(0), beat(4), beat(12))
            );
            assert_eq!(c.notes().len(), 1);
            assert_eq!(c.notes()[0].velocity(), 93);
            assert_eq!(
                (v.midi_editor.marker, v.audio_pub.offline_cursor),
                (before.2, before.3)
            );
            s.project.snapshot()
        });
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
        }
        assert_scope(
            &mut visual,
            first as f32 / 4.0,
            last as f32 / 4.0,
            true,
            true,
        );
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
    }
    let after = editor.read_with(&visual, |v, _| {
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .looping()
        );
        v.state.as_ref().unwrap().project.snapshot()
    });
    assert_eq!(
        roundtrip(&editor, &mut visual, &environment).snapshot(),
        after
    );
    // Read the real saved source through the existing worker; its accepted
    // Playback is rendered headlessly, never through a native output device.
    let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    let mut custody = FileCustody {
        environment: std::sync::Arc::clone(&environment),
        acknowledged: false,
    };
    service
        .submit(Request::Open(environment.root().join("source-start.hex")))
        .unwrap();
    let mut opened = next(&service);
    custody.acknowledged = true;
    let project = &opened.state.project;
    let mut playback = opened
        .playback
        .take()
        .expect("accepted prepared source playback");
    for (position, audible) in [
        (BeatTime::from_ratio(5, 2).unwrap(), true),
        (BeatTime::from_ratio(7, 2).unwrap(), false),
        (BeatTime::from_ratio(9, 2).unwrap(), true),
    ] {
        let frame = project.tempo_map().beat_to_frame(position).unwrap();
        playback.apply(hex_engine::PlaybackCommand::PlayFrom(frame));
        let mut output = [[0.0; 2]; 128];
        playback.render(&mut output).unwrap();
        let energy: f64 = output.iter().flatten().map(|x| f64::from(*x).powi(2)).sum();
        assert_eq!(
            energy > 1e-8,
            audible,
            "loop repeat at {}: {energy}",
            position.raw()
        );
    }
}
#[gpui::test]
fn follow_scope_activates_a_dimmed_loop_and_releases_when_looping_stops(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let before = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert!(!p.midi_source(clip).unwrap().looping());
        p.snapshot()
    });
    let follow = |visual: &mut VisualTestContext| {
        crate::editor::clip_loop::click_follow_scope(&editor, visual, "midi-loop-ruler", false);
        pump(&editor, visual);
        assert!(visual.debug_bounds("scope-follow-play").is_some());
        editor.read_with(visual, |v, _| {
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_source(clip)
                    .unwrap()
                    .looping()
            )
        });
    };
    follow(&mut visual);
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("scope-follow-play").is_none());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    follow(&mut visual);
    for enabled in [false, true] {
        let toggle = visual.debug_bounds("midi-loop-ruler-toggle").unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("scope-follow-play").is_none());
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_source(clip)
                    .unwrap()
                    .looping(),
                enabled
            )
        });
    }
}

#[gpui::test]
fn follow_scope_pins_arrangement_midi_preview_and_source(cx: &mut TestAppContext) {
    check_follow_scope_midi(cx, false);
}

#[gpui::test]
fn follow_scope_pins_console_midi_preview_and_source(cx: &mut TestAppContext) {
    check_follow_scope_midi(cx, true);
}

fn check_follow_scope_midi(cx: &mut TestAppContext, console: bool) {
    let (mut visual, editor, _environment, arrangement) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip: arrangement,
                source_length: beat(4),
                source_start: beat(2),
                loop_start: beat(1),
                loop_end: beat(3),
                looping: true,
                length: beat(12),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let clip = if console {
        open_console_copy(&editor, &mut visual, arrangement)
    } else {
        arrangement
    };
    let follow = |visual: &mut VisualTestContext, checked| {
        crate::editor::clip_loop::click_follow_scope(&editor, visual, "midi-loop-ruler", checked);
        pump(&editor, visual);
    };
    follow(&mut visual, false);
    let before = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.midi_source(clip).unwrap().source_start(), beat(1));
        p.snapshot()
    });
    assert!(visual.debug_bounds("scope-follow-play").is_some());
    for locked in [true, false] {
        if !locked {
            follow(&mut visual, true);
            assert!(visual.debug_bounds("scope-follow-play").is_none());
        }
        let down = at(&mut visual, 0.5);
        let up = at(&mut visual, if console { 0.0 } else { 0.25 });
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        let target = if locked { beat(0) } else { beat(1) };
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.midi_display_play_start(), Some(target.raw()));
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let source = p.midi_source(clip).unwrap();
            assert_eq!(
                (
                    source.loop_start(),
                    source.loop_end(),
                    source.source_start()
                ),
                (beat(0), beat(2), target)
            );
            if console {
                assert_eq!(p.midi_clip(arrangement).unwrap().source_start(), beat(2));
            } else {
                let item = p.midi_clip(clip).unwrap();
                assert_eq!(item.arrangement_length(), beat(12));
                assert_eq!(
                    item.source_playback()
                        .unwrap()
                        .source_phase_at_elapsed(BeatTime::ZERO),
                    Some(target)
                );
            }
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
}

#[gpui::test]
fn midi_scope_passes_play_start_and_moves_the_marker_before_release(cx: &mut TestAppContext) {
    check_midi_scope_pass(cx, false);
}

#[gpui::test]
fn console_midi_scope_passes_play_start_and_moves_the_marker_before_release(
    cx: &mut TestAppContext,
) {
    check_midi_scope_pass(cx, true);
}

fn check_midi_scope_pass(cx: &mut TestAppContext, console: bool) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: beat(4),
                source_start: beat(3),
                loop_start: beat(2),
                loop_end: beat(4),
                looping: true,
                length: beat(12),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let clip = if console {
        open_console_copy(&editor, &mut visual, clip)
    } else {
        clip
    };
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = at(&mut visual, 0.875);
    // The Console opens zoomed to the two-beat loop. Drag a full viewport
    // left there, and half of the four-beat Arrangement viewport.
    let up = at(&mut visual, if console { -0.125 } else { 0.375 });
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    for destination in [up, down, up] {
        visual.simulate_mouse_move(destination, Some(MouseButton::Left), Modifiers::default());
        editor.read_with(&visual, |v, _| {
            let preview = v.midi_editor.ruler.gesture.unwrap().preview;
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            let (start, end, play) = if destination == down {
                (2, 4, 3)
            } else {
                (0, 2, 0)
            };
            assert_eq!(
                (preview.loop_start, preview.loop_end),
                (beat(start).raw(), beat(end).raw())
            );
            assert_eq!(v.midi_display_play_start(), Some(beat(play).raw()));
        });
    }
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let item = project.midi_source(clip).unwrap();
        assert_eq!(
            (item.loop_start(), item.loop_end(), item.source_start()),
            (beat(0), beat(2), beat(0))
        );
        if !console {
            assert_eq!(
                project.midi_clip(clip).unwrap().arrangement_length(),
                beat(12)
            );
        }
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}

#[gpui::test]
fn unlooped_midi_clip_end_resizes_arranger_clip_while_scope_bar_stays_independent(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    // Unlooped Arrangement clip with a shorter retained loop brace:
    // arr = 4b, src = 1.25b, loop = 0..0.5b, loop = off.
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: BeatTime::from_ratio(5, 4).unwrap(),
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: BeatTime::from_ratio(1, 2).unwrap(),
                looping: false,
                length: beat(4),
            }
        ))));
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();
    // Dimmed scope bar stays at the retained 0..0.5b loop brace, independent of clip length (4b).
    assert_scope(&mut visual, 0.0, 0.125, false, false);

    // Dragging the dimmed scope bar right edge edits only the retained loop brace;
    // Arrangement length, play_start, and clip grid stay fixed.
    let down = at(&mut visual, 0.125);
    let up = at(&mut visual, 0.5);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert_scope(&mut visual, 0.0, 0.5, false, true);
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
        assert!(!c.looping());
        assert_eq!(c.start(), beat(0));
        assert_eq!(c.length(), beat(4));
        assert_eq!(c.source_start(), beat(0));
        assert_eq!(c.scope_range(), Some((beat(0), beat(2))));
        assert_eq!(c.clip_end(), Some(beat(4)));
    });

    // Dragging the Clip End marker on midi-source-ruler shrinks the Arrangement clip
    // with live preview and zero release flicker across delayed-ACK repaints,
    // without touching play_start or the dimmed loop brace.
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let ruler_bounds = content_bounds(&mut visual, "midi-source-ruler");
    let ruler_point = |fraction: f32| {
        point(
            (ruler_bounds.origin.x + ruler_bounds.size.width * fraction)
                .min(ruler_bounds.bottom_right().x - px(1.0)),
            ruler_bounds.origin.y + px(13.0),
        )
    };
    let end_down = ruler_point(1.0);
    let end_up = ruler_point(0.75);
    visual.simulate_mouse_down(end_down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end_up, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let visual_selector = Box::leak(format!("midi-clip-visual-{}", clip.value()).into_boxed_str());
    let held_clip_bounds = visual
        .debug_bounds(visual_selector)
        .expect("live arranger MIDI clip-end preview overlay");
    visual.simulate_mouse_up(end_up, MouseButton::Left, Modifiers::default());
    let terminal = crate::editor::clip_editor_loop_ui_tests::hold(&editor, &mut visual);
    assert!(
        terminal.request_complete && terminal.error.is_none(),
        "{:?}",
        terminal.error
    );
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds(visual_selector),
            Some(held_clip_bounds),
            "released arranger MIDI clip-end preview stays stable until exact ACK"
        );
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
        assert!(!c.looping());
        assert_eq!(c.start(), beat(0));
        assert_eq!(c.source_start(), beat(0));
        assert_eq!(c.length(), beat(3));
        assert_eq!(c.clip_end(), Some(beat(3)));
        assert_eq!(c.scope_range(), Some((beat(0), beat(2))));
    });
    assert_scope(&mut visual, 0.0, 0.5, false, false);

    // Undo restores the 4b Arrangement clip while keeping the dimmed 0..2b scope bar.
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    assert_scope(&mut visual, 0.0, 0.5, false, false);
}

#[gpui::test]
fn disabled_loop_keeps_markers_and_refuses_invalid_enable_without_history(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, arrangement) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "disabled loop".into()
            }
        ))));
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
        ))));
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
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetSessionMidiClipSource {
                clip,
                source_length: beat(4),
                source_start: beat(3),
                loop_start: beat(1),
                loop_end: beat(2),
                looping: false,
            }
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| {
        (
            v.state.as_ref().unwrap().project.snapshot(),
            v.state.as_ref().unwrap().revision,
        )
    });
    assert_scope(&mut visual, 0.25, 0.5, false, false);
    let toggle = visual.debug_bounds("midi-loop-ruler-toggle").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            (
                v.state.as_ref().unwrap().project.snapshot(),
                v.state.as_ref().unwrap().revision
            ),
            before
        );
        assert!(
            v.error
                .as_ref()
                .is_some_and(|error| error.contains("invalid"))
        );
    });
    let down = at(&mut visual, 0.5);
    let up = at(&mut visual, 1.0);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let s = v.state.as_ref().unwrap().project.midi_source(clip).unwrap();
        assert!(!s.looping());
        assert_eq!(
            (s.loop_start(), s.loop_end(), s.source_start()),
            (beat(1), beat(4), beat(3))
        );
    });
    visual.simulate_click(toggle.center(), Modifiers::default());
    pump(&editor, &mut visual);
    assert_scope(&mut visual, 0.25, 1.0, true, false);
}
#[gpui::test]
fn loop_capture_cancel_and_stale_frame_preserve_source_and_transport(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    for cancel in 0..3 {
        let down = at(&mut visual, 1.0);
        let up = at(&mut visual, 0.5);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.midi_editor.ruler.gesture.unwrap().preview.loop_end,
                beat(2).raw()
            )
        });
        match cancel {
            0 => visual.simulate_keystrokes("escape"),
            1 => visual.update(|window, cx| editor.update(cx, |v, _| v.focus.focus(window))),
            _ => {
                editor.update(&mut visual, |v, cx| {
                    v.midi_editor.snap_grid = v.midi_editor.snap_grid.next();
                    cx.notify();
                });
            }
        };
        visual.run_until_parked();
        // Escape ends GPUI's pointer drag so hover re-engages over the bar at 0.5;
        // focus/grid cancellations leave the mouse button dragging so hover stays off.
        assert_scope(&mut visual, 0.0, 1.0, false, cancel == 0);
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
    let down = at(&mut visual, 1.0);
    visual.update(|window, cx| {
        editor.update(cx, |v, _| v.project_generation += 1);
        window.dispatch_input(
            gpui::PlatformInput::MouseDown(MouseDownEvent {
                position: down,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Modifiers::default(),
                first_mouse: false,
            }),
            cx,
        );
        assert!(editor.read(cx).midi_editor.ruler.gesture.is_none());
    });
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .loop_end(),
            beat(4)
        );
        assert!(v.test_probes.last_transport_command.is_none());
    });
}

fn open_console_copy(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    arrangement: ClipId,
) -> ClipId {
    editor.update(visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "loop scene".into()
            }
        ))))
    });
    pump(editor, visual);
    let scene = editor.read_with(visual, |v, _| {
        v.state.as_ref().unwrap().project.scenes()[0].id()
    });
    editor.update(visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::CopyArrangementMidiToSession {
                source: arrangement,
                scene
            }
        ))))
    });
    pump(editor, visual);
    let clip = editor.update(visual, |v, cx| {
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
    clip
}

#[gpui::test]
fn console_loop_resize_enable_and_roundtrip_leave_arrangement_source_unchanged(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, arrangement) = fixture(cx);
    let clip = open_console_copy(&editor, &mut visual, arrangement);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = at(&mut visual, 1.0);
    let up = at(&mut visual, 0.5);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.midi_source(clip).unwrap().loop_end(), beat(2));
        assert_eq!(p.midi_source(arrangement).unwrap().loop_end(), beat(4));
        p.snapshot()
    });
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
    let toggle = visual.debug_bounds("midi-loop-ruler-toggle").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    pump(&editor, &mut visual);
    let saved = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert!(p.midi_source(clip).unwrap().looping());
        assert!(!p.midi_source(arrangement).unwrap().looping());
        p.snapshot()
    });
    assert_eq!(
        roundtrip(&editor, &mut visual, &environment).snapshot(),
        saved
    );
}
