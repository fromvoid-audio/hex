//! Real canonical worker + rendered `[` / `]` scope-boundary shortcut tests
//! across Arrangement, MIDI clip editor, and Audio clip editor.
use super::super::{
    EditorView, bind_editor_keys, clip_drag_ui_test, edit_cursor::EditCursor, midi_canvas,
    midi_drag::MidiGrid, musical_time::SnapGrid, viewport::Viewport,
};
use gpui::{
    AppContext, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size,
};
use hex_project::{BeatTime, Command, LoopRegion};
use hex_session::service::{Event, Request, Service};
use std::time::{Duration, Instant};

fn next(service: &Service) -> Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(Instant::now() < until, "next: hang guard expired");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let until = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |v, cx| {
            if v.tick(cx) {
                cx.notify();
            }
            v.worker_requests_pending == 0 && v.pending_requests.is_empty()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(Instant::now() < until, "pump: hang guard expired");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn arrangement_fixture(
    cx: &mut TestAppContext,
    initial_loop: Option<(u64, u64, bool)>,
    viewport: Viewport,
) -> (gpui::AnyWindowHandle, Entity<EditorView>) {
    cx.update(bind_editor_keys);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let event = next(&service);
    let track = event.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(16).unwrap(),
            },
        )))
        .unwrap();
    let mut event = next(&service);
    if let Some((start, end, enabled)) = initial_loop {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start,
                    end,
                    enabled,
                },
            )))
            .unwrap();
        event = next(&service);
    }
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline scope bounds test".into()))
            });
            editor.update(cx, |v, cx| {
                v.state = Some(event.state);
                v.viewport = Some(viewport);
                v.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    (handle, editor)
}

fn set_arrangement_cursor(editor: &Entity<EditorView>, visual: &mut VisualTestContext, frame: u64) {
    editor.update(visual, |v, cx| {
        v.interaction.edit_cursor = Some(EditCursor {
            track: None,
            frame,
            generation: v.project_generation,
            pulse_color: 0,
            pulse_started: Instant::now(),
        });
        cx.notify();
    });
    visual.run_until_parked();
}

fn arrangement_region(editor: &Entity<EditorView>, visual: &VisualTestContext) -> LoopRegion {
    editor.read_with(visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        v.state.as_ref().unwrap().project.loop_region().unwrap()
    })
}

fn bar_point(
    visual: &mut VisualTestContext,
    selector: &'static str,
    fraction: f32,
) -> gpui::Point<gpui::Pixels> {
    let bounds = visual.debug_bounds(selector).unwrap();
    point(
        bounds.left() + bounds.size.width * fraction,
        bounds.top() + bounds.size.height / 2.0,
    )
}

#[gpui::test]
fn arrangement_brackets_follow_cursor_and_hover_with_snapping_and_push_on_cross(
    cx: &mut TestAppContext,
) {
    // 48 kHz @ 120 BPM => 1 quarter note = 24_000 frames, 1 bar (4/4) = 96_000 frames.
    let (handle, editor) = arrangement_fixture(
        cx,
        Some((48_000, 144_000, true)),
        Viewport {
            start: 0,
            length: 384_000,
        },
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    // Park pointer away from the scope rail so cursor mode applies.
    visual.simulate_mouse_move(point(px(10.0), px(500.0)), None, Modifiers::default());
    visual.run_until_parked();

    // Snapping ON (Quarter = 24_000 frames): cursor at 76_000 snaps to 72_000.
    editor.update(&mut visual, |v, cx| {
        v.timeline_nav.snap_grid = SnapGrid::Quarter;
        cx.notify();
    });
    set_arrangement_cursor(&editor, &mut visual, 76_000);
    visual.simulate_keystrokes("[");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end(), r.enabled()), (72_000, 144_000, true));

    // Snapping OFF: cursor at 130_000 sets exact end -> length becomes 58_000.
    editor.update(&mut visual, |v, cx| {
        v.timeline_nav.snap_grid = SnapGrid::Off;
        cx.notify();
    });
    set_arrangement_cursor(&editor, &mut visual, 130_000);
    visual.simulate_keystrokes("]");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (72_000, 130_000));

    // Start beyond end (>= 130_000) pushes the entire scope right, preserving 58_000 length.
    set_arrangement_cursor(&editor, &mut visual, 200_000);
    visual.simulate_keystrokes("[");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (200_000, 258_000));

    // End before start (<= 200_000) pushes the entire scope left, preserving 58_000 length.
    set_arrangement_cursor(&editor, &mut visual, 100_000);
    visual.simulate_keystrokes("]");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (42_000, 100_000));

    // Hovering arrangement-loop-rail overrides cursor and respects snapping.
    editor.update(&mut visual, |v, cx| {
        v.timeline_nav.snap_grid = SnapGrid::Quarter;
        cx.notify();
    });
    // Fraction 0.76 of 384_000 = 291_840 -> snaps to 288_000 (beat 12).
    let hover_end = bar_point(&mut visual, "arrangement-loop-rail", 0.76);
    visual.simulate_mouse_move(hover_end, None, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("]");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (42_000, 288_000));

    // Hovering at 0.24 of 384_000 = 92_160 -> snaps to 96_000 (beat 4).
    let hover_start = bar_point(&mut visual, "arrangement-loop-rail", 0.24);
    visual.simulate_mouse_move(hover_start, None, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("[");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (96_000, 288_000));

    // Undo restores the prior scope.
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (42_000, 288_000));

    // Typing `[` / `]` inside an active text input (track rename) must not alter scope.
    let (track, generation, revision) = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        (
            state.project.tracks()[0].id(),
            v.project_generation,
            state.revision,
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.begin_captured_name(
                super::super::track_name::Target::Track(track),
                generation,
                revision,
                window,
                cx,
            );
            assert!(
                v.tracks.name.is_editing(),
                "track rename input must be active"
            );
            cx.notify();
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("[");
    visual.simulate_keystrokes("]");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end()), (42_000, 288_000));
}

