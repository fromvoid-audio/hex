//! Real pointer scenes across a held, genuine Service response.
use super::*;
use crate::editor::test_environment::Environment;
use gpui::{AppContext, Entity, Modifiers, TestAppContext, VisualTestContext, point, size};
use hex_project::Command;
use hex_session::service::{Event, Request, Service};
use std::{sync::Arc, time::Instant};

fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let ready = editor.update(&mut *visual, |v, cx| {
            if v.tick(cx) {
                cx.notify();
            }
            v.state.is_some() && !v.edit_pending()
        });
        visual.run_until_parked();
        if ready {
            return;
        }
        assert!(Instant::now() < deadline, "actual Service completion");
        std::thread::yield_now();
    }
}
fn fixture(
    cx: &mut TestAppContext,
    old: LoopRegion,
) -> (Arc<Environment>, Entity<EditorView>, VisualTestContext) {
    cx.update(crate::editor::bind_editor_keys);
    let environment = Environment::new().unwrap();
    std::fs::create_dir_all(environment.root().join("samples")).unwrap();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 4_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1400.), px(800.)));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "source".into()
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            length: 384_000,
        });
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: old.start(),
                end: old.end(),
                enabled: old.enabled()
            }
        ))));
        cx.notify();
    });
    pump(&editor, &mut visual);
    (environment, editor, visual)
}
fn toggle_fixture(
    cx: &mut TestAppContext,
    old: LoopRegion,
) -> (Arc<Environment>, Entity<EditorView>, VisualTestContext) {
    #[cfg(target_os = "macos")]
    {
        cx.use_native_text_system().expect("native text shaping");
        cx.update(|cx| theme::load_fonts(cx).expect("bundled ioskeley mono"));
    }
    fixture(cx, old)
}

fn rail_point(visual: &mut VisualTestContext, fraction: f32) -> gpui::Point<gpui::Pixels> {
    let rail = visual.debug_bounds("arrangement-loop-rail").unwrap();
    point(rail.left() + rail.size.width * fraction, rail.center().y)
}
fn hold_real_response(editor: &Entity<EditorView>, visual: &mut VisualTestContext) -> Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if let Some(event) = editor.update(&mut *visual, |v, _| v.service.try_event().ok()) {
            return event;
        }
        assert!(Instant::now() < deadline, "real worker response");
        std::thread::yield_now();
    }
}
fn painted_range(visual: &mut VisualTestContext) -> Bounds<gpui::Pixels> {
    let bounds = visual
        .debug_bounds("loop-rail-range")
        .expect("rendered loop geometry");
    assert!(
        !visual
            .rendered_quad_paint_layers("loop-rail-range", false)
            .is_empty(),
        "completed scene must contain the actual filled range quad"
    );
    bounds
}
fn assert_loop_paint(
    visual: &mut VisualTestContext,
    enabled: Option<bool>,
    hovered: bool,
    message: &str,
) {
    let expected_fill: Option<gpui::Background> = enabled.map(|enabled| {
        theme::scope_bar_fill(&*visual, enabled, hovered)
            .hsla()
            .into()
    });
    assert_eq!(
        visual.rendered_background("loop-rail-range"),
        expected_fill,
        "{message}"
    );
    if enabled.is_some() {
        let _ = painted_range(visual);
    } else {
        assert!(
            visual.debug_bounds("loop-rail-range").is_none(),
            "{message}"
        );
        assert!(
            visual.debug_bounds("loop-guide-start").is_none(),
            "{message}"
        );
        assert!(visual.debug_bounds("loop-guide-end").is_none(), "{message}");
    }
    #[cfg(target_os = "macos")]
    {
        let button_role = if enabled == Some(true) {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        };
        let button_colors = visual.rendered_monochrome_colors("transport-loop-toggle");
        assert!(
            button_colors.contains(&rgb(theme::color_in(&*visual, button_role)).into()),
            "{message}: toolbar glyph colors {button_colors:?}"
        );
    }
}
fn painted_guides(visual: &mut VisualTestContext) -> [Bounds<gpui::Pixels>; 2] {
    ["loop-guide-start", "loop-guide-end"].map(|name| {
        let bounds = visual.debug_bounds(name).expect("rendered loop guide");
        assert!(!visual.rendered_quad_paint_layers(name, false).is_empty());
        bounds
    })
}

