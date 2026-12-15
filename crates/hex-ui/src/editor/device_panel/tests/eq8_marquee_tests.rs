use super::*;

fn window(
    cx: &mut TestAppContext,
) -> (gpui::AnyWindowHandle, Entity<EditorView>, TrackId, DeviceId) {
    window_for(cx, hex_devices::eq8::EQ8_TYPE_ID)
}

fn window_for(
    cx: &mut TestAppContext,
    type_id: hex_lattice_contract::DeviceTypeId,
) -> (gpui::AnyWindowHandle, Entity<EditorView>, TrackId, DeviceId) {
    cx.update(hex_widgets::bind_response_graph_keys);
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: "eq8".into() },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Created::Track(track) = event.created.unwrap() else {
        panic!("track")
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        })
        .unwrap();
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).unwrap().devices()[0].id();
    // Fixed slots start disabled. Enable the two selected slots so disable
    // changes canonical state and its Undo cannot consume the AddDevice edge.
    let mut state = state;
    for parameter in [6, 11] {
        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(parameter),
                value: ParameterValue::Bool(true),
            })
            .unwrap();
        state = receive_service_event(&service).state;
    }
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    (handle, editor, track, device)
}
fn mask(view: &EditorView, device: DeviceId) -> u8 {
    let p = &view.device_panel.eq8_panels[&device];
    p.selected_bands.unwrap_or(1 << p.selected_band)
}
fn idle(editor: &Entity<EditorView>, cx: &mut TestAppContext) {
    pump_until(editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture.snapshot().is_none()
            && v.device_panel.gesture_barriers.is_empty()
    });
}
fn geometry(
    editor: &Entity<EditorView>,
    cx: &TestAppContext,
    device: DeviceId,
) -> (gpui::Bounds<gpui::Pixels>, [gpui::Point<gpui::Pixels>; 2]) {
    editor.read_with(cx, |v, cx| {
        let graph = v.device_panel.eq8_graphs[&device].entity.read(cx);
        let plot = graph.plot_bounds().unwrap();
        let points = [1, 2].map(|id| {
            let p = graph.node_position(id).unwrap();
            point(
                plot.left() + plot.size.width * p[0],
                plot.top() + plot.size.height * (1.0 - p[1]),
            )
        });
        (plot, points)
    })
}
fn marquee(visual: &mut VisualTestContext, points: [gpui::Point<gpui::Pixels>; 2]) {
    let left = points[0].x.min(points[1].x) - px(10.0);
    let right = points[0].x.max(points[1].x) + px(10.0);
    let top = points[0].y.min(points[1].y) - px(14.0);
    let bottom = points[0].y.max(points[1].y) + px(14.0);
    let from = point(left, top);
    let to = point(right, bottom);
    visual.simulate_mouse_down(
        from,
        MouseButton::Left,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_move(
        to,
        Some(MouseButton::Left),
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_up(
        to,
        MouseButton::Left,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
}

#[gpui::test]
fn eq8_marquee_group_move_and_disable_each_commit_one_undo(cx: &mut TestAppContext) {
    exercise_graph(cx, hex_devices::eq8::EQ8_TYPE_ID, true);
}

pub(super) fn exercise_graph(
    cx: &mut TestAppContext,
    type_id: hex_lattice_contract::DeviceTypeId,
    audition: bool,
) {
    let (handle, editor, track, device) = window_for(cx, type_id);
    let mut callback = editor.update(cx, |v, cx| {
        cx.notify();
        install_spectrum_test_channel(v)
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (plot, points) = geometry(&editor, cx, device);
    callback.begin_block();
    assert_eq!(callback.current().unwrap().identity.device_type, type_id);
    let before = editor.read_with(cx, |v, _| {
        assert_eq!(
            v.device_panel.eq8_audition_toggles.contains_key(&device),
            audition
        );
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .state()
            .clone()
    });
    marquee(&mut visual, points);
    editor.read_with(cx, |v, _| {
        assert_eq!(mask(v, device), 6);
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        );
    });
    let (_, points) = geometry(&editor, cx, device);
    let from = points[0];
    let to = point(
        from.x + plot.size.width * 0.04,
        from.y - plot.size.height * 0.08,
    );
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        let snapshot = v.device_panel.gesture.snapshot().unwrap();
        assert_eq!(
            snapshot.target,
            hex_session::device_gesture::GestureTarget::DeviceParameterSnapshot { device }
        );
        assert_eq!(snapshot.parameters.unwrap().entries().len(), 4);
        assert_eq!(mask(v, device), 6);
    });
    let frozen = geometry(&editor, cx, device).1;
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    // Hold the actual Service terminal. No virtual clock advancement or
    // fabricated acknowledgement may conceal release-to-commit repaint flicker.
    let mut terminal = None;
    for _ in 0..4 {
        editor.update(cx, |v, _| {
            let _ = v.pump_device_gesture();
            assert!(v.worker_requests_pending > 0);
        });
        let event = editor.read_with(cx, |v, _| receive_service_event(&v.service));
        assert!(event.error.is_none());
        let ack = event.gesture_ack.as_ref().unwrap();
        assert!(ack.accepted);
        if ack.phase == hex_session::device_gesture::GesturePhase::Commit {
            terminal = Some(event);
            break;
        }
        editor.update(cx, |v, _| v.receive(event));
    }
    let terminal = terminal.expect("actual group commit acknowledgement");
    for _ in 0..3 {
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert_eq!(geometry(&editor, cx, device).1, frozen);
        editor.read_with(cx, |v, _| {
            assert!(v.device_panel.gesture.has_pending_terminal());
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &before
            );
        });
    }
    editor.update(cx, |v, _| v.receive(terminal));
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        let state = v
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .state();
        assert_ne!(state, &before);
        for id in [8, 9, 13, 14] {
            assert_ne!(
                hex_engine::native_device_parameter(
                    state,
                    hex_lattice_contract::ParameterId::from_static(id)
                )
                .unwrap(),
                hex_engine::native_device_parameter(
                    &before,
                    hex_lattice_contract::ParameterId::from_static(id)
                )
                .unwrap()
            );
        }
        assert_eq!(mask(v, device), 6);
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        )
    });
    // The marquee remains selected through ordinary history; delete disables it.
    visual.simulate_keystrokes("backspace");
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        let state = v
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .state();
        for id in [6, 11] {
            assert_eq!(
                hex_engine::native_device_parameter(
                    state,
                    hex_lattice_contract::ParameterId::from_static(id)
                )
                .unwrap(),
                ParameterValue::Bool(false)
            );
        }
        assert!(v.state.as_ref().unwrap().project.device(device).is_some());
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        )
    });
}

