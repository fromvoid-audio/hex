use super::*;

#[gpui::test]
fn compressor_shared_panel_fits_and_drag_commits_one_undoable_edit(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "compressor".into(),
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
                "hex.compressor",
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
                name: "compressor return".into(),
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
        .expect("return compressor");
    let state = receive_service_event(&service).state;
    let return_device = state.project.return_tracks()[0].devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let compact = visual
        .debug_bounds(selector("effect-device"))
        .expect("card");
    let parameter = |id| -> &'static str {
        Box::leak(format!("device-{}-parameter-{id}", device.value()).into_boxed_str())
    };
    let panel = visual.debug_bounds(selector("device-body")).unwrap();
    assert!(panel.size.width <= px(280.0), "compact body: {panel:?}");
    let plot = visual
        .debug_bounds(selector("compressor-transfer"))
        .unwrap();
    assert!(plot.size.width >= px(128.0) && plot.size.height >= px(135.0));
    let threshold = visual.debug_bounds(parameter(1)).unwrap();
    assert_eq!(threshold.size.width, px(64.0), "room for -60.00 db");
    let slider = visual
        .debug_bounds(Box::leak(
            format!("{}-slider", parameter(1)).into_boxed_str(),
        ))
        .expect("threshold slider");
    // The shared numeric control reserves a one-pixel focus inset on all sides.
    assert_eq!(slider.left(), threshold.left() + px(1.0));
    assert_eq!(slider.right(), threshold.right() - px(1.0));
    assert!(slider.top() >= plot.bottom());
    // The automatic switches sit directly under their release and output dials.
    for (left, right) in [(2, 5), (3, 7), (4, 6), (11, 12)] {
        let a = visual.debug_bounds(parameter(left)).unwrap();
        let b = visual.debug_bounds(parameter(right)).unwrap();
        assert_eq!(a.center().y, b.center().y, "row {left} / {right}");
        assert!(a.right() <= plot.left() && b.left() >= plot.right());
        if left != 11 {
            assert_eq!(a.size, b.size);
            assert!(a.size.height >= px(hex_widgets::COMPACT_DIAL_HEIGHT));
        }
    }
    let toggle = |visual: &mut VisualTestContext, name| {
        let button = visual
            .debug_bounds(selector(name))
            .expect("compressor disclosure");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        visual.debug_bounds(selector("effect-device")).unwrap()
    };
    assert!(
        visual
            .debug_bounds(selector("compressor-sidechain"))
            .is_none()
    );
    assert!(
        visual
            .debug_bounds(selector("compressor-attack-curve-preview"))
            .is_none()
    );
    let keyed = toggle(&mut visual, "compressor-toggle-sidechain");
    assert!(keyed.size.width > compact.size.width);
    assert!(
        visual
            .debug_bounds(selector("compressor-sidechain"))
            .is_some()
    );
    let card = toggle(&mut visual, "compressor-toggle-advanced");
    assert!(card.size.width > keyed.size.width);
    let body = visual.debug_bounds(selector("device-body")).expect("body");
    assert!(body.size.width <= px(584.0), "expanded body: {body:?}");
    let graph = visual
        .debug_bounds(selector("compressor-transfer"))
        .expect("transfer plot");
    assert_eq!(graph.size, plot.size);
    assert_eq!(
        card.size.width,
        px(
            editor.read_with(cx, |view, _| compressor_panel::panels(view, device).width())
                + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
                + device_meter::WIDTH
        )
    );
    assert_eq!(card.size.height, px(DEVICE_FRAME_HEIGHT));
    assert!(graph.size.height >= px(50.0));
    let center = visual
        .debug_bounds(selector("compressor-view-curve"))
        .unwrap()
        .center()
        .y;
    for name in [
        "compressor-toggle-sidechain",
        "compressor-view-meters",
        "compressor-view-activity",
        "compressor-toggle-advanced",
    ] {
        assert_eq!(
            visual.debug_bounds(selector(name)).unwrap().center().y,
            center
        );
    }
    let mut fields = Vec::new();
    for id in 1..=22 {
        let control = visual.debug_bounds(parameter(id)).expect("shared control");
        for (other, bounds) in &fields {
            assert!(
                !control.intersects(bounds),
                "parameters {id} and {other} overlap: {control:?} {bounds:?}"
            );
        }
        fields.push((id, control));
        if matches!(id, 8..=10 | 13 | 16 | 19 | 20) {
            assert!(
                control.size.width >= px(64.0),
                "selector {id} squeezed to {control:?}"
            );
        }
        assert!(control.origin.y >= body.origin.y);
        assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
        assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
    }
    for mode in [
        "compressor-view-meters",
        "compressor-view-activity",
        "compressor-view-curve",
    ] {
        let button = visual.debug_bounds(selector(mode)).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        for &(id, bounds) in &fields {
            assert_eq!(
                visual.debug_bounds(parameter(id)),
                Some(bounds),
                "{mode} moved or hid parameter {id}"
            );
        }
    }
    let advanced = toggle(&mut visual, "compressor-toggle-sidechain");
    assert_eq!(
        advanced.size.width - compact.size.width,
        card.size.width - keyed.size.width
    );
    assert!(
        visual
            .debug_bounds(selector("compressor-sidechain"))
            .is_none()
    );
    assert!(
        visual
            .debug_bounds(selector("compressor-attack-curve-preview"))
            .is_some()
    );
    assert_eq!(
        toggle(&mut visual, "compressor-toggle-advanced").size,
        compact.size
    );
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
            format!("compressor-transfer-{}", return_device.value()).into_boxed_str(),
        ))
        .expect("return transfer plot");
    assert_eq!(return_card.size, compact.size);
    assert!(return_graph.size.height >= px(50.0));
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = None;
        cx.notify();
    });
    visual.run_until_parked();
    let threshold_selector = parameter(1);
    assert_eq!(visual.debug_bounds(threshold_selector), Some(threshold));
    let start = threshold.center();
    let moved = point(start.x, start.y - px(25.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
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
        .expect("threshold draft");
        assert_eq!(
            compressor_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_compressor_transfer_curve(&expected)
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
    let before = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
    visual.run_until_parked();
    let meters = visual
        .debug_bounds(selector("compressor-view-meters"))
        .unwrap();
    visual.simulate_click(meters.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(selector("compressor-meters")).is_some());
    assert!(
        visual
            .debug_bounds(selector("compressor-transfer"))
            .is_none()
    );
    assert!(visual.debug_bounds(threshold_selector).is_some());
    // Keyboard selection uses the same view controls as the pointer.
    visual.simulate_keystrokes("right right");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds(selector("compressor-activity"))
            .is_some()
    );
    assert!(visual.debug_bounds(threshold_selector).is_some());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, before);
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn compressor_preview_uses_unacknowledged_draft_and_retires_on_owner_change(
    cx: &mut TestAppContext,
) {
    let (project, track, _, _) = crate::editor::clip_drag_ui_test::midi_project();
    let original = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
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
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let expected = hex_engine::patch_native_device_parameter(
        &original,
        hex_lattice_contract::ParameterId::from_static(1),
        ParameterValue::Float(-42.0),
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
            ParameterValue::Float(-42.0),
        );
        view.device_panel.pending_values.insert(
            ParameterKey {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(8),
            },
            ParameterValue::Choice(1),
        );
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("compressor-rms-detector-{}", device.value()).into_boxed_str()
            ))
            .is_some(),
        "pending mode updates the detector selector"
    );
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
            compressor_panel::cached_curve(view, device),
            Some(
                &hex_devices::device_previews::native_compressor_transfer_curve(&expected)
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
        assert!(compressor_panel::cached_curve(view, device).is_none())
    });
}

