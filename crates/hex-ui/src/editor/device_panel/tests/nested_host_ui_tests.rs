//! Shared native device host nested-unit rendering, picker/browser insertion,
//! UI-only collapse, effective parent bypass, subtree copy, and refusal proofs (#6849).
use super::*;

#[gpui::test]
fn vector_to_delay_renders_full_card_meter_marker_collapse_power_and_descendant_edits(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    cx.update(hex_widgets::bind_numeric_control_keys);
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    let edit = |command| {
        service.submit(Request::Edit(command)).unwrap();
        let event = receive_service_event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };

    let Some(Created::Track(track)) = edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
        name: "vector".into(),
    }))
    .created
    else {
        panic!("track")
    };
    let operator_state = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let inserted = edit(Command::from(
        hex_project::DeviceCommand::InsertInstrument {
            track,
            state: operator_state,
        },
    ));
    let Some(Created::Device(vector_id)) = inserted.created else {
        panic!("vector")
    };
    let source_id = inserted
        .state
        .project
        .track(track)
        .unwrap()
        .source_id()
        .unwrap();

    let (handle, editor) = actor_editor_window(cx, service, inserted.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // Exposing the empty chain changes only the view. Its own + opens the picker.
    let before = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    let append_sel: &'static str =
        Box::leak(format!("device-{}-append-nested", vector_id.value()).into_boxed_str());
    assert!(visual.debug_bounds(append_sel).is_none());
    let nested_add_sel: &'static str =
        Box::leak(format!("device-{}-nested-toggle", vector_id.value()).into_boxed_str());
    let nested_add_bounds = visual
        .debug_bounds(nested_add_sel)
        .expect("vector nested insertion target");
    visual.simulate_click(nested_add_bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-picker-search").is_none());
    let empty = visual.debug_bounds(append_sel).expect("empty nested chain");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, before);
        assert_eq!(view.worker_requests_pending, 0);
    });
    visual.simulate_click(empty.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("add-nested-effect-hex.delay").is_some(),
        "admitted source effect hex.delay must appear in nested picker"
    );
    assert!(
        visual
            .debug_bounds("add-nested-effect-hex.limiter")
            .is_none(),
        "nonzero-latency hex.limiter must not appear in source nested picker"
    );
    // Offscreen rows also have debug bounds. Filter the picker before
    // clicking so catalog growth cannot send the click outside the list.
    let search = visual.debug_bounds("device-picker-search").unwrap();
    visual.simulate_click(search.center(), Modifiers::default());
    visual.simulate_keystrokes("hex.delay");
    visual.run_until_parked();
    let delay_row = visual
        .debug_bounds("add-nested-effect-hex.delay")
        .expect("delay picker row");
    let list = visual.debug_bounds("device-picker-list").unwrap();
    assert!(
        list.contains(&delay_row.center()),
        "{delay_row:?} in {list:?}"
    );
    visual.simulate_click(delay_row.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.native_source(source_id))
            .is_some_and(|s| s.post_instrument_effects().len() == 1)
    });
    visual.run_until_parked();

    let delay_id = editor.read_with(&visual, |view, _| {
        let source = view
            .state
            .as_ref()
            .unwrap()
            .project
            .native_source(source_id)
            .unwrap();
        let child = &source.post_instrument_effects()[0];
        assert_eq!(child.parent(), Some(vector_id));
        assert_eq!(child.state().type_id().as_str(), Ok("hex.delay"));
        child.id()
    });

    // Full 200px Delay card geometry, intervening meter/add, membership marker, and source housing.
    let delay_card_sel: &'static str =
        Box::leak(format!("effect-device-{}", delay_id.value()).into_boxed_str());
    let delay_card = visual
        .debug_bounds(delay_card_sel)
        .expect("full delay child card");
    assert_eq!(delay_card.size.height, px(DEVICE_FRAME_HEIGHT));
    assert_eq!(
        delay_card.size.width,
        px(delay_panel::FRAME_WIDTH + hex_widgets::DEVICE_FRAME_HEADER_WIDTH + device_meter::WIDTH)
    );
    let delay_meter_sel: &'static str =
        Box::leak(format!("device-{}-output-meter", delay_id.value()).into_boxed_str());
    let delay_add_sel: &'static str =
        Box::leak(format!("device-{}-add-after", delay_id.value()).into_boxed_str());
    let delay_marker_sel: &'static str =
        Box::leak(format!("device-nested-marker-{}", delay_id.value()).into_boxed_str());
    let delay_parent_depth_sel: &'static str =
        Box::leak(format!("device-nested-parent-{}-depth-1", vector_id.value()).into_boxed_str());
    assert!(visual.debug_bounds(delay_meter_sel).is_some());
    let marker = visual.debug_bounds(delay_marker_sel).unwrap();
    assert_eq!(marker.origin, delay_card.origin);
    assert_eq!(marker.bottom(), delay_card.bottom());
    assert_eq!(marker.right(), delay_card.right() - px(device_meter::WIDTH));
    let (_, edges, _) = visual
        .rendered_border(delay_marker_sel)
        .expect("nested bracket");
    assert_eq!(edges.left, gpui::ScaledPixels::default());
    assert!(edges.top > gpui::ScaledPixels::default());
    assert_eq!(edges.top, edges.right);
    assert_eq!(edges.top, edges.bottom);
    assert!(visual.debug_bounds(delay_parent_depth_sel).is_some());
    let housing = visual
        .debug_bounds("source-chain-housing")
        .expect("source chain housing");
    assert!(housing.contains(&delay_card.center()));

    // The ordinary + beside the nested one stays on the track.
    let scroll = editor.read_with(&visual, |view, _| {
        view.device_panel.chain_window.scroll.clone()
    });
    let original = scroll.offset();
    scroll.set_offset(point(-scroll.max_offset().width, px(0.0)));
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    let outer = visual.debug_bounds(delay_add_sel).unwrap();
    assert!(
        visual
            .debug_bounds("device-chain-scroll")
            .unwrap()
            .contains(&outer.center())
    );
    assert!(visual.debug_bounds(append_sel).unwrap().right() < outer.left());
    visual.simulate_click(outer.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-add-menu").is_some());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            device_add::destination(view, DevicePanelOwner::Track(track)),
            Some(device_add::Destination::Chain {
                section: hex_project::DeviceChainSection::Main,
                before: None
            })
        );
    });
    visual.simulate_keystrokes("escape");
    scroll.set_offset(original);
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();

    // UI-only collapse hides Delay without sending any worker request or mutating project state.
    let (rev_before_collapse, project_before_collapse) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (state.revision, state.project.clone())
    });
    let toggle_sel = nested_add_sel;
    let toggle_bounds = visual
        .debug_bounds(toggle_sel)
        .expect("vector nested collapse toggle");
    visual.simulate_click(toggle_bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(delay_card_sel).is_none(),
        "collapsed parent hides nested child cards in the UI"
    );
    assert!(visual.debug_bounds(append_sel).is_none());
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, rev_before_collapse);
        assert_eq!(state.project, project_before_collapse);
        assert_eq!(view.worker_requests_pending, 0);
    });
    // Expand again restores the full child card.
    let toggle_bounds = visual
        .debug_bounds(toggle_sel)
        .expect("vector nested expand toggle");
    visual.simulate_click(toggle_bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(delay_card_sel).is_some());

    // Parent on/off uses effective unit bypass while preserving Delay's authored switch.
    let vector_bypass_sel: &'static str =
        Box::leak(format!("device-bypass-{}", vector_id.value()).into_boxed_str());
    let parent_off_marker_sel: &'static str =
        Box::leak(format!("device-bypass-parent-off-{}", delay_id.value()).into_boxed_str());
    assert!(visual.debug_bounds(parent_off_marker_sel).is_none());
    let bypass_bounds = visual
        .debug_bounds(vector_bypass_sel)
        .expect("vector power button");
    visual.simulate_click(bypass_bounds.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.device(vector_id))
            .is_some_and(hex_project::Device::bypassed)
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(parent_off_marker_sel).is_some(),
        "child must reflect effective ancestor bypass"
    );
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.device(vector_id).unwrap().bypassed());
        assert!(!project.device(delay_id).unwrap().bypassed());
        assert!(hex_engine::project_device_ancestor_bypassed(
            project, delay_id
        ));
    });
    // Turn Vector back on: Delay's authored switch (enabled) is preserved.
    let bypass_bounds = visual
        .debug_bounds(vector_bypass_sel)
        .expect("vector power button");
    visual.simulate_click(bypass_bounds.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.device(vector_id))
            .is_some_and(|d| !d.bypassed())
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(parent_off_marker_sel).is_none());

    // Descendant edit on Delay inside Vector + Undo restores original value.
    let dry_wet = hex_devices::delay::DRY_WET;
    let initial_wet = editor.read_with(&visual, |view, _| {
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(delay_id)
                .unwrap()
                .state(),
            dry_wet,
        )
        .unwrap()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SetDeviceParameter {
            device: delay_id,
            parameter: dry_wet,
            value: ParameterValue::Float(0.75),
        }));
    });
    pump_until(&editor, cx, |view| {
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(delay_id)
                .unwrap()
                .state(),
            dry_wet,
        )
        .ok()
            == Some(ParameterValue::Float(0.75))
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(delay_id)
                .unwrap()
                .state(),
            dry_wet,
        )
        .ok()
            == Some(initial_wet)
    });
}

