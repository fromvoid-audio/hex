//! Rendered pointer selection must retain the cursor anchor across Shift-clicks.
use crate::editor::{
    clip_drag_ui_test::{audio_project, editor_window},
    musical_time::SnapGrid,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext, point};
use std::sync::Arc;

#[gpui::test]
fn shift_click_extends_from_cursor_forward_backward_and_plain_click_resets(
    cx: &mut TestAppContext,
) {
    for main in [false, true] {
        for off in [false, true] {
            let (project, source, target, _) = audio_project();
            let before = project.snapshot();
            let (handle, editor) = editor_window(cx, project, Arc::default());
            let mut visual = VisualTestContext::from_window(handle, cx);
            editor.update(&mut visual, |view, cx| {
                view.timeline_nav.snap_grid = if off {
                    SnapGrid::Off
                } else {
                    SnapGrid::Adaptive
                };
                cx.notify();
            });
            visual.run_until_parked();
            let lane = visual
                .debug_bounds(if main {
                    "main-track-lane"
                } else {
                    Box::leak(format!("arrangement-lane-{}", target.value()).into_boxed_str())
                })
                .unwrap();
            let at = |fraction| {
                point(
                    lane.origin.x + lane.size.width * fraction,
                    lane.origin.y + lane.size.height * 0.75,
                )
            };
            visual.simulate_click(at(0.5), Modifiers::default());
            visual.run_until_parked();
            let anchor = editor.read_with(&visual, |view, _| {
                view.interaction.edit_cursor.unwrap().frame
            });
            for fraction in [0.8, 0.2, 0.65] {
                let expected = editor.read_with(&visual, |view, _| {
                    let state = view.state.as_ref().unwrap();
                    let viewport = view.visible_viewport(state.timeline_frames);
                    let measured = if main {
                        view.timeline_caches.main_track_lane_bounds.unwrap()
                    } else {
                        view.timeline_caches.drag_lanes[&target]
                    };
                    let frame = crate::editor::seek::pointer_to_frame(
                        f32::from(at(fraction).x),
                        measured.left,
                        measured.width,
                        viewport,
                    )
                    .unwrap();
                    view.timeline_nav
                        .snap_grid
                        .snap_frame(&state.project, frame, viewport, measured.width)
                        .unwrap()
                });
                visual.simulate_click(
                    at(fraction),
                    Modifiers {
                        shift: true,
                        ..Modifiers::default()
                    },
                );
                visual.run_until_parked();
                editor.read_with(&visual, |view, _| {
                    let range = view
                        .normalized_time_selection()
                        .expect("Shift-click extends a range");
                    assert_eq!(
                        (range.start(), range.end()),
                        (anchor.min(expected), anchor.max(expected))
                    );
                    let tracks = if main {
                        vec![source, target]
                    } else {
                        vec![target]
                    };
                    assert_eq!(range.tracks(), tracks);
                    assert_eq!(view.interaction.edit_cursor.unwrap().frame, anchor);
                    assert_eq!(view.interaction.time_selection_project_scope, main);
                    assert!(
                        view.interaction.time_selection_gesture.is_none()
                            && view.interaction.time_range_move_gesture.is_none()
                    );
                    assert!(
                        view.test_probes.last_enqueued_edit.is_none()
                            && view.test_probes.last_transport_command.is_none()
                    );
                    assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
                });
                let selector = if main {
                    "main-project-time-selection"
                } else {
                    Box::leak(format!("edit-time-selection-{}", target.value()).into_boxed_str())
                };
                assert!(visual.debug_bounds(selector).is_some());
            }
            visual.simulate_click(at(0.4), Modifiers::default());
            visual.run_until_parked();
            let replacement = editor.read_with(&visual, |view, _| {
                assert!(view.normalized_time_selection().is_none());
                view.interaction.edit_cursor.unwrap().frame
            });
            assert_ne!(replacement, anchor);
            visual.simulate_click(
                at(0.7),
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            );
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert_eq!(
                    view.interaction.time_selection.unwrap().anchor_frame,
                    replacement
                )
            });
            editor.update(&mut visual, |view, _| view.project_generation += 1);
            visual.simulate_click(
                at(0.9),
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            );
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert!(
                    view.normalized_time_selection().is_none(),
                    "old-document cursor cannot anchor a new range"
                );
                assert_eq!(
                    view.interaction.edit_cursor.unwrap().generation,
                    view.project_generation
                );
            });
        }
    }
}