#[gpui::test]
fn arrangement_brackets_create_default_bar_scope_when_none_exists(cx: &mut TestAppContext) {
    let (handle, editor) = arrangement_fixture(
        cx,
        None,
        Viewport {
            start: 0,
            length: 384_000,
        },
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();
    visual.simulate_mouse_move(point(px(10.0), px(500.0)), None, Modifiers::default());
    visual.run_until_parked();

    editor.update(&mut visual, |v, cx| {
        v.timeline_nav.snap_grid = SnapGrid::Quarter;
        cx.notify();
    });
    set_arrangement_cursor(&editor, &mut visual, 96_000);
    visual.simulate_keystrokes("[");
    pump(&editor, &mut visual);
    let r = arrangement_region(&editor, &visual);
    assert_eq!((r.start(), r.end(), r.enabled()), (96_000, 192_000, true));
}

#[gpui::test]
fn midi_clip_brackets_follow_cursor_and_hover_with_snapping_and_push_on_cross(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, clip) = midi_canvas::creation_tests::fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: BeatTime::from_quarters(4).unwrap(),
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: BeatTime::from_quarters(4).unwrap(),
                looping: true,
                length: BeatTime::from_quarters(8).unwrap(),
            }
        ))));
    });
    midi_canvas::creation_tests::pump(&editor, &mut visual);

    // Park pointer outside the MIDI scope bar so cursor mode applies.
    visual.simulate_mouse_move(point(px(10.0), px(10.0)), None, Modifiers::default());
    visual.run_until_parked();

    // Snapping ON (Quarter): marker at 1.25 beats snaps to 1.0 beat.
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.snap_grid = MidiGrid::Quarter;
        v.midi_editor.marker = Some(BeatTime::from_ratio(5, 4).unwrap().raw());
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("[");
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let p = &v.state.as_ref().unwrap().project;
        let c = p.midi_clip(clip).unwrap();
        assert_eq!(c.loop_start(), BeatTime::from_quarters(1).unwrap());
        assert_eq!(c.loop_end(), BeatTime::from_quarters(4).unwrap());
        assert_eq!(c.length(), BeatTime::from_quarters(8).unwrap());
        assert!(p.loop_region().is_none());
    });

    // Snapping OFF: marker at 2.5 beats sets exact end (length becomes 1.5 beats).
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.snap_grid = MidiGrid::Off;
        v.midi_editor.marker = Some(BeatTime::from_ratio(5, 2).unwrap().raw());
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("]");
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
        assert_eq!(c.loop_start(), BeatTime::from_quarters(1).unwrap());
        assert_eq!(c.loop_end(), BeatTime::from_ratio(5, 2).unwrap());
    });

    // Start beyond end (3.0 >= 2.5) pushes scope right preserving 1.5-beat length -> [3.0, 4.5).
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.marker = Some(BeatTime::from_quarters(3).unwrap().raw());
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("[");
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
        assert_eq!(c.loop_start(), BeatTime::from_quarters(3).unwrap());
        assert_eq!(c.loop_end(), BeatTime::from_ratio(9, 2).unwrap());
    });

    // End before start (2.0 <= 3.0) pushes scope left preserving 1.5-beat length -> [0.5, 2.0).
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.marker = Some(BeatTime::from_quarters(2).unwrap().raw());
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("]");
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
        assert_eq!(c.loop_start(), BeatTime::from_ratio(1, 2).unwrap());
        assert_eq!(c.loop_end(), BeatTime::from_quarters(2).unwrap());
    });

    // Hovering midi-loop-ruler overrides cursor and respects snapping.
    editor.update(&mut visual, |v, cx| {
        v.midi_editor.snap_grid = MidiGrid::Quarter;
        cx.notify();
    });
    visual.run_until_parked();
    // Viewport spans 0..4 beats; 0.76 -> ~3.04 beats, snaps to 3.0 beats.
    let hover_end = bar_point(&mut visual, "midi-loop-ruler", 0.76);
    visual.simulate_mouse_move(hover_end, None, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("]");
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let c = p.midi_clip(clip).unwrap();
        assert_eq!(c.loop_start(), BeatTime::from_ratio(1, 2).unwrap());
        assert_eq!(c.loop_end(), BeatTime::from_quarters(3).unwrap());
        assert!(p.loop_region().is_none());
    });
}

