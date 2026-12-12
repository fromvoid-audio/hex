//! Whole-clip placement must keep out-of-window material and released display custody.
use super::workflow_tests::{edit, open, pump};
use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, point, px};

#[gpui::test]
fn copied_event_waveform_uses_the_forward_root_of_a_reversed_clip(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48000 },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetGain {
            event: 1,
            gain: hex_project::ClipGain::new(-12000).unwrap(),
        },
    );
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::ClipCommand::ReverseClips(vec![clip]))
        )));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        let state = v.state.as_ref().unwrap();
        let source = &state.audio_clip_waveforms[&clip];
        let first = 16000;
        let end = first + 8;
        let expected = source
            .preview_root
            .as_ref()
            .unwrap()
            .waveform
            .peaks_for_frames(first, end)
            .unwrap();
        let outer = source.waveform.peaks_for_frames(first, end).unwrap();
        assert_ne!(
            expected, outer,
            "fixture must distinguish the two time coordinates"
        );
        let (first, end) = (first as u64, end as u64);
        v.audio_detail.event.range = Some((first, end));
        v.event_copy(false);
        let clipboard = v.audio_detail.event.clipboard.as_ref().unwrap();
        let preview = clipboard
            .waveform
            .as_ref()
            .unwrap()
            .preview(
                &root,
                v.state.as_ref().unwrap().project.tempo_map(),
                first,
                end - first,
            )
            .unwrap();
        assert_eq!(
            preview.waveform.peaks_for_frames(0, 8).unwrap(),
            expected,
            "copied waveform used the reversed Arrangement window"
        );
    });
}

#[gpui::test]
fn pasting_an_event_after_its_retained_source_changes_refuses_the_stale_clipboard(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 4 },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Place {
            event: 1,
            start: (duration * 2) as i64,
        },
    );
    let (source, child) = editor.update(&mut visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        let events = root.domain.events.as_deref().unwrap();
        let event = events.events.iter().find(|e| e.id == 1).unwrap();
        let child = events
            .sources
            .iter()
            .find(|r| r.id == event.source)
            .unwrap()
            .clip
            .audio_events()
            .events[0];
        assert!(child.active);
        v.audio_detail.event.range = Some((event.start, event.start + 8));
        v.event_copy(false);
        assert!(v.audio_detail.event.clipboard.is_some());
        (event.source, child.id)
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetRetainedActive {
            source,
            events: vec![child],
            active: false,
        },
    );
    editor.update(&mut visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        let events = root.domain.events.as_deref().unwrap();
        let current = events.sources.iter().find(|r| r.id == source).unwrap();
        assert!(
            !current
                .clip
                .audio_events()
                .events
                .iter()
                .find(|e| e.id == child)
                .unwrap()
                .active
        );
        v.audio_detail.event.cursor = root.view_end + 1;
        v.error = None;
        v.event_paste(false);
        assert!(
            v.audio_detail.event.pending.is_none(),
            "stale paste was admitted against changed audio"
        );
        assert!(
            v.error
                .as_deref()
                .is_some_and(|e| e.contains("changed clip"))
        );
    });
}

#[gpui::test]
fn copied_event_pastes_into_exposed_group_time_beyond_the_arrangement_window(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 4 },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Place {
            event: 1,
            start: (duration * 2) as i64,
        },
    );
    let destination = editor.update(&mut visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        let event = root
            .domain
            .events
            .as_ref()
            .unwrap()
            .events
            .iter()
            .find(|event| event.id == 1)
            .unwrap();
        let at = root.view_end + 1;
        assert!(at + 8 < event.start && event.end <= editor_bounds(&root).1);
        v.audio_detail.event.range = Some((event.start, event.start + 8));
        v.event_copy(false);
        assert!(v.audio_detail.event.clipboard.is_some());
        v.audio_detail.event.cursor = at;
        v.event_paste(false);
        assert!(
            v.audio_detail.event.pending.is_some(),
            "group paste was refused: {:?}",
            v.error
        );
        let preview = v
            .audio_detail
            .event
            .pending
            .as_ref()
            .unwrap()
            .waveform
            .as_ref()
            .expect("copied group root has a waveform");
        let peaks = preview.waveform.peaks_for_frames(0, 8).unwrap();
        assert_eq!(
            peaks[0].max, 0.25,
            "clipboard showed silence for audible material beyond the arrangement window"
        );
        at
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let clip = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert_eq!(clip.duration(), duration);
        assert!(
            clip.audio_events()
                .events
                .iter()
                .any(|e| e.start == destination && e.end == destination + 8)
        );
    });
}