fn toggle_follow(editor: &Entity<EditorView>, visual: &mut VisualTestContext, checked: bool) {
    let position = painted_range(visual).center();
    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&*visual, |view, _| {
        let menu = view
            .interaction
            .context_menu
            .as_ref()
            .expect("scope bar menu");
        assert_eq!(menu.items[0].label, "follow scope bar");
        assert_eq!(menu.items[0].checked, checked);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
}

#[gpui::test]
fn selected_scope_bar_follows_the_drawn_grid_and_keeps_follow_feedback(cx: &mut TestAppContext) {
    let region = LoopRegion::new(0, 192_000, true).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, region);
    toggle_follow(&editor, &mut visual, false);
    let outside = rail_point(&mut visual, 0.9);
    let bar = painted_range(&mut visual);
    let width = f32::from(
        visual
            .debug_bounds("arrangement-loop-rail")
            .unwrap()
            .size
            .width,
    );
    let grid_start = editor.update(&mut visual, |view, cx| {
        view.timeline_nav.snap_grid = SnapGrid::Adaptive;
        cx.notify();
        let state = view.state.as_ref().unwrap();
        crate::editor::musical_time::grid_lines(
            &state.project,
            view.visible_viewport(state.timeline_frames),
            width,
            SnapGrid::Adaptive,
        )
        .into_iter()
        .find(|line| line.frame > 0)
        .unwrap()
        .frame
    });
    visual.simulate_mouse_move(outside, None, Modifiers::default());
    visual.run_until_parked();
    let idle = visual.rendered_background("loop-rail-range").unwrap();
    visual.simulate_mouse_move(bar.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert_ne!(visual.rendered_background("loop-rail-range"), Some(idle));
    visual.simulate_click(bar.center(), Modifiers::default());
    visual.simulate_mouse_move(outside, None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("scope-bar-selection"), Some(bar));
    assert!(visual.debug_bounds("scope-follow-play").is_some());
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.playback_start_frame(), grid_start);
        assert_eq!(view.project_point_cursor().unwrap().frame, grid_start);
    });
    visual.simulate_keystrokes("up");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.loop_region(),
            Some(LoopRegion::new(grid_start + 192_000, grid_start + 384_000, true).unwrap())
        );
    });
    visual.simulate_keystrokes("tab tab");
    visual.run_until_parked();
    assert!(visual.debug_bounds("scope-bar-selection").is_none());
}

#[gpui::test]
fn follow_scope_bar_menu_toggles_the_start_and_indicator_without_editing(cx: &mut TestAppContext) {
    let region = LoopRegion::new(48_000, 144_000, false).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, region);
    let bar = painted_range(&mut visual);
    let revision = editor.update(&mut visual, |view, _| {
        view.interaction.play_start_at_beginning = true;
        assert_eq!(view.playback_start_frame(), 0);
        view.state.as_ref().unwrap().revision
    });
    let outside = rail_point(&mut visual, 0.75);
    visual.simulate_mouse_down(outside, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(outside, MouseButton::Right, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.context_menu.is_none())
    });

    for checked in [false, true] {
        toggle_follow(&editor, &mut visual, checked);
        visual.simulate_mouse_move(outside, None, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.interaction.context_menu.is_none());
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
            assert_eq!(
                view.state.as_ref().unwrap().project.loop_region(),
                Some(region)
            );
            assert_eq!(
                view.playback_start_frame(),
                if checked { 0 } else { region.start() }
            );
            assert!(view.test_probes.last_transport_command.is_none());
        });
        assert_eq!(painted_range(&mut visual), bar);
        let ordinary = theme::scope_bar_fill(&visual, false, false).hsla().into();
        assert_eq!(
            visual.rendered_background("loop-rail-range") == Some(ordinary),
            checked
        );
        let arrow = visual.debug_bounds("scope-follow-play");
        assert_eq!(arrow.is_some(), !checked);
        if let Some(arrow) = arrow {
            let secondary =
                gpui::Hsla::from(rgb(theme::color_in(&visual, theme::PaletteRole::Secondary)))
                    .alpha(theme::scope_bar_fill(&visual, false, false).opacity);
            assert_eq!(
                visual.rendered_background("loop-rail-range"),
                Some(secondary.into())
            );
            assert!(arrow.left() >= bar.left() && arrow.right() <= bar.left() + px(12.));
            let dot = visual.debug_bounds("loop-binary-length-marker").unwrap();
            assert!(arrow.right() <= dot.left());
        }
    }
}

