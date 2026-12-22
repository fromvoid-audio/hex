use super::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use std::sync::Arc;

#[gpui::test]
fn track_switch_observation_paints_without_installing_project_and_rejects_stale_scope(
    cx: &mut TestAppContext,
) {
    use hex_session::service::{TrackSwitchState, TrackSwitchViewObservation};
    let (project, first, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (generation, revision) = editor.read_with(&visual, |view, _| {
        (
            view.project_generation,
            view.state.as_ref().unwrap().revision,
        )
    });
    let selector = Box::leak(format!("track-solo-{}", first.value()).into_boxed_str());
    let before = visual.rendered_background(selector);
    editor.update(&mut visual, |view, cx| {
        assert!(view.observe_track_switch_view(TrackSwitchViewObservation {
            project_generation: generation,
            first_previous_revision: revision,
            previous_revision: revision,
            revision: revision + 1,
            tracks: vec![TrackSwitchState {
                track: first,
                muted: false,
                soloed: true,
                solo_locked: false,
            }],
        }));
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(first)
                .unwrap()
                .soloed()
        );
        cx.notify();
    });
    visual.run_until_parked();
    let after = visual.rendered_background(selector);
    assert_ne!(before, after);
    editor.update(&mut visual, |view, cx| {
        let track = view.state.as_ref().unwrap().project.track(first).unwrap();
        assert_eq!(view.displayed_track_switches(track), (false, true, false));
        assert!(!view.observe_track_switch_view(TrackSwitchViewObservation {
            project_generation: generation + 1,
            first_previous_revision: revision,
            previous_revision: revision,
            revision: revision + 1,
            tracks: vec![TrackSwitchState {
                track: first,
                muted: false,
                soloed: false,
                solo_locked: false,
            }],
        }));
        let track = view.state.as_ref().unwrap().project.track(first).unwrap();
        assert_eq!(view.displayed_track_switches(track), (false, true, false));
        view.project_generation += 1;
        assert_eq!(view.displayed_track_switches(track), (false, false, false));
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.rendered_background(selector), before);
}

#[gpui::test]
fn coalesced_track_switch_view_requires_a_valid_contiguous_span(cx: &mut TestAppContext) {
    use hex_session::service::{TrackSwitchState, TrackSwitchViewObservation};
    let (project, track, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        let revision = view.state.as_ref().unwrap().revision;
        let make = |generation, first, previous| TrackSwitchViewObservation {
            project_generation: generation,
            first_previous_revision: first,
            previous_revision: previous,
            revision: previous + 1,
            tracks: vec![TrackSwitchState {
                track,
                muted: true,
                soloed: false,
                solo_locked: false,
            }],
        };
        let generation = view.project_generation;
        assert!(!view.observe_track_switch_view(make(generation, revision + 1, revision + 1)));
        assert!(!view.observe_track_switch_view(make(generation, revision + 2, revision + 1)));
        assert!(view.observe_track_switch_view(make(generation, revision, revision + 1)));
        let canonical = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert!(view.displayed_track_switches(canonical).0);
        view.project_generation += 1;
        assert!(!view.observe_track_switch_view(make(
            view.project_generation,
            revision + 2,
            revision + 2
        )));
        let canonical = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert!(!view.displayed_track_switches(canonical).0);
    });
}

