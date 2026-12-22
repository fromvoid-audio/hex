use super::device_comparison_tests::Directory;
use super::*;

fn save_button(visual: &mut VisualTestContext, device: DeviceId) -> Bounds<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("device-preset-menu-{}", device.value()).into_boxed_str(),
        ))
        .expect("discoverable save action")
}

fn click_save(visual: &mut VisualTestContext, device: DeviceId) {
    let bounds = save_button(visual, device);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    if let Some(menu) = visual.debug_bounds("context-menu-panel") {
        visual.simulate_click(
            point(menu.center().x, menu.top() + px(38.0)),
            Modifiers::default(),
        );
        visual.run_until_parked();
    }
}

#[gpui::test]
fn sidebar_menu_keyboard_saves_default_to_configured_disk_and_retires_when_hidden(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let (service, _, track, device, _, _) = actor_utility_fixture();
    service
        .submit(Request::SetDeviceParameter {
            device,
            parameter: hex_lattice_contract::ParameterId::from_static(1),
            value: ParameterValue::Float(0.42),
        })
        .unwrap();
    let event = receive_service_event(&service);
    assert!(event.error.is_none());
    let state = event.state;
    let original = state.project.clone();
    let revision = state.revision;
    let expected = state
        .project
        .device(device)
        .unwrap()
        .state()
        .payload()
        .to_vec();
    let (handle, editor) = directory.window(cx, service, state, track, None);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let title = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(title.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("shift-f10");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .map(|i| i.label)
                .collect::<Vec<_>>(),
            [
                "load preset",
                "save preset",
                "save as default",
                "capture loudness reference",
                "group in container",
                "capture sound a",
                "capture sound b",
            ]
        )
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|window, app| {
        editor.read_with(app, |view, _| {
            assert!(
                view.device_panel
                    .chain_window
                    .device_is_focused(device, window)
            )
        })
    });
    visual.simulate_keystrokes("shift-f10");
    visual.run_until_parked();
    visual.simulate_keystrokes("down down enter");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    let root = editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        view.browser.data_directory().unwrap().to_path_buf()
    });
    assert!(root.starts_with(&directory.0));
    let file = root.join("device-defaults/v1/effect/device-hex.utility.hex-device-preset.json");
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(json["nodes"][0]["payload"], serde_json::json!(expected));
    visual.run_until_parked();
    let button = save_button(&mut visual, device);
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none())
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.utility"
            )),
            before: None,
        }));
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(
            devices.len(),
            original.track(track).unwrap().devices().len() + 1
        );
        let added = devices.last().unwrap();
        assert_ne!(added.id(), device);
        assert_eq!(added.state().payload(), expected);
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.tracks(),
            original.tracks()
        )
    });
}

#[gpui::test]
fn return_and_main_menu_ownership_refuses_a_stale_action_and_saves_the_main_state(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let (service, state, track, bus, returned, _) = actor_return_utility_fixture();
    let main_state = hex_engine::patch_native_device_parameter_for_class(
        NativeDeviceClass::Effect,
        state.project.device(returned).unwrap().state(),
        hex_lattice_contract::ParameterId::from_static(1),
        ParameterValue::Float(0.42),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: main_state.clone(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let main = state.project.main_devices()[0].id();
    let original = state.project.clone();
    let (handle, editor) = directory.window(cx, service, state, track, Some(bus));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let button = save_button(&mut visual, returned);
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    let stale = editor.read_with(cx, |view, _| {
        view.interaction.context_menu.as_ref().unwrap().items[2]
            .action
            .clone()
    });
    visual.update(|window, app| {
        editor.update(app, |view, cx| {
            super::super::select_main(view, window, cx);
        });
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none())
    });
    editor.update_in(&mut visual, |view, window, cx| {
        view.perform_device_preset_action(
            match stale {
                super::super::super::context_menu::EditorContextAction::DevicePreset(intent) => {
                    intent
                }
                _ => panic!("preset intent"),
            },
            window,
            cx,
        )
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(view.state.as_ref().unwrap().project, original);
    });
    let button = save_button(&mut visual, main);
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("down down enter");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    let root = editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.state.as_ref().unwrap().project, original);
        view.browser.data_directory().unwrap().to_path_buf()
    });
    let json: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            root.join("device-defaults/v1/effect/device-hex.utility.hex-device-preset.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        json["nodes"][0]["payload"],
        serde_json::json!(main_state.payload())
    );
}

