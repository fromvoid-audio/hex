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