#[gpui::test]
fn consecutive_switch_views_stay_visible_through_earlier_terminal(cx: &mut TestAppContext) {
    use gpui::AppContext;
    use hex_session::service::{Request, Service};
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    let next = |service: &Service| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                break event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "initial service event"
            );
            std::thread::yield_now();
        }
    };
    next(&service);
    service
        .submit(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let track = state.project.tracks()[0].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                super::EditorView::new(window, cx, service, Err("offline ui test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = Box::leak(format!("track-mute-{}", track.value()).into_boxed_str());
    let original = visual.rendered_background(selector);
    let mut events = Vec::new();
    for expected in [true, false] {
        editor.read_with(&visual, |view, _| {
            view.service
                .submit(Request::Edit(hex_project::Command::from(
                    hex_project::TrackCommand::ToggleMute(track),
                )))
                .unwrap()
        });
        let deadline = crate::test_wait::hang_deadline();
        let event = loop {
            if let Ok(event) = editor.read_with(&visual, |view, _| view.service.try_event()) {
                break event;
            }
            assert!(std::time::Instant::now() < deadline, "switch terminal");
            std::thread::yield_now();
        };
        let observation = editor.read_with(&visual, |view, _| {
            view.service.try_track_switch_view().unwrap()
        });
        editor.update(&mut visual, |view, cx| {
            assert!(view.observe_track_switch_view(observation));
            let canonical = view.state.as_ref().unwrap().project.track(track).unwrap();
            assert_eq!(view.displayed_track_switches(canonical).0, expected);
            cx.notify();
        });
        visual.run_until_parked();
        if expected {
            assert_ne!(visual.rendered_background(selector), original);
        } else {
            assert_eq!(visual.rendered_background(selector), original);
        }
        events.push(event);
    }
    let second = events.pop().unwrap();
    let first = events.pop().unwrap();
    editor.update(&mut visual, |view, cx| {
        view.receive(first);
        let canonical = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert!(!view.displayed_track_switches(canonical).0);
        assert!(view.diagnostics.track_switch_observation.is_some());
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.rendered_background(selector), original);
    editor.update(&mut visual, |view, cx| {
        view.receive(second);
        assert!(view.diagnostics.track_switch_observation.is_none());
        cx.notify();
    });
}

#[gpui::test]
fn track_headers_toggle_range_and_render_explicit_members_including_empty_tracks(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let (project, source, empty, clip) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let names = [source, empty]
        .map(|id| Box::leak(format!("track-name-{}", id.value()).into_boxed_str()) as &'static str);
    let first = visual.debug_bounds(names[0]).expect("source name").center();
    let last = visual.debug_bounds(names[1]).expect("empty name").center();
    visual.simulate_click(first, Modifiers::default());
    visual.simulate_click(
        last,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.selected_track_ids(), [source, empty])
    });
    for id in [source, empty] {
        let name = Box::leak(format!("track-name-{}", id.value()).into_boxed_str());
        let marker = visual
            .debug_bounds(Box::leak(
                format!("selected-track-marker-{}", id.value()).into_boxed_str(),
            ))
            .expect("selected member has a compact inset");
        let name_bounds = visual.debug_bounds(name).unwrap();
        assert!(name_bounds.contains(&marker.center()));
        assert_eq!(marker.size.width, gpui::px(4.5));
        assert_eq!(marker.size.height, gpui::px(15.0));
        assert!(
            visual
                .rendered_border(name)
                .is_none_or(|(_, widths, _)| widths == Default::default())
        );
    }
    visual.simulate_click(
        first,
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert_eq!(view.selected_track_ids(), [empty]));
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("selected-track-marker-{}", source.value()).into_boxed_str()
            ))
            .is_none()
    );
    visual.simulate_click(
        last,
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(view.selected_track_ids().is_empty()));
    for id in [source, empty] {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("selected-track-marker-{}", id.value()).into_boxed_str()
                ))
                .is_none()
        );
    }
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("selected-track-marker-{}", source.value()).into_boxed_str()
            ))
            .is_some()
    );
    editor.read_with(cx, |view, _| {
        assert_eq!(view.selected_track_ids(), [source]);
        assert_eq!(
            view.status, "track selected",
            "keyboard selection updates member-count feedback"
        );
    });
    visual.simulate_click(last, Modifiers::default());
    let clip_bounds = visual
        .debug_bounds(Box::leak(
            format!("clip-drag-surface-{}", clip.value()).into_boxed_str(),
        ))
        .expect("audio clip");
    visual.simulate_click(clip_bounds.center(), Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.selected_track_ids(),
            [source],
            "a clip click selects its unselected canonical owner"
        );
    });
    visual.simulate_click(first, Modifiers::default());
    editor.update(cx, |view, _| {
        view.interaction.time_selection_project_scope = true;
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(source),
            end_track: Some(empty),
            anchor_frame: 0,
            end_frame: 48_000,
        });
        assert_eq!(
            view.selected_track_ids(),
            [source],
            "time-highlight tracks are not selected source members"
        );
    });
}

#[gpui::test]
fn explicit_track_members_survive_insertions_and_prune_removed_ids(cx: &mut TestAppContext) {
    let (project, source, empty, _) = audio_project();
    let (_handle, editor) = editor_window(cx, project.clone(), Arc::default());
    editor.update(cx, |view, _| {
        assert!(view.tracks.selection.select(&project, source, false, false));
        assert!(view.tracks.selection.select(&project, empty, false, true));
        let mut model = hex_project::Editor::new(project, 8).expect("history");
        let hex_project::Created::Track(new) = model
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "new".into() },
            ))
            .expect("insert")
        else {
            panic!("track");
        };
        view.tracks.selection.reconcile(model.project());
        assert_eq!(
            view.tracks.selection.ordered(model.project()),
            [source, empty]
        );
        assert!(!view.tracks.selection.contains(new));
        model
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::RemoveTrack(source),
            ))
            .expect("remove");
        view.tracks.selection.reconcile(model.project());
        assert_eq!(view.tracks.selection.ordered(model.project()), [empty]);
        assert!(model.undo());
        view.tracks.selection.reconcile(model.project());
        assert_eq!(
            view.tracks.selection.ordered(model.project()),
            [empty],
            "Undo does not invent explicit membership for a removed ID"
        );
    });
}