#[gpui::test]
fn removing_return_compressor_retires_preview_without_changing_owner(cx: &mut TestAppContext) {
    let (service, _, track, return_track, device, _) = actor_return_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: hex_engine::default_native_device_state(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
                )
                .expect("compressor"),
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
        assert!(compressor_panel::cached_curve(view, device).is_some());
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
            compressor_panel::cached_curve(view, device).is_none(),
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
fn compressor_mix_track_and_return_real_gesture_cancel_history_and_save_open(
    cx: &mut TestAppContext,
) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, _, track, return_track, return_device, _) = actor_return_utility_fixture();
    let original = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: return_device,
                state: original.clone(),
            },
        )))
        .unwrap();
    assert!(receive_service_event(&service).error.is_none());
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: original.clone(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let track_device = state.project.track(track).unwrap().devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let mix_id = hex_lattice_contract::ParameterId::from_static(7);
    for (owner, device) in [(None, track_device), (Some(return_track), return_device)] {
        editor.update(cx, |view, cx| {
            view.session_grid.focused_return = owner;
            cx.notify();
        });
        visual.run_until_parked();
        let selector = Box::leak(format!("device-{}-parameter-7", device.value()).into_boxed_str());
        let before = editor.read_with(cx, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                .clone()
        });
        let start = visual
            .debug_bounds(selector)
            .expect("real mix control")
            .center();
        let moved = point(start.x, start.y + px(35.0));
        // Actual pointer Begin/Change, followed by the existing cancellation path.
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let gesture = view
                .device_panel
                .gesture
                .snapshot()
                .expect("real mix gesture");
            assert_ne!(gesture.value, ParameterValue::Float(1.0));
            let expected =
                hex_engine::patch_native_device_parameter(&before, mix_id, gesture.value).unwrap();
            assert_eq!(
                compressor_panel::cached_curve(view, device),
                Some(
                    &hex_devices::device_previews::native_compressor_transfer_curve(&expected)
                        .unwrap()
                )
            );
        });
        editor.update(cx, |view, _| view.cancel_device_gesture().unwrap());
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view.device_panel.gesture.snapshot().is_none()
                && view.device_panel.gesture_barriers.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &before
            )
        });
        visual.run_until_parked();
        let value_selector =
            Box::leak(format!("device-{}-parameter-7-value", device.value()).into_boxed_str());
        for invalid in ["nan", "inf", "101%"] {
            let value = visual
                .debug_bounds(value_selector)
                .expect("real editable percentage");
            visual.simulate_click(value.center(), Modifiers::default());
            visual.simulate_keystrokes("cmd-a");
            visual.simulate_input(invalid);
            visual.simulate_keystrokes("enter");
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
                    &before
                );
                assert!(
                    view.device_panel.gesture.snapshot().is_none(),
                    "invalid text cannot begin an edit"
                );
            });
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view.device_panel.gesture.snapshot().is_none()
                && view.device_panel.gesture_barriers.is_empty()
        });
        let changed = editor.read_with(cx, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                .clone()
        });
        assert_ne!(changed, before);
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &before
            )
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &changed
            )
        });
    }
    let expected = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
    let _temp_file = crate::test_temp::TestTempFile::new("hex-compressor-mix", "hex");
    let path = _temp_file.path().to_path_buf();
    assert!(!path.exists(), "disposable create-new fixture");
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "save must succeed")
    });
    let reload = Service::new(48_000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&reload);
    reload.submit(Request::Open(path.clone())).unwrap();
    let reopened = receive_service_event(&reload);
    assert!(reopened.error.is_none());
    for device in [track_device, return_device] {
        assert_eq!(
            reopened.state.project.device(device).unwrap().state(),
            expected.device(device).unwrap().state()
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn compressor_mode_menu_track_return_cancel_commit_preview_history_and_reopen(
    cx: &mut TestAppContext,
) {
    let (service, _, track, return_track, return_device, _) = actor_return_utility_fixture();
    let original = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: return_device,
                state: original.clone(),
            },
        )))
        .unwrap();
    assert!(receive_service_event(&service).error.is_none());
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: original.clone(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).unwrap().devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(640.0)));
    for (owner, device) in [(None, device), (Some(return_track), return_device)] {
        editor.update(cx, |view, cx| {
            view.session_grid.focused_return = owner;
            cx.notify();
        });
        visual.run_until_parked();
        let selector = Box::leak(format!("device-{}-parameter-8", device.value()).into_boxed_str());
        let graph = visual
            .debug_bounds(Box::leak(
                format!("compressor-transfer-{}", device.value()).into_boxed_str(),
            ))
            .expect("actual provider-backed plot");
        assert!(graph.size.width > px(30.0) && graph.size.height > px(40.0));
        let before = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
        let position = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(position, Modifiers::default());
        visual.run_until_parked();
        let option =
            Box::leak(format!("device-{}-parameter-8-option-1", device.value()).into_boxed_str());
        let option_bounds = visual
            .debug_bounds(option)
            .expect("actual detector mode options");
        visual.simulate_mouse_move(option_bounds.center(), None, Modifiers::default());
        visual.simulate_keystrokes("down");
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(option).is_some(),
            "browsing must leave detector menu open"
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(option).is_none(),
            "dismiss selector without applying hovered option"
        );
        editor.read_with(cx, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, before)
        });
        let position = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(position, Modifiers::default());
        visual.run_until_parked();
        let position = visual.debug_bounds(option).unwrap().center();
        if owner.is_some() {
            visual.simulate_keystrokes("down enter");
        } else {
            visual.simulate_click(position, Modifiers::default());
        }
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        let changed = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
        assert_ne!(changed, before);
        let changed_state = changed.device(device).unwrap().state();
        assert_eq!(
            hex_engine::native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                changed_state,
                hex_lattice_contract::ParameterId::from_static(8)
            )
            .unwrap(),
            ParameterValue::Choice(1)
        );
        visual.run_until_parked();
        let mode_label =
            Box::leak(format!("compressor-rms-detector-{}", device.value()).into_boxed_str());
        assert!(
            visual.debug_bounds(mode_label).is_some(),
            "detector selector shows RMS"
        );
        editor.read_with(cx, |view, _| {
            assert_eq!(
                compressor_panel::cached_curve(view, device),
                Some(
                    &hex_devices::device_previews::native_compressor_transfer_curve(changed_state)
                        .unwrap()
                )
            );
            assert_eq!(changed_state.state_version(), 6);
            assert_eq!(changed_state.payload().len(), 88);
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project,
                before,
                "one Undo covers selected option"
            )
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, changed)
        });
    }
    let expected = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
    let _temp_file = crate::test_temp::TestTempFile::new("hex-compressor-mode", "hex");
    let path = _temp_file.path().to_path_buf();
    assert!(!path.exists());
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| assert!(view.error.is_none()));
    let reload = Service::new(48000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&reload);
    reload.submit(Request::Open(path.clone())).unwrap();
    let reopened = receive_service_event(&reload);
    assert!(reopened.error.is_none());
    for id in [device, return_device] {
        assert_eq!(
            reopened.state.project.device(id).unwrap().state(),
            expected.device(id).unwrap().state()
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn compressor_sidechain_dropdown_and_track_drop_share_one_undoable_route(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    let add = |name: &str| {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() },
            )))
            .unwrap();
        let Some(Created::Track(track)) = receive_service_event(&service).created else {
            panic!("track")
        };
        track
    };
    let receiver = add("Receiver");
    let first = add("First Key");
    let second = add("Second Key");
    let blocked = add("Cyclic Key");
    service
        .submit(Request::Edit(Command::from(
            hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Track(receiver),
                destination: blocked,
                gain: 1.0,
            },
        )))
        .unwrap();
    assert!(receive_service_event(&service).error.is_none());
    service
        .submit(Request::AddNativeDevice {
            track: receiver,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.compressor",
            )),
            before: None,
        })
        .unwrap();
    let state = receive_service_event(&service).state;
    let device = state.project.track(receiver).unwrap().devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, receiver);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let toggle =
        Box::leak(format!("compressor-toggle-sidechain-{}", device.value()).into_boxed_str());
    let id = format!("compressor-sidechain-{}", device.value());
    let field: &'static str = Box::leak(id.clone().into_boxed_str());
    let option = |i| -> &'static str { Box::leak(format!("{id}-option-{i}").into_boxed_str()) };
    let source = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .sidechains()
            .first()
            .map(|route| route.source)
    };

    let drag = |visual: &mut VisualTestContext, track: TrackId, target: &'static str| {
        let header = Box::leak(format!("session-track-{}", track.value()).into_boxed_str());
        let from = visual
            .debug_bounds(header)
            .expect("visible source track")
            .center();
        let to = visual
            .debug_bounds(target)
            .expect("visible drop target")
            .center();
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    let compact = visual.debug_bounds(toggle).unwrap();
    assert!(visual.debug_bounds(field).is_none());
    drag(&mut visual, first, toggle);
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    assert_eq!(
        editor.read_with(cx, |view, _| source(view)),
        Some(first),
        "closed Sidechain accepts a track header"
    );
    assert!(
        visual.debug_bounds(field).is_none(),
        "routing keeps the card compact"
    );
    assert_eq!(visual.debug_bounds(toggle), Some(compact));
    drag(&mut visual, first, toggle);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.worker_requests_pending, 0,
            "same key is already active"
        );
        assert!(view.pending_requests.is_empty());
    });
    drag(&mut visual, blocked, toggle);
    editor.read_with(cx, |view, _| {
        assert_eq!(source(view), Some(first));
        assert_eq!(
            view.error.as_deref(),
            Some("track cannot feed this compressor sidechain")
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| source(view).is_none());
    visual.run_until_parked();
    visual.simulate_click(compact.center(), Modifiers::default());
    visual.run_until_parked();
    let anchor = visual
        .debug_bounds(field)
        .expect("sidechain field")
        .center();
    visual.simulate_click(anchor, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(option(2)).is_some());
    assert!(
        visual.debug_bounds(option(3)).is_none(),
        "cyclic source must be excluded"
    );
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(option(1)).is_some(),
        "browsing must leave sidechain menu open"
    );
    editor.read_with(cx, |view, _| assert_eq!(source(view), None));
    let first_option = visual.debug_bounds(option(1)).unwrap().center();
    visual.simulate_click(first_option, Modifiers::default());
    pump_until(&editor, cx, |view| source(view) == Some(first));
    visual.run_until_parked();

    let named = |name: &str| -> &'static str {
        Box::leak(format!("compressor-{name}-{}", device.value()).into_boxed_str())
    };
    assert!(visual.debug_bounds(named("activity")).is_some());
    let curve_tab = visual.debug_bounds(named("view-curve")).unwrap().center();
    visual.simulate_click(curve_tab, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(named("transfer")).is_some());
    drag(&mut visual, second, field);
    pump_until(&editor, cx, |view| source(view) == Some(second));
    visual.run_until_parked();
    assert!(visual.debug_bounds(named("transfer")).is_some());
    drag(&mut visual, blocked, field);
    assert_eq!(editor.read_with(cx, |view, _| source(view)), Some(second));
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("track cannot feed this compressor sidechain")
        );
    });
    assert_eq!(
        editor.read_with(cx, |view, _| view
            .state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .map(hex_project::Track::id)
            .collect::<Vec<_>>()),
        [receiver, first, second, blocked],
    );

    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump_until(&editor, cx, |view| source(view) == Some(first));
    visual.run_until_parked();
    let anchor = visual.debug_bounds(field).unwrap().center();
    visual.simulate_click(anchor, Modifiers::default());
    visual.run_until_parked();
    let internal = visual.debug_bounds(option(0)).unwrap().center();
    visual.simulate_click(internal, Modifiers::default());
    pump_until(&editor, cx, |view| source(view).is_none());
}