#[gpui::test]
fn dragging_blank_space_left_of_the_root_cannot_move_its_first_event(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _) = open(cx);
    let before = editor.update(&mut visual, |v, cx| {
        for _ in 0..3 {
            v.event_pan(false);
        }
        cx.notify();
        v.state.as_ref().unwrap().project.snapshot()
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    assert!(visual.debug_bounds("audio-event-1").is_none());
    let down = point(lane.center().x, lane.top() + px(33.0));
    let moved = point(down.x + lane.size.width * 0.25, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(matches!(
            v.audio_detail.event.gesture.as_ref().unwrap().kind,
            Kind::Select
        ));
    });
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn frame_event_drag_beyond_clip_end_keeps_waveform_release_history_and_saved_material(
    cx: &mut TestAppContext,
) {
    let (files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 4 },
    );
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: duration * 3,
        });
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let original = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(original.center().x, original.top() + px(8.0));
    let moved = point(down.x + lane.size.width * 0.5, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-1").unwrap();
    assert!(
        (f32::from(held.left() - original.left() - lane.size.width * 0.5)).abs() < 2.0,
        "event must move past the unchanged Arrangement window: {original:?} -> {held:?}"
    );
    assert!(
        visual.debug_bounds("audio-event-waveform-1").is_some(),
        "held source peaks follow the event"
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, cx| {
                v.receive(event);
                cx.notify();
            });
        }
        assert!(std::time::Instant::now() < deadline, "placement terminal");
        std::thread::yield_now();
    };
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("audio-event-1").unwrap(),
            held,
            "release must retain the frozen whole-root geometry through completed repaints"
        );
        assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    let after = editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        let project = &v.state.as_ref().unwrap().project;
        let c = project.clip(clip).unwrap();
        assert_eq!(
            (c.start(), c.duration()),
            (before.clip(clip).unwrap().start(), duration)
        );
        let events = c.audio_events();
        let event = events.events.iter().find(|e| e.id == 1).unwrap();
        assert!(event.start > duration);
        assert_eq!(event.source_start, 0);
        assert_eq!(event.length(), duration / 4);
        project.clone()
    });
    assert_eq!(visual.debug_bounds("audio-event-1").unwrap(), held);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, after)
    });
    let path = files.root().join("free-event.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        assert_eq!(v.state.as_ref().unwrap().project, after);
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        v.sync_audio_navigation();
        for _ in 0..32 {
            v.event_pan(true);
        }
        let viewport = v.event_viewport(&v.event_context().unwrap().1);
        assert!(
            viewport.start > duration * 4,
            "camera should not stop at four clip lengths"
        );
        assert!(viewport.end().unwrap() <= hex_project::MAX_SPARSE_AUDIO_TIMELINE_FRAMES);
        assert_eq!(v.state.as_ref().unwrap().project, after);
        cx.notify();
    });
}

#[gpui::test]
fn free_event_extreme_pointer_reversal_and_escape_leave_canonical_material_untouched(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 4 },
    );
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: duration * 3,
        });
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-event-2").unwrap();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = point(bounds.center().x, bounds.top() + px(8.0));
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(px(f32::MAX), down.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    editor.read_with(&visual, |v, _| {
        let query = v
            .audio_detail
            .event
            .gesture
            .as_ref()
            .unwrap()
            .placement
            .as_ref()
            .unwrap();
        assert_eq!(
            query.clip().audio_event_root().domain.clock.length(),
            hex_project::MAX_SPARSE_AUDIO_TIMELINE_FRAMES
        );
        assert_eq!(v.state.as_ref().unwrap().project, before);
        assert!(v.audio_detail.event.pending.is_none());
    });
    visual.simulate_mouse_move(
        point(down.x + lane.size.width * 0.5, down.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let moved = visual.debug_bounds("audio-event-2").unwrap();
    assert!(
        (f32::from(moved.left() - bounds.left() - lane.size.width * 0.5)).abs() < 2.0,
        "reversal must derive from the original pointer and event"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before);
        assert!(v.audio_detail.event.gesture.is_none());
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.worker_requests_pending, 0);
    });
    assert_eq!(visual.debug_bounds("audio-event-2").unwrap(), bounds);
}

