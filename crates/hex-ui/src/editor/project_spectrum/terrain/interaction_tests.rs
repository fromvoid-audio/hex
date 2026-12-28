//! Exercise the real control strip and both window roots.
use super::*;
use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};

fn click(visual: &mut VisualTestContext, id: &'static str) {
    let at = visual
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .center();
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn terrain_pan_tool_moves_both_axes_and_returns_to_orbit_in_either_window(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut main = VisualTestContext::from_window(handle, cx);
    main.simulate_resize(size(px(1280.), px(800.)));
    main.run_until_parked();
    click(&mut main, "show-terrain");
    let (view, revision) = editor.read_with(&main, |e, _| {
        (
            e.device_panel.project_spectrum.terrain.clone().unwrap(),
            e.state.as_ref().unwrap().revision,
        )
    });
    let exercise = |visual: &mut VisualTestContext, id: &'static str| {
        let drag = |visual: &mut VisualTestContext| {
            let at = visual.debug_bounds(id).unwrap().center();
            let to = at + point(px(32.), px(-12.));
            visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        };
        let before = view.read_with(&*visual, |v, _| v.camera());
        click(visual, "terrain-pan");
        drag(visual);
        let moved = view.read_with(&*visual, |v, _| v.camera());
        assert!(moved.pan[0] > before.pan[0] && moved.pan[1] < before.pan[1]);
        assert_eq!(
            (moved.yaw, moved.pitch, moved.zoom),
            (before.yaw, before.pitch, before.zoom)
        );
        click(visual, "terrain-pan");
        drag(visual);
        let rotated = view.read_with(&*visual, |v, _| v.camera());
        assert_eq!(rotated.pan, moved.pan);
        assert_ne!(rotated.yaw, moved.yaw);
        click(visual, "terrain-pan");
        click(visual, "terrain-reset");
        assert!(view.read_with(&*visual, |v, _| v.camera()) == Camera::default());
        drag(visual);
        assert_eq!(view.read_with(&*visual, |v, _| v.camera().pan), [0.; 2]);
    };
    exercise(&mut main, "terrain-mix");
    click(&mut main, "terrain-pop-out");
    let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
    let mut detached = VisualTestContext::from_window(other, cx);
    detached.simulate_resize(size(px(1280.), px(480.)));
    detached.run_until_parked();
    exercise(&mut detached, "terrain-reference");
    editor.read_with(&main, |e, _| {
        assert_eq!(e.state.as_ref().unwrap().revision, revision)
    });
}

