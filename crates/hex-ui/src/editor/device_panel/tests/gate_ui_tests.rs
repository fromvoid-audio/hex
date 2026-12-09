use super::*;

#[gpui::test]
fn gate_compact_panel_fits_track_and_return_and_keeps_edits_undoable(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "gate track".into(),
            },
        )))
        .expect("track");
    let event = receive_service_event(&service);
    let Created::Track(track) = event.created.expect("track result") else {
        panic!("track")
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static("hex.gate")),
            before: None,
        })
        .expect("track gate");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.track(track).expect("track").devices()[0]
        .state()
        .clone();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "gate return".into(),
            },
        )))
        .expect("return track");
    let event = receive_service_event(&service);
    let Created::ReturnTrack(return_track) = event.created.expect("return result") else {
        panic!("return track")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track,
                before: None,
                state: original.clone(),
            },
        )))
        .expect("return gate");
    let state = receive_service_event(&service).state;
    let return_device = state.project.return_tracks()[0].devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let assert_gate_bounds = |visual: &mut VisualTestContext, device: DeviceId| {
        let frame = visual
            .debug_bounds(Box::leak(
                format!("effect-device-{}", device.value()).into_boxed_str(),
            ))
            .expect("gate frame");
        let body = visual
            .debug_bounds(Box::leak(
                format!("device-body-{}", device.value()).into_boxed_str(),
            ))
            .expect("gate body");
        assert_eq!(
            frame.size.width,
            px(gate_panel::FRAME_WIDTH
                + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
                + device_meter::WIDTH)
        );
        assert_eq!(frame.size.height, px(DEVICE_FRAME_HEIGHT));
        for parameter in 1..=13 {
            let control = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}", device.value()).into_boxed_str(),
                ))
                .expect("shared compact dial");
            assert!(control.origin.x >= body.origin.x);
            assert!(control.origin.y >= body.origin.y);
            assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
            assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
        }
        let sidechain_row = visual
            .debug_bounds(Box::leak(
                format!("gate-sidechain-row-{}", device.value()).into_boxed_str(),
            ))
            .expect("gate sidechain selector row driven by typed port capabilities");
        assert!(sidechain_row.origin.x >= body.origin.x);
        assert!(sidechain_row.origin.y >= body.origin.y);
        assert!(
            sidechain_row.origin.x + sidechain_row.size.width <= body.origin.x + body.size.width
        );
        assert!(
            sidechain_row.origin.y + sidechain_row.size.height <= body.origin.y + body.size.height
        );
        (frame, body)
    };
    let (track_frame, _) = assert_gate_bounds(&mut visual, device);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    visual.run_until_parked();
    let (return_frame, _) = assert_gate_bounds(&mut visual, return_device);
    assert_eq!(return_frame.size, track_frame.size);

    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = None;
        cx.notify();
    });
    visual.run_until_parked();
    let threshold = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-knob", device.value()).into_boxed_str(),
        ))
        .expect("threshold dial");
    let start = threshold.center();
    let moved = point(start.x, start.y - px(20.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
            && view.device_panel.gesture_barriers.is_empty()
    });
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().expect("state");
        let current = state.project.device(device).expect("gate").state();
        assert_ne!(current, &original, "threshold drag commits canonically");
        assert!(
            state.can_undo,
            "gesture becomes one undoable project change"
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .expect("undo state")
                .project
                .device(device)
                .expect("gate")
                .state(),
            &original
        );
    });

    enter_typed_value(
        &mut visual,
        device,
        hex_lattice_contract::ParameterId::from_static(1),
        "-50",
    );
    visual.simulate_keystrokes("enter");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .expect("state")
                .project
                .device(device)
                .expect("gate")
                .state(),
            &original
        );
        assert!(
            view.error
                .as_deref()
                .is_some_and(|error| error.contains("invalid")),
            "invalid threshold/return relation is surfaced"
        );
    });
}

#[gpui::test]
fn gate_live_display_handles_adjust_threshold_return_floor_and_preserve_hysteresis(
    cx: &mut TestAppContext,
) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "gate handles".into(),
            },
        )))
        .expect("track");
    let Created::Track(track) = receive_service_event(&service).created.expect("track") else {
        panic!("track")
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static("hex.gate")),
            before: None,
        })
        .expect("gate");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.0), px(640.0)));
    visual.run_until_parked();

    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let read_param = |cx: &mut TestAppContext, param: u32| -> f32 {
        editor.read_with(cx, |view, _| {
            let state = view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            match hex_engine::native_device_parameter(
                state,
                hex_lattice_contract::ParameterId::from_static(param),
            )
            .unwrap()
            {
                ParameterValue::Float(v) => v,
                other => panic!("expected float, got {other:?}"),
            }
        })
    };
    let wait_idle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view.device_panel.gesture.snapshot().is_none()
                && view.device_panel.gesture_barriers.is_empty()
        });
    };

    let body = visual.debug_bounds(selector("device-body")).expect("body");
    let activity = visual
        .debug_bounds(selector("gate-activity"))
        .expect("gate activity plot");
    assert!(activity.origin.x >= body.origin.x);
    assert!(activity.origin.x + activity.size.width <= body.origin.x + body.size.width);
    assert!(activity.size.width >= px(60.0) && activity.size.height >= px(60.0));

    // 1. Dragging Gate Threshold handle down past the initial Return (-45 dBFS)
    // moves both Threshold and Return atomically, preserving the 5 dB hysteresis.
    let thresh_handle = visual
        .debug_bounds(selector("gate-threshold-handle"))
        .expect("threshold handle");
    let start = thresh_handle.center();
    let moved = point(start.x, start.y + px(30.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    let new_thresh = read_param(cx, 1);
    let new_ret = read_param(cx, 2);
    assert!(
        new_thresh < -46.0,
        "threshold dragged below initial return (-45): {new_thresh}"
    );
    assert!(
        (new_thresh - new_ret - 5.0).abs() < 0.25,
        "hysteresis preserved: thresh={new_thresh}, ret={new_ret}"
    );
    editor.read_with(cx, |view, _| assert!(view.error.is_none()));
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    wait_idle(cx);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state(),
            &original,
            "one Undo restores both threshold and return"
        );
    });

    // 2. Dragging Return handle adjusts hysteresis independently.
    let ret_handle = visual
        .debug_bounds(selector("gate-return-handle"))
        .expect("return handle");
    let r_start = ret_handle.center();
    let r_moved = point(r_start.x, r_start.y + px(18.0));
    visual.simulate_mouse_down(r_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(r_moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(r_moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert!(read_param(cx, 2) < -48.0);
    assert!((read_param(cx, 1) - (-40.0)).abs() < 1e-4);

    // 3. Dragging Floor handle raises floor, and double-click resets to -60 dB.
    let floor_handle = visual
        .debug_bounds(selector("gate-floor-handle"))
        .expect("floor handle");
    let f_start = floor_handle.center();
    let f_moved = point(f_start.x, f_start.y - px(28.0));
    visual.simulate_mouse_down(f_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(f_moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(f_moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert!(read_param(cx, 3) > -50.0);
    let floor_after = visual
        .debug_bounds(selector("gate-floor-handle"))
        .expect("moved floor handle");
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: floor_after.center(),
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    wait_idle(cx);
    visual.run_until_parked();
    assert!((read_param(cx, 3) - (-60.0)).abs() < 1e-4);
}