#[gpui::test]
fn export_sources_use_explicit_ids_and_names_not_time_scope_or_focused_track(
    cx: &mut TestAppContext,
) {
    let (project, source, empty, _) = audio_project();
    let mut model = hex_project::Editor::new(project, 8).expect("history");
    let hex_project::Created::Track(third) = model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "Unselected Case".into(),
            },
        ))
        .expect("third")
    else {
        panic!("track");
    };
    let (_handle, editor) = editor_window(cx, model.project().clone(), Arc::default());
    editor.update(cx, |view, _| {
        assert!(
            view.tracks
                .selection
                .select(model.project(), source, false, false)
        );
        assert!(
            view.tracks
                .selection
                .select(model.project(), empty, false, true)
        );
        view.selected_track = Some(third);
        view.interaction.time_selection_project_scope = true;
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(source),
            end_track: Some(third),
            anchor_frame: 0,
            end_frame: 48_000,
        });
        let stems = view.selected_export_tracks();
        assert_eq!(stems.len(), 2);
        assert_eq!(stems[0].id, hex_engine::OutputCaptureId::Track(source));
        assert_eq!(stems[1].id, hex_engine::OutputCaptureId::Track(empty));
        assert_eq!(
            stems[0].name,
            model.project().track(source).expect("source").name()
        );
        assert_eq!(
            stems[1].name,
            model.project().track(empty).expect("empty").name()
        );
        assert!(
            !stems
                .iter()
                .any(|stem| stem.id == hex_engine::OutputCaptureId::Track(third))
        );
        assert!(
            view.tracks
                .selection
                .select(model.project(), source, false, true)
        );
        assert!(
            view.tracks
                .selection
                .select(model.project(), empty, false, true)
        );
        assert!(
            view.selected_export_tracks().is_empty(),
            "zero explicit members never fall back to a focused or time-highlight track"
        );
    });
}

#[gpui::test]
fn selected_track_lanes_fill_bounds_only_for_explicit_members(cx: &mut TestAppContext) {
    let (project, source, empty, _) = audio_project();
    let before = project.snapshot();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = |prefix: &str, id: hex_project::TrackId| {
        Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str()) as &'static str
    };
    let names = [source, empty].map(|id| {
        visual
            .debug_bounds(selector("track-name", id))
            .unwrap()
            .center()
    });
    for id in [source, empty] {
        assert!(
            visual
                .debug_bounds(selector("selected-track-lane", id))
                .is_none()
        );
    }
    for (position, modifiers, selected) in [
        (names[0], Modifiers::default(), vec![source]),
        (
            names[1],
            Modifiers {
                shift: true,
                ..Default::default()
            },
            vec![source, empty],
        ),
        (
            names[0],
            Modifiers {
                platform: true,
                ..Default::default()
            },
            vec![empty],
        ),
        (
            names[1],
            Modifiers {
                platform: true,
                ..Default::default()
            },
            vec![],
        ),
    ] {
        visual.simulate_click(position, modifiers);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track_ids(), selected);
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        });
        for id in [source, empty] {
            let active = selected.contains(&id);
            let tint = selector("selected-track-lane", id);
            assert_eq!(visual.debug_bounds(tint).is_some(), active);
            for edge in ["selected-track-lane-top", "selected-track-lane-bottom"] {
                assert!(visual.debug_bounds(selector(edge, id)).is_none());
            }
            if active {
                assert!(visual.rendered_background(tint).is_some());
                assert_eq!(
                    visual.debug_bounds(tint),
                    visual.debug_bounds(selector("arrangement-lane", id))
                );
            }
        }
    }
}

#[gpui::test]
fn selected_lane_palette_and_paint_order_preserve_clip_fill_and_outer_selection_stroke(
    cx: &mut TestAppContext,
) {
    use crate::theme;
    let (project, source, _, clip) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let name = Box::leak(format!("track-name-{}", source.value()).into_boxed_str());
    let at = visual.debug_bounds(name).unwrap().center();
    visual.simulate_click(at, Modifiers::default());
    let clip_name = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
    let at = visual.debug_bounds(clip_name).unwrap().center();
    visual.simulate_click(at, Modifiers::default());
    let tint = Box::leak(format!("selected-track-lane-{}", source.value()).into_boxed_str());
    let clip_visual = Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
    for (palette, expected_tint) in [
        (hex_preferences::ThemePreferences::default(), 0xa4ccd7),
        (
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(240, 240, 240),
                text: hex_preferences::RgbColor::new(16, 16, 16),
                primary: hex_preferences::RgbColor::new(166, 65, 47),
                secondary: hex_preferences::RgbColor::new(40, 88, 170),
                ..hex_preferences::ThemePreferences::default()
            },
            0x2858aa,
        ),
    ] {
        visual.update(|_, cx| theme::apply_preferences_in(cx, palette));
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            visual.rendered_background(tint),
            Some(gpui::Hsla::from(gpui::rgb(0xf1f5f6)).alpha(0.08).into())
        );
        let fill = editor.read_with(&visual, |v, cx| {
            let p = &v.state.as_ref().unwrap().project;
            theme::arrangement_clip_body_fill(
                theme::clip_fill(
                    cx,
                    p.track(source).unwrap().color(),
                    p.clip(clip).unwrap().flavor(),
                    false,
                ),
                true,
            )
        });
        assert_eq!(
            visual.rendered_background(clip_visual),
            Some(gpui::rgb(fill).into())
        );
        assert_eq!(
            visual.rendered_border(clip_visual).unwrap().0,
            gpui::Hsla::from(gpui::rgb(theme::color_in(
                &visual,
                theme::PaletteRole::Primary,
            )))
        );
        let wash = Box::leak(format!("selected-track-wash-{}", source.value()).into_boxed_str());
        let header =
            Box::leak(format!("selected-track-header-wash-{}", source.value()).into_boxed_str());
        assert_eq!(visual.debug_bounds(wash), visual.debug_bounds(tint));
        assert_eq!(
            visual.rendered_background(header),
            Some(
                gpui::Hsla::from(gpui::rgb(expected_tint))
                    .alpha(0.23)
                    .into()
            )
        );
        // The scene probe groups all quads with the same bounds. The row
        // tint and wash bracket the clip at exactly the same geometry.
        let row_layers = visual.rendered_quad_paint_layers(tint, false);
        let clip_layers = visual.rendered_quad_paint_layers(clip_visual, false);
        assert!(row_layers.len() >= 2 && !clip_layers.is_empty());
        assert!(
            row_layers.iter().map(|x| x.0).max().unwrap()
                > clip_layers.iter().map(|x| x.0).max().unwrap()
        );
        assert!(
            row_layers.iter().map(|x| x.0).min().unwrap()
                < clip_layers.iter().map(|x| x.0).min().unwrap()
        );
    }
}