#[gpui::test]
fn follow_scope_bar_accepts_only_in_range_cursors_unless_locked(cx: &mut TestAppContext) {
    let region = LoopRegion::new(48_000, 144_000, false).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, region);
    toggle_follow(&editor, &mut visual, false);
    for enabled in [false, true] {
        if enabled {
            editor.update(&mut visual, |view, _| view.toggle_loop());
            pump(&editor, &mut visual);
        }
        editor.update(&mut visual, |view, cx| {
            assert_eq!(
                view.state()
                    .unwrap()
                    .project
                    .loop_region()
                    .unwrap()
                    .enabled(),
                enabled
            );
            for (cursor, start) in [
                (47_999, 48_000),
                (48_000, 48_000),
                (84_000, 84_000),
                (143_999, 143_999),
                (144_000, 48_000),
                (160_000, 48_000),
            ] {
                view.place_locator_play_start(cursor);
                assert_eq!(view.playback_start_frame(), start);
                assert_eq!(
                    view.playback_start_frame_with_cursor(None, Some(cursor)),
                    start
                );
            }
            assert!(view.lock_play_start(Some(24_000), cx));
            view.place_locator_play_start(80_000);
            assert_eq!(view.playback_start_frame(), 24_000);
        });
        visual.simulate_keystrokes("u");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.playback_start_frame(), 80_000)
        });
    }
}

#[gpui::test]
fn follow_scope_bar_click_resets_the_cursor_without_unlocking_or_playing(cx: &mut TestAppContext) {
    let region = LoopRegion::new(48_000, 144_000, true).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, region);
    toggle_follow(&editor, &mut visual, false);
    let bar = painted_range(&mut visual);
    for locked in [false, true] {
        editor.update(&mut visual, |view, cx| {
            view.place_locator_play_start(96_000);
            if locked {
                assert!(view.lock_play_start(Some(72_000), cx));
            }
        });
        visual.simulate_click(bar.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.project_point_cursor().unwrap().frame, region.start());
            assert_eq!(
                view.playback_start_frame(),
                if locked { 72_000 } else { region.start() }
            );
            assert_eq!(view.state().unwrap().project.loop_region(), Some(region));
            assert!(view.test_probes.last_transport_command.is_none());
        });
        assert!(visual.debug_bounds("scope-bar-selection").is_some());
    }
}

#[gpui::test]
fn double_click_scope_bar_toggles_once_and_preserves_follow_and_lock(cx: &mut TestAppContext) {
    let region = LoopRegion::new(48_000, 144_000, false).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, region);
    toggle_follow(&editor, &mut visual, false);
    editor.update(&mut visual, |view, cx| {
        assert!(view.lock_play_start(Some(24_000), cx));
    });
    let bar = painted_range(&mut visual);
    let position = bar.center();
    for enabled in [true, false] {
        visual.simulate_click(position, Modifiers::default());
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_event(MouseUpEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state().unwrap().project.loop_region(),
                Some(LoopRegion::new(region.start(), region.end(), enabled).unwrap())
            );
            assert!(view.interaction.scope_follow.enabled());
            assert_eq!(view.playback_start_frame(), 24_000);
            assert_eq!(view.project_point_cursor().unwrap().frame, region.start());
        });
        assert_eq!(visual.debug_bounds("scope-bar-selection"), Some(bar));
    }
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state()
                .unwrap()
                .project
                .loop_region()
                .unwrap()
                .enabled()
        );
    });
}