#[gpui::test]
fn device_preset_rendered_save_cancel_and_stale_dialog_preserve_project(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let original = state.project.clone();
    let revision = state.revision;
    let owner = hex_session::service::preset::Owner {
        project_generation: 0,
        revision,
        device,
        class: NativeDeviceClass::Effect,
        type_id: state.project.device(device).unwrap().state().type_id(),
    };
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let save = save_button(&mut visual, device);
    let load = visual
        .debug_bounds(Box::leak(
            format!("device-preset-menu-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(load.size.width > px(0.0));
    let frame = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(save.origin.x >= frame.origin.x && save.right() <= frame.right());
    assert!(load.origin.x >= frame.origin.x && load.right() <= frame.right());
    click_save(&mut visual, device);
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(!view.device_panel.preset_dialog_open);
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert_eq!(view.worker_requests_pending, 0);
    });
    editor.update(cx, |view, cx| {
        view.choose_device_preset(
            hex_session::service::preset::Owner {
                project_generation: 99,
                ..owner
            },
            std::path::PathBuf::from("should-not-exist.hex-device-preset.json"),
            true,
            cx,
        );
        assert!(view.error.as_deref().unwrap().contains("project changed"));
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn device_preset_rendered_save_and_worker_load_one_history_step(cx: &mut TestAppContext) {
    let (service, state, track, device, parameter, original_bool) = actor_utility_fixture();
    let original = state.project.clone();
    let directory = crate::test_temp::TestTempDir::new("hex-preset-ui");
    let path = directory.join("user.hexpreset");
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(cx, |view, _| {
        view.browser.directory = directory.path().to_owned();
        view.browser.places.push(directory.path().to_owned());
    });
    click_save(&mut visual, device);
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_input(path.file_stem().unwrap().to_str().unwrap());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    assert!(path.exists());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
    click_toggle(&mut visual, device, parameter);
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    let changed = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let owner = hex_session::service::preset::Owner {
            project_generation: view.project_generation,
            revision: state.revision,
            device,
            class: NativeDeviceClass::Effect,
            type_id: state.project.device(device).unwrap().state().type_id(),
        };
        // The test platform has no open-file prompt implementation. Exercise
        // the actual chosen-path callback and worker instead of faking a dialog.
        view.choose_device_preset(owner, path.clone(), false, cx);
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert!(view.error.is_none(), "{:?}", view.error);
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, changed)
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            bool_value(view.state.as_ref().unwrap(), track, device, parameter),
            original_bool
        )
    });
    // TestTempDir cleans up `directory` on drop.
}