#[gpui::test]
fn effect_host_nested_browser_drop_subtree_copy_and_refusal_preserve_project(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    let edit = |command| {
        service.submit(Request::Edit(command)).unwrap();
        let event = receive_service_event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };

    let Some(Created::Track(track)) = edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
        name: "fx".into(),
    }))
    .created
    else {
        panic!("track")
    };
    let midi_type = hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor)
        .unwrap()
        .remove(0)
        .type_id;
    let midi_ev = edit(Command::from(
        hex_project::DeviceCommand::InsertMidiProcessor {
            track,
            state: hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::MidiProcessor,
                midi_type,
            )
            .unwrap(),
        },
    ));
    let Some(Created::Device(midi_id)) = midi_ev.created else {
        panic!("midi processor")
    };
    let utility_type = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    let delay_type = hex_lattice_contract::DeviceTypeId::from_static("hex.delay");
    let root_ev = edit(Command::from(hex_project::DeviceCommand::InsertDevice {
        track,
        before: None,
        state: hex_engine::default_native_device_state_for_class(
            NativeDeviceClass::Effect,
            utility_type,
        )
        .unwrap(),
    }));
    let Some(Created::Device(root_id)) = root_ev.created else {
        panic!("root utility")
    };

    let (handle, editor) = actor_editor_window(cx, service, root_ev.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // No decorative nested slot on MIDI processor.
    let midi_nested_sel: &'static str =
        Box::leak(format!("device-{}-nested-slot", midi_id.value()).into_boxed_str());
    assert!(visual.debug_bounds(midi_nested_sel).is_none());

    // Browser drop into effect host nested slot inserts Delay as child of Utility.
    let (generation, revision) = editor.read_with(&visual, |view, _| {
        (
            view.project_generation,
            view.state.as_ref().unwrap().revision,
        )
    });
    let browser_delay = drag::NativeDeviceDrag {
        project_generation: generation,
        revision,
        source: drag::NativeDeviceDragSource::Browser {
            class: NativeDeviceClass::Effect,
            type_id: delay_type,
        },
        destination: std::rc::Rc::new(std::cell::Cell::new(None)),
        return_destination: std::rc::Rc::new(std::cell::Cell::new(None)),
    };
    editor.update(&mut visual, |view, cx| {
        view.drop_device_into_nested(&browser_delay, root_id, false, cx);
    });
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .is_some_and(|t| t.devices().len() == 2)
    });
    visual.run_until_parked();

    let child_id = editor.read_with(&visual, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices[0].id(), root_id);
        assert_eq!(devices[1].parent(), Some(root_id));
        assert_eq!(devices[1].state().type_id(), delay_type);
        devices[1].id()
    });
    let child_marker_sel: &'static str =
        Box::leak(format!("device-nested-marker-{}", child_id.value()).into_boxed_str());
    assert!(visual.debug_bounds(child_marker_sel).is_some());

    // Invalid (Instrument) and stale-revision browser drops into nested slot refuse cleanly.
    let (baseline_project, current_rev) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (state.project.clone(), state.revision)
    });
    let invalid_instrument = drag::NativeDeviceDrag {
        project_generation: generation,
        revision: current_rev,
        source: drag::NativeDeviceDragSource::Browser {
            class: NativeDeviceClass::Instrument,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
        },
        destination: std::rc::Rc::new(std::cell::Cell::new(None)),
        return_destination: std::rc::Rc::new(std::cell::Cell::new(None)),
    };
    let stale_delay = drag::NativeDeviceDrag {
        project_generation: generation,
        revision: current_rev.saturating_sub(1),
        source: drag::NativeDeviceDragSource::Browser {
            class: NativeDeviceClass::Effect,
            type_id: delay_type,
        },
        destination: std::rc::Rc::new(std::cell::Cell::new(None)),
        return_destination: std::rc::Rc::new(std::cell::Cell::new(None)),
    };
    editor.update(&mut visual, |view, cx| {
        view.drop_device_into_nested(&invalid_instrument, root_id, false, cx);
        assert!(view.device_panel.message.is_some());
        view.drop_device_into_nested(&stale_delay, root_id, false, cx);
        assert!(view.device_panel.message.is_some());
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, baseline_project);
        assert_eq!(view.worker_requests_pending, 0);
    });

    // Subtree duplicate (`d`) copies root + child atomically and one Undo removes the copy.
    let root_title_sel: &'static str =
        Box::leak(format!("device-drag-title-{}", root_id.value()).into_boxed_str());
    let root_bounds = visual.debug_bounds(root_title_sel).expect("root title");
    visual.simulate_click(root_bounds.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .is_some_and(|t| t.devices().len() == 4)
    });
    editor.read_with(&visual, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices[0].id(), root_id);
        assert_eq!(devices[1].parent(), Some(root_id));
        assert_eq!(devices[2].parent(), None);
        assert_eq!(devices[3].parent(), Some(devices[2].id()));
        assert_eq!(devices[3].state().type_id(), delay_type);
    });
    // The first subtree ends before another root. Append inside it without hovering.
    visual.run_until_parked();
    let append_sel =
        Box::leak(format!("device-{}-append-nested", root_id.value()).into_boxed_str());
    let append = visual.debug_bounds(append_sel).expect("nested append bar");
    assert!(append.left() >= visual.debug_bounds(child_marker_sel).unwrap().right());
    visual.simulate_click(append.center(), Modifiers::default());
    visual.run_until_parked();
    let row = visual
        .debug_bounds("add-nested-effect-hex.utility")
        .expect("nested picker");
    visual.simulate_click(row.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .is_some_and(|t| t.devices().len() == 5)
    });
    editor.read_with(&visual, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices[1].id(), child_id);
        assert_eq!(devices[2].parent(), Some(root_id));
        assert_eq!(devices[2].state().type_id(), utility_type);
        assert_eq!(devices[3].parent(), None);
        assert_eq!(devices[4].parent(), Some(devices[3].id()));
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .is_some_and(|t| t.devices().len() == 4)
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .is_some_and(|t| t.devices().len() == 2)
    });
}