#[gpui::test]
fn cropped_frame_source_keeps_camera_and_clip_window_when_moved_beyond_its_right_edge(
    cx: &mut TestAppContext,
) {
    use hex_project::{Command, TrimEdge};
    let (_files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: duration / 4
            }
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: duration * 3,
        });
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let id = editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        c.editable_audio_events()
            .unwrap()
            .events
            .iter()
            .find(|e| e.start == c.audio_event_root().view_start)
            .unwrap()
            .id
    });
    let selector = Box::leak(format!("audio-event-{id}").into_boxed_str());
    let bounds = visual.debug_bounds(selector).unwrap();
    let down = point(bounds.center().x, bounds.top() + px(8.0));
    let moved = point(down.x + lane.size.width * 0.5, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds(selector).unwrap();
    assert!((f32::from(held.left() - bounds.left() - lane.size.width * 0.5)).abs() < 2.0);
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds(selector).unwrap(), held);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let old = before.clip(clip).unwrap();
        assert_eq!((c.start(), c.duration()), (old.start(), old.duration()));
        assert!(
            c.audio_events()
                .events
                .iter()
                .find(|e| e.id == id)
                .unwrap()
                .start
                > c.audio_event_root().view_end
        );
    });
}

#[gpui::test]
fn frame_event_drag_before_clip_zero_preserves_camera_waveform_history_and_saved_material(
    cx: &mut TestAppContext,
) {
    let (files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 4 },
    );
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: duration * 3,
        });
        v.audio_detail.event.cursor = duration / 2;
        v.event_pan(false);
        assert!(v.event_frame_window(&v.event_context().unwrap().1).start < 0);
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let original = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(original.center().x, original.top() + px(8.0));
    let moved = point(down.x - lane.size.width * 0.5, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let cursor_before = visual.debug_bounds("audio-event-cursor").unwrap();
    let marker_before = visual.debug_bounds("audio-play-start-marker");
    let raw_cursor = editor.read_with(&visual, |v, _| v.audio_detail.event.cursor);
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-1").unwrap();
    assert!(
        (f32::from(held.left() - original.left() + lane.size.width * 0.5)).abs() < 2.0,
        "event must move past the unchanged Arrangement window: {original:?} -> {held:?}"
    );
    assert_eq!(
        visual.debug_bounds("audio-event-cursor").unwrap(),
        cursor_before
    );
    assert_eq!(
        visual.debug_bounds("audio-play-start-marker"),
        marker_before
    );
    assert!(
        visual.debug_bounds("audio-event-waveform-1").is_some(),
        "held source peaks follow the event"
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, cx| {
                v.receive(event);
                cx.notify();
            });
        }
        assert!(std::time::Instant::now() < deadline, "placement terminal");
        std::thread::yield_now();
    };
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("audio-event-1").unwrap(),
            held,
            "release must retain the frozen whole-root geometry through completed repaints"
        );
        assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    let after = editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        let project = &v.state.as_ref().unwrap().project;
        let c = project.clip(clip).unwrap();
        assert_eq!(
            (c.start(), c.duration()),
            (before.clip(clip).unwrap().start(), duration)
        );
        let events = c.audio_events();
        let event = events.events.iter().find(|e| e.id == 1).unwrap();
        assert_eq!(event.start, 0);
        let lead = c.audio_event_root().view_start;
        assert!(lead > duration);
        assert_eq!(v.audio_detail.event.cursor, raw_cursor + lead);
        assert_eq!(
            c.audio_events()
                .events
                .iter()
                .find(|e| e.id == 2)
                .unwrap()
                .start,
            duration / 4 + lead
        );
        assert_eq!(event.source_start, 0);
        assert_eq!(event.length(), duration / 4);
        project.clone()
    });
    assert_eq!(visual.debug_bounds("audio-event-1").unwrap(), held);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, after)
    });
    let path = files.root().join("negative-free-event.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        assert_eq!(v.state.as_ref().unwrap().project, after);
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        v.sync_audio_navigation();
        v.audio_fit_all();
        let root = v.event_context().unwrap().1;
        let window = v.event_root_window(&root).unwrap();
        assert!(window.contains(0));
        assert!(v.event_frame_window(&root).start < 0);
        for _ in 0..32 {
            v.event_pan(false);
        }
        assert!(v.event_frame_window(&root).start < -i128::from(duration * 4));
        let prior = v.event_frame_window(&root);
        v.audio_detail.event.range = Some((0, duration / 4));
        assert!(v.event_fit_selection(false));
        assert!(v.event_fit_selection(true));
        assert_eq!(v.event_frame_window(&root), prior);
        assert_eq!(v.state.as_ref().unwrap().project, after);
        cx.notify();
    });
}