#[gpui::test]
fn device_preset_return_owner_exposes_actions_and_cancel_keeps_sends(cx: &mut TestAppContext) {
    let (service, state, track, return_track, device, _) = actor_return_utility_fixture();
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click_save(&mut visual, device);
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn device_preset_operator_header_saves_complete_native_state(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, _, _, _) = actor_utility_fixture();
    let device = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    service
        .submit(Request::ReplaceNativeDevice {
            device,
            class: NativeDeviceClass::Instrument,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.instrument.operator",
            )),
        })
        .unwrap();
    let replaced = receive_service_event(&service);
    assert!(replaced.error.is_none());
    service
        .submit(Request::SetDeviceParameter {
            device,
            parameter: hex_lattice_contract::ParameterId::from_static(1),
            value: ParameterValue::Float(1.2345),
        })
        .unwrap();
    let replaced = receive_service_event(&service);
    assert!(replaced.error.is_none());
    let original_revision = replaced.state.revision;
    let original = replaced.state.project.clone();
    let directory = crate::test_temp::TestTempDir::new("hex-operator-preset-ui");
    let path = directory.join("operator.hexpreset");
    let (handle, editor) = actor_editor_window(cx, service, replaced.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let save = save_button(&mut visual, device);
    let load = visual
        .debug_bounds(Box::leak(
            format!("device-preset-menu-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let frame = visual
        .debug_bounds(Box::leak(
            format!("instrument-device-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(save.right() <= frame.right() && load.right() <= frame.right());
    let oscillator = visual
        .debug_bounds(Box::leak(
            format!("operator-page-{}-oscillator", device.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(oscillator.center(), Modifiers::default());
    visual.run_until_parked();
    let ratio = hex_lattice_contract::ParameterId::from_static(1);
    let assert_draft = |visual: &mut VisualTestContext, focused, editing, text: &str| {
        visual.update(|window, cx| {
            editor.read_with(cx, |view, cx| {
                let ParameterControl::Float { entity, .. } = &view.device_panel.controls
                    [&ParameterKey {
                        device,
                        parameter: ratio,
                    }]
                else {
                    panic!("ratio control");
                };
                let control = entity.read(cx);
                assert_eq!(
                    gpui::Focusable::focus_handle(control, cx).is_focused(window),
                    focused
                );
                assert_eq!(control.is_editing(), editing);
                assert_eq!(control.display_text(), text);
                assert_eq!(control.value(), f64::from(1.2345_f32));
                assert_eq!(view.state.as_ref().unwrap().project, original);
                assert_eq!(view.state.as_ref().unwrap().revision, original_revision);
                assert_eq!(view.worker_requests_pending, 0);
                assert!(view.pending_requests.is_empty());
            });
        });
    };
    enter_typed_value(&mut visual, device, ratio, "--");
    assert_draft(&mut visual, true, true, "--");
    click_save(&mut visual, device);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            !view.device_panel.preset_dialog_open,
            "invalid current draft must refuse save"
        );
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert_eq!(view.state.as_ref().unwrap().revision, original_revision);
        assert_eq!(view.worker_requests_pending, 0);
    });
    assert!(!path.exists());
    assert_draft(&mut visual, false, true, "--");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_draft(&mut visual, false, true, "--");
    let field = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-value", device.value()).into_boxed_str(),
        ))
        .unwrap();
    // Save moved focus to its card. Reclick must retain the invalid draft;
    // only Escape delivered to this focused input may cancel it.
    visual.simulate_click(field.center(), Modifiers::default());
    visual.run_until_parked();
    assert_draft(&mut visual, true, true, "--");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_draft(&mut visual, true, false, "1.23");
    visual.simulate_click(field.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&ParameterKey {
            device,
            parameter: ratio,
        }] else {
            panic!("ratio control");
        };
        assert!(entity.read(cx).is_editing());
        assert_eq!(entity.read(cx).display_text(), "1.23");
    });
    editor.update(cx, |view, _| {
        view.browser.directory = directory.path().to_owned();
        view.browser.places.push(directory.path().to_owned());
    });
    click_save(&mut visual, device);
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_input(path.file_stem().unwrap().to_str().unwrap());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    assert!(path.exists());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original);
        assert_eq!(
            view.state.as_ref().unwrap().revision,
            original_revision,
            "untouched rounded display must not author a preset-time edit"
        );
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SetDeviceParameter {
            device,
            parameter: hex_lattice_contract::ParameterId::from_static(1),
            value: ParameterValue::Float(0.27),
        }))
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let owner = hex_session::service::preset::Owner {
            project_generation: view.project_generation,
            revision: state.revision,
            device,
            class: NativeDeviceClass::Instrument,
            type_id: state.project.device(device).unwrap().state().type_id(),
        };
        view.choose_device_preset(owner, path.clone(), false, cx);
    });
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });
    editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.state.as_ref().unwrap().project, original);
    });
    // TestTempDir cleans up `directory` on drop.
}

#[gpui::test]
fn nested_device_control_and_preset_menu_target_the_child(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let directory = Directory::new();
    let (service, state, track, parent, _, _) = actor_utility_fixture();
    let original = state.project.device(parent).unwrap().state().clone();
    let gain = hex_engine::native_device_view(&original)
        .unwrap()
        .parameters
        .into_iter()
        .find(|parameter| parameter.descriptor.label == "gain")
        .unwrap()
        .descriptor
        .id;
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent,
                state: original.clone(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    assert!(event.error.is_none(), "{:?}", event.error);
    let Some(Created::Device(child)) = event.created else {
        panic!("nested device")
    };
    let (handle, editor) = directory.window(cx, service, event.state, track, None);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    enter_typed_value(&mut visual, child, gain, "6 db");
    editor.update(cx, |view, cx| {
        assert!(super::super::finalize_controls(view, cx))
    });
    pump_until(&editor, cx, |view| {
        matches!(
            parameter_value(view.state.as_ref().unwrap(), track, child, gain),
            ParameterValue::Float(value) if (value - 10.0_f32.powf(6.0 / 20.0)).abs() < 0.000_01
        )
    });
    visual.run_until_parked();
    let button = save_button(&mut visual, child);
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.selected_device, Some(child));
        assert!(view.interaction.context_menu.is_some());
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(parent).unwrap().state(), &original);
        assert_eq!(project.device(child).unwrap().parent(), Some(parent));
    });
    visual.simulate_keystrokes("escape");
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(child)
            .unwrap()
            .state()
            == &original
    });
}