#[gpui::test]
fn coincident_chain_ends_offer_each_parent_from_inside_out(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, root, _, _) = actor_utility_fixture();
    let authored = state.project.device(root).unwrap().state();
    let insert = |parent| {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertNestedDevice {
                    parent,
                    state: authored.clone(),
                },
            )))
            .unwrap();
        let event = receive_service_event(&service);
        let Some(Created::Device(id)) = event.created else {
            panic!("nested device: {:?}", event.error)
        };
        (id, event.state)
    };
    let (child, _) = insert(root);
    let (_, state) = insert(child);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(2400.0), px(800.0)));
    visual.run_until_parked();
    let mut previous = px(0.);
    for parent in [child, root] {
        let selector =
            Box::leak(format!("device-{}-append-nested", parent.value()).into_boxed_str());
        let bar = visual.debug_bounds(selector).unwrap();
        assert!(bar.left() > previous);
        previous = bar.right();
        visual.simulate_click(bar.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("device-add-menu").is_some(),
            "no menu for {parent:?} at {bar:?}"
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                device_add::nested_parent(view, DevicePanelOwner::Track(track)),
                Some(parent)
            );
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
    }
}

#[gpui::test]
fn browser_drag_reveals_empty_chain_and_can_cancel_or_drop_inside(cx: &mut TestAppContext) {
    let (service, state, track, parent) =
        actor_native_effect_fixture(hex_devices::container::TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    editor.update(cx, |view, cx| {
        view.browser.section = crate::editor::browser::BrowserSection::Instruments;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(1050.0)));
    visual.run_until_parked();
    let toggle: &'static str =
        Box::leak(format!("device-{}-nested-toggle", parent.value()).into_boxed_str());
    let slot: &'static str =
        Box::leak(format!("device-{}-append-nested", parent.value()).into_boxed_str());
    let button = visual.debug_bounds(toggle).unwrap();
    assert_eq!(
        visual.rendered_background(toggle),
        Some(rgb(theme::action_style(&visual).background).into()),
        "the closed chain has a neutral fill"
    );
    let scale = visual.update(|window, _| window.scale_factor());
    let (corners, _) = visual.rendered_surface_geometry(toggle).unwrap();
    assert_eq!(corners.top_left, (button.size.width / 2.0).scale(scale));
    visual.simulate_mouse_move(button.center(), None, Modifiers::default());
    visual.run_until_parked();
    for cancel in [true, false] {
        assert!(visual.debug_bounds(slot).is_none());
        let start = visual
            .debug_bounds("browser-device-effect-hex.utility")
            .unwrap()
            .center();
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            start + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(button.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let target = visual
            .debug_bounds(slot)
            .expect("reveal before drop")
            .center();
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(slot).is_some());
        assert_eq!(visual.debug_bounds(toggle), Some(button));
        assert_eq!(
            visual.rendered_background(toggle),
            Some(rgb(theme::color_in(&visual, theme::PaletteRole::Primary)).into()),
            "the open chain stays accented after the drag leaves the button"
        );
        if cancel {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project, original);
                assert_eq!(view.worker_requests_pending, 0);
            });
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
        } else {
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        }
    }
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()
            .len()
            == 2
    });
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let devices = project.track(track).unwrap().devices();
        assert_eq!(devices[0].id(), parent);
        assert_eq!(devices[1].parent(), Some(parent));
        assert_eq!(
            devices[1].state().type_id(),
            hex_devices::utility::UTILITY_TYPE_ID
        );
    });
}

