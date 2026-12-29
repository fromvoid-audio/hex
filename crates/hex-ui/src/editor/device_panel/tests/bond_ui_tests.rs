use super::*;

#[gpui::test]
fn bond_shows_its_meter_route_and_bound_controls_with_an_undoable_drag(cx: &mut TestAppContext) {
    let (service, state, track, device) = actor_native_effect_fixture(hex_devices::bond::TYPE_ID);
    let original = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let id = device.value();
    let bounds = |visual: &mut VisualTestContext, key: String| {
        visual
            .debug_bounds(Box::leak(key.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let diagram = bounds(&mut visual, format!("bond-meter-{id}"));
    let body = bounds(&mut visual, format!("device-body-{id}"));
    assert!(diagram.size.width >= px(165.) && diagram.size.height >= px(100.));
    assert_eq!(
        bounds(&mut visual, format!("effect-device-{id}"))
            .size
            .height,
        px(DEVICE_FRAME_HEIGHT)
    );
    let route = bounds(&mut visual, format!("bond-sidechain-{id}"));
    let mut seen = vec![diagram, route];
    for n in 1..=18 {
        let control = bounds(&mut visual, format!("device-{id}-parameter-{n}"));
        assert!(
            control.origin.x >= body.origin.x
                && control.right() <= body.right()
                && control.origin.y >= body.origin.y
                && control.bottom() <= body.bottom(),
            "{n} {control:?} in {body:?}"
        );
        assert!(
            seen.iter().all(|other| !other.intersects(&control)),
            "overlap at {n} {control:?}"
        );
        seen.push(control);
    }
    let start = bounds(&mut visual, format!("device-{id}-parameter-1-knob")).center();
    let end = point(start.x, start.y - px(24.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture.snapshot().is_none()
            && v.device_panel.gesture_barriers.is_empty()
    });
    let saved = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state()
            .clone()
    };
    assert_ne!(editor.read_with(cx, |v, _| saved(v)), original);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    assert_eq!(editor.read_with(cx, |v, _| saved(v)), original);
    click_toggle(&mut visual, device, hex_devices::bond::parameter::SOFT);
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    assert!(
        hex_devices::bond::decode(&editor.read_with(cx, |v, _| saved(v)))
            .unwrap()
            .soft
    );
}