#[gpui::test]
fn chain_title_drop_names_a_preset_in_the_browser_without_moving_the_device(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let samples = directory.0.join("samples");
    let folder = samples.join("presets");
    std::fs::create_dir(&folder).unwrap();
    let (service, state, track, device, parameter, _) = actor_utility_fixture();
    let original = state.project.clone();
    let (handle, editor) = directory.window(cx, service, state, track, None);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(900.)));
    editor.update(&mut visual, |view, cx| {
        view.browser.open = true;
        cx.notify();
    });
    visual.run_until_parked();
    let place = visual.debug_bounds("browser-place-0").unwrap().center();
    visual.simulate_click(place, Modifiers::default());
    visual.run_until_parked();
    let title = Box::leak(format!("device-drag-title-{}", device.value()).into_boxed_str());
    let path = samples.join("warm.hexpreset");
    let settled =
        |view: &EditorView| view.worker_requests_pending == 0 && view.pending_requests.is_empty();
    for (selector, destination, save) in [
        ("browser-files", &samples, false),
        ("browser-entry-0", &folder, false),
        ("browser-place-0", &samples, true),
    ] {
        let start = visual.debug_bounds(title).unwrap().center();
        let end = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            start + point(px(12.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let mut stale = view.device_panel.active_native_drag.clone().unwrap();
            stale.revision += 1;
            assert!(view.dragged_preset_target(&stale).is_none());
        });
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.device_panel.preset_dialog_open, "{:?}", view.error);
            assert_eq!(&view.browser.directory, destination);
            assert!(view.device_panel.active_native_drag.is_none());
        });
        assert!(visual.debug_bounds("browser-preset-draft").is_some());
        assert!(!path.exists());
        visual.simulate_input("warm");
        visual.simulate_keystrokes(if save { "enter" } else { "escape" });
        visual.run_until_parked();
        assert!(visual.debug_bounds("browser-preset-draft").is_none());
        pump_until(&editor, &mut visual, settled);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, original)
        });
    }
    let saved = std::fs::read(&path).unwrap();
    click_save(&mut visual, device);
    visual.simulate_input("warm");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
    click_toggle(&mut visual, device, parameter);
    pump_until(&editor, &mut visual, settled);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_ne!(view.state.as_ref().unwrap().project, original);
    });
    let preset = visual.debug_bounds("browser-entry-1").unwrap().center();
    visual.simulate_click(preset, Modifiers::default());
    visual.simulate_keystrokes("enter");
    pump_until(&editor, &mut visual, settled);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.state.as_ref().unwrap().project, original);
    });
}

#[gpui::test]
fn multi_selection_saves_a_browser_chain_and_loads_it_on_an_empty_track(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    service
        .submit(Request::Edit(
            hex_project::MidiCommand::AddMidiTrack {
                name: "receiver".into(),
            }
            .into(),
        ))
        .unwrap();
    let before = receive_service_event(&service).state;
    let receiver = before.project.tracks().last().unwrap().id();
    assert_ne!(receiver, track);
    let directory = crate::test_temp::TestTempDir::new("chain-preset-ui");
    let path = directory.join("keys.hexchain");
    let (handle, editor) = actor_editor_window(cx, service, before.clone(), track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|w, _| w.activate_window());
    visual.run_until_parked();
    editor.update(cx, |v, cx| {
        v.browser.directory = directory.path().to_owned();
        v.browser.places.push(directory.path().to_owned());
        v.device_panel.select_only(Some(instrument));
        v.device_panel.select_click(
            device,
            &[instrument, device],
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        cx.notify();
    });
    visual.run_until_parked();
    let button = save_button(&mut visual, device);
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    let index = editor.read_with(cx, |v, _| {
        v.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|i| i.label == "save selected chain")
            .unwrap()
    });
    for _ in 0..index {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-preset-draft").is_some());
    visual.simulate_input("keys");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    editor.read_with(cx, |v, _| {
        assert!(path.exists(), "{:?}", v.error);
        assert_eq!(v.state.as_ref().unwrap().project, before.project);
    });
    editor.update(cx, |v, cx| {
        v.selected_track = Some(receiver);
        v.device_panel.select_only(None);
        v.load_browser_device_preset(path, cx);
    });
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    editor.read_with(cx, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let p = &v.state.as_ref().unwrap().project;
        let new = p.track(receiver).unwrap();
        assert_eq!(
            new.instrument().unwrap().state(),
            before.project.device(instrument).unwrap().state()
        );
        assert_eq!(
            new.devices()[0].state(),
            before.project.device(device).unwrap().state()
        );
        assert_ne!(new.devices()[0].id(), device);
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0 && v.pending_requests.is_empty()
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let mut expected = before.project.snapshot();
        expected.next_id = p.snapshot().next_id;
        assert_eq!(p.snapshot(), expected);
    });
}

