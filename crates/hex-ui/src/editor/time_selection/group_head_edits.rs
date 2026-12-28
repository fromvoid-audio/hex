//! Group overview edits through the rendered arrangement and session worker.
use crate::editor::{
    EditorView,
    track_reorder_ui_test::{live_tracks_with_notes, receive},
    viewport::Viewport,
};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point,
};
use hex_project::{Command, TrackCommand, TrackId, TrackSelectionIds};
use hex_session::service::Request;

fn fixture(
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<EditorView>, Vec<TrackId>, TrackId) {
    let (mut visual, view, ids) = live_tracks_with_notes(cx, 3, 1);
    view.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&ids[..2]).unwrap(),
                name: "drums".into(),
            })))
        );
    });
    receive(&mut visual, &view);
    view.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&ids[1..2]).unwrap(),
                name: "percussion".into(),
            })))
        );
    });
    receive(&mut visual, &view);
    let group = view.update(&mut visual, |v, cx| {
        let group = v.state.as_ref().unwrap().project.tracks()[0].id();
        v.timeline_nav
            .arrangement_focus
            .projection
            .toggle_fold(group);
        v.viewport = Some(Viewport {
            start: 0,
            length: 768_000,
        });
        cx.notify();
        group
    });
    visual.run_until_parked();
    (visual, view, ids, group)
}

fn group_bar(visual: &mut VisualTestContext, group: TrackId, index: usize) -> Bounds<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("group-head-top-bar-{}-{index}", group.value()).into_boxed_str(),
        ))
        .unwrap()
}

fn group_lane(visual: &mut VisualTestContext, group: TrackId) -> Bounds<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", group.value()).into_boxed_str(),
        ))
        .unwrap()
}

fn assert_counts(
    visual: &VisualTestContext,
    view: &Entity<EditorView>,
    ids: &[TrackId],
    expected: [usize; 3],
) {
    view.read_with(visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert_eq!(
            ids.iter()
                .map(|id| project.track(*id).unwrap().midi_clips().len())
                .collect::<Vec<_>>(),
            expected
        );
    });
}

#[gpui::test]
fn deleting_muted_folded_group_removes_the_empty_block_and_undo_restores_it(
    cx: &mut TestAppContext,
) {
    let (mut visual, view, ids, group) = fixture(cx);
    let overlay = Box::leak(format!("group-output-mute-{}-0", group.value()).into_boxed_str())
        as &'static str;
    let bar = group_bar(&mut visual, group, 0);
    visual.simulate_click(bar.center(), Modifiers::default());
    visual.simulate_keystrokes("/");
    receive(&mut visual, &view);
    assert!(visual.debug_bounds(overlay).is_some());
    let muted = group_bar(&mut visual, group, 0);
    visual.simulate_click(muted.center(), Modifiers::default());
    visual.simulate_keystrokes("backspace");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [0, 0, 1]);
    assert!(visual.debug_bounds(overlay).is_none());
    visual.simulate_keystrokes("cmd-z");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [1, 1, 1]);
    assert!(visual.debug_bounds(overlay).is_some());
}

#[gpui::test]
fn duplicate_folded_group_block(cx: &mut TestAppContext) {
    let (mut visual, view, ids, group) = fixture(cx);
    let bar = group_bar(&mut visual, group, 0);
    visual.simulate_click(bar.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-d");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [2, 2, 1]);
    view.read_with(&visual, |v, _| {
        let selection = v.normalized_time_selection().unwrap();
        assert_eq!(selection.tracks(), &[group]);
        assert_eq!(selection.start(), 384_000);
    });
    visual.simulate_keystrokes("cmd-z");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [1, 1, 1]);
}

#[gpui::test]
fn split_and_edit_partial_group_range(cx: &mut TestAppContext) {
    let (mut visual, view, ids, group) = fixture(cx);
    let bar = group_bar(&mut visual, group, 0);
    let lane = group_lane(&mut visual, group);
    let middle = point(bar.center().x, lane.center().y);
    visual.simulate_click(middle, Modifiers::default());
    crate::editor::cut_tool::tap_e(&mut visual);
    assert!(view.read_with(&visual, |v, _| v.edit_pending()));
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [2, 2, 1]);
    let right = group_bar(&mut visual, group, 1);
    visual.simulate_click(right.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-x");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [1, 1, 1]);
    visual.simulate_keystrokes("cmd-v");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [2, 2, 1]);
    let left = group_bar(&mut visual, group, 0);
    visual.simulate_click(left.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-c");
    receive(&mut visual, &view);
    visual.simulate_click(
        point(middle.x + bar.size.width, middle.y),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("cmd-v");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [3, 3, 1]);
}

#[gpui::test]
fn drag_group_time_selection_preserves_descendant_rows(cx: &mut TestAppContext) {
    let (mut visual, view, ids, group) = fixture(cx);
    let bar = group_bar(&mut visual, group, 0);
    let lane = group_lane(&mut visual, group);
    let start = point(bar.origin.x + bar.size.width * 0.25, lane.center().y);
    let end = point(bar.origin.x + bar.size.width * 0.75, start.y);
    let drag = |visual: &mut VisualTestContext, a, b, alt| {
        let mods = Modifiers {
            alt,
            ..Modifiers::default()
        };
        visual.simulate_mouse_down(a, MouseButton::Left, mods);
        visual.simulate_mouse_move(b, Some(MouseButton::Left), mods);
        visual.simulate_mouse_up(b, MouseButton::Left, mods);
    };
    drag(&mut visual, start, end, false);
    crate::editor::cut_tool::tap_e(&mut visual);
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [3, 3, 1]);
    visual.simulate_keystrokes("cmd-z");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [1, 1, 1]);
    drag(&mut visual, start, end, false);
    let source = bar.center();
    let copy = point(source.x + bar.size.width, source.y);
    let destination = point(copy.x - bar.size.width * 0.25, source.y);
    drag(&mut visual, source, copy, true);
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [2, 2, 1]);
    drag(&mut visual, copy, destination, false);
    visual.run_until_parked();
    let preview = visual
        .debug_bounds(Box::leak(
            format!("time-selection-move-preview-{}", group.value()).into_boxed_str(),
        ))
        .expect("group preview remains until the worker responds");
    assert!((f32::from(preview.center().x - destination.x)).abs() < 2.0);
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [2, 2, 1]);
    view.read_with(&visual, |v, _| {
        let range = v.normalized_time_selection().unwrap();
        assert_eq!(range.tracks(), &[group]);
        assert_eq!((range.start(), range.end()), (384_000, 576_000));
        let project = &v.state.as_ref().unwrap().project;
        for id in &ids[..2] {
            let clips = project.track(*id).unwrap().midi_clips();
            assert_eq!(
                clips[1].start(),
                hex_project::BeatTime::from_quarters(16).unwrap()
            );
        }
    });
    visual.simulate_keystrokes("backspace");
    receive(&mut visual, &view);
    assert_counts(&visual, &view, &ids, [1, 1, 1]);
}