#[gpui::test]
fn eq8_group_drag_cancel_and_blank_selection_never_remove_fixed_device(cx: &mut TestAppContext) {
    let (handle, editor, track, device) = window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (plot, points) = geometry(&editor, cx, device);
    marquee(&mut visual, points);
    let before = editor.read_with(cx, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .state()
            .clone()
    });
    let (_, points) = geometry(&editor, cx, device);
    let from = points[0];
    let to = point(from.x + px(15.0), from.y - px(12.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        );
        assert_eq!(mask(v, device), 6);
    });
    let blank = point(plot.left() + px(2.0), plot.top() + px(2.0));
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let end = point(blank.x + px(8.0), blank.y + px(8.0));
    visual.simulate_mouse_down(blank, MouseButton::Left, shift);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), shift);
    visual.simulate_mouse_up(end, MouseButton::Left, shift);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| assert_eq!(mask(v, device), 0));
    visual.simulate_keystrokes("backspace");
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        assert!(v.state.as_ref().unwrap().project.device(device).is_some());
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        );
    });
}

#[gpui::test]
fn eq8_group_drag_survives_nested_begin_and_mismatched_node_events(cx: &mut TestAppContext) {
    let (handle, editor, track, device) = window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (_, points) = geometry(&editor, cx, device);
    marquee(&mut visual, points);
    let before = editor.read_with(cx, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .state()
            .clone()
    });
    let (_, points) = geometry(&editor, cx, device);
    let from = points[0];
    let to = point(from.x + px(15.0), from.y - px(12.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();

    // Feed a nested Begin AND a mismatched node_id Change/Commit while the live group drag is active.
    editor.update(&mut visual, |view, cx| {
        let active_mask = mask(view, device);
        let grabbed_node = view
            .device_panel
            .eq8_graphs
            .get(&device)
            .and_then(|c| c.group_drag.as_ref().map(|d| d.node))
            .expect("active eq8 group drag");
        let other_node = if grabbed_node == 1 { 2 } else { 1 };
        let nested_begin = hex_widgets::ResponseGraphEvent {
            phase: hex_widgets::ResponseGraphPhase::Begin,
            node_id: other_node,
            position: [0.5, 0.5],
            modifiers: Modifiers::default(),
        };
        crate::editor::device_panel::eq8_panel::group::event(
            view,
            device,
            active_mask,
            nested_begin,
            cx,
        );
        assert!(
            view.device_panel
                .eq8_graphs
                .get(&device)
                .is_some_and(|c| c.group_drag.is_some()),
            "nested Begin must not wipe active EQ8 group drag"
        );

        let mismatched_change = hex_widgets::ResponseGraphEvent {
            phase: hex_widgets::ResponseGraphPhase::Change,
            node_id: other_node,
            position: [0.6, 0.6],
            modifiers: Modifiers::default(),
        };
        crate::editor::device_panel::eq8_panel::group::event(
            view,
            device,
            active_mask,
            mismatched_change,
            cx,
        );
        assert!(
            view.device_panel
                .eq8_graphs
                .get(&device)
                .is_some_and(|c| c.group_drag.is_some()),
            "mismatched node_id event must not drop active EQ8 group drag"
        );
    });

    // Releasing the real drag must still commit cleanly and not leave an orphaned worker gesture.
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    idle(&editor, cx);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        assert!(v.device_panel.gesture.snapshot().is_none());
        assert!(
            v.device_panel
                .eq8_graphs
                .get(&device)
                .is_some_and(|c| c.group_drag.is_none())
        );
        assert_ne!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state(),
            &before
        );
    });
}