#[gpui::test]
fn removed_track_retires_selected_lane_paint_after_actual_worker_completion(
    cx: &mut TestAppContext,
) {
    use super::drag::group_drag_ui_test::{fixture, pump};
    use hex_session::service::Request;
    let (_files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let source = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0].id()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "empty".into()
            }
        ))))
    });
    pump(&editor, &mut visual);
    let empty = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[1].id()
    });
    for (id, shift) in [(source, false), (empty, true)] {
        let name = Box::leak(format!("track-name-{}", id.value()).into_boxed_str());
        let at = visual.debug_bounds(name).unwrap().center();
        visual.simulate_click(
            at,
            Modifiers {
                shift,
                ..Default::default()
            },
        );
    }
    visual.run_until_parked();
    let source_tint = Box::leak(format!("selected-track-lane-{}", source.value()).into_boxed_str());
    let empty_tint = Box::leak(format!("selected-track-lane-{}", empty.value()).into_boxed_str());
    assert!(
        visual.rendered_background(source_tint).is_some()
            && visual.rendered_background(empty_tint).is_some()
    );
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::RemoveTrack(source)
        ))))
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();
    assert!(visual.debug_bounds(source_tint).is_none());
    assert!(visual.rendered_background(empty_tint).is_some());
    editor.read_with(&visual, |v, _| assert_eq!(v.selected_track_ids(), [empty]));
}

#[gpui::test]
fn empty_lane_click_moves_header_and_lane_highlight_with_active_track(cx: &mut TestAppContext) {
    use gpui::{MouseButton, point};
    let (project, source, empty, _) = audio_project();
    let before = project.snapshot();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = |prefix: &str, id: hex_project::TrackId| {
        Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str()) as &'static str
    };
    for (previous, target, modifiers) in [
        (source, empty, Modifiers::default()),
        (
            empty,
            source,
            Modifiers {
                platform: true,
                ..Default::default()
            },
        ),
        (
            source,
            empty,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
    ] {
        let header = visual
            .debug_bounds(selector("track-name", previous))
            .unwrap();
        visual.simulate_click(header.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track_ids(), [previous])
        });
        let lane = visual
            .debug_bounds(selector("arrangement-lane", target))
            .unwrap();
        let position = point(
            lane.left() + lane.size.width * if modifiers.shift { 0.8 } else { 0.7 },
            lane.center().y,
        );
        visual.simulate_mouse_down(position, MouseButton::Left, modifiers);
        visual.run_until_parked();
        let selected = if modifiers.shift {
            vec![source, empty]
        } else {
            vec![target]
        };
        for released in [false, true] {
            if released {
                visual.simulate_mouse_up(position, MouseButton::Left, modifiers);
                visual.run_until_parked();
            }
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.selected_track, Some(target));
                assert_eq!(view.selected_track_ids(), selected);
                assert_eq!(
                    view.cursor_position(),
                    0,
                    "lane selection does not seek playback"
                );
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
                if !modifiers.shift {
                    assert_eq!(view.interaction.edit_cursor.unwrap().track, Some(target));
                }
            });
            for id in [source, empty] {
                let name = selector("selected-track-lane", id);
                assert_eq!(visual.debug_bounds(name).is_some(), selected.contains(&id));
                if selected.contains(&id) {
                    assert!(
                        visual.rendered_background(name).is_some(),
                        "completed lane paint"
                    );
                }
                for prefix in [
                    "selected-track",
                    "selected-track-lane-top",
                    "selected-track-lane-bottom",
                ] {
                    assert!(visual.debug_bounds(selector(prefix, id)).is_none());
                }
            }
        }
    }
}

