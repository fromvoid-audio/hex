//! Native search input, list keyboard ownership and real catalog activation.
use super::*;
fn click(visual: &mut VisualTestContext, id: &'static str) {
    let bounds = visual.debug_bounds(id).unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

fn open_add_picker(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    if visual.debug_bounds("device-chain-empty-add").is_some() {
        click(visual, "device-chain-empty-add");
    } else {
        let first = editor.read_with(&*visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let owner = view.device_panel.owner.expect("active device panel owner");
            *section_chain_ids(project, owner, hex_project::DeviceChainSection::Main)
                .first()
                .expect("populated main chain")
        });
        device_add::reveal_and_click_after(editor, visual, first);
    }
}
#[gpui::test]
fn native_picker_search_clear_keyboard_cancel_and_one_insertion(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, state, track, _, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    for (iteration, dimensions) in [(880.0, 540.0), (1440.0, 800.0)].into_iter().enumerate() {
        visual.simulate_resize(size(px(dimensions.0), px(dimensions.1)));
        visual.run_until_parked();
        let original = editor.read_with(&visual, |view, _| {
            view.state.as_ref().unwrap().project.snapshot()
        });
        assert!(!visual.update(|window, _| window.modal_panel_raised()));
        open_add_picker(&editor, &mut visual);
        assert!(visual.update(|window, _| window.modal_panel_raised()));
        visual.deactivate_window();
        assert!(!visual.update(|window, _| window.modal_panel_raised()));
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        assert!(visual.update(|window, _| window.modal_panel_raised()));
        let panel = visual.debug_bounds("device-picker-modal").unwrap();
        let popup = visual.debug_bounds("device-add-menu").unwrap();
        let input = visual.debug_bounds("device-picker-search").unwrap();
        assert!(popup.size.width <= px(360.0));
        assert!(popup.top() >= panel.top() && popup.bottom() <= panel.bottom());
        assert!(input.left() >= popup.left() && input.right() <= popup.right());
        visual.simulate_input("delay");
        visual.run_until_parked();
        assert!(visual.debug_bounds("add-native-effect-hex.delay").is_some());
        assert!(
            visual
                .debug_bounds("add-native-effect-hex.utility")
                .is_none()
        );
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("no such device");
        visual.run_until_parked();
        assert!(visual.debug_bounds("device-picker-empty").is_some());
        visual.simulate_keystrokes("cmd-z");
        pump_until(&editor, &mut visual, |view| !view.edit_pending());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original)
        });
        click(&mut visual, "device-picker-search-clear");
        assert!(visual.debug_bounds("device-picker-empty").is_none());
        assert!(
            visual
                .debug_bounds("add-native-effect-hex.utility")
                .is_some()
        );
        visual.simulate_keystrokes("down");
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        let first_row = if iteration == 0 {
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor)
                .ok()
                .and_then(|mut entries| (!entries.is_empty()).then(|| entries.remove(0)))
                .map_or("add-native-effect-hex.utility", |entry| {
                    Box::leak(
                        format!("add-native-midi-{}", entry.type_id.as_str().unwrap())
                            .into_boxed_str(),
                    )
                })
        } else {
            "device-picker-recent-0"
        };
        assert_eq!(
            visual.rendered_background(first_row),
            Some(
                gpui::rgb(crate::theme::color_in(
                    &visual,
                    crate::theme::PaletteRole::Primary
                ))
                .into()
            )
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(visual.debug_bounds("device-add-menu").is_none());
        assert!(!visual.update(|window, _| window.modal_panel_raised()));
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original)
        });
        open_add_picker(&editor, &mut visual);
        assert!(visual.update(|window, _| window.modal_panel_raised()));
        visual.simulate_input("hex.utility");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(!visual.update(|window, _| window.modal_panel_raised()));
        assert!(
            visual.debug_bounds("device-chain-loading-slot").is_some(),
            "the Track picker must paint while the worker result is held"
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
        });
        pump_until(&editor, &mut visual, |view| !view.edit_pending());
        visual.run_until_parked();
        assert!(visual.debug_bounds("device-chain-loading-slot").is_none());
        editor.read_with(&visual, |view, _| {
            assert!(!view.device_panel.add_menu_open);
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .devices()
                    .len(),
                2
            );
        });
        visual.update(|window, cx| {
            editor.read_with(cx, |view, _| assert!(view.focus.is_focused(window)))
        });
        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, &mut visual, |view| !view.edit_pending());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let mut restored = view.state.as_ref().unwrap().project.snapshot();
            restored.next_id = original.next_id;
            assert_eq!(restored, original);
        });
    }
    // Buses never advertise instruments as working insertion choices.
    editor.update(&mut visual, |view, cx| {
        view.selected_track = None;
        view.device_panel.main_selected = Some(view.project_generation);
        cx.notify();
    });
    visual.run_until_parked();
    open_add_picker(&editor, &mut visual);
    visual.simulate_input("instrument");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-picker-empty").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // Catalog failures stay visible without modifying canonical project data.
    let (original, catalog) = editor.update(&mut visual, |view, cx| {
        let original = view.state.as_ref().unwrap().project.snapshot();
        let catalog = view
            .device_panel
            .effect_catalog
            .replace(Err("fixture catalog failure".into()));
        cx.notify();
        (original, catalog)
    });
    open_add_picker(&editor, &mut visual);
    assert!(visual.debug_bounds("device-picker-error-0").is_some());
    visual.simulate_keystrokes("escape");
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
        view.device_panel.effect_catalog = catalog;
    });
}