#[gpui::test]
fn follow_scope_bar_restarts_outside_and_preserves_a_running_loop_inside(cx: &mut TestAppContext) {
    use crate::editor::worker_ui_fixture;
    use hex_project::TrackCommand;
    use std::sync::atomic::Ordering::Acquire;

    cx.update(crate::editor::bind_editor_keys);
    let mut fixture = worker_ui_fixture::open_with_section_support(
        cx,
        vec![
            Command::from(TrackCommand::AddTrack {
                name: "scope".into(),
            }),
            Command::from(TrackCommand::SetLoopRegion {
                start: 24_000,
                end: 48_000,
                enabled: false,
            }),
        ],
        false,
        true,
    );
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    let editor = &fixture.editor;
    editor.update(&mut visual, |view, cx| {
        view.viewport = Some(Viewport {
            start: 0,
            length: 384_000,
        });
        view.interaction.locked_play_start = Some(crate::editor::edit_cursor::EditCursor::new(
            None,
            1_024,
            view.project_generation,
        ));
        cx.notify();
    });
    visual.run_until_parked();
    toggle_follow(editor, &mut visual, false);
    editor.update(&mut visual, |view, _| {
        view.toggle_play_with_clip_cursor(Some(2_000))
    });
    for _ in 0..735 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(&mut visual, |view, cx| {
        view.tick(cx);
        assert_eq!(
            view.cursor_position(),
            48_064,
            "start at the lock and play past the scope end"
        );
        view.interaction.locked_play_start = None;
    });

    // Let the real worker install each edit. Count rendered frames to distinguish
    // uninterrupted playback from a restart, independently of worker scheduling.
    for (start, enabled, restart) in [
        (40_000, false, true),
        (72_000, false, true),
        (72_000, true, false),
        (60_000, true, false),
        (120_000, true, true),
        (24_000, true, true),
    ] {
        let region = LoopRegion::new(start, start + 24_000, enabled).unwrap();
        let before = editor.update(&mut visual, |view, _| {
            assert!(view.submit_loop_preview(view.project_generation, region));
            view.cursor_position()
        });
        let deadline = crate::test_wait::hang_deadline();
        let mut elapsed = 0;
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            elapsed += 64;
            let settled = editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                assert!(view.audio_status().unwrap().playing.load(Acquire));
                assert!(view.error.is_none(), "{:?}", view.error);
                state.project.loop_region() == Some(region)
                    && view.applied_project_revision() == Some(state.revision)
                    && view.audio_pub.deferred_metadata_seek.is_none()
            });
            if settled {
                break;
            }
            assert!(Instant::now() < deadline, "scope did not settle");
            std::thread::yield_now();
        }
        let position = editor.read_with(&visual, |view, _| {
            assert_eq!(view.seek_pending(), restart, "new scope {region:?}");
            view.cursor_position()
        });
        if restart {
            // A running seek lands exactly after the 128-frame transport
            // fade at 48 kHz. Command admission precedes that boundary.
            for _ in 0..2 {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            }
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                assert_eq!(view.cursor_position(), start, "new scope {region:?}");
                assert!(!view.seek_pending());
            });
        } else {
            assert_eq!(position, before + elapsed, "inside the moved loop");
            for _ in 0..375 {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            }
            assert_eq!(
                editor.read_with(&visual, |v, _| v.cursor_position()),
                position
            );
        }
    }
    // Stop wins even if the scope edit has reached the worker but not the UI.
    let moved = LoopRegion::new(96_000, 120_000, true).unwrap();
    editor.update(&mut visual, |view, _| {
        assert!(view.submit_loop_preview(view.project_generation, moved));
        view.stop_from_transport();
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            let state = view.state.as_ref().unwrap();
            state.project.loop_region() == Some(moved)
                && view.applied_project_revision() == Some(state.revision)
                && !view.audio_status().unwrap().playing.load(Acquire)
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "stop and move did not settle");
        std::thread::yield_now();
    }
    editor.update(&mut visual, |view, _| {
        assert!(!view.seek_pending() && !view.desired_playing(false));
        assert_eq!(view.playback_start_frame(), moved.start());
        view.toggle_play();
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    assert_eq!(
        editor.read_with(&visual, |v, _| v.cursor_position()),
        moved.start() + 64
    );
    fixture.finish(cx);
}

#[gpui::test]
fn toggles_display_the_requested_state_while_the_real_response_is_held(cx: &mut TestAppContext) {
    let old = LoopRegion::new(24_000, 48_000, false).unwrap();
    let (_environment, editor, mut visual) = toggle_fixture(cx, old);
    let bounds = painted_range(&mut visual);
    for (index, enabled) in [true, false, true, false, true].into_iter().enumerate() {
        match index {
            0 | 1 => {
                let button = visual.debug_bounds("transport-loop-toggle").unwrap();
                visual.simulate_click(button.center(), Modifiers::default());
            }
            2 => visual.simulate_keystrokes("cmd-l"),
            3 => visual.simulate_click(
                bounds.center(),
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            ),
            _ => visual.simulate_keystrokes("w"),
        }
        let response = hold_real_response(&editor, &mut visual);
        assert!(response.request_complete && response.error.is_none());
        let expected = LoopRegion::new(old.start(), old.end(), enabled).unwrap();
        assert_eq!(response.state.project.loop_region(), Some(expected));
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            assert_ne!(state.project.loop_region(), Some(expected));
        });
        let message = if index == 0 {
            "held toggle must repaint the loop range"
        } else {
            "held toggle and response must repaint both loop controls"
        };
        let hovered = index >= 3;
        assert_loop_paint(&mut visual, Some(enabled), hovered, message);
        install(&editor, &mut visual, response);
        assert_loop_paint(
            &mut visual,
            Some(enabled),
            hovered,
            "installed toggle repaint",
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.loop_region(),
                Some(expected)
            );
            assert!(v.interaction.pending_loop.is_none());
        });
    }

    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_loop_paint(&mut visual, Some(false), true, "undo toggle repaint");
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.loop_region(), Some(old));
    });

    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_loop_paint(&mut visual, Some(true), true, "redo toggle repaint");
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state.as_ref().unwrap().project.loop_region(),
            Some(LoopRegion::new(old.start(), old.end(), true).unwrap())
        );
    });
}