#[gpui::test]
fn track_switch_clicks_paint_before_the_terminal_and_solo_preserves_selection(
    cx: &mut TestAppContext,
) {
    use gpui::AppContext;
    use hex_project::{Command, TrackId};
    use hex_session::service::{Event, Request, Service};
    fn next(service: &Service) -> Event {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "next: hang guard expired"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fn flush(editor: &gpui::Entity<super::EditorView>, cx: &mut TestAppContext) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            editor.update(cx, |view, cx| {
                view.tick(cx);
                cx.notify();
            });
            if editor.read_with(cx, |view, _| {
                view.worker_requests_pending == 0 && view.pending_requests.is_empty()
            }) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "flush: hang guard expired"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fn observe_switch(editor: &gpui::Entity<super::EditorView>, visual: &mut VisualTestContext) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            let observed = editor.update(&mut *visual, |view, cx| {
                if let Ok(observation) = view.service.try_track_switch_view() {
                    let accepted = view.observe_track_switch_view(observation);
                    cx.notify();
                    accepted
                } else {
                    false
                }
            });
            if observed {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "track switch observation missing"
            );
            std::thread::yield_now();
        }
    }
    let files = super::test_environment::Environment::new().unwrap();
    let mut log = hex_diagnostics::SessionLog::start(files.root().join("logs")).unwrap();
    cx.update(|cx| {
        super::bind_editor_keys(cx);
        crate::diagnostics::install_session_log(cx, Ok(log.handle()));
        crate::diagnostics::install_action_diagnostics(cx, true);
    });
    let service = Service::new(48_000, 16, 64).unwrap();
    let _ = next(&service);
    let mut state = None;
    for name in ["first", "outside", "last"] {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() },
            )))
            .unwrap();
        state = Some(next(&service).state);
    }
    let state = state.unwrap();
    let tracks: Vec<TrackId> = state
        .project
        .tracks()
        .iter()
        .map(|track| track.id())
        .collect();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = window.replace_root(cx, |window, cx| {
                super::EditorView::new(window, cx, service, Err("offline solo test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.selected_track = Some(tracks[0]);
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = |visual: &mut VisualTestContext, prefix: &str, track: TrackId| {
        visual
            .debug_bounds(Box::leak(
                format!("{prefix}-{}", track.value()).into_boxed_str(),
            ))
            .unwrap()
    };
    let first = bounds(&mut visual, "track-name", tracks[0]).center();
    visual.simulate_click(first, Modifiers::default());
    let last = bounds(&mut visual, "track-name", tracks[2]).center();
    visual.simulate_click(
        last,
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    let check = |expected: [bool; 3], cx: &TestAppContext| {
        editor.read_with(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(
                tracks
                    .iter()
                    .map(|id| state.project.track(*id).unwrap().soloed())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                view.selected_track_ids(),
                [tracks[0], tracks[2]],
                "solo preserves explicit selection"
            );
        })
    };
    let revision = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().revision);
    let solo = bounds(&mut visual, "track-solo", tracks[0]);
    visual.simulate_click(solo.center(), Modifiers::default());
    observe_switch(&editor, &mut visual);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        for id in [tracks[0], tracks[2]] {
            assert_eq!(
                view.displayed_track_switches(state.project.track(id).unwrap()),
                (false, true, false)
            );
        }
        assert_eq!(state.revision, revision);
    });
    log.handle().record("before first solo terminal").unwrap();
    flush(&editor, cx);
    check([true, false, true], cx);
    editor.read_with(cx, |view, _| {
        assert!(view.diagnostics.track_switch_observation.is_none())
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision + 1)
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    flush(&editor, cx);
    check([false; 3], cx);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    flush(&editor, cx);
    check([true, false, true], cx);
    visual.simulate_keystrokes("s");
    flush(&editor, cx);
    check([false; 3], cx);
    visual.run_until_parked();
    let outside = bounds(&mut visual, "track-solo", tracks[1]);
    visual.simulate_click(outside.center(), Modifiers::default());
    flush(&editor, cx);
    check([false, true, false], cx);
    visual.run_until_parked();
    let solo = bounds(&mut visual, "track-solo", tracks[0]);
    visual.simulate_click(
        solo.center(),
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    flush(&editor, cx);
    check([true; 3], cx);
    for (mode, prefix, muted) in [
        (super::EditorMode::Arrangement, "track-mute", true),
        (super::EditorMode::Session, "console-track-mute", false),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.set_mode(mode);
            cx.notify();
        });
        visual.run_until_parked();
        let selector = Box::leak(format!("{prefix}-{}", tracks[0].value()).into_boxed_str());
        let before = visual
            .rendered_background(selector)
            .expect("track activator paints");
        let hit = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(hit, Modifiers::default());
        visual.simulate_mouse_move(
            gpui::point(gpui::px(-1.0), gpui::px(-1.0)),
            None,
            Modifiers::default(),
        );
        observe_switch(&editor, &mut visual);
        visual.run_until_parked();
        let after = visual.rendered_background(selector).unwrap();
        let (background, _) = super::track_gain::activator_colors(&visual, !muted);
        assert_eq!(after, gpui::rgb(background).into());
        assert_ne!(before, after);
        editor.read_with(&visual, |view, _| {
            let track = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(tracks[0])
                .unwrap();
            assert_eq!(track.muted(), !muted, "terminal has not been installed");
            assert_eq!(view.displayed_track_switches(track), (muted, true, false));
        });
        if mode == super::EditorMode::Arrangement {
            log.handle().record("before first mute terminal").unwrap();
        }
        flush(&editor, cx);
        visual.run_until_parked();
        assert_eq!(visual.rendered_background(selector), Some(after));
        editor.read_with(&visual, |view, _| {
            assert!(view.diagnostics.track_switch_observation.is_none())
        });
    }
    // Repaint a real value transition after disabling the optional observer.
    editor.update(&mut visual, |view, cx| {
        view.set_mode(super::EditorMode::Arrangement);
        cx.notify();
    });
    visual.run_until_parked();
    cx.update(|cx| crate::diagnostics::install_action_diagnostics(cx, false));
    log.handle().record("paint diagnostics disabled").unwrap();
    let mute_button = bounds(&mut visual, "track-mute", tracks[0]);
    visual.simulate_click(mute_button.center(), Modifiers::default());
    flush(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(tracks[0])
                .unwrap()
                .muted()
        );
    });
    log.shutdown().unwrap();
    let records = std::fs::read_to_string(log.path()).unwrap();
    let generation = editor.read_with(cx, |view, _| view.project_generation);
    let before_solo = records.split_once("before first solo terminal").unwrap().0;
    for track in [tracks[0], tracks[2]] {
        let record = format!(
            "stage=track_switch_painted generation={generation} revision={} track={} switch=solo value=true",
            revision + 1,
            track.value()
        );
        assert_eq!(
            before_solo.matches(&record).count(),
            1,
            "first visible solo paint"
        );
        assert_eq!(
            records.matches(&record).count(),
            1,
            "unchanged canonical repaint"
        );
    }
    let disabled = records.split_once("paint diagnostics disabled").unwrap().1;
    assert!(!disabled.contains("stage=track_switch_painted"));
    let before_mute = records.split_once("before first mute terminal").unwrap().0;
    let mute = format!("track={} switch=mute value=true", tracks[0].value());
    assert_eq!(
        before_mute.matches(&mute).count(),
        1,
        "first visible mute paint"
    );
}