#[gpui::test]
fn native_picker_replacement_keeps_the_instrument_until_its_terminal(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, state, track, _, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        let state = hex_engine::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            hex_lattice_contract::DeviceTypeId::from_static("hex.test.sine"),
        )
        .unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state }
        ))));
    });
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    visual.run_until_parked();
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let device = original.track(track).unwrap().instrument().unwrap().id();
    let card = Box::leak(format!("device-drop-card-{}", device.value()).into_boxed_str());

    open_add_picker(&editor, &mut visual);
    visual.simulate_input("hex.instrument.operator");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let proposal = visual.debug_bounds("device-chain-loading-slot").unwrap();
    assert!(proposal.right() <= visual.debug_bounds(card).unwrap().left());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original);
    });

    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-chain-loading-slot").is_none());
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let after = state.project.track(track).unwrap();
        let instrument = after.instrument().unwrap();
        assert_eq!(instrument.id(), device);
        assert_eq!(
            instrument.state().type_id().as_str().unwrap(),
            "hex.instrument.operator"
        );
        assert_eq!(after.devices(), original.track(track).unwrap().devices());
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.track(track),
            original.track(track)
        );
    });
}

#[gpui::test]
fn device_picker_plus_on_first_effect_of_multi_effect_track_inserts_native_instrument(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, state, track, first_effect, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.0), px(800.0)));
    editor.update(&mut visual, |view, _| {
        if view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_some()
        {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track }
            ))));
        }
        let eq_state = hex_engine::default_native_device_state(
            hex_lattice_contract::DeviceTypeId::from_static("hex.eq"),
        )
        .unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: eq_state,
            }
        ))));
    });
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    visual.run_until_parked();

    let (second_effect, effects_before) = editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert!(track_ref.instrument().is_none());
        assert_eq!(track_ref.devices().len(), 2);
        assert_eq!(track_ref.devices()[0].id(), first_effect);
        (track_ref.devices()[1].id(), track_ref.devices().to_vec())
    });

    // Reveal and click `+` on the first effect card (so `before == Some(second_effect)`), then pick a native instrument.
    device_add::reveal_and_click_after(&editor, &mut visual, first_effect);
    visual.simulate_input("hex.test.sine");
    visual.simulate_keystrokes("enter");
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(
            view.error.is_none(),
            "adding native instrument from first effect `+` must succeed: {:?}",
            view.error
        );
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        let instrument = track_ref
            .instrument()
            .expect("native instrument must be inserted");
        assert_eq!(
            instrument.state().type_id().as_str().unwrap(),
            "hex.test.sine"
        );
        assert_eq!(track_ref.devices(), effects_before.as_slice());
        assert_eq!(track_ref.devices()[1].id(), second_effect);
    });
}