#[gpui::test]
fn sound_menus_restore_one_parameter_then_the_whole_bank(cx: &mut TestAppContext) {
    let (service, state, track, device, parameter, original) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state.clone(), track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|w, _| w.activate_window());
    visual.run_until_parked();
    let settle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |v| {
            v.worker_requests_pending == 0 && v.pending_requests.is_empty()
        });
        editor.read_with(cx, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            v.state.as_ref().unwrap().clone()
        })
    };
    let choose = |visual: &mut VisualTestContext, cx: &mut TestAppContext, label: &str| {
        if label.starts_with("value") {
            visual.update(|w, c| {
                editor.update(c, |v, c| {
                    assert!(v.open_parameter_automation_menu(
                        point(px(270.), px(190.)),
                        device,
                        hex_lattice_contract::DeviceAutomationTarget::Parameter(parameter),
                        w,
                        c
                    ));
                })
            });
        } else {
            let button = save_button(visual, device);
            visual.simulate_click(button.center(), Modifiers::default());
        }
        visual.run_until_parked();
        let index = editor.read_with(cx, |v, _| {
            v.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .position(|i| i.label == label)
                .unwrap()
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let next = settle(cx);
        visual.run_until_parked();
        next
    };
    let a = choose(&mut visual, cx, "capture sound a");
    assert!(
        a.project
            .track_sound(track, hex_project::DeviceVariant::A)
            .is_some()
    );
    editor.update(cx, |v, _| {
        assert!(v.enqueue(Request::SetDeviceParameter {
            device,
            parameter,
            value: ParameterValue::Bool(!original)
        }))
    });
    settle(cx);
    let gain = hex_lattice_contract::ParameterId::from_static(1);
    editor.update(cx, |v, _| {
        assert!(v.enqueue(Request::SetDeviceParameter {
            device,
            parameter: gain,
            value: ParameterValue::Float(0.42)
        }))
    });
    settle(cx);
    visual.run_until_parked();
    let b = choose(&mut visual, cx, "capture sound b");
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(&b.project).unwrap()).unwrap(),
        *b.project
    );
    let one = choose(&mut visual, cx, "value from sound a");
    assert_eq!(
        parameter_value(&one, track, device, parameter),
        ParameterValue::Bool(original)
    );
    assert_eq!(
        parameter_value(&one, track, device, gain),
        parameter_value(&b, track, device, gain)
    );
    let all = choose(&mut visual, cx, "recall sound a");
    assert_eq!(all.project.device(device), state.project.device(device));
    let device_only = choose(&mut visual, cx, "device from sound b");
    assert_eq!(device_only.project.device(device), b.project.device(device));
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    assert_eq!(settle(cx).project, all.project);
}

#[gpui::test]
fn right_click_groups_selected_effects_at_full_mix(cx: &mut TestAppContext) {
    let (service, _, track, first) =
        actor_native_effect_fixture(hex_devices::utility::UTILITY_TYPE_ID);
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_devices::utility::UTILITY_TYPE_ID,
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Some(Created::Device(second)) = event.created else {
        panic!("effect")
    };
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(800.)));
    visual.run_until_parked();
    let mut title = |device: DeviceId| {
        visual
            .debug_bounds(Box::leak(
                format!("device-drag-title-{}", device.value()).into_boxed_str(),
            ))
            .unwrap()
            .center()
    };
    let a = title(first);
    let b = title(second);
    visual.simulate_click(a, Modifiers::default());
    visual.simulate_click(
        b,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    visual.simulate_mouse_down(a, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(a, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    let index = editor.read_with(cx, |view, _| {
        assert!(view.device_panel.is_selected(first) && view.device_panel.is_selected(second));
        view.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|item| item.label == "group in container")
            .unwrap()
    });
    for _ in 0..index {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    pump_until(&editor, cx, |view| {
        view.pending_requests.is_empty() && view.worker_requests_pending == 0
    });
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let group = project
            .device(first)
            .unwrap()
            .parent()
            .expect("grouped effect");
        assert_eq!(project.device(second).unwrap().parent(), Some(group));
        let state = project.device(group).unwrap().state();
        assert_eq!(state.type_id(), hex_devices::container::TYPE_ID);
        assert_eq!(
            hex_engine::native_device_parameter(
                state,
                hex_lattice_contract::ParameterId::from_static(1)
            )
            .unwrap(),
            ParameterValue::Float(100.0)
        );
    });
}
