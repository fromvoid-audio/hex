use super::*;

fn assert_compact_panel(visual: &mut VisualTestContext, device: DeviceId) {
    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let card = visual
        .debug_bounds(selector("effect-device"))
        .expect("card");
    let body = visual.debug_bounds(selector("device-body")).expect("body");
    let graph = visual
        .debug_bounds(selector("saturator-transfer"))
        .expect("transfer plot");
    assert_eq!(
        card.size.width,
        px(saturator_panel::FRAME_WIDTH
            + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
            + device_meter::WIDTH)
    );
    assert_eq!(card.size.height, px(DEVICE_FRAME_HEIGHT));
    assert!(
        body.size.width <= px(340.0),
        "Saturator must fit a compact chain slot, got {:?}",
        body.size.width
    );
    assert!(graph.size.width >= px(190.0) && graph.size.height >= px(50.0));
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(
        visual
            .rendered_surface_geometry("device-plot-section")
            .expect("shared rounded transfer section")
            .0
            .top_left,
        px(hex_widgets::DEVICE_SECTION_RADIUS).scale(scale)
    );
    let mut occupied = vec![graph];
    #[cfg(target_os = "macos")]
    let glyph_width = visual.update(|window, _| {
        let text = window.text_system();
        let font = text.resolve_font(&gpui::font(theme::FONT_FAMILY));
        text.ch_advance(font, px(8.0)).unwrap()
    });
    for parameter in 1..=17 {
        let control = visual
            .debug_bounds(Box::leak(
                format!("device-{}-parameter-{parameter}", device.value()).into_boxed_str(),
            ))
            .expect("shared control");
        assert!(control.size.width > px(0.0) && control.size.height >= px(12.0));
        assert!(control.origin.x >= body.origin.x);
        assert!(control.origin.y >= body.origin.y);
        assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
        assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
        assert!(
            occupied.iter().all(|other| !other.intersects(&control)),
            "parameter {parameter} overlaps another target or the plot"
        );
        if parameter == 10 {
            assert!(
                control.size.width >= px(50.0),
                "soft clip must fit on one line"
            );
        }
        #[cfg(target_os = "macos")]
        if matches!(parameter, 5 | 7 | 9) {
            let value = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}-value", device.value())
                        .into_boxed_str(),
                ))
                .expect("tone readout");
            // Both "-36.00 db" and "14.99 khz" need nine cells plus the field insets.
            assert!(
                value.size.width >= glyph_width * 9.0 + px(6.0),
                "tone control {parameter} clips a sign or unit at {:?}",
                value.size.width
            );
        }
        occupied.push(control);
    }
}

#[gpui::test]
fn saturator_shared_panel_fits_and_drag_commits_one_undoable_edit(cx: &mut TestAppContext) {
    #[cfg(target_os = "macos")]
    {
        cx.use_native_text_system().unwrap();
        cx.update(|cx| theme::load_fonts(cx).unwrap());
    }
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "saturator".into(),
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
                "hex.saturator",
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
                name: "saturator return".into(),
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
        .expect("return saturator");
    let state = receive_service_event(&service).state;
    let return_device = state.project.return_tracks()[0].devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert_compact_panel(&mut visual, device);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    visual.run_until_parked();
    assert_compact_panel(&mut visual, return_device);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = None;
        cx.notify();
    });
    visual.run_until_parked();
    let drive_selector =
        Box::leak(format!("device-{}-parameter-1", device.value()).into_boxed_str());
    let drive = visual.debug_bounds(drive_selector).expect("drive knob");
    let start = drive.center();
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
        .expect("drive draft");
        assert_eq!(
            saturator_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_saturator_transfer_curve(&expected)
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
fn saturator_preview_uses_unacknowledged_draft_and_retires_on_owner_change(
    cx: &mut TestAppContext,
) {
    let (project, track, _, _) = crate::editor::clip_drag_ui_test::midi_project();
    let original = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.saturator"),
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
        ParameterValue::Float(24.0),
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
            ParameterValue::Float(24.0),
        );
        cx.notify();
    });
    visual.run_until_parked();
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
        assert_eq!(
            saturator_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_saturator_transfer_curve(&expected)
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
        assert!(saturator_panel::cached_curve(view, device).is_none())
    });
}

#[gpui::test]
fn removing_return_saturator_retires_preview_without_changing_owner(cx: &mut TestAppContext) {
    let (service, _, track, return_track, device, _) = actor_return_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: hex_engine::default_native_device_state(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.saturator"),
                )
                .expect("saturator"),
            },
        )))
        .expect("replace utility");
    let state = receive_service_event(&service).state;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(saturator_panel::cached_curve(view, device).is_some());
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(device)
        ))));
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.session_grid.focused_return, Some(return_track));
        assert!(
            saturator_panel::cached_curve(view, device).is_none(),
            "removed Return preview must retire immediately"
        );
    });
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("effect-device-{}", device.value()).into_boxed_str()
            ))
            .is_none()
    );
}

#[gpui::test]
fn waveshaper_sliders_stay_in_place_and_edit_the_selected_curve(cx: &mut TestAppContext) {
    use hex_devices::saturator::{SATURATOR_TYPE_ID, parameter};

    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(SATURATOR_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(850.0)));
    visual.run_until_parked();
    let target = |suffix: &str| -> &'static str {
        Box::leak(format!("device-{}-parameter-{suffix}", device.value()).into_boxed_str())
    };
    let sliders = |visual: &mut VisualTestContext| {
        (12..=17)
            .map(|id| {
                visual
                    .debug_bounds(target(&format!("{id}-slider")))
                    .expect("shaping slider")
            })
            .collect::<Vec<_>>()
    };
    let before = sliders(&mut visual);
    let body = visual
        .debug_bounds(Box::leak(
            format!("device-body-{}", device.value()).into_boxed_str(),
        ))
        .expect("Saturator body");
    assert!(
        body.right() - before[0].right() <= px(12.0),
        "leave space for the label instead of an empty gutter after the slider"
    );
    assert!(before.windows(2).all(|pair| {
        pair[0].left() == pair[1].left()
            && pair[0].right() == pair[1].right()
            && pair[0].bottom() < pair[1].top()
    }));
    let active =
        Box::leak(format!("saturator-waveshaper-active-{}", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(active).is_none());
    for name in ["4", "4-option-7"] {
        let center = visual
            .debug_bounds(target(name))
            .expect("curve choice")
            .center();
        visual.simulate_click(center, Modifiers::default());
        visual.run_until_parked();
    }
    let idle =
        |view: &EditorView| view.worker_requests_pending == 0 && view.pending_requests.is_empty();
    pump_until(&editor, cx, idle);
    visual.run_until_parked();
    assert!(visual.debug_bounds(active).is_some());
    assert_eq!(sliders(&mut visual), before);
    enter_typed_value(&mut visual, device, parameter::WS_DRIVE, "75");
    visual.simulate_keystrokes("enter");
    pump_until(&editor, cx, idle);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(
            parameter_value(state, track, device, parameter::WS_DRIVE),
            ParameterValue::Float(0.75)
        );
        assert_eq!(
            parameter_value(state, track, device, parameter::DRIVE),
            ParameterValue::Float(0.0)
        );
        let current = state.project.device(device).unwrap().state();
        assert_eq!(
            saturator_panel::cached_curve(view, device),
            Some(&hex_devices::device_previews::native_saturator_transfer_curve(current).unwrap())
        );
    });
}