#[gpui::test]
fn signed_range_drag_keeps_waveform_and_selection_through_release_and_history(
    cx: &mut TestAppContext,
) {
    let (files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| v.event_context().unwrap().1.view_end);
    editor.update(&mut visual, |v, _| {
        v.settings.track_defaults.set_test_split_fade(true, 5)
    });
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    for direction in [-0.25, 0.4] {
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = SnapGrid::Off;
            v.store_event_camera(SignedFrameViewport {
                start: -i128::from(duration),
                length: duration * 3,
            });
            v.audio_detail.event.range = Some((0, duration / 4));
            cx.notify();
        });
        visual.run_until_parked();
        let lane = visual.debug_bounds("audio-events-waveform").unwrap();
        let down = visual
            .debug_bounds("audio-event-range-handle")
            .unwrap()
            .center();
        let moved = point(down.x + lane.size.width * direction, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(matches!(
                v.audio_detail.event.gesture.as_ref().map(|g| g.kind),
                Some(Kind::FreeRangeMove { .. })
            ));
        });
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.pending.is_none());
            assert_eq!(v.state.as_ref().unwrap().project, before);
        });

        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.range = Some((0, duration / 4));
            cx.notify();
        });
        visual.run_until_parked();
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let held = visual.debug_bounds("audio-event-1").unwrap();
        let selection = visual.debug_bounds("audio-event-range-handle").unwrap();
        assert!((selection.center().x - moved.x).abs() < px(2.0));
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
            assert_eq!(
                visual.debug_bounds("audio-event-range-handle"),
                Some(selection)
            );
            assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
        }
        pump(&editor, &mut visual);
        assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
        assert_eq!(
            visual.debug_bounds("audio-event-range-handle"),
            Some(selection)
        );
        let after = editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let c = project.clip(clip).unwrap();
            assert_eq!(c.duration(), duration);
            let events = c.audio_events();
            let event = events.events.iter().find(|e| e.id == 1).unwrap();
            assert_eq!(event.source_start, 0);
            let shape = event.fade.unwrap().shape();
            assert_eq!((shape.fade_in(), shape.fade_out()), (0, 240));
            assert_eq!(v.audio_detail.event.range, Some((event.start, event.end)));
            project.clone()
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, before)
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, after)
        });
        if direction > 0.0 {
            let path = files.root().join("signed-range.hex");
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::SaveNew(path.clone())))
            });
            pump(&editor, &mut visual);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project, after)
            });
        } else {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
        }
    }
}

#[gpui::test]
fn finite_frame_drag_preserves_the_cycle_markers_and_root_waveform(cx: &mut TestAppContext) {
    use hex_project::{AudioViewResizeOperation, Command};
    let (files, mut visual, editor, clip) = open(cx);
    let duration = editor.read_with(&visual, |v, _| v.event_context().unwrap().1.view_end);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: duration / 8 },
    );
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::CycleRange {
                    start: duration / 4,
                    end: duration * 3 / 4,
                    looping: true,
                },
            }
        ))));
    });
    pump(&editor, &mut visual);
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        v.store_event_camera(SignedFrameViewport {
            start: -i128::from(duration),
            length: duration * 3,
        });
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let original = visual.debug_bounds("audio-event-1").unwrap();
    let marker = visual.debug_bounds("audio-play-start-marker").unwrap();
    let down = point(original.center().x, original.top() + px(8.0));
    let moved = point(down.x - lane.size.width * 0.25, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-1").unwrap();
    assert!((held.center().x - moved.x).abs() < px(2.0));
    assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
        assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
        assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    }
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
    assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
    assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    let after = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let c = project.clip(clip).unwrap();
        let prior = before.clip(clip).unwrap();
        assert_eq!((c.start(), c.duration()), (prior.start(), prior.duration()));
        assert_eq!(
            c.audio_event_root().placement,
            prior.audio_event_root().placement
        );
        assert_eq!(c.audio_events().events[0].start, 0);
        project.clone()
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    let path = files.root().join("placed-finite.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, after)
    });
}

