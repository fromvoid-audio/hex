use super::*;

#[gpui::test]
fn overdrive_shared_panel_fits_and_drag_commits_one_undoable_edit(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "overdrive".into(),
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
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.overdrive",
            )),
            before: None,
        })
        .expect("device");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.track(track).expect("track").devices()[0]
        .state()
        .clone();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "overdrive return".into(),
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
        .expect("return overdrive");
    let state = receive_service_event(&service).state;
    let return_device = state.project.return_tracks()[0].devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let card = visual
        .debug_bounds(selector("effect-device"))
        .expect("card");
    let body = visual.debug_bounds(selector("device-body")).expect("body");
    let graph = visual
        .debug_bounds(selector("overdrive-filter"))
        .expect("transfer plot");
    assert_eq!(
        card.size.width,
        px(overdrive_panel::FRAME_WIDTH
            + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
            + device_meter::WIDTH)
    );
    assert_eq!(card.size.height, px(DEVICE_FRAME_HEIGHT));
    assert!(body.size.width <= px(220.0), "compact body: {body:?}");
    assert!(graph.size.width >= body.size.width - px(16.0));
    assert!(graph.size.height >= px(110.0));
    for axis in ["x", "y", "right"] {
        let tick = visual
            .debug_bounds(Box::leak(
                format!("overdrive-xy-graph-{}-axis-{axis}-0", device.value()).into_boxed_str(),
            ))
            .expect("visible frequency, response and bandwidth scales");
        assert!(graph.contains(&tick.center()));
    }
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(
        visual
            .rendered_surface_geometry("device-plot-section")
            .expect("shared rounded transfer section")
            .0
            .top_left,
        px(hex_widgets::DEVICE_SECTION_RADIUS).scale(scale)
    );
    for parameter in 1..=6 {
        let mut bounds = |suffix: &str| {
            visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}{suffix}", device.value())
                        .into_boxed_str(),
                ))
                .expect("shared control")
        };
        let control = bounds("");
        assert!(control.top() >= graph.bottom());
        assert!(control.left() >= body.left());
        if parameter >= 3 {
            assert!(control.size.width >= px(60.0) && control.size.height >= px(18.0));
            let slider = bounds("-slider");
            let fill = bounds("-bar-fill");
            assert_eq!(fill.left(), slider.left());
            assert_eq!(fill.size.width, slider.size.width * 0.5);
            assert_eq!(fill.size.height, slider.size.height);
        }
        assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
        assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
    }
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    visual.run_until_parked();
    let return_card = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", return_device.value()).into_boxed_str(),
        ))
        .expect("return card");
    let return_graph = visual
        .debug_bounds(Box::leak(
            format!("overdrive-filter-{}", return_device.value()).into_boxed_str(),
        ))
        .expect("return transfer plot");
    assert_eq!(return_card.size, card.size);
    assert_eq!(return_graph.size, graph.size);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = None;
        cx.notify();
    });
    visual.run_until_parked();
    let frequency_selector =
        Box::leak(format!("device-{}-parameter-1", device.value()).into_boxed_str());
    let frequency = visual.debug_bounds(frequency_selector).expect("frequency");
    assert!(frequency.size.width >= px(58.0), "room for 19.99 khz");
    let start = frequency.center();
    let moved = point(start.x, start.y - px(25.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let gesture = view
            .device_panel
            .gesture
            .snapshot()
            .expect("active shared-control gesture");
        let expected = hex_engine::patch_native_device_parameter(
            &original,
            hex_lattice_contract::ParameterId::from_static(1),
            gesture.value,
        )
        .expect("frequency draft");
        assert_eq!(
            overdrive_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_overdrive_filter_response(&expected, 48_000)
                    .expect("draft curve")
            )
        );
    });
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
            && view.device_panel.gesture_barriers.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_ne!(
            view.state
                .as_ref()
                .expect("state")
                .project
                .track(track)
                .expect("track")
                .devices()[0]
                .state(),
            &original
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
                .expect("state")
                .project
                .track(track)
                .expect("track")
                .devices()[0]
                .state(),
            &original,
            "one undo restores the entire drag"
        );
    });
}