#[gpui::test]
fn device_picker_offers_instruments_and_effects_on_a_group(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, state, track, _, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.0), px(800.0)));
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }
        ))));
    });
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    let group_track = editor.update(&mut visual, |view, cx| {
        let group = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|t| t.is_group())
            .expect("group track")
            .id();
        view.selected_track = Some(group);
        view.device_panel.owner = Some(DevicePanelOwner::Track(group));
        cx.notify();
        group
    });
    visual.run_until_parked();

    open_add_picker(&editor, &mut visual);
    visual.simulate_input("instrument");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("add-native-instrument-hex.test.sine")
            .is_some(),
        "group track device picker must offer native instruments"
    );

    click(&mut visual, "device-picker-search-clear");
    visual.simulate_input("hex.utility");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("add-native-effect-hex.utility")
            .is_some(),
        "group track device picker must still offer native effects"
    );
    visual.simulate_keystrokes("enter");
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let group = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(group_track)
            .unwrap();
        assert_eq!(group.devices().len(), 1);
        assert_eq!(
            group.devices()[0].state().type_id().as_str().unwrap(),
            "hex.utility"
        );
    });
}

pub(in super::super) fn picker_test_catalog() -> hex_plugin_catalog::Catalog {
    let fx_cid = [0x11_u8; 16];
    let inst_cid = [0x22_u8; 16];
    let path = std::path::PathBuf::from("/Library/Audio/Plug-Ins/VST3/FixturePack.vst3");
    let report = serde_json::from_value(serde_json::json!({
        "profile": "explicit-user-trusted-macos-factory-only",
        "request": 1,
        "generation": 1,
        "receipt_sha256": "a".repeat(64),
        "helper_sha256": "b".repeat(64),
        "bundle": {
            "supplied_path": path,
            "canonical_path": path,
            "info_sha256": "c".repeat(64)
        },
        "executable": {
            "relative_path": "Contents/MacOS/FixturePack",
            "sha256": "d".repeat(64),
            "image": "thin_arm64"
        },
        "bundle_identifier": "org.hex.fixturepack",
        "interruption": null,
        "error": null,
        "stdout": "",
        "stderr": "",
        "cleanup": {
            "direct_reaped": true,
            "direct_exit_code": 0,
            "direct_exit_signal": null,
            "custody_lost": false,
            "cleanup_unconfirmed": false,
            "exit_observed_before_signals": true,
            "original_group_term": { "status": "absent" },
            "original_group_kill": { "status": "absent" },
            "direct_kill": null,
            "descendants": "unknown",
            "pending": false
        },
        "discovery": {
            "request": 1,
            "sdk": "3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96",
            "public_sdk": "586dc5e6c8012c3e4b01c79389375cbe96bdb1da",
            "platform": "darwin-arm64",
            "factory_flags": 0,
            "vendor": "Fixture Vendor",
            "url": "",
            "email": "",
            "classes": [
                {
                    "cid": fx_cid.to_vec(),
                    "cardinality": 1,
                    "category": "Audio Module Class",
                    "name": "Fixture Reverb",
                    "class_flags": 0,
                    "subcategories": "Fx|Reverb",
                    "class_vendor": "Fixture Vendor",
                    "class_version": "1",
                    "class_sdk_version": "3.8"
                },
                {
                    "cid": inst_cid.to_vec(),
                    "cardinality": 1,
                    "category": "Audio Module Class",
                    "name": "Fixture Synth",
                    "class_flags": 0,
                    "subcategories": "Instrument|Synth",
                    "class_vendor": "Fixture Vendor",
                    "class_version": "1",
                    "class_sdk_version": "3.8"
                }
            ]
        }
    }))
    .expect("valid fixture report");
    let mut catalog = hex_plugin_catalog::Catalog::default();
    catalog
        .record(path, Ok((report, "e".repeat(40))))
        .expect("record fixture catalog");
    catalog
}