#[gpui::test]
fn warped_event_drag_snaps_on_both_sides_and_keeps_the_waveform_through_ack(
    cx: &mut TestAppContext,
) {
    warped_drag_through_ack(cx, false);
}

#[gpui::test]
fn scoped_warped_event_drag_keeps_the_scope_and_waveform_through_ack(cx: &mut TestAppContext) {
    warped_drag_through_ack(cx, true);
}

fn warped_drag_through_ack(cx: &mut TestAppContext, scoped: bool) {
    use hex_project::{AudioViewResizeOperation, BeatTime, Command, Tempo, WarpMode};
    let (files, mut visual, editor, clip) = open(cx);
    let settings = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        hex_project::default_audio_warp(
            project.clip(clip).unwrap(),
            project.tempo_map(),
            WarpMode::RePitch,
        )
        .unwrap()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings)
            }
        ))));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::from_quarters(1).unwrap(),
                tempo: Tempo::new(160_000_000).unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (root, duration) = editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        (c.audio_event_root(), c.duration())
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split {
            at: root.domain.clock.length() / 4,
        },
    );
    if scoped {
        let length = root.domain.clock.length();
        for operation in [
            AudioViewResizeOperation::ScopeRange {
                start: 0,
                end: length * 3 / 4,
                looping: true,
            },
            AudioViewResizeOperation::PlayStart {
                position: length / 8,
            },
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView { clip, operation }
                ))));
            });
            pump(&editor, &mut visual);
        }
    }
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    for direction in [-0.26, 0.44] {
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = SnapGrid::Quarter;
            v.store_event_camera(SignedFrameViewport {
                start: -i128::from(duration),
                length: duration * 3,
            });
            cx.notify();
        });
        visual.run_until_parked();
        let lane = visual.debug_bounds("audio-events-waveform").unwrap();
        let original = visual.debug_bounds("audio-event-1").unwrap();
        let marker = visual.debug_bounds("audio-play-start-marker").unwrap();
        let down = point(original.center().x, original.top() + px(8.0));
        let moved = point(down.x + lane.size.width * direction, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let held = visual.debug_bounds("audio-event-1").unwrap();
        assert!(if direction < 0.0 {
            held.right() < original.left()
        } else {
            held.left() > original.right()
        });
        assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
        assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
        editor.read_with(&visual, |v, _| {
            let Some(AudioEventEdit::Place { start, .. }) = v
                .audio_detail
                .event
                .gesture
                .as_ref()
                .and_then(|g| g.operation.as_ref())
            else {
                panic!("signed placement")
            };
            // A phased scope has its own processing origin. Check the ruler's
            // project-frame grid instead of testing raw source beat ticks.
            let state = v.state.as_ref().unwrap();
            let tempo = state.project.tempo_map();
            let clip = state.project.clip(clip).unwrap();
            let root = clip.audio_event_root();
            let anchor = root
                .root_frame_at(event_grid_origin(clip, &root, tempo), tempo)
                .unwrap();
            let frame = i128::from(clip.start())
                + root
                    .signed_root_frame_at(i128::from(*start), tempo)
                    .unwrap()
                - i128::from(anchor);
            assert_eq!(
                SnapGrid::Quarter.snap_signed_frame(
                    &state.project,
                    frame,
                    v.event_project_window(&root).unwrap(),
                    f32::from(lane.size.width),
                ),
                Some(frame)
            );
        });
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
            assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
            assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
        }
        pump(&editor, &mut visual);
        assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
        assert_eq!(visual.debug_bounds("audio-play-start-marker"), Some(marker));
        let after = editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let c = project.clip(clip).unwrap();
            let previous = before.clip(clip).unwrap();
            assert_eq!(
                (c.start(), c.duration()),
                (previous.start(), previous.duration())
            );
            assert!(c.audio_event_root().domain.musical_event_source.is_some());
            assert_eq!(
                c.audio_event_root().placement,
                previous.audio_event_root().placement
            );
            project.clone()
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, before)
        });
        if direction > 0.0 {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
            pump(&editor, &mut visual);
            let path = files.root().join("signed-musical-editor.hex");
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::SaveNew(path.clone())))
            });
            pump(&editor, &mut visual);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project, after)
            });
        }
    }
}