#[gpui::test]
fn terrain_wheel_focus_and_reset_leave_the_project_untouched(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();
    click(&mut visual, "show-terrain");
    let (view, revision) = editor.read_with(&visual, |e, _| {
        (
            e.device_panel.project_spectrum.terrain.clone().unwrap(),
            e.state.as_ref().unwrap().revision,
        )
    });
    let before = view.read_with(&visual, |v, _| v.camera());
    click(&mut visual, "terrain-freeze");
    for shaded in [true, false] {
        click(&mut visual, "terrain-shading");
        view.read_with(&visual, |v, _| {
            assert_eq!(v.prefs.shaded, shaded);
            assert!(v.frozen && v.camera() == before);
        });
    }
    let pane = visual.debug_bounds("terrain-mix").unwrap();
    let at = pane.center() + point(px(60.), px(10.));
    visual.simulate_event(ScrollWheelEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.), px(48.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let zoom = view.read_with(&visual, |v, _| v.camera());
    assert!(zoom.zoom > before.zoom, "wheel should magnify both panes");
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let to = at + point(px(30.), px(-15.));
    visual.simulate_mouse_down(at, MouseButton::Left, shift);
    visual.simulate_mouse_move(to, MouseButton::Left, shift);
    visual.simulate_mouse_up(to, MouseButton::Left, shift);
    visual.run_until_parked();
    let pan = view.read_with(&visual, |v, _| v.camera());
    assert!(pan != zoom && pan.yaw == zoom.yaw && pan.pitch == zoom.pitch);
    click(&mut visual, "terrain-sub");
    view.read_with(&visual, |v, _| {
        assert!(
            v.panes
                .iter()
                .all(|p| p.surface.mapping.focus == Focus::Sub)
        )
    });
    let anchor = visual.debug_bounds("terrain-reference").unwrap().center();
    for _ in 0..2 {
        visual.simulate_event(ScrollWheelEvent {
            position: anchor,
            delta: ScrollDelta::Lines(point(0., 20.)),
            ..Default::default()
        });
        visual.run_until_parked();
    }
    assert_eq!(view.read_with(&visual, |v, _| v.camera().zoom), 3.);
    click(&mut visual, "terrain-reset");
    view.read_with(&visual, |v, _| {
        assert!(
            v.panes
                .iter()
                .all(|p| p.surface.mapping.focus == Focus::All)
        )
    });
    assert!(view.read_with(&visual, |v, _| v.camera()) == Camera::default());
    editor.read_with(&visual, |e, _| {
        assert_eq!(e.state.as_ref().unwrap().revision, revision);
        assert!(e.pending_requests.is_empty());
    });
}

#[gpui::test]
fn terrain_legend_follows_selection_but_freeze_holds_the_measured_tracks(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let id = project.tracks()[0].id();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();
    click(&mut visual, "show-terrain");
    let select = |tracks: &[hex_project::TrackId], visual: &mut VisualTestContext| {
        editor.update(visual, |e, cx| {
            e.tracks.selection.replace(tracks);
            e.tick_project_spectrum(cx);
            cx.notify();
        });
        visual.run_until_parked();
    };
    select(&[id], &mut visual);
    assert!(visual.debug_bounds("terrain-selection").is_some());
    click(&mut visual, "terrain-freeze");
    select(&[], &mut visual);
    assert!(visual.debug_bounds("terrain-selection").is_some());
    click(&mut visual, "terrain-highlights");
    assert!(visual.debug_bounds("terrain-selection").is_none());
    click(&mut visual, "terrain-pop-out");
    let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
    let mut detached = VisualTestContext::from_window(other, cx);
    detached.run_until_parked();
    assert!(detached.debug_bounds("terrain-selection").is_none());
    click(&mut detached, "terrain-highlights");
    assert!(detached.debug_bounds("terrain-selection").is_some());
    click(&mut detached, "terrain-freeze");
    select(&[], &mut detached);
    assert!(detached.debug_bounds("terrain-selection").is_none());
    select(&[id], &mut detached);
    assert!(detached.debug_bounds("terrain-selection").is_some());
}

#[gpui::test]
fn terrain_pop_out_reuses_one_view_and_closes_with_its_editor(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut main = VisualTestContext::from_window(handle, cx);
    main.simulate_resize(size(px(1280.), px(800.)));
    main.run_until_parked();
    click(&mut main, "show-terrain");
    click(&mut main, "terrain-freeze");
    let view = editor.read_with(&main, |e, _| {
        e.device_panel.project_spectrum.terrain.clone().unwrap()
    });
    for cycle in 0..3 {
        click(&mut main, "terrain-pop-out");
        assert_eq!(cx.windows().len(), 2);
        assert!(main.debug_bounds("project-spectrum-plot").is_some());
        assert!(main.debug_bounds("terrain-mix").is_none());
        let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
        let mut detached = VisualTestContext::from_window(other, cx);
        detached.run_until_parked();
        assert!(detached.debug_bounds("terrain-reference").is_some());
        click(&mut main, "show-terrain");
        assert_eq!(cx.windows().len(), 2);
        click(&mut detached, "terrain-freeze");
        assert_eq!(view.read_with(&detached, |v, _| v.frozen), cycle == 1);
        if cycle == 0 {
            click(&mut main, "show-spectrogram");
            assert!(main.debug_bounds("spectrogram-plot").is_some());
            click(&mut detached, "terrain-editor");
            assert!(main.debug_bounds("reference-player").is_some());
            assert!(detached.debug_bounds("terrain-mix").is_some());
            click(&mut detached, "terrain-dock");
            assert_eq!(cx.windows().len(), 1);
            assert!(main.debug_bounds("terrain-mix").is_some());
        } else if cycle == 1 {
            detached.update(|window, _| window.remove_window());
            main.run_until_parked();
            assert_eq!(cx.windows().len(), 1);
            assert!(main.debug_bounds("project-spectrum-plot").is_some());
            click(&mut main, "show-terrain");
        }
    }
    // The host can still hold an editor entity during orderly shutdown.
    main.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

fn pan_over_gain_target(
    visual: &mut VisualTestContext,
    terrain: &Entity<Terrain>,
    id: &'static str,
) {
    click(visual, "terrain-pan");
    let start = visual.debug_bounds(id).unwrap().center();
    let end = start + point(px(0.), px(12.));
    let before = terrain.read_with(&*visual, |v, _| v.camera());
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    assert!(terrain.read_with(&*visual, |v, _| v.gain_drag.is_none()));
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(terrain.read_with(&*visual, |v, _| v.camera().pan[1] > before.pan[1]));
    click(visual, "terrain-reset");
}

#[gpui::test]
fn terrain_surface_previews_relative_gains_and_releases_one_undo(cx: &mut TestAppContext) {
    use crate::editor::track_gain::tests::{actor_fixture, pump};
    use hex_session::service::Request;

    let (_directory, mut visual, editor, [track, other]) = actor_fixture(cx);
    editor.update(cx, |e, cx| {
        e.tracks.selection.replace(&[track, other]);
        e.selected_track = Some(track);
        cx.notify();
    });
    visual.run_until_parked();
    click(&mut visual, "show-terrain");
    let terrain = editor.read_with(cx, |e, _| {
        e.device_panel.project_spectrum.terrain.clone().unwrap()
    });
    terrain.update(cx, |view, cx| {
        let mut history = highlights::History::default();
        history.prepare(&[track.value()], true);
        let mut frame = SpectrumFrame::silent(48_000);
        frame.bins_dbfs.fill(-16.);
        let mix = &mut view.panes[1];
        for i in 0..view.prefs.history {
            history.measure(track.value(), i as u64 * 960, &frame, 16_000., 960);
            mix.surface.push_mix(
                analysis::Column {
                    bands: [[-23.; 2]; analysis::BANDS],
                    power: [0.005; 2],
                },
                history.advance(),
            );
        }
        mix.changed();
        cx.notify();
    });
    visual.run_until_parked();
    pan_over_gain_target(&mut visual, &terrain, "terrain-mix");
    let camera = terrain.read_with(cx, |v, _| v.camera());
    let start = visual.debug_bounds("terrain-mix").unwrap().center();
    let end = point(start.x, start.y - px(12.));
    click(&mut visual, "terrain-highlights");
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    assert!(terrain.read_with(cx, |v, _| v.gain_drag.is_none()));
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_ne!(terrain.read_with(cx, |v, _| v.camera().pitch), camera.pitch);
    click(&mut visual, "terrain-reset");
    click(&mut visual, "terrain-highlights");
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    assert!(terrain.read_with(cx, |v, _| v.gain_drag.is_some()));
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    let held = editor.read_with(cx, |e, _| {
        let a = e.live_track_gain_display(track, 0.5);
        let b = e.live_track_gain_display(other, 1.5);
        assert!(a > 0.5 && (b - (3. * a).min(2.)).abs() < 1e-6);
        [a, b]
    });
    assert!(terrain.read_with(cx, |v, _| v.camera() == camera));
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    let settled = |e: &EditorView| {
        e.device_panel.gesture.snapshot().is_none() && e.worker_requests_pending == 0
    };
    pump(&editor, cx, settled);
    let gains = |cx: &TestAppContext| {
        editor.read_with(cx, |e, _| {
            let project = &e.state.as_ref().unwrap().project;
            [track, other].map(|id| project.track(id).unwrap().gain())
        })
    };
    assert_eq!(gains(cx), held);
    for (request, expected) in [(Request::Undo, [0.5, 1.5]), (Request::Redo, held)] {
        editor.update(cx, |e, _| assert!(e.enqueue(request)));
        pump(&editor, cx, settled);
        assert_eq!(gains(cx), expected);
    }
}

#[gpui::test]
fn detached_terrain_gain_cancels_on_escape_and_selection_change(cx: &mut TestAppContext) {
    use crate::editor::track_gain::tests::{actor_fixture, pump};
    let (_directory, mut main, editor, [track, other]) = actor_fixture(cx);
    editor.update(cx, |e, cx| {
        e.tracks.selection.replace(&[track]);
        e.selected_track = Some(track);
        cx.notify();
    });
    main.run_until_parked();
    click(&mut main, "show-terrain");
    let owner = cx.windows()[0];
    click(&mut main, "terrain-pop-out");
    let window = cx.windows().into_iter().find(|h| *h != owner).unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    let selector: &'static str =
        Box::leak(format!("terrain-track-{}", track.value()).into_boxed_str());
    let terrain = editor.read_with(cx, |e, _| {
        e.device_panel.project_spectrum.terrain.clone().unwrap()
    });
    visual.simulate_resize(size(px(1280.), px(480.)));
    visual.run_until_parked();
    pan_over_gain_target(&mut visual, &terrain, selector);
    for reselect in [false, true] {
        visual.run_until_parked();
        let start = visual.debug_bounds(selector).unwrap().center();
        let end = point(start.x, start.y + px(18.));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        assert!(editor.read_with(cx, |e, _| e.live_track_gain_display(track, 0.5) < 0.5));
        if reselect {
            editor.update(cx, |e, cx| {
                e.tracks.selection.replace(&[other]);
                e.selected_track = Some(other);
                e.tick_project_spectrum(cx);
                cx.notify();
            });
        } else {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump(&editor, cx, |e| {
            e.device_panel.gesture.snapshot().is_none() && e.worker_requests_pending == 0
        });
        editor.read_with(cx, |e, _| {
            let project = &e.state.as_ref().unwrap().project;
            assert_eq!(project.track(track).unwrap().gain(), 0.5);
            assert_eq!(project.track(other).unwrap().gain(), 1.5);
        });
    }
}