#[gpui::test]
fn device_picker_lists_filters_gates_and_dispatches_discovered_vst3_plugins(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, _, track, first_effect, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let return_id = state.project.return_tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.0), px(800.0)));
    // The catalog loaded at startup would replace the fixture.
    visual.run_until_parked();

    let fx_hex = "11".repeat(16);
    let inst_hex = "22".repeat(16);
    let catalog = picker_test_catalog();
    editor.update(&mut visual, |view, cx| {
        view.apply_plugin_catalog(catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();

    // Ordinary track shows both VST3 effect and VST3 instrument when searching.
    let track_fx_selector: &'static str =
        Box::leak(format!("add-vst3-track-effect-{fx_hex}").into_boxed_str());
    let track_inst_selector: &'static str =
        Box::leak(format!("add-vst3-track-instrument-{inst_hex}").into_boxed_str());
    open_add_picker(&editor, &mut visual);
    visual.simulate_input("vst3");
    visual.run_until_parked();
    assert!(visual.debug_bounds(track_fx_selector).is_some());
    assert!(visual.debug_bounds(track_inst_selector).is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Main bus and Return bus show VST3 effects and hide VST3 instruments.
    for (owner, prefix) in [
        (DevicePanelOwner::Main, "main"),
        (DevicePanelOwner::Return(return_id), "return"),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.selected_track = None;
            view.session_grid.focused_return = match owner {
                DevicePanelOwner::Return(id) => Some(id),
                _ => None,
            };
            view.device_panel.main_selected =
                (owner == DevicePanelOwner::Main).then_some(view.project_generation);
            cx.notify();
        });
        visual.run_until_parked();
        open_add_picker(&editor, &mut visual);
        visual.simulate_input("Fixture");
        visual.run_until_parked();
        let bus_fx: &'static str =
            Box::leak(format!("add-vst3-{prefix}-effect-{fx_hex}").into_boxed_str());
        let bus_inst: &'static str =
            Box::leak(format!("add-vst3-{prefix}-instrument-{inst_hex}").into_boxed_str());
        assert!(
            visual.debug_bounds(bus_fx).is_some(),
            "{prefix} picker must show VST3 effects"
        );
        assert!(
            visual.debug_bounds(bus_inst).is_none(),
            "{prefix} picker must hide VST3 instruments"
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
    }

    // Clicking `+` under the instrument's meter on the track and activating the
    // VST3 effect dispatches a pending plugin insertion with `before = Some(first_effect)`.
    editor.update(&mut visual, |view, cx| {
        view.session_grid.focused_return = None;
        view.device_panel.main_selected = None;
        view.selected_track = Some(track);
        cx.notify();
    });
    visual.run_until_parked();
    let instrument_id = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
    });
    device_add::reveal_and_click_after(&editor, &mut visual, instrument_id);
    visual.simulate_input("Fixture Reverb");
    visual.run_until_parked();
    assert!(visual.debug_bounds(track_fx_selector).is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.add_menu_open);
        assert!(view.error.is_none(), "{:?}", view.error);
        let pending = view
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .expect("activating VST3 from post-meter `+` must enqueue plugin insertion");
        assert_eq!(
            pending.proposal.destination,
            hex_session::service::PluginEffectDestination::Track(track)
        );
        assert_eq!(pending.proposal.before, Some(first_effect));
    });
}