#[gpui::test]
fn partial_range_drag_keeps_streamed_event_peaks_until_ack(cx: &mut TestAppContext) {
    check_partial_range_drag(cx, false);
}

#[gpui::test]
fn partial_range_drag_reprojects_clip_fades_until_ack(cx: &mut TestAppContext) {
    check_partial_range_drag(cx, true);
}

fn check_partial_range_drag(cx: &mut TestAppContext, faded: bool) {
    let (_files, mut visual, editor, clip) = open(cx);
    if faded {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::ClipCommand::SetClipFades {
                    clip,
                    fade_in: 24000,
                    fade_out: 0
                })
            )))
        });
        pump(&editor, &mut visual);
    } else {
        edit(
            &mut visual,
            &editor,
            clip,
            AudioEventEdit::SetGain {
                event: 1,
                gain: hex_project::ClipGain::new(-6000).unwrap(),
            },
        );
        editor.update(&mut visual, |v, _| {
            let prior = v.state.as_ref().unwrap();
            let data = prior.project.clip(clip).unwrap();
            assert!(data.audio_edit().is_some() && prior.waveforms.contains_key(&data.asset()));

            // A streamed gain edit can have source peaks without a processed summary.
            v.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
                project: prior.project.clone(),
                canonical_audio_source: prior.canonical_audio_source.clone(),
                comparison_audio: prior.comparison_audio.clone(),
                waveforms: prior.waveforms.clone(),
                source_overviews: prior.source_overviews.clone(),
                audio_clip_waveforms: Default::default(),
                midi_preview: prior.midi_preview.clone(),
                gain_preview: prior.gain_preview.clone(),
                timeline_frames: prior.timeline_frames,
                can_undo: prior.can_undo,
                can_redo: prior.can_redo,
                revision: prior.revision,
                unsaved: prior.unsaved,
                document_path: prior.document_path.clone(),
            }));
        });
    }
    editor.update(&mut visual, |v, cx| {
        let len = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration();
        v.settings.track_defaults.set_test_split_fade(faded, 5);
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.range = Some((len / 8, len / 4));
        cx.notify();
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-event-range-handle")
        .unwrap()
        .center();
    let moved = point(down.x + lane.size.width * 0.5, down.y);
    assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    // Require a fresh, nonempty paint for the moving selection and every
    // surviving fragment. An empty canvas at the correct bounds is insufficient.
    let check = |visual: &mut gpui::VisualTestContext| {
        editor.update(visual, |v, cx| {
            v.audio_detail
                .waveform_geometry_cache
                .borrow_mut()
                .clear_paint_samples();
            cx.notify();
        });
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        editor.read_with(visual, |v, _| {
            let cache = v.audio_detail.waveform_geometry_cache.borrow();
            for x in [
                lane.left() + lane.size.width / 16.,
                lane.left() + lane.size.width * 7. / 16.,
                moved.x,
                lane.left() + lane.size.width * 7. / 8.,
            ] {
                let paint = cache
                    .painted_waveforms()
                    .iter()
                    .find(|p| (p.bounds.center().x - x).abs() < px(2.))
                    .unwrap_or_else(|| panic!("missing waveform at {x:?}"));
                assert!(paint.envelope_points > 0);
                // The fixture is positive constant PCM, so a valid flat line
                // sits above the zero axis and can have zero vertical span.
                let zero = f32::from(paint.bounds.top())
                    + f32::from(paint.bounds.size.height) / (2. * paint.lane_count as f32);
                assert!(
                    paint.ordinates[0].0 < zero,
                    "missing positive signal at {x:?}"
                );
            }
        });
    };
    check(&mut visual);
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    check(&mut visual);
    pump(&editor, &mut visual);
    check(&mut visual);
    editor.read_with(&visual, |v, _| {
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(events.events.len(), 4);
        for (event, (incoming, outgoing)) in
            events
                .events
                .iter()
                .zip([(0, 240), (240, 240), (240, 240), (240, 0)])
        {
            if faded {
                let fade = event.fade.expect("cut edges should fade").shape();
                assert_eq!((fade.fade_in(), fade.fade_out()), (incoming, outgoing));
            } else {
                assert!(event.fade.is_none());
            }
        }
    });
}
