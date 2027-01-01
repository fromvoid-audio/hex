use super::super::{
    AudioEventEdit,
    workflow_tests::{edit, open, pump},
};
use gpui::{Modifiers, MouseButton, MouseDownEvent, VisualTestContext, point, px};

fn double_click(visual: &mut VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    visual.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Left,
        click_count: 2,
        modifiers: Modifiers::default(),
        first_mouse: false,
    });
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn arrangement_shows_separate_audio_events_under_one_header(cx: &mut gpui::TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    let parent = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    let first = visual
        .debug_bounds("arranged-event-1-0")
        .expect("first body");
    let second = visual
        .debug_bounds("arranged-event-2-0")
        .expect("second body");
    assert!((first.top() - parent.bottom()).abs() <= px(2.));
    assert!((first.right() - second.left()).abs() <= px(2.));
    assert!(first.left() < parent.center().x && second.right() > parent.center().x);
    assert!(visual.debug_bounds("arranged-event-header-1-0").is_none());
    double_click(&mut visual, parent.center());
    assert!(visual.debug_bounds("arranged-event-header-1-0").is_some());
    assert!(visual.debug_bounds("arranged-event-header-2-0").is_some());
    double_click(&mut visual, parent.center());
    assert!(visual.debug_bounds("arranged-event-header-1-0").is_none());
    assert!(visual.debug_bounds("arranged-event-1-0").is_some());
}

#[gpui::test]
fn inline_audio_split_and_delete_edit_the_event_not_the_parent(cx: &mut gpui::TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    let parent = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    double_click(&mut visual, parent.center());
    let body = visual
        .debug_bounds("arranged-event-1-0")
        .expect("open event");
    visual.simulate_click(
        point(body.center().x, body.bottom() - px(4.)),
        Modifiers::default(),
    );
    visual.run_until_parked();
    let cursor = visual
        .debug_bounds("arranged-event-selection-0")
        .expect("visible split cursor");
    assert!((cursor.center().x - body.center().x).abs() < px(3.));
    visual.simulate_keystrokes("e");
    pump(&editor, &mut visual);
    let right = visual
        .debug_bounds("arranged-event-header-2-0")
        .expect("split in place");
    visual.simulate_click(right.center(), Modifiers::default());
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("arranged-event-header-2-0").is_none());
    assert!(visual.debug_bounds("arranged-event-header-1-0").is_some());
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("arranged-event-header-2-0").is_some());
}

#[gpui::test]
fn later_cycle_drag_previews_both_occurrences_and_commits_one_edit(cx: &mut gpui::TestAppContext) {
    use hex_project::{AudioViewResizeOperation, ClipCommand, Command};
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Trim {
            event: 1,
            start: 0,
            end: 24_000,
        },
    );
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(hex_session::service::Request::Edit(Command::from(
                ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: AudioViewResizeOperation::CycleRange {
                        start: 0,
                        end: 48_000,
                        looping: true
                    },
                }
            )))
        );
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();
    let parent = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    double_click(&mut visual, parent.center());
    let first = visual.debug_bounds("arranged-event-header-1-0").unwrap();
    let later = visual.debug_bounds("arranged-event-header-1-1").unwrap();
    assert!(later.left() > first.right() + px(4.));
    let down = later.center();
    let to = point(down.x + later.size.width * 0.25, down.y);
    let mods = Modifiers {
        platform: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(down, MouseButton::Left, mods);
    visual.simulate_mouse_move(to, MouseButton::Left, mods);
    visual.run_until_parked();
    let held = visual.debug_bounds("arranged-event-header-1-0").unwrap();
    assert!(held.left() > first.left() + px(3.));
    let moved = visual.debug_bounds("arranged-event-header-1-1").unwrap();
    assert!(((held.left() - first.left()) - (moved.left() - later.left())).abs() <= px(2.));
    visual.simulate_mouse_up(to, MouseButton::Left, mods);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert_eq!((c.start(), c.duration()), (0, 96_000));
        let events = c.audio_events();
        assert_eq!(events.events.len(), 1);
        assert!(events.events[0].start > 0);
    });
    let edge = visual.debug_bounds("arranged-event-header-1-0").unwrap();
    assert!((edge.left() - held.left()).abs() < px(2.));
    let from = point(edge.right() - px(2.), edge.center().y);
    let to = point(from.x - edge.size.width * 0.2, from.y);
    visual.simulate_mouse_down(from, MouseButton::Left, mods);
    visual.simulate_mouse_move(to, MouseButton::Left, mods);
    visual.simulate_mouse_up(to, MouseButton::Left, mods);
    pump(&editor, &mut visual);
    assert!(
        visual
            .debug_bounds("arranged-event-header-1-1")
            .unwrap()
            .size
            .width
            < later.size.width - px(2.)
    );
    let track = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[1].id()
    });
    let outside = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(outside.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("arranged-event-header-1-0").is_none());
}

#[gpui::test]
fn shared_audio_previews_follow_the_drag_and_commit_together(cx: &mut gpui::TestAppContext) {
    use hex_project::{ClipCommand, Command};
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Trim {
            event: 1,
            start: 0,
            end: 48_000,
        },
    );
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(hex_session::service::Request::Edit(Command::from(
            ClipCommand::DuplicateAliasClips(vec![clip])
        ))));
    });
    pump(&editor, &mut visual);
    let parent = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    double_click(&mut visual, parent.center());
    let event = visual.debug_bounds("arranged-event-header-1-0").unwrap();
    let from = event.center();
    let to = point(from.x + event.size.width * 0.25, from.y);
    let mods = Modifiers {
        platform: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(from, MouseButton::Left, mods);
    visual.simulate_mouse_move(to, MouseButton::Left, mods);
    visual.run_until_parked();
    let expected = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let clips = project.tracks()[0].clips();
        assert_eq!(clips.len(), 2);
        let original = v
            .arrangement_event_amplitude(&clips[0])
            .expect("held source");
        let instance = v
            .arrangement_event_amplitude(&clips[1])
            .expect("held instance");
        assert!(original.events[0].start > 0);
        assert_eq!(original.events, instance.events);
        assert_eq!(clips[1].audio_events().events[0].start, 0);
        original.events[0].start
    });
    visual.simulate_mouse_up(to, MouseButton::Left, mods);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let clips = v.state.as_ref().unwrap().project.tracks()[0].clips();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].audio_events().events[0].start, expected);
        assert_eq!(clips[1].audio_events().events[0].start, expected);
        assert_eq!(clips[1].start(), 96_000);
    });
}

#[gpui::test]
fn duplicate_from_an_event_header_fills_the_gap_without_duplicating_the_parent(
    cx: &mut gpui::TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Trim {
            event: 1,
            start: 0,
            end: 48_000,
        },
    );
    let parent = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    let body = visual.debug_bounds("arranged-event-1-0").unwrap();
    assert!((body.right() - parent.center().x).abs() < px(2.));
    double_click(&mut visual, parent.center());
    let first = visual.debug_bounds("arranged-event-header-1-0").unwrap();
    visual.simulate_click(first.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let clips = v.state.as_ref().unwrap().project.tracks()[0].clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].id(), clips[0].duration()), (clip, 96_000));
        let events = clips[0].audio_events();
        assert_eq!(events.events.len(), 2);
        assert_eq!(
            (events.events[1].start, events.events[1].end),
            (48_000, 96_000)
        );
    });
}