#[gpui::test]
fn cmd_a_on_selected_track_header_selects_all_visible_headers_in_both_views(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let (project, source, second, clip) = audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    let hex_project::Created::Track(third) = model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "third".into(),
            },
        ))
        .unwrap()
    else {
        panic!("expected third track");
    };
    let project = model.project().clone();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let name_center = |visual: &mut VisualTestContext, id: hex_project::TrackId| {
        visual
            .debug_bounds(Box::leak(
                format!("track-name-{}", id.value()).into_boxed_str(),
            ))
            .expect("track name bounds")
            .center()
    };

    // 1. Arrangement view: clicking a track header and pressing cmd-a selects all track headers,
    // keeps the focused track header primary, and paints selection markers on every track.
    let second_pos = name_center(&mut visual, second);
    visual.simulate_click(second_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [second]);
    });
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [source, second, third]);
        assert_eq!(view.selected_track(), Some(second));
        assert_eq!(view.status, "3 tracks selected");
    });
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| {
            assert!(
                view.track_header_focused(window),
                "cmd-a must keep track header focus for follow-up header shortcuts"
            );
        });
    });
    for id in [source, second, third] {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("selected-track-marker-{}", id.value()).into_boxed_str(),
                ))
                .is_some(),
            "selected marker must render on track {}",
            id.value()
        );
    }

    // 2. Non-header focus (clicking a clip on the timeline): cmd-a must not select all tracks.
    visual.simulate_click(second_pos, Modifiers::default());
    let clip_pos = visual
        .debug_bounds(Box::leak(
            format!("clip-drag-surface-{}", clip.value()).into_boxed_str(),
        ))
        .expect("clip bounds")
        .center();
    visual.simulate_click(clip_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [source]);
    });
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.selected_track_ids(),
            [source],
            "cmd-a outside track header focus must not select all track headers"
        );
    });

    // 3. Inline track rename: cmd-a must select rename text, not all tracks.
    let source_pos = name_center(&mut visual, source);
    visual.simulate_click(source_pos, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.name.is_editing());
        assert_eq!(
            view.selected_track_ids(),
            [source],
            "cmd-a while renaming must not select other track headers"
        );
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 4. Nested numeric control inside a track header: cmd-a must select numeric text, not tracks.
    if let Some(gain_bounds) = visual.debug_bounds(Box::leak(
        format!("track-gain-{}-value", source.value()).into_boxed_str(),
    )) {
        visual.simulate_click(gain_bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("cmd-a");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.selected_track_ids(),
                [source],
                "cmd-a inside a header numeric control must not select other track headers"
            );
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
    }

    // 5. Deselected track header: cmd-a must not select tracks when none is selected.
    visual.simulate_click(source_pos, Modifiers::default());
    visual.simulate_click(
        source_pos,
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.selected_track_ids().is_empty());
    });
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.selected_track_ids().is_empty(),
            "cmd-a with no selected track header must not select tracks"
        );
    });

    // 6. Console / Session view: clicking a console track header + cmd-a selects all headers.
    editor.update(&mut visual, |view, cx| {
        view.set_mode(super::EditorMode::Session);
        cx.notify();
    });
    visual.run_until_parked();
    let console_header = visual
        .debug_bounds(Box::leak(
            format!("session-track-{}", second.value()).into_boxed_str(),
        ))
        .expect("console track header")
        .center();
    visual.simulate_click(console_header, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [second]);
    });
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [source, second, third]);
        assert_eq!(view.selected_track(), Some(second));
        assert_eq!(view.status, "3 tracks selected");
    });
    for id in [source, second, third] {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("selected-console-track-{}", id.value()).into_boxed_str(),
                ))
                .is_some(),
            "console track {} must render selected outline",
            id.value()
        );
    }
}