#[gpui::test]
fn overdrive_preview_uses_unacknowledged_draft_and_retires_on_owner_change(
    cx: &mut TestAppContext,
) {
    let (project, track, _, _) = crate::editor::clip_drag_ui_test::midi_project();
    let original = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.overdrive"),
    )
    .expect("state");
    let mut controller = Editor::new(project, 8).expect("editor");
    controller
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: original.clone(),
        }))
        .expect("device");
    let device = controller.project().track(track).expect("track").devices()[0].id();
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        controller.project().clone(),
        Arc::default(),
    );
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        cx.notify();
    });
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let expected = hex_engine::patch_native_device_parameter(
        &original,
        hex_lattice_contract::ParameterId::from_static(1),
        ParameterValue::Float(19_990.0),
    )
    .expect("draft");
    editor.update(cx, |view, cx| {
        // The no-worker fixture deliberately holds acknowledgement outstanding.
        view.worker_requests_pending = 1;
        view.device_panel.pending_values.insert(
            ParameterKey {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(1),
            },
            ParameterValue::Float(19_990.0),
        );
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        for (parameter, expected) in [(1, "19.99 khz"), (2, "6.50 oct")] {
            let key = ParameterKey {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(parameter),
            };
            let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key] else {
                panic!("expected numeric filter readout");
            };
            assert_eq!(entity.read(cx).presented_text(), expected);
        }
        assert_eq!(
            view.state
                .as_ref()
                .expect("state")
                .project
                .track(track)
                .expect("track")
                .devices()[0]
                .state(),
            &original
        );
        assert_eq!(
            overdrive_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_overdrive_filter_response(&expected, 48_000)
                    .expect("draft preview")
            )
        );
    });
    editor.update(cx, |view, cx| {
        view.worker_requests_pending = 0;
        view.selected_track = None;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(overdrive_panel::cached_curve(view, device).is_none())
    });
}

#[gpui::test]
fn overdrive_xy_filter_graph_drag_updates_freq_and_bandwidth_atomically(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "overdrive xy".into(),
            },
        )))
        .expect("track");
    let Created::Track(track) = receive_service_event(&service).created.expect("track") else {
        panic!("track");
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.overdrive",
            )),
            before: None,
        })
        .expect("device");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.track(track).expect("track").devices()[0]
        .state()
        .clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let graph = editor.read_with(cx, |v, _| overdrive_panel::graph_for_test(v, device));
    let guides = |graph: &hex_widgets::ResponseGraph| {
        let [x, y] = graph.node_position(1).expect("xy node");
        assert!(
            graph
                .references()
                .iter()
                .any(|line| line.points.as_ref() == [[x, 0.0], [x, y], [1.0, y]]),
            "guides join the handle to the frequency and width scales"
        );
        [x, y]
    };
    let (plot, node_pos) = graph.read_with(cx, |g, _| {
        (g.plot_bounds().expect("plot bounds"), guides(g))
    });
    let point_at = |p: [f32; 2]| {
        point(
            plot.left() + plot.size.width * p[0],
            plot.bottom() - plot.size.height * p[1],
        )
    };
    let start = point_at(node_pos);
    let dest = point_at([0.35, 0.25]);
    let active: &'static str =
        Box::leak(format!("overdrive-grab-{}", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(active).is_none());
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(dest, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(active).is_some());
    graph.read_with(cx, |g, _| {
        let [x, y] = guides(g);
        assert!((x - 0.35).abs() < 0.001 && (y - 0.25).abs() < 0.001);
    });
    editor.read_with(cx, |v, _| {
        assert!(
            v.device_panel.gesture.snapshot().is_some(),
            "xy graph drag must start paired gesture; plot={plot:?} node={node_pos:?} msg={:?}",
            v.device_panel.message
        );
    });
    visual.simulate_mouse_up(dest, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
            && view.device_panel.gesture_barriers.is_empty()
    });

    let freq_id = hex_lattice_contract::ParameterId::from_static(1);
    let bw_id = hex_lattice_contract::ParameterId::from_static(2);
    visual.run_until_parked();
    assert!(visual.debug_bounds(active).is_none());
    editor.read_with(cx, |view, _| {
        let updated = view
            .state
            .as_ref()
            .expect("state")
            .project
            .track(track)
            .expect("track")
            .devices()[0]
            .state();
        assert_ne!(updated, &original);
        assert_ne!(
            hex_engine::native_device_parameter(updated, freq_id).unwrap(),
            hex_engine::native_device_parameter(&original, freq_id).unwrap(),
            "horizontal drag must change frequency"
        );
        assert_ne!(
            hex_engine::native_device_parameter(updated, bw_id).unwrap(),
            hex_engine::native_device_parameter(&original, bw_id).unwrap(),
            "vertical drag must change bandwidth"
        );
    });

    // Single Undo restores both Frequency and Bandwidth atomically.
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .expect("state")
                .project
                .track(track)
                .expect("track")
                .devices()[0]
                .state(),
            &original
        );
    });
}