#[gpui::test]
fn stale_toolbar_toggle_refusal_preserves_clear_history_and_repaints(cx: &mut TestAppContext) {
    let old = LoopRegion::new(24_000, 48_000, false).unwrap();
    let (_environment, editor, mut visual) = toggle_fixture(cx, old);
    let original_range = painted_range(&mut visual);
    let old_snapshot =
        editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());

    // Change the Service's canonical loop without delivering its successful
    // response, leaving the view stale for the actual toolbar toggle.
    editor.update(&mut visual, |v, _| {
        v.service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::ClearLoopRegion,
            )))
            .unwrap();
    });
    let cleared = hold_real_response(&editor, &mut visual);
    assert!(cleared.request_complete && cleared.error.is_none());
    assert_eq!(cleared.state.project.loop_region(), None);
    assert!(cleared.state.can_undo);

    let button = visual.debug_bounds("transport-loop-toggle").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    let refused = hold_real_response(&editor, &mut visual);
    assert!(refused.request_complete && refused.error.is_some());
    assert_eq!(
        refused.state.project.snapshot(),
        cleared.state.project.snapshot()
    );
    assert_eq!(refused.state.can_undo, cleared.state.can_undo);
    assert_eq!(refused.state.can_redo, cleared.state.can_redo);
    assert_eq!(refused.state.revision, cleared.state.revision);
    assert_eq!(
        editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot()),
        old_snapshot,
        "the held failure must not install canonical state early"
    );

    visual.run_until_parked();
    assert_loop_paint(
        &mut visual,
        Some(true),
        false,
        "held refused toggle repaint",
    );

    // The earlier clear terminal is used as the history oracle; install the
    // genuine failed toggle terminal, which carries that same canonical state.
    install(&editor, &mut visual, refused);
    assert_loop_paint(&mut visual, None, false, "failed toggle installed repaint");
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_loop.is_none());
        assert_eq!(v.worker_requests_pending, 0);
        assert_eq!(v.state.as_ref().unwrap().project.loop_region(), None);
        assert_eq!(v.state.as_ref().unwrap().can_undo, cleared.state.can_undo);
        assert_eq!(v.state.as_ref().unwrap().can_redo, cleared.state.can_redo);
    });

    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(painted_range(&mut visual), original_range);
    assert_loop_paint(
        &mut visual,
        Some(false),
        false,
        "undo failed toggle history repaint",
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.loop_region(), Some(old));
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_loop_paint(
        &mut visual,
        None,
        false,
        "redo failed toggle history repaint",
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.loop_region(), None);
    });
}