#[gpui::test]
fn existing_eq_drops_into_saturator_with_undo(cx: &mut TestAppContext) {
    exercise_nested_effects(cx, hex_devices::saturator::SATURATOR_TYPE_ID);
}

#[gpui::test]
fn container_accepts_two_nested_effects_and_undo(cx: &mut TestAppContext) {
    exercise_nested_effects(cx, hex_devices::container::TYPE_ID);
}

fn exercise_nested_effects(cx: &mut TestAppContext, host: hex_lattice_contract::DeviceTypeId) {
    let (service, _, track, parent_id) = actor_native_effect_fixture(host);
    let insert = |type_id| {
        let state = hex_engine::default_native_device_state(type_id).unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                },
            )))
            .unwrap();
        let event = receive_service_event(&service);
        let Some(Created::Device(id)) = event.created else {
            panic!("effect")
        };
        (id, event)
    };
    let (eq, _) = insert(hex_devices::eq::EQ_TYPE_ID);
    let (utility, event) = insert(hex_devices::utility::UTILITY_TYPE_ID);
    let original = event.state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(3200.0), px(800.0)));
    visual.run_until_parked();
    let drop_on =
        |visual: &mut VisualTestContext, device: DeviceId, parent: DeviceId, suffix: &str| {
            let selector =
                Box::leak(format!("device-{}-{suffix}", parent.value()).into_boxed_str());
            let toggle = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-nested-toggle", parent.value()).into_boxed_str(),
                ))
                .unwrap()
                .center();
            let append: &'static str =
                Box::leak(format!("device-{}-append-nested", parent.value()).into_boxed_str());
            if suffix == "append-nested" {
                visual.simulate_click(toggle, Modifiers::default());
                visual.run_until_parked();
            }
            assert!(visual.debug_bounds(append).is_none());
            device_reorder_tests::drag_title(
                visual,
                device,
                parent,
                DevicePanelOwner::Track(track),
                true,
            );
            visual.simulate_mouse_move(toggle, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.debug_bounds(append).is_some(),
                device != parent_id,
                "reveal compatible chains before mouse up"
            );
            let target = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        };
    let settle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |view| {
            view.pending_requests.is_empty() && view.worker_requests_pending == 0
        });
    };
    for (device, suffix) in [(eq, "nested-toggle"), (utility, "append-nested")] {
        drop_on(&mut visual, device, parent_id, suffix);
        settle(cx);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.active_native_drag.is_none());
            let effect = view.state.as_ref().unwrap().project.device(device).unwrap();
            assert_eq!(
                effect.parent(),
                Some(parent_id),
                "{:?}",
                view.device_panel.message
            );
            assert_eq!(effect.state(), original.device(device).unwrap().state());
        });
    }
    let nested = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    drop_on(&mut visual, parent_id, eq, "nested-toggle");
    settle(cx);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, nested);
        assert!(
            view.device_panel
                .message
                .as_deref()
                .is_some_and(|text| text.contains("ancestor"))
        );
    });
    for _ in 0..2 {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
        settle(cx);
    }
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn browser_drop_after_a_collapsed_parent_skips_its_hidden_effects(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, _, track, parent, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent,
                state: hex_engine::default_native_device_state(
                    hex_devices::utility::UTILITY_TYPE_ID,
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let nested = receive_service_event(&service);
    let Some(Created::Device(child)) = nested.created else {
        panic!("nested utility")
    };
    let (handle, editor) = actor_editor_window(cx, service, nested.state, track);
    editor.update(cx, |view, cx| {
        view.browser.section = crate::editor::browser::BrowserSection::Instruments;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(1050.0)));
    visual.run_until_parked();
    let toggle = Box::leak(format!("device-{}-nested-toggle", parent.value()).into_boxed_str());
    let card: &'static str =
        Box::leak(format!("device-drop-card-{}", parent.value()).into_boxed_str());
    let child_card: &'static str =
        Box::leak(format!("device-drop-card-{}", child.value()).into_boxed_str());
    assert!(visual.debug_bounds(child_card).is_some());
    let toggle_center = visual.debug_bounds(toggle).unwrap().center();
    visual.simulate_click(toggle_center, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(child_card).is_none());

    device_add::reveal_and_click_after(&editor, &mut visual, parent);
    let picker_anchor = editor.read_with(cx, |view, _| {
        device_add::before(view, DevicePanelOwner::Track(track)).expect("outer picker")
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-picker-search").is_none());

    let start = visual
        .debug_bounds("browser-device-effect-hex.utility")
        .unwrap()
        .center();
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        start + point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let bounds = visual.debug_bounds(card).unwrap();
    let target = point(bounds.right() - px(16.0), bounds.center().y);
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let drag = view.device_panel.active_native_drag.as_ref().unwrap();
        let drop_anchor = drag.destination.get().unwrap().before;
        assert_eq!((picker_anchor, drop_anchor), (None, None));
    });
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()
            .len()
            == 3
    });
    editor.read_with(cx, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices[1].id(), child);
        assert_eq!(devices[1].parent(), Some(parent));
        assert_eq!(devices[2].parent(), None);
    });
}