#[gpui::test]
fn cmd_a_on_selected_track_header_excludes_hidden_folded_group_children(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let (project, child, sibling, _) = audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    let group_members = hex_project::TrackSelectionIds::new(&[child]).unwrap();
    let hex_project::Created::Track(group) = model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::GroupTracks {
                name: "group".into(),
                tracks: group_members,
            },
        ))
        .unwrap()
    else {
        panic!("expected group track");
    };
    let project = model.project().clone();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        view.timeline_nav
            .arrangement_focus
            .projection
            .toggle_fold(group);
        view.reconcile_arrangement_focus();
        cx.notify();
    });
    visual.run_until_parked();

    let sibling_pos = visual
        .debug_bounds(Box::leak(
            format!("track-name-{}", sibling.value()).into_boxed_str(),
        ))
        .expect("sibling header")
        .center();
    visual.simulate_click(sibling_pos, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.selected_track_ids(),
            [group, sibling],
            "cmd-a must select only visible track headers and skip hidden folded children"
        );
    });
}

#[gpui::test]
fn mute_button_affects_all_selected_tracks_in_both_views_and_respects_unselected_click(
    cx: &mut TestAppContext,
) {
    use gpui::AppContext;
    use hex_session::service::Service;
    cx.update(super::bind_editor_keys);
    let service = Service::new(48_000, 16, 0).unwrap();
    let deadline = || crate::test_wait::hang_deadline();
    let recv = |service: &Service| {
        let until = deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(std::time::Instant::now() < until, "service event timeout");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    let mut state = recv(&service).state;
    for name in ["one", "two", "three"] {
        service
            .submit(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }),
            ))
            .unwrap();
        state = recv(&service).state;
    }
    let tracks: Vec<_> = state.project.tracks().iter().map(|t| t.id()).collect();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                super::EditorView::new(window, cx, service, Err("offline".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let flush = |editor: &gpui::Entity<super::EditorView>, visual: &mut VisualTestContext| {
        let until = deadline();
        loop {
            let done = editor.update(&mut *visual, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
                !view.edit_pending()
            });
            if done {
                visual.run_until_parked();
                return;
            }
            assert!(std::time::Instant::now() < until, "editor flush timeout");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    let muted_states = |editor: &gpui::Entity<super::EditorView>, visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            tracks
                .iter()
                .map(|id| project.track(*id).unwrap().muted())
                .collect::<Vec<_>>()
        })
    };
    let click_selector = |visual: &mut VisualTestContext,
                          prefix: &str,
                          id: hex_project::TrackId,
                          mods: Modifiers| {
        let pos = visual
            .debug_bounds(Box::leak(
                format!("{prefix}-{}", id.value()).into_boxed_str(),
            ))
            .expect("selector bounds")
            .center();
        visual.simulate_click(pos, mods);
        visual.run_until_parked();
    };

    // Select tracks[0] and tracks[2] (leaving tracks[1] unselected).
    click_selector(&mut visual, "track-name", tracks[0], Modifiers::default());
    click_selector(
        &mut visual,
        "track-name",
        tracks[2],
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [tracks[0], tracks[2]]);
    });

    // Arrangement: clicking a selected track's mute button mutes all selected tracks,
    // preserving selection and leaving unselected tracks untouched.
    click_selector(&mut visual, "track-mute", tracks[0], Modifiers::default());
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, false, true]);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [tracks[0], tracks[2]]);
    });

    // Clicking an unselected track's mute button affects only that track.
    click_selector(&mut visual, "track-mute", tracks[1], Modifiers::default());
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, true, true]);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [tracks[0], tracks[2]]);
    });

    // Console: clicking a selected track's mute button unmutes all selected tracks together.
    editor.update(&mut visual, |view, cx| {
        view.set_mode(super::EditorMode::Session);
        cx.notify();
    });
    visual.run_until_parked();
    click_selector(
        &mut visual,
        "console-track-mute",
        tracks[2],
        Modifiers::default(),
    );
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [false, true, false]);

    // Single Undo restores all selected tracks' mute states together.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Undo));
    });
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, true, true]);
}