#[gpui::test]
fn replacement_loop_stays_painted_until_its_real_response_installs(cx: &mut TestAppContext) {
    let old = LoopRegion::new(24_000, 48_000, true).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, old);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let old_paint = painted_range(&mut visual);
    let old_guides = painted_guides(&mut visual);
    let rail = visual.debug_bounds("arrangement-loop-rail").unwrap();
    for (guide, frame) in old_guides.iter().zip([24_000.0, 48_000.0]) {
        let expected = rail.left() + rail.size.width * (frame / 384_000.0);
        assert!((f32::from(guide.left() - expected)).abs() < 1.0);
    }
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            length: 192_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    let zoomed = painted_guides(&mut visual);
    for (guide, frame) in zoomed.iter().zip([24_000.0, 48_000.0]) {
        let expected = rail.left() + rail.size.width * (frame / 192_000.0);
        assert!((f32::from(guide.left() - expected)).abs() < 1.0);
    }
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            length: 384_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    let start = rail_point(&mut visual, 0.25);
    let end = rail_point(&mut visual, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let held = painted_range(&mut visual);
    let held_guides = painted_guides(&mut visual);
    assert!((f32::from(held_guides[0].left() - held.left())).abs() < 1.0);
    assert!((f32::from(held_guides[1].left() - held.right())).abs() < 1.0);
    assert_ne!(held, old_paint);
    let expected = editor.read_with(&visual, |v, _| {
        v.interaction.loop_rail_gesture.unwrap().preview.unwrap()
    });
    assert_eq!(expected, LoopRegion::new(96_000, 192_000, false).unwrap());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    // Delay UI delivery of a real worker Event, without faking acceptance or state.
    let response = hold_real_response(&editor, &mut visual);
    assert!(
        response.request_complete && response.error.is_none(),
        "{:?}",
        response.error
    );
    assert_eq!(response.state.project.loop_region(), Some(expected));
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    visual.run_until_parked();
    assert_eq!(
        painted_range(&mut visual),
        held,
        "accepted replacement must not flash the old canonical bar before its actual response"
    );
    assert_eq!(painted_guides(&mut visual), held_guides);
    editor.update(&mut visual, |v, cx| {
        v.receive(response);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(painted_range(&mut visual), held);
    assert_eq!(painted_guides(&mut visual), held_guides);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state.as_ref().unwrap().project.loop_region(),
            Some(expected)
        );
        assert!(v.interaction.loop_rail_gesture.is_none());
        assert_eq!(v.worker_requests_pending, 0);
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    assert_eq!(painted_range(&mut visual), old_paint);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(painted_range(&mut visual), held);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ClearLoopRegion
        ))))
    });
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("loop-guide-start").is_none());
    assert!(visual.debug_bounds("loop-guide-end").is_none());
}