#[gpui::test]
fn eq8_slash_toggles_selected_single_and_multi_bands_uniformly_and_undoes_in_one_step(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, device) = window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let band_enabled = |editor: &Entity<EditorView>, cx: &TestAppContext, parameter: u32| {
        editor.read_with(cx, |v, _| {
            let state = v
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state();
            hex_engine::native_device_parameter(
                state,
                hex_lattice_contract::ParameterId::from_static(parameter),
            )
            .unwrap()
                == ParameterValue::Bool(true)
        })
    };

    // Single band click (band index 1 -> parameter 6): `/` disables only that band.
    let (_, points) = geometry(&editor, cx, device);
    visual.simulate_click(points[0], Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("/");
    idle(&editor, cx);
    visual.run_until_parked();
    assert!(!band_enabled(&editor, cx, 6));
    assert!(band_enabled(&editor, cx, 11));
    editor.read_with(cx, |v, _| {
        assert!(
            !v.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .bypassed()
        );
    });

    // Mixed marquee group (band 1 off, band 2 on): `/` disables both uniformly.
    let (_, points) = geometry(&editor, cx, device);
    marquee(&mut visual, points);
    assert_eq!(editor.read_with(cx, |v, _| mask(v, device)), 6);
    visual.simulate_keystrokes("/");
    idle(&editor, cx);
    visual.run_until_parked();
    assert!(!band_enabled(&editor, cx, 6));
    assert!(!band_enabled(&editor, cx, 11));

    // All selected off: `/` enables both uniformly in one atomic Undo step.
    visual.simulate_keystrokes("/");
    idle(&editor, cx);
    visual.run_until_parked();
    assert!(band_enabled(&editor, cx, 6));
    assert!(band_enabled(&editor, cx, 11));

    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    idle(&editor, cx);
    visual.run_until_parked();
    assert!(!band_enabled(&editor, cx, 6));
    assert!(!band_enabled(&editor, cx, 11));
}