#[gpui::test]
fn audio_clip_brackets_follow_cursor_and_hover_with_snapping_and_push_on_cross(
    cx: &mut TestAppContext,
) {
    let (_files, handle, editor) = clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    let clip = editor.update(&mut visual, |v, cx| {
        let t = &v.state.as_ref().unwrap().project.tracks()[0];
        let clip = t.clips()[0].id();
        v.selected_track = Some(t.id());
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        cx.notify();
        clip
    });
    visual.run_until_parked();
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.audio_detail.focus.focus(window)));
    visual.run_until_parked();

    // Disable snapping first so waveform clicks place the cursor precisely.
    if !editor.read_with(&visual, |v, _| v.audio_loop_grid().is_off()) {
        visual.simulate_keystrokes("cmd-4");
        visual.run_until_parked();
    }

    let click_waveform = |visual: &mut VisualTestContext, fraction: f32| {
        let p = bar_point(visual, "audio-events-waveform", fraction);
        visual.simulate_mouse_down(p, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(p, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    let audio_scope = |editor: &Entity<EditorView>, visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            assert!(p.loop_region().is_none());
            let r = p.clip(clip).unwrap().audio_event_root();
            assert_eq!(
                (r.view_start, r.view_end),
                (0, 96_000),
                "unlooped clip scope shortcuts must not shift play_start or clip_end"
            );
            r.loop_bounds()
        })
    };

    // Place cursor at 25% of waveform and press `[` -> updates scope start.
    click_waveform(&mut visual, 0.25);
    let cursor_start = editor.read_with(&visual, |v, _| v.audio_detail.event.cursor());
    visual.simulate_keystrokes("[");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let (s1, e1) = audio_scope(&editor, &visual);
    assert_eq!(s1, cursor_start);
    assert!(e1 > s1);

    // Place cursor at 50% of waveform and press `]` -> updates scope end.
    click_waveform(&mut visual, 0.50);
    let cursor_end = editor.read_with(&visual, |v, _| v.audio_detail.event.cursor());
    visual.simulate_keystrokes("]");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let (s2, e2) = audio_scope(&editor, &visual);
    assert_eq!((s2, e2), (s1, cursor_end));
    let scope_len = e2 - s2;
    assert!(scope_len > 0);

    // Place cursor at 70% (> e2) and press `[` -> pushes entire scope right, preserving length.
    click_waveform(&mut visual, 0.70);
    let cursor_push_right = editor.read_with(&visual, |v, _| v.audio_detail.event.cursor());
    assert!(cursor_push_right > e2);
    visual.simulate_keystrokes("[");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let (s3, e3) = audio_scope(&editor, &visual);
    assert_eq!(s3, cursor_push_right);
    assert_eq!(e3 - s3, scope_len);

    // Place cursor at 40% (< s3) and press `]` -> pushes entire scope left, preserving length.
    click_waveform(&mut visual, 0.40);
    let cursor_push_left = editor.read_with(&visual, |v, _| v.audio_detail.event.cursor());
    assert!(cursor_push_left < s3);
    visual.simulate_keystrokes("]");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let (s4, e4) = audio_scope(&editor, &visual);
    assert_eq!(e4, cursor_push_left);
    assert_eq!(e4 - s4, scope_len);

    // Hovering audio-loop-ruler overrides cursor and respects snapping.
    if editor.read_with(&visual, |v, _| v.audio_loop_grid().is_off()) {
        visual.simulate_keystrokes("cmd-4");
        visual.run_until_parked();
    }
    assert!(!editor.read_with(&visual, |v, _| v.audio_loop_grid().is_off()));
    let hover_end = bar_point(&mut visual, "audio-loop-ruler", 0.80);
    visual.simulate_mouse_move(hover_end, None, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("]");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let (s5, e5) = audio_scope(&editor, &visual);
    assert_eq!(s5, s4);
    assert!(
        e5 > e4,
        "hovering audio-loop-ruler at 80% should advance scope end beyond cursor-set end"
    );
}