fn install(editor: &Entity<EditorView>, visual: &mut VisualTestContext, event: Event) {
    editor.update(&mut *visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
}
fn begin_paint(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> Bounds<gpui::Pixels> {
    let start = rail_point(visual, 0.25);
    let end = rail_point(visual, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |v, _| {
        assert!(v.interaction.loop_rail_gesture.is_some())
    });
    painted_range(visual)
}
#[gpui::test]
fn earlier_success_and_refusal_ack_do_not_retire_loop_replacement(cx: &mut TestAppContext) {
    for fail in [false, true] {
        let old = LoopRegion::new(24_000, 48_000, true).unwrap();
        let (_environment, editor, mut visual) = fixture(cx, old);
        let held = begin_paint(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::MasterGain {
                    gain: if fail { f32::NAN } else { 0.5 }
                }
            ))))
        });
        let end = rail_point(&mut visual, 0.5);
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        let earlier = hold_real_response(&editor, &mut visual);
        let own = hold_real_response(&editor, &mut visual);
        assert_eq!(earlier.error.is_some(), fail);
        assert_eq!(earlier.state.project.loop_region(), Some(old));
        assert!(own.error.is_none(), "{:?}", own.error);
        let before_own = earlier.state.project.snapshot();
        install(&editor, &mut visual, earlier);
        assert_eq!(painted_range(&mut visual), held);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.interaction.pending_loop.unwrap().remaining, Some(1))
        });
        install(&editor, &mut visual, own);
        assert_eq!(painted_range(&mut visual), held);
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.pending_loop.is_none())
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before_own)
        });
    }
}
#[gpui::test]
fn deferred_loop_is_stamped_only_when_the_real_request_is_submitted(cx: &mut TestAppContext) {
    let old = LoopRegion::new(24_000, 48_000, true).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, old);
    let held = begin_paint(&editor, &mut visual);
    // Existing UI backpressure queue; both entries will execute on real Service.
    editor.update(&mut visual, |v, _| {
        v.pending_requests.push_back(Request::Edit(Command::from(
            hex_project::TrackCommand::MasterGain { gain: 0.75 },
        )))
    });
    let end = rail_point(&mut visual, 0.5);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.pending_requests.len(), 2);
        assert_eq!(v.worker_requests_pending, 0);
        assert!(v.interaction.pending_loop.unwrap().remaining.is_none());
    });
    assert_eq!(painted_range(&mut visual), held);
    editor.update(&mut visual, |v, cx| {
        v.tick(cx);
        cx.notify();
    });
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.interaction.pending_loop.unwrap().remaining, Some(2))
    });
    let earlier = hold_real_response(&editor, &mut visual);
    let own = hold_real_response(&editor, &mut visual);
    assert!(earlier.error.is_none() && own.error.is_none());
    install(&editor, &mut visual, earlier);
    assert_eq!(painted_range(&mut visual), held);
    install(&editor, &mut visual, own);
    assert_eq!(painted_range(&mut visual), held);
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_loop.is_none())
    });
}
#[gpui::test]
fn queue_refusal_restores_real_old_paint_without_inserting_loop_history(cx: &mut TestAppContext) {
    let old = LoopRegion::new(24_000, 48_000, true).unwrap();
    let (_environment, editor, mut visual) = fixture(cx, old);
    let old_paint = painted_range(&mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    begin_paint(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        for _ in 0..crate::editor::UI_REQUEST_CAPACITY {
            v.pending_requests.push_back(Request::Edit(Command::from(
                hex_project::TrackCommand::MasterGain { gain: 0.25 },
            )));
        }
    });
    let end = rail_point(&mut visual, 0.5);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(
            v.error
                .as_ref()
                .unwrap()
                .to_string()
                .contains("request queue full")
        );
        assert!(v.interaction.pending_loop.is_none() && v.interaction.loop_rail_gesture.is_none());
        assert_eq!(v.pending_requests.len(), crate::editor::UI_REQUEST_CAPACITY);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    assert_eq!(painted_range(&mut visual), old_paint);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.loop_region(), Some(old))
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}
#[gpui::test]
fn escape_button_loss_and_focus_loss_cancel_held_loop_without_a_request(cx: &mut TestAppContext) {
    for cancel in 0..3 {
        let old = LoopRegion::new(24_000, 48_000, true).unwrap();
        let (_environment, editor, mut visual) = fixture(cx, old);
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        let old_paint = painted_range(&mut visual);
        begin_paint(&editor, &mut visual);
        match cancel {
            0 => visual.simulate_keystrokes("escape"),
            1 => {
                let end = rail_point(&mut visual, 0.5);
                visual.simulate_mouse_move(end, None, Modifiers::default());
            }
            _ => {
                let search = visual
                    .debug_bounds("browser-search")
                    .expect("actual focusable input");
                visual.simulate_mouse_down(
                    search.center(),
                    MouseButton::Left,
                    Modifiers::default(),
                );
                visual.simulate_mouse_up(search.center(), MouseButton::Left, Modifiers::default());
            }
        }
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(
                v.interaction.loop_rail_gesture.is_none(),
                "actual cancellation mode {cancel}"
            );
            assert!(v.interaction.pending_loop.is_none() && v.pending_requests.is_empty());
            assert_eq!(v.worker_requests_pending, 0);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        assert_eq!(
            painted_range(&mut visual),
            old_paint,
            "completed cancellation scene {cancel}"
        );
        let end = rail_point(&mut visual, 0.5);
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert_eq!(v.worker_requests_pending, 0));
    }
}
#[gpui::test]
fn active_loop_retires_on_real_revision_or_document_replacement(cx: &mut TestAppContext) {
    for replace in [false, true] {
        let (_environment, editor, mut visual) =
            fixture(cx, LoopRegion::new(24_000, 48_000, true).unwrap());
        toggle_follow(&editor, &mut visual, false);
        begin_paint(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(if replace {
                Request::NewWithAudioMode {
                    mode: hex_session::DocumentAudioMode::Resident,
                    reservation: None,
                }
            } else {
                Request::Edit(Command::from(hex_project::TrackCommand::MasterGain {
                    gain: 0.75,
                }))
            }))
        });
        pump(&editor, &mut visual);
        let expected = editor.read_with(&visual, |v, _| {
            assert_eq!(v.interaction.scope_follow.enabled(), !replace);
            assert!(
                v.interaction.loop_rail_gesture.is_none() && v.interaction.pending_loop.is_none()
            );
            v.state.as_ref().unwrap().project.snapshot()
        });
        let end = rail_point(&mut visual, 0.5);
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), expected);
            assert_eq!(v.worker_requests_pending, 0);
        });
    }
}

