use super::*;

#[gpui::test]
fn alloy_shows_two_bodies_and_bound_controls_with_an_undoable_drag(cx: &mut TestAppContext) {
    let (service, state, track, device) = actor_native_effect_fixture(hex_devices::alloy::TYPE_ID);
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
    let diagram = bounds(&mut visual, format!("alloy-modes-{id}"));
    let body = bounds(&mut visual, format!("device-body-{id}"));
    assert!(diagram.size.width >= px(112.) && diagram.size.height >= px(40.));
    assert_eq!(
        bounds(&mut visual, format!("effect-device-{id}"))
            .size
            .height,
        px(DEVICE_FRAME_HEIGHT)
    );
    let mut seen = vec![diagram];
    for n in (1..=33).filter(|n| *n != 19) {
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
    let start = bounds(&mut visual, format!("device-{id}-parameter-3-knob")).center();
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
    click_toggle(&mut visual, device, hex_devices::alloy::parameter::LFO_SYNC);
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    visual.run_until_parked();
    bounds(&mut visual, format!("device-{id}-parameter-19"));
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("device-{id}-parameter-18").into_boxed_str()
            ))
            .is_none()
    );
}

#[gpui::test]
fn alloy_field_moves_both_positions_in_one_edit_and_cancels_on_escape(cx: &mut TestAppContext) {
    use hex_devices::alloy;
    let (service, state, track, device) = actor_native_effect_fixture(alloy::TYPE_ID);
    let original = alloy::decode(state.project.device(device).unwrap().state()).unwrap();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let diagram = visual
        .debug_bounds(Box::leak(
            format!("alloy-modes-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let read = |cx: &TestAppContext| {
        editor.read_with(cx, |v, _| {
            alloy::decode(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
            )
            .unwrap()
        })
    };
    let settle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |v| {
            v.worker_requests_pending == 0
                && v.pending_requests.is_empty()
                && v.device_panel.gesture.snapshot().is_none()
                && v.device_panel.gesture_barriers.is_empty()
        })
    };
    let start = point(
        diagram.left() + diagram.size.width * 0.25,
        diagram.center().y,
    );
    let end = point(diagram.right() + px(15.), diagram.top() - px(12.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    settle(cx);
    let changed = read(cx);
    assert_eq!(
        (changed.strike, changed.pickup),
        (0.99, 0.99),
        "the projected body must edit hit and listen together"
    );
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    settle(cx);
    assert_eq!(read(cx), original);
    visual.run_until_parked();
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    settle(cx);
    assert_eq!(read(cx), original);

    visual.run_until_parked();
    let field = visual
        .debug_bounds(Box::leak(
            format!("alloy-field-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(
        field.size.width >= px(140.) && field.size.height >= px(58.),
        "{field:?}"
    );
    // Drag each position separately, including well beyond its rail.
    let hit = point(field.center().x, field.bottom() - px(4.));
    visual.simulate_mouse_down(hit, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    settle(cx);
    assert_eq!(
        read(cx),
        alloy::Settings {
            strike: 0.99,
            ..original
        }
    );
    visual.run_until_parked();
    let listen = point(field.left() + px(4.), field.center().y);
    let far = point(field.left() - px(8.), field.bottom() + px(25.));
    visual.simulate_mouse_down(listen, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(far, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(far, MouseButton::Left, Modifiers::default());
    settle(cx);
    assert_eq!(
        read(cx),
        alloy::Settings {
            strike: 0.99,
            pickup: 0.01,
            ..original
        }
    );
}