#[gpui::test]
fn compressor_threshold_and_output_handles_drag_preview_commit_reset_and_undo(
    cx: &mut TestAppContext,
) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "handles".into(),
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
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.compressor",
            )),
            before: None,
        })
        .expect("compressor");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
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

    let button = visual
        .debug_bounds(selector("compressor-view-meters"))
        .unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    // 1. Input meter Threshold handle drag down lowers threshold and commits one Undo step.
    let initial_thresh = read_param(cx, 1);
    let thresh_handle = visual
        .debug_bounds(selector("compressor-threshold-handle"))
        .expect("input threshold handle");
    let start = thresh_handle.center();
    let moved = point(start.x, start.y + px(24.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            view.device_panel.gesture.snapshot().is_some(),
            "threshold handle drag drives canonical device gesture"
        );
    });
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    let lowered_thresh = read_param(cx, 1);
    assert!(
        lowered_thresh < initial_thresh - 5.0,
        "expected lowered threshold, got {lowered_thresh} vs {initial_thresh}"
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    wait_idle(cx);
    visual.run_until_parked();
    assert!((read_param(cx, 1) - initial_thresh).abs() < 1e-4);

    // 2. Output meter handle drag up raises makeup/output gain; double-click resets to 0 dB.
    let initial_output = read_param(cx, 6);
    let out_handle = visual
        .debug_bounds(selector("compressor-output-handle"))
        .expect("output gain handle");
    let out_start = out_handle.center();
    let out_moved = point(out_start.x, out_start.y - px(26.0));
    visual.simulate_mouse_down(out_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(out_moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(out_moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    let raised_output = read_param(cx, 6);
    assert!(
        raised_output > initial_output + 3.0,
        "expected raised output gain, got {raised_output} vs {initial_output}"
    );
    let out_after = visual
        .debug_bounds(selector("compressor-output-handle"))
        .expect("moved output handle");
    visual.simulate_mouse_down(out_after.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(out_after.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: out_after.center(),
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    wait_idle(cx);
    visual.run_until_parked();
    assert!(
        (read_param(cx, 6) - 0.0).abs() < 1e-4,
        "double-click resets output gain to 0 dB"
    );

    let button = visual
        .debug_bounds(selector("compressor-view-curve"))
        .unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    // 3. Transfer curve threshold node drags horizontally.
    let curve_handle = visual
        .debug_bounds(selector("compressor-curve-threshold-handle"))
        .expect("curve threshold handle");
    let c_start = curve_handle.center();
    let c_moved = point(c_start.x - px(24.0), c_start.y);
    visual.simulate_mouse_down(c_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(c_moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(c_moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert!(read_param(cx, 1) < initial_thresh - 3.0);

    // 4. Activity view threshold handle drags vertically.
    let activity_tab = visual
        .debug_bounds(selector("compressor-view-activity"))
        .expect("activity tab");
    visual.simulate_click(activity_tab.center(), Modifiers::default());
    visual.run_until_parked();
    let before_act = read_param(cx, 1);
    let act_handle = visual
        .debug_bounds(selector("compressor-activity-threshold-handle"))
        .expect("activity threshold handle");
    let a_start = act_handle.center();
    let a_moved = point(a_start.x, a_start.y - px(20.0));
    visual.simulate_mouse_down(a_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(a_moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(a_moved, MouseButton::Left, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert!(read_param(cx, 1) > before_act + 3.0);

    // The main output knob stays usable without opening either optional panel.
    let output: &'static str =
        Box::leak(format!("device-{}-parameter-6-knob", device.value()).into_boxed_str());
    let knob = visual.debug_bounds(output).unwrap();
    for name in [
        "compressor-view-curve",
        "compressor-view-meters",
        "compressor-view-activity",
    ] {
        let tab = visual.debug_bounds(selector(name)).unwrap();
        visual.simulate_click(tab.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(output), Some(knob), "{name}");
        let start = knob.center();
        let end = point(start.x, start.y - px(20.0));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        wait_idle(cx);
        visual.run_until_parked();
        assert!(read_param(cx, 6) > initial_output, "{name} output drag");
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        wait_idle(cx);
        visual.run_until_parked();
        assert_eq!(read_param(cx, 6), initial_output);
    }
}

#[gpui::test]
fn compressor_attack_and_release_curves_select_preview_undo_redo_and_reopen(
    cx: &mut TestAppContext,
) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "curves".into(),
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
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.compressor",
            )),
            before: None,
        })
        .expect("compressor");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1100.0), px(640.0)));
    visual.run_until_parked();

    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let read_choice = |cx: &mut TestAppContext, param: u32| -> u32 {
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
                ParameterValue::Choice(v) => v,
                other => panic!("expected choice, got {other:?}"),
            }
        })
    };
    let wait_idle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
    };

    let button = visual
        .debug_bounds(selector("compressor-toggle-advanced"))
        .unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    let body = visual.debug_bounds(selector("device-body")).expect("body");
    for name in [
        "compressor-attack-curve-preview",
        "compressor-release-curve-preview",
    ] {
        let preview = visual.debug_bounds(selector(name)).expect("curve preview");
        assert!(preview.origin.x >= body.origin.x);
        assert!(preview.origin.y >= body.origin.y);
        assert!(preview.origin.x + preview.size.width <= body.origin.x + body.size.width);
        assert!(preview.origin.y + preview.size.height <= body.origin.y + body.size.height);
        assert!(preview.size.height >= px(24.0));
    }
    assert!(
        visual
            .debug_bounds(selector("compressor-release-curve-illustrative"))
            .is_none(),
        "Exponential release is not illustrative"
    );

    // Select Slow Start (choice 3) for Attack Curve (param 19).
    let atk_sel = Box::leak(format!("device-{}-parameter-19", device.value()).into_boxed_str());
    let atk_pos = visual
        .debug_bounds(atk_sel)
        .expect("atk curve selector")
        .center();
    visual.simulate_click(atk_pos, Modifiers::default());
    visual.run_until_parked();
    let atk_opt =
        Box::leak(format!("device-{}-parameter-19-option-3", device.value()).into_boxed_str());
    let atk_opt_pos = visual
        .debug_bounds(atk_opt)
        .expect("slow start option")
        .center();
    visual.simulate_click(atk_opt_pos, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert_eq!(read_choice(cx, 19), 3);

    // Select Adaptive (choice 5) for Release Curve (param 20).
    let rel_sel = Box::leak(format!("device-{}-parameter-20", device.value()).into_boxed_str());
    let rel_pos = visual
        .debug_bounds(rel_sel)
        .expect("rel curve selector")
        .center();
    visual.simulate_click(rel_pos, Modifiers::default());
    visual.run_until_parked();
    let rel_opt =
        Box::leak(format!("device-{}-parameter-20-option-5", device.value()).into_boxed_str());
    let rel_opt_pos = visual
        .debug_bounds(rel_opt)
        .expect("adaptive option")
        .center();
    visual.simulate_click(rel_opt_pos, Modifiers::default());
    wait_idle(cx);
    visual.run_until_parked();
    assert_eq!(read_choice(cx, 20), 5);
    assert!(
        visual
            .debug_bounds(selector("compressor-release-curve-illustrative"))
            .is_some(),
        "Adaptive release shows illustrative indicator"
    );

    // Undo restores Release Curve to Exponential and hides illustrative indicator; Redo restores it.
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    wait_idle(cx);
    visual.run_until_parked();
    assert_eq!(read_choice(cx, 20), 0);
    assert!(
        visual
            .debug_bounds(selector("compressor-release-curve-illustrative"))
            .is_none()
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    wait_idle(cx);
    visual.run_until_parked();
    assert_eq!(read_choice(cx, 20), 5);

    // Save & reopen persists both Attack Curve (3) and Release Curve (5).
    let expected = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state()
            .clone()
    });
    let _temp_file = crate::test_temp::TestTempFile::new("hex-compressor-curves", "hex");
    let path = _temp_file.path().to_path_buf();
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    wait_idle(cx);
    let reload = Service::new(48_000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&reload);
    reload.submit(Request::Open(path.clone())).unwrap();
    let reopened = receive_service_event(&reload);
    assert!(reopened.error.is_none());
    assert_eq!(
        reopened.state.project.device(device).unwrap().state(),
        &expected
    );
    let _ = std::fs::remove_file(path);
}