#[gpui::test]
fn reverse_free_final_release_and_repeated_replacement_keep_exact_worker_geometry(
    cx: &mut TestAppContext,
) {
    for enabled in [false, true] {
        let (_environment, editor, mut visual) =
            fixture(cx, LoopRegion::new(24_000, 48_000, enabled).unwrap());
        for (anchor, movement, release, modifiers) in [
            (0.7, 0.5, 0.4, Modifiers::default()),
            (
                0.2,
                0.4,
                0.613,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            ),
        ] {
            let before =
                editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
            let start = rail_point(&mut visual, anchor);
            let moved = rail_point(&mut visual, movement);
            let final_point = rail_point(&mut visual, release);
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
            // No final MouseMove: the MouseUp resolver must use its real final x/modifier.
            visual.simulate_mouse_up(final_point, MouseButton::Left, modifiers);
            visual.run_until_parked();
            let expected =
                editor.read_with(&visual, |v, _| v.interaction.pending_loop.unwrap().region);
            let submitted_paint = painted_range(&mut visual);
            let response = hold_real_response(&editor, &mut visual);
            assert!(response.error.is_none(), "{:?}", response.error);
            assert_eq!(response.state.project.loop_region(), Some(expected));
            assert_eq!(
                response
                    .playback
                    .as_ref()
                    .unwrap()
                    .prepared_revision()
                    .unwrap()
                    .arrangement()
                    .loop_region(),
                Some(expected)
            );
            install(&editor, &mut visual, response);
            assert_eq!(painted_range(&mut visual), submitted_paint);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
            });
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
            pump(&editor, &mut visual);
            assert_eq!(painted_range(&mut visual), submitted_paint);
            let saved = _environment
                .root()
                .join(format!("replacement-{}.hex", expected.start()));
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::SaveNew(saved.clone())))
            });
            pump(&editor, &mut visual);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(saved))));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                assert_eq!(
                    v.state.as_ref().unwrap().project.loop_region(),
                    Some(expected)
                );
                assert!(v.interaction.pending_loop.is_none());
            });
        }
    }
}

#[gpui::test]
fn another_paint_while_deferred_keeps_the_original_pending_intent(cx: &mut TestAppContext) {
    let (_environment, editor, mut visual) =
        fixture(cx, LoopRegion::new(24_000, 48_000, true).unwrap());
    let held = begin_paint(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        v.pending_requests.push_back(Request::Edit(Command::from(
            hex_project::TrackCommand::MasterGain { gain: 0.75 },
        )))
    });
    let end = rail_point(&mut visual, 0.5);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    let start = rail_point(&mut visual, 0.7);
    let other = rail_point(&mut visual, 0.8);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(other, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(other, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.loop_rail_gesture.is_none());
        assert_eq!(v.pending_requests.len(), 2);
    });
    assert_eq!(painted_range(&mut visual), held);
    editor.update(&mut visual, |v, cx| {
        v.tick(cx);
        cx.notify();
    });
    let before = hold_real_response(&editor, &mut visual);
    let own = hold_real_response(&editor, &mut visual);
    assert!(before.error.is_none() && own.error.is_none());
    install(&editor, &mut visual, before);
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_loop.is_some())
    });
    assert_eq!(painted_range(&mut visual), held);
    install(&editor, &mut visual, own);
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_loop.is_none())
    });
    assert_eq!(painted_range(&mut visual), held);
}