#[gpui::test]
fn device_picker_shows_ten_global_recent_devices_filters_by_owner_and_persists(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_text_input_keys);
    let (service, state, track, _, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.0), px(800.0)));
    let wait_recent_io = |editor: &Entity<EditorView>, visual: &mut VisualTestContext| {
        let until = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.read_with(&*visual, |view, _| view.settings.recent_devices.io_idle()) {
                return;
            }
            assert!(
                std::time::Instant::now() < until,
                "recent devices io did not settle"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    wait_recent_io(&editor, &mut visual);

    // Initially no recent section is shown.
    open_add_picker(&editor, &mut visual);
    assert!(
        visual
            .debug_bounds("device-picker-recent-section")
            .is_none()
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Insert 3 devices through the `+` modal (effect, effect, instrument).
    for query in ["hex.delay", "hex.eq", "hex.instrument.operator"] {
        open_add_picker(&editor, &mut visual);
        visual.simulate_input(query);
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        pump_until(&editor, &mut visual, |view| !view.edit_pending());
        wait_recent_io(&editor, &mut visual);
    }

    let expected_first_three = [
        hex_preferences::RecentDevice::Native {
            type_id: "hex.instrument.operator".into(),
        },
        hex_preferences::RecentDevice::Native {
            type_id: "hex.eq".into(),
        },
        hex_preferences::RecentDevice::Native {
            type_id: "hex.delay".into(),
        },
    ];
    let recent_path = editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.settings.recent_devices.devices.devices(),
            expected_first_three
        );
        view.settings.recent_devices.test_path().to_owned()
    });
    assert_eq!(
        hex_preferences::load_recent_devices(&recent_path)
            .unwrap()
            .devices(),
        expected_first_three,
        "recent devices must persist globally to recent-devices.json"
    );

    // Track picker shows the `recent` section when query is empty, hides it while searching.
    open_add_picker(&editor, &mut visual);
    assert!(
        visual
            .debug_bounds("device-picker-recent-section")
            .is_some()
    );
    assert!(visual.debug_bounds("device-picker-all-section").is_some());
    assert!(visual.debug_bounds("device-picker-recent-0").is_some());
    assert!(visual.debug_bounds("device-picker-recent-1").is_some());
    assert!(visual.debug_bounds("device-picker-recent-2").is_some());
    assert!(visual.debug_bounds("device-picker-recent-3").is_none());
    visual.simulate_input("delay");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("device-picker-recent-section")
            .is_none()
    );
    click(&mut visual, "device-picker-search-clear");
    assert!(
        visual
            .debug_bounds("device-picker-recent-section")
            .is_some()
    );

    // Activating the 3rd recent row (`hex.delay`) inserts it and promotes it to index 0.
    click(&mut visual, "device-picker-recent-2");
    pump_until(&editor, &mut visual, |view| !view.edit_pending());
    wait_recent_io(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.settings.recent_devices.devices.devices()[0],
            hex_preferences::RecentDevice::Native {
                type_id: "hex.delay".into(),
            }
        );
    });

    // On Main bus, instruments in global recents are filtered out while effects stay visible.
    editor.update(&mut visual, |view, cx| {
        view.selected_track = None;
        view.device_panel.main_selected = Some(view.project_generation);
        cx.notify();
    });
    visual.run_until_parked();
    open_add_picker(&editor, &mut visual);
    assert!(
        visual
            .debug_bounds("device-picker-recent-section")
            .is_some()
    );
    assert!(visual.debug_bounds("device-picker-recent-0").is_some());
    assert!(visual.debug_bounds("device-picker-recent-1").is_some());
    assert!(
        visual.debug_bounds("device-picker-recent-2").is_none(),
        "Main bus must exclude instruments from the displayed recent list"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Verify 10-item cap and global reload into a brand new EditorView sharing the same config dir.
    let catalog_ids: Vec<String> =
        hex_engine::native_device_catalog_for_class(NativeDeviceClass::Effect)
            .unwrap()
            .into_iter()
            .filter_map(|entry| entry.type_id.as_str().ok().map(str::to_owned))
            .take(hex_preferences::MAX_RECENT_DEVICES)
            .collect();
    assert!(
        catalog_ids.len() >= 10,
        "need at least 10 native effects to test the 10-device cap"
    );
    let seeded = hex_preferences::RecentDevices::new(catalog_ids.iter().map(|id| {
        hex_preferences::RecentDevice::Native {
            type_id: id.clone(),
        }
    }))
    .unwrap();
    hex_preferences::save_recent_devices(&recent_path, &seeded).unwrap();

    let (service2, state2, track2, _, _, _) = actor_utility_fixture();
    let config_dir = recent_path.parent().unwrap().to_owned();
    let handle2 = *cx.add_window(|_, _| gpui::Empty);
    let editor2 = cx
        .update_window(handle2, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_theme_preferences_path(
                    window,
                    cx,
                    service2,
                    Err("offline".into()),
                    config_dir.join("browser.json"),
                    config_dir.join("recent-projects.json"),
                    config_dir.join("theme.json"),
                )
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state2);
                view.selected_track = Some(track2);
                view.audio_detail.clip_view_open = true;
                view.device_panel.active = true;
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual2 = VisualTestContext::from_window(handle2, cx);
    visual2.simulate_resize(size(px(1440.0), px(800.0)));
    wait_recent_io(&editor2, &mut visual2);

    editor2.read_with(&visual2, |view, _| {
        assert_eq!(view.settings.recent_devices.devices, seeded);
    });
    open_add_picker(&editor2, &mut visual2);
    assert!(
        visual2
            .debug_bounds("device-picker-recent-section")
            .is_some()
    );
    assert!(visual2.debug_bounds("device-picker-recent-0").is_some());
    assert!(visual2.debug_bounds("device-picker-recent-9").is_some());
    assert!(visual2.debug_bounds("device-picker-recent-10").is_none());
}