#[gpui::test]
fn shift_click_without_cursor_places_one_and_clip_headers_keep_selection_precedence(
    cx: &mut TestAppContext,
) {
    let (project, source, target, clip) = audio_project();
    let before = project.snapshot();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let target_lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", target.value()).into_boxed_str(),
        ))
        .unwrap();
    let source_lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", source.value()).into_boxed_str(),
        ))
        .unwrap();
    let at = |lane: gpui::Bounds<gpui::Pixels>, fraction| {
        point(
            lane.origin.x + lane.size.width * fraction,
            lane.origin.y + lane.size.height * 0.75,
        )
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    assert!(editor.read_with(&visual, |view, _| view.interaction.edit_cursor.is_none()));
    visual.simulate_click(at(target_lane, 0.05), shift);
    visual.run_until_parked();
    let anchor = editor.read_with(&visual, |view, _| {
        assert!(view.normalized_time_selection().is_none());
        view.interaction.edit_cursor.unwrap().frame
    });
    visual.simulate_click(at(source_lane, 0.8), shift);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let range = view.normalized_time_selection().unwrap();
        assert_eq!(range.tracks(), [source, target]);
        assert_eq!(range.start(), anchor);
    });
    // Native repeated Shift-click may carry a double-click count. It extends the
    // range without entering double-click clip creation.
    let end = at(source_lane, 0.7);
    visual.simulate_event(gpui::MouseDownEvent {
        position: end,
        button: gpui::MouseButton::Left,
        click_count: 2,
        modifiers: shift,
        first_mouse: false,
    });
    visual.simulate_mouse_up(end, gpui::MouseButton::Left, shift);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.interaction.time_selection.unwrap().anchor_frame,
            anchor
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    let header = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(header.center(), shift);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_clip_ids(), vec![clip]);
        assert!(view.normalized_time_selection().is_none());
        assert!(
            view.interaction.time_selection_gesture.is_none()
                && view.interaction.time_range_move_gesture.is_none()
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn contiguous_time_range_drag_refuses_drops_intersecting_hidden_tracks(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, Command, Created, Editor, Project, TrackCommand};
    use std::sync::Arc;

    let mut doc = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let mut add = |name: &str| {
        let Created::Track(id) = doc
            .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
            .unwrap()
        else {
            panic!("track {name}");
        };
        id
    };
    let t0 = add("t0");
    let t1 = add("t1");
    let hidden_child = add("hidden");
    let t3 = add("t3");
    let Created::Track(group) = doc
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[hidden_child]).unwrap(),
            name: "grp".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    // Canonical order: [t0 (0), t1 (1), group (2), hidden_child (3), t3 (4)].
    for track in [t0, t1, hidden_child] {
        doc.execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    }

    let (handle, editor) =
        crate::editor::clip_drag_ui_test::editor_window(cx, doc.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(720.0)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // Fold `group` so `hidden_child` (index 3) is hidden while `t0`, `t1`, `group`, `t3` are visible.
    editor.update(&mut visual, |view, cx| {
        view.timeline_nav
            .arrangement_focus
            .projection
            .toggle_fold(group);
        view.interaction.time_selection = Some(super::TimeSelection {
            anchor_track: Some(t0),
            end_track: Some(t1),
            anchor_frame: 0,
            end_frame: 48_000,
        });
        view.interaction.time_selection_project_scope = false;
        cx.notify();
    });
    visual.run_until_parked();

    let (t1_lane, t3_lane) = editor.read_with(&visual, |view, _| {
        assert!(view.arrangement_track_visible(t0));
        assert!(view.arrangement_track_visible(t1));
        assert!(view.arrangement_track_visible(group));
        assert!(!view.arrangement_track_visible(hidden_child));
        assert!(view.arrangement_track_visible(t3));
        (
            view.timeline_caches.drag_lanes[&t1],
            view.timeline_caches.drag_lanes[&t3],
        )
    });

    // Grab the contiguous [t0, t1] selection on t1's top move rail (grab_track_offset = 1).
    let start_x = t1_lane.left + 12.0;
    let start_y = t1_lane.top + 4.0;
    editor.update(&mut visual, |view, _| {
        assert!(view.begin_time_range_move_gesture(start_x, start_y));
        // Dragging onto t3 (index 4) would map [t0, t1] -> [hidden_child (3), t3 (4)]: must refuse preview & drop!
        assert!(view.update_time_range_move_gesture(start_x + 40.0, t3_lane.top + 8.0, true));
        assert!(
            view.interaction
                .time_range_move_gesture
                .as_ref()
                .unwrap()
                .preview
                .is_none(),
            "contiguous time-range drag intersecting hidden track must clear preview"
        );
        assert!(view.finish_time_range_move_gesture());
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "dropping contiguous time-range onto hidden track must not enqueue an edit"
        );
    });

    // Horizontal drag staying on visible [t0, t1] still previews and commits cleanly.
    editor.update(&mut visual, |view, _| {
        assert!(view.begin_time_range_move_gesture(start_x, start_y));
        assert!(view.update_time_range_move_gesture(start_x + 80.0, start_y, true));
        assert!(
            view.interaction
                .time_range_move_gesture
                .as_ref()
                .unwrap()
                .preview
                .is_some(),
            "horizontal drag on visible [t0, t1] must keep a valid preview"
        );
        assert!(view.finish_time_range_move_gesture());
        assert!(view.test_probes.last_enqueued_edit.is_some());
    });
}