#[gpui::test]
fn backslash_toggles_mute_on_selected_tracks_and_focused_return_except_in_text_inputs(
    cx: &mut TestAppContext,
) {
    use gpui::AppContext as _;
    cx.update(super::bind_editor_keys);
    let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
    let recv = |service: &hex_session::service::Service| {
        let until = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(std::time::Instant::now() < until, "service timeout");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    recv(&service);
    let mut tracks = Vec::new();
    for name in ["first", "second", "third"] {
        service
            .submit(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }),
            ))
            .unwrap();
        let event = recv(&service);
        tracks.push(event.state.project.tracks().last().unwrap().id());
    }
    service
        .submit(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "reverb".into(),
            }),
        ))
        .unwrap();
    let event = recv(&service);
    let return_id = event.state.project.return_tracks().last().unwrap().id();

    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = window.replace_root(cx, |window, cx| {
                super::EditorView::new(window, cx, service, Err("offline".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                view.selected_track = Some(tracks[0]);
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(720.0)));
    visual.run_until_parked();

    let flush = |editor: &gpui::Entity<super::EditorView>, visual: &mut VisualTestContext| {
        let until = crate::test_wait::hang_deadline();
        loop {
            let done = editor.update(&mut *visual, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
                view.worker_requests_pending == 0 && view.pending_requests.is_empty()
            });
            if done {
                visual.run_until_parked();
                return;
            }
            assert!(std::time::Instant::now() < until, "editor flush timeout");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    let muted_states = |editor: &gpui::Entity<super::EditorView>, visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            tracks
                .iter()
                .map(|id| project.track(*id).unwrap().muted())
                .collect::<Vec<_>>()
        })
    };
    let return_muted = |editor: &gpui::Entity<super::EditorView>, visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .return_tracks()
                .iter()
                .find(|r| r.id() == return_id)
                .unwrap()
                .muted()
        })
    };

    // 1. Single selected track: `\` mutes and unmutes it.
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, false, false]);
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [false, false, false]);

    // 2. Multi-selected tracks: `\` mutes and unmutes all selected tracks together.
    let click_track =
        |visual: &mut VisualTestContext, id: hex_project::TrackId, mods: Modifiers| {
            let pos = visual
                .debug_bounds(Box::leak(
                    format!("track-name-{}", id.value()).into_boxed_str(),
                ))
                .expect("track name bounds")
                .center();
            visual.simulate_click(pos, mods);
            visual.run_until_parked();
        };
    click_track(&mut visual, tracks[0], Modifiers::default());
    click_track(
        &mut visual,
        tracks[2],
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [tracks[0], tracks[2]]);
    });
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, false, true]);

    // Console view also honors `\` for selected tracks.
    editor.update(&mut visual, |view, cx| {
        view.set_mode(super::EditorMode::Session);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [false, false, false]);

    // Single Undo restores both selected tracks' mute states.
    visual.simulate_keystrokes("cmd-z");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, false, true]);

    // 3. Focused Return track: `\` mutes/unmutes the Return without touching ordinary tracks.
    editor.update(&mut visual, |view, cx| {
        view.session_grid.focused_return = Some(return_id);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert!(return_muted(&editor, &visual));
    assert_eq!(muted_states(&editor, &visual), [true, false, true]);
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert!(!return_muted(&editor, &visual));

    // Both requests leave before the editor can install either reply.
    editor.update(&mut visual, |view, _| {
        view.toggle_selected_tracks_mute();
        view.toggle_selected_tracks_mute();
    });
    flush(&editor, &mut visual);
    assert!(!return_muted(&editor, &visual));
    visual.simulate_keystrokes("cmd-z");
    flush(&editor, &mut visual);
    assert!(return_muted(&editor, &visual));
    visual.simulate_keystrokes("cmd-shift-z");
    flush(&editor, &mut visual);
    assert!(!return_muted(&editor, &visual));

    // 4. Text input guard: typing `\` while renaming a track does not change mute state.
    editor.update(&mut visual, |view, cx| {
        view.session_grid.focused_return = None;
        view.set_mode(super::EditorMode::Arrangement);
        cx.notify();
    });
    visual.run_until_parked();
    let (generation, revision) = editor.read_with(&visual, |view, _| {
        (
            view.project_generation,
            view.state.as_ref().unwrap().revision,
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.begin_captured_name(
                super::track_name::Target::Track(tracks[0]),
                generation,
                revision,
                window,
                cx,
            );
            assert!(view.tracks.name.is_editing());
            cx.notify();
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    assert_eq!(muted_states(&editor, &visual), [true, false, true]);
}
