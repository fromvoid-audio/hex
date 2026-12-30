use super::*;

#[gpui::test]
fn lfo_per_note_panel_switches_trigger_and_reopens(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::Voices("lfo"));
}
#[gpui::test]
fn random_per_note_panel_uses_note_triggers_and_reopens(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::Voices("random"));
}

#[gpui::test]
fn instrument_lfo_restart_modes_survive_recall_and_undo(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::LfoRestart);
}

#[gpui::test]
fn shaped_lfo_controls_preserve_scale_and_recall_edited_sound(cx: &mut TestAppContext) {
    use hex_devices::modulation::lfo;
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(640.)));
    visual.run_until_parked();
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "lfo");
    let source = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .sources()
            .first()
            .cloned()
    };
    pump_until(&editor, cx, |v| source(v).is_some());
    visual.run_until_parked();
    let original = editor.read_with(cx, |v, _| source(v).unwrap());
    let control = |name: &str| format!("lfo-{}-{name}", original.id.value());
    let expected = |skew, bipolar, fade_micros| {
        lfo::Settings {
            skew,
            bipolar,
            fade_micros,
            ..Default::default()
        }
        .encode()
        .unwrap()
    };
    let check = |cx: &mut TestAppContext, expected| {
        pump_until(&editor, cx, |v| !v.edit_pending());
        editor.read_with(cx, |v, _| {
            let value = source(v).unwrap();
            assert_eq!(value.state, expected);
            assert_eq!(value.scale, original.scale);
        });
    };
    type_modulator_field(&mut visual, control("skew"), "50");
    check(cx, expected(0.5, true, 0));
    visual.run_until_parked();
    click_modulator_control(&mut visual, control("polarity"), true);
    check(cx, expected(0.5, false, 0));
    visual.run_until_parked();
    type_modulator_field(&mut visual, control("fade"), "250");
    check(cx, expected(0.5, false, 250_000));
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(
            reopened.device(device).unwrap().modulation().sources()[0],
            source(v).unwrap()
        );
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    check(cx, expected(0.5, false, 0));
}

#[gpui::test]
fn selected_oscillator_exposes_phase_in_degrees_and_preserves_every_other_setting(
    cx: &mut TestAppContext,
) {
    use hex_devices::modulation::lfo;
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(640.)));
    visual.run_until_parked();
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let settings =
        |view: &EditorView| lfo::Settings::decode(&bank(view).sources()[0].state).unwrap();
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "lfo");
    pump_until(&editor, cx, |v| bank(v).sources().len() == 1);
    visual.run_until_parked();
    let id = editor.read_with(cx, |v, _| bank(v).sources()[0].id.value());
    let control = |name: &str| format!("lfo-{id}-{name}");
    // An effect has no instrument events and cycles between these two modes only.
    for expected in [lfo::Trigger::Song, lfo::Trigger::Free] {
        click_modulator_control(&mut visual, control("trigger"), false);
        pump_until(&editor, cx, |v| settings(v).trigger == expected);
        visual.run_until_parked();
    }
    click_modulator_control(&mut visual, control("waveform"), true);
    pump_until(&editor, cx, |v| {
        settings(v).waveform == lfo::Waveform::Triangle
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| settings(v));
    let detail = visual
        .debug_bounds("modulation-source-detail")
        .expect("large source display");
    assert!(detail.size.width >= px(100.) && detail.size.height >= px(50.));
    type_modulator_field(&mut visual, control("phase"), "90");
    let changed = lfo::Settings {
        phase: 0.25,
        ..before
    };
    pump_until(&editor, cx, |v| settings(v) == changed);
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(reopened.device(device).unwrap().modulation(), &bank(v));
        assert!(v.device_panel.mapping_source.is_none());
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| settings(v) == before);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Redo)));
    pump_until(&editor, cx, |v| settings(v) == changed);
    visual.run_until_parked();
    let phase = modulator_control_position(&mut visual, control("phase"), true);
    visual.simulate_event(gpui::MouseDownEvent {
        position: phase,
        button: MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    visual.simulate_mouse_up(phase, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |v| settings(v) == before);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| settings(v) == changed);
    visual.run_until_parked();
    type_modulator_field(&mut visual, control("phase"), "360");
    pump_until(&editor, cx, |v| settings(v) == before);
}

#[gpui::test]
fn selecting_a_modulator_only_shows_its_own_settings(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(650.)));
    visual.run_until_parked();
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    assert!(visual.debug_bounds("device-modulator-scroll").is_none());
    assert!(visual.debug_bounds("modulation-source-detail").is_none());
    for (index, kind) in ["lfo", "random"].into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let before = editor.read_with(cx, |view, _| bank(view));
    let lfo = before.sources()[0].id.value();
    let random = before.sources()[1].id.value();
    let body = format!("host-slot-action-mod-{lfo}");
    let settings =
        |kind, id| -> &'static str { Box::leak(format!("{kind}-{id}-power").into_boxed_str()) };
    let lfo_settings = settings("lfo", lfo);
    let random_settings = settings("random", random);
    click(&mut visual, body.clone(), false);
    assert!(editor.read_with(cx, |view, _| view.device_panel.mapping_source.is_none()));
    assert!(visual.debug_bounds(lfo_settings).is_some());
    assert!(visual.debug_bounds(random_settings).is_none());
    click(&mut visual, body, false);
    assert!(visual.debug_bounds(lfo_settings).is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-modulator-scroll").is_none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds(lfo_settings).is_some());
    assert!(editor.read_with(cx, |view, _| view.device_panel.mapping_source.is_none()));
    click(&mut visual, format!("host-slot-map-mod-{lfo}"), false);
    assert!(editor.read_with(cx, |view, _| view.device_panel.mapping_source.is_some()));
    click(&mut visual, format!("host-slot-action-mod-{random}"), false);
    assert!(visual.debug_bounds(random_settings).is_some());
    assert!(visual.debug_bounds("modulation-source-detail").is_some());
    assert!(visual.debug_bounds(lfo_settings).is_none());
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.mapping_source.is_none());
        assert_eq!(bank(view), before);
    });

    // A macro lives in the separate strip. It still opens its own settings.
    add_modulator_from_menu(&mut visual, device, "macro");
    pump_until(&editor, cx, |view| bank(view).sources().len() == 3);
    visual.run_until_parked();
    let macro_id = editor.read_with(cx, |view, _| bank(view).sources()[2].id.value());
    click(&mut visual, format!("host-slot-action-mod-{random}"), false);
    click(&mut visual, "device-modulator-toggle".into(), false);
    click(&mut visual, "device-macro-toggle".into(), false);
    click(
        &mut visual,
        format!("host-slot-action-macro-{macro_id}"),
        false,
    );
    assert!(visual.debug_bounds(settings("macro", macro_id)).is_some());
    assert!(editor.read_with(cx, |view, _| view.device_panel.mapping_source.is_none()));
}

#[gpui::test]
fn closing_the_modulator_panel_ends_mapping_without_removing_routes(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(650.)));
    visual.run_until_parked();
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let toggle = |visual: &mut VisualTestContext| {
        click_modulator_control(visual, "device-modulator-toggle".into(), false);
    };
    toggle(&mut visual);
    add_modulator_from_menu(&mut visual, device, "lfo");
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    visual.run_until_parked();
    let source = editor.read_with(cx, |view, _| bank(view).sources()[0].id);
    let arm = |visual: &mut VisualTestContext| {
        click_modulator_control(visual, format!("lfo-{}-map", source.value()), true);
    };
    let target: &'static str = Box::leak(
        format!(
            "map-target-{}-{}",
            device.value(),
            hex_devices::utility::parameter::GAIN.value()
        )
        .into_boxed_str(),
    );
    arm(&mut visual);
    click_modulator_control(&mut visual, target.to_owned(), false);
    pump_until(&editor, cx, |view| bank(view).routes().len() == 1);
    visual.run_until_parked();
    let mapped = editor.read_with(cx, |view, _| bank(view));
    assert!(visual.debug_bounds(target).is_some());
    toggle(&mut visual);
    assert!(visual.debug_bounds("device-modulator-panel").is_none());
    assert!(
        visual.debug_bounds(target).is_none(),
        "hidden mapping intercepted the gain control"
    );
    toggle(&mut visual);
    assert!(editor.read_with(cx, |view, _| view.device_panel.mapping_source.is_none()));
    arm(&mut visual);
    // Focus the adjacent disclosure to close the modulator strip from the keyboard.
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    assert!(visual.debug_bounds(target).is_some());
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-modulator-panel").is_none());
    assert!(visual.debug_bounds(target).is_none());
    // The editor reserves Space for transport. Enter toggles the focused panel.
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-modulator-panel").is_some());
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.mapping_source.is_none());
        assert_eq!(bank(view), mapped);
    });
}

#[gpui::test]
fn modulation_panel_maps_vector_adsr_and_edits_all_controls(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::Adsr);
}

#[gpui::test]
fn modulation_panel_maps_vector_attack_and_preserves_the_authored_state(cx: &mut TestAppContext) {
    exercise_vector_modulation_mapper(cx, Some("lfo"));
}

#[gpui::test]
fn modulation_panel_omits_note_sources_on_legacy_vector(cx: &mut TestAppContext) {
    exercise_vector_modulation_mapper(cx, None);
}

#[gpui::test]
fn modulation_panel_maps_only_the_vector_host_output_stage(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::HostOutput);
}

#[gpui::test]
fn modulation_panel_defaults_vector_steps_to_free_and_accepts_note_and_song_modes(
    cx: &mut TestAppContext,
) {
    exercise_vector_source(cx, VectorSourceFixture::Steps);
}

#[gpui::test]
fn modulation_panel_duplicates_a_mapped_source_and_undoes_it_in_one_edit(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let click = click_modulator_control;
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    click(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "lfo");
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    visual.run_until_parked();
    let source = editor.read_with(cx, |view, _| bank(view).sources()[0].id);
    click(&mut visual, format!("lfo-{}-map", source.value()), true);
    click(
        &mut visual,
        format!(
            "map-target-{}-{}",
            device.value(),
            hex_devices::utility::parameter::GAIN.value()
        ),
        false,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 1);
    visual.run_until_parked();
    let original = editor.read_with(cx, |view, _| bank(view));
    click(
        &mut visual,
        format!("lfo-{}-duplicate", source.value()),
        true,
    );
    assert!(editor.read_with(cx, |view, _| {
        view.worker_requests_pending > 0
            || !view.pending_requests.is_empty()
            || bank(view).sources().len() == 2
    }));
    pump_until(&editor, cx, |view| bank(view).sources().len() == 2);
    let duplicate = editor.read_with(cx, |view, _| {
        let bank = bank(view);
        assert_eq!(bank.sources()[0], original.sources()[0]);
        assert_ne!(bank.sources()[1].id, source);
        assert!(!bank.sources()[1].enabled);
        assert_eq!(bank.sources()[1].state, original.sources()[0].state);
        assert_eq!(bank.routes()[0], original.routes()[0]);
        assert_ne!(bank.routes()[1].id, original.routes()[0].id);
        assert_eq!(bank.routes()[1].source, bank.sources()[1].id);
        assert_eq!(
            bank.routes()[1].destination,
            original.routes()[0].destination
        );
        let project = &view.state.as_ref().unwrap().project;
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(reopened.device(device).unwrap().modulation(), &bank);
        bank
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| bank(view) == original);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| bank(view) == duplicate);
}

#[gpui::test]
fn modulation_panel_adds_and_maps_an_envelope_follower(cx: &mut TestAppContext) {
    assert_modulation_mapping(
        cx,
        hex_devices::utility::UTILITY_TYPE_ID,
        "follower",
        hex_devices::modulation::envelope_follower::TYPE_ID,
        &[hex_devices::utility::parameter::GAIN],
    );
}

#[gpui::test]
fn modulation_panel_adds_and_maps_a_manual_macro(cx: &mut TestAppContext) {
    use hex_devices::utility::parameter;
    assert_modulation_mapping(
        cx,
        hex_devices::utility::UTILITY_TYPE_ID,
        "macro",
        hex_devices::modulation::macro_value::TYPE_ID,
        &[parameter::GAIN, parameter::WIDTH],
    );
}

#[gpui::test]
fn modulation_panel_maps_independent_macro_four_outputs_and_an_incoming_control(
    cx: &mut TestAppContext,
) {
    use hex_devices::modulation::macro_four;
    use hex_devices::utility::parameter;
    use hex_project::{DeviceModulation, ModulationDestination, ModulationOutputId};

    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let base = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    for (index, kind) in ["macro-4", "lfo"].into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let slots = editor.read_with(cx, |view, _| bank(view));
    let source = slots.sources()[0].id;
    let lfo = slots.sources()[1].id;
    click_modulator_control(
        &mut visual,
        format!("host-slot-action-macro-{}", source.value()),
        false,
    );
    let controls = |view: &EditorView| {
        macro_four::Settings::decode(&bank(view).sources()[0].state)
            .unwrap()
            .values
    };
    let gain_overlay = || format!("map-target-{}-{}", device.value(), parameter::GAIN.value());
    for (index, output) in [1, 3].into_iter().enumerate() {
        drag_modulator_field(
            &mut visual,
            format!("macro-4-{}-{output}-value", source.value()),
            5.0,
        );
        pump_until(&editor, cx, |view| controls(view)[output - 1] == 0.05);
        visual.run_until_parked();
        click(
            &mut visual,
            format!("macro-4-{}-{output}-map", source.value()),
            true,
        );
        click(&mut visual, gain_overlay(), false);
        pump_until(&editor, cx, |view| bank(view).routes().len() == index + 1);
        visual.run_until_parked();
    }
    let unscaled = editor.read_with(cx, |view, _| bank(view));
    type_modulator_field(
        &mut visual,
        format!("macro-4-{}-scale", source.value()),
        "0.5",
    );
    pump_until(&editor, cx, |view| {
        bank(view).sources()[0].scale.get() == 0.5
    });
    visual.run_until_parked();
    let scaled = editor.read_with(cx, |view, _| bank(view));
    assert_eq!(scaled.routes(), unscaled.routes());
    for r in scaled.routes() {
        assert_eq!(scaled.scaled_amount(r), 0.5 * r.amount.get());
    }
    assert_eq!(scaled.sources()[1], unscaled.sources()[1]);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| bank(v) == unscaled);
    visual.run_until_parked();
    let second = editor.read_with(cx, |view, _| bank(view).routes()[1]);
    for expected in [0.05_f32, 0.0, -0.05] {
        drag_modulator_field(
            &mut visual,
            format!("modulation-route-{}-depth", second.id.value()),
            -5.0,
        );
        pump_until(&editor, cx, |view| {
            bank(view).routes()[1].amount.get() == expected
        });
        visual.run_until_parked();
    }
    click_modulator_control(
        &mut visual,
        format!("host-slot-map-mod-{}", lfo.value()),
        false,
    );
    click(
        &mut visual,
        format!("map-macro-4-{}-{}-3", device.value(), source.value()),
        true,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 3);
    visual.run_until_parked();
    let mapped = editor.read_with(cx, |view, _| {
        assert_eq!(controls(view), [0.05, 0.0, 0.05, 0.0]);
        let mapped = bank(view);
        let routes = mapped.routes();
        assert_eq!([routes[0].source, routes[1].source], [source; 2]);
        assert_eq!(routes[0].output, ModulationOutputId::MAIN);
        assert_eq!(routes[1].output, ModulationOutputId::new(3).unwrap());
        assert_eq!(routes[0].destination, routes[1].destination);
        assert_eq!(
            [routes[0].amount.get(), routes[1].amount.get()],
            [0.1, -0.05]
        );
        assert_eq!(routes[2].source, lfo);
        assert_eq!(
            routes[2].destination,
            ModulationDestination::Modulator {
                source,
                module_type: macro_four::TYPE_ID,
                parameter: macro_four::VALUE_PARAMETERS[2],
            }
        );
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(device).unwrap().state(), &base);
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(&reopened, project.as_ref());
        mapped
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes() == &mapped.routes()[..2]
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| bank(view) == mapped);
}

#[gpui::test]
fn modulation_panel_maps_two_math_inputs_and_the_result(cx: &mut TestAppContext) {
    use hex_devices::modulation::math;
    use hex_devices::utility::parameter;
    use hex_project::{DeviceModulation, ModulationDestination};

    let (service, state, track, device, _, _) = actor_utility_fixture();
    let base = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    for (index, kind) in ["lfo", "macro", "math"].into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let slots = editor.read_with(cx, |view, _| bank(view));
    let lfo = slots.sources()[0].id;
    let manual = slots.sources()[1].id;
    let math_source = slots.sources()[2].id;
    let settings =
        |view: &EditorView| math::Settings::decode(&bank(view).sources()[2].state).unwrap();
    let key = |suffix| format!("math-{}-{suffix}", math_source.value());
    click(&mut visual, key("operation"), true);
    pump_until(&editor, cx, |view| !view.edit_pending());
    assert_eq!(
        editor.read_with(cx, |v, _| settings(v).operation),
        math::Operation::Add
    );
    visual.run_until_parked();
    drag_modulator_field(&mut visual, key("a"), 5.0);
    pump_until(&editor, cx, |view| !view.edit_pending());
    assert_eq!(
        editor.read_with(cx, |view, _| settings(view).inputs[0]),
        0.05
    );
    visual.run_until_parked();
    drag_modulator_field(&mut visual, key("b"), -5.0);
    pump_until(&editor, cx, |view| !view.edit_pending());
    assert_eq!(
        editor.read_with(cx, |view, _| settings(view).inputs[1]),
        0.95
    );
    visual.run_until_parked();
    for (index, (name, upstream, input)) in [("mod", lfo, "a"), ("macro", manual, "b")]
        .into_iter()
        .enumerate()
    {
        click(
            &mut visual,
            format!("host-slot-map-{name}-{}", upstream.value()),
            false,
        );
        click(
            &mut visual,
            format!(
                "map-math-{input}-{}-{}",
                device.value(),
                math_source.value()
            ),
            true,
        );
        pump_until(&editor, cx, |view| !view.edit_pending());
        assert_eq!(
            editor.read_with(cx, |view, _| bank(view).routes().len()),
            index + 1
        );
        visual.run_until_parked();
    }
    click_modulator_control(
        &mut visual,
        format!("host-slot-map-mod-{}", math_source.value()),
        false,
    );
    click(
        &mut visual,
        format!("map-target-{}-{}", device.value(), parameter::GAIN.value()),
        false,
    );
    pump_until(&editor, cx, |view| !view.edit_pending());
    assert_eq!(editor.read_with(cx, |view, _| bank(view).routes().len()), 3);
    visual.run_until_parked();
    let mapped = editor.read_with(cx, |view, _| {
        let mapped = bank(view);
        let routes = mapped.routes();
        for (route, (source, parameter)) in routes
            .iter()
            .zip([(lfo, math::INPUT_A), (manual, math::INPUT_B)])
        {
            assert_eq!(route.source, source);
            assert_eq!(
                route.destination,
                ModulationDestination::Modulator {
                    source: math_source,
                    module_type: math::TYPE_ID,
                    parameter,
                }
            );
        }
        assert_eq!(routes[2].source, math_source);
        assert_eq!(
            routes[2].destination,
            ModulationDestination::Device {
                device_type: base.type_id(),
                target: hex_project::DeviceAutomationTarget::Parameter(parameter::GAIN),
                vst3_class: None,
            }
        );
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(device).unwrap().state(), &base);
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(&reopened, project.as_ref());
        mapped
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes() == &mapped.routes()[..2]
    });
}

#[gpui::test]
fn modulation_panel_closes_the_add_menu_when_its_device_is_removed(cx: &mut TestAppContext) {
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::utility::UTILITY_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(
        &mut visual,
        format!("add-modulator-{}-1", device.value()),
        false,
    );
    assert!(visual.debug_bounds("context-menu-panel").is_some());
    assert!(editor.read_with(cx, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .all(|item| item.label != "note pressure")
    }));

    editor.update(cx, |view, cx| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(device)
        ))));
        cx.notify();
    });
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .is_none()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("context-menu-panel").is_none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .is_none()
        );
        assert!(view.error.is_none());
    });
}

#[gpui::test]
fn modulation_panel_maps_all_three_mix_inputs_and_the_result(cx: &mut TestAppContext) {
    use hex_devices::modulation::mix;
    use hex_devices::utility::parameter::GAIN;
    use hex_project::{DeviceAutomationTarget, DeviceModulation, ModulationDestination};

    let (service, state, track, device, _, _) = actor_utility_fixture();
    let base = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    let source_kinds = ["lfo", "macro", "random", "mix"];
    for (index, kind) in source_kinds.into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let slots = editor.read_with(cx, |view, _| bank(view));
    let mix_source = slots.sources()[3].id;
    let key = |suffix| format!("mix-{}-{suffix}", mix_source.value());
    let settings =
        |view: &EditorView| mix::Settings::decode(&bank(view).sources()[3].state).unwrap();
    let edits = [
        (
            "a",
            mix::Settings {
                inputs: [0.05, 1.0],
                blend: 0.5,
            },
        ),
        (
            "b",
            mix::Settings {
                inputs: [0.05, 0.95],
                blend: 0.5,
            },
        ),
        (
            "blend",
            mix::Settings {
                inputs: [0.05, 0.95],
                blend: 0.55,
            },
        ),
    ];
    for (suffix, expected) in edits {
        drag_modulator_field(
            &mut visual,
            key(suffix),
            if suffix == "b" { -5.0 } else { 5.0 },
        );
        pump_until(&editor, cx, |view| settings(view) == expected);
        visual.run_until_parked();
    }
    let target_key = |input| format!("map-mix-{input}-{}-{}", device.value(), mix_source.value());
    let drag = |visual: &mut VisualTestContext, input, delta| {
        let start = modulator_control_position(visual, target_key(input), true);
        let end = point(start.x, start.y + px(delta));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    for (index, input) in ["a", "b", "blend"].into_iter().enumerate() {
        let upstream = slots.sources()[index].id;
        click(
            &mut visual,
            format!(
                "host-slot-map-{}-{}",
                if source_kinds[index] == "macro" {
                    "macro"
                } else {
                    "mod"
                },
                upstream.value()
            ),
            false,
        );
        if input == "blend" {
            drag(&mut visual, input, 30.0);
        } else {
            click(&mut visual, target_key(input), true);
        }
        pump_until(&editor, cx, |view| bank(view).routes().len() == index + 1);
        visual.run_until_parked();
    }
    let first = editor.read_with(cx, |view, _| bank(view));
    assert_eq!(first.routes()[2].amount.get(), -0.3);
    drag(&mut visual, "blend", -60.0);
    pump_until(&editor, cx, |view| {
        bank(view).routes()[2].amount.get() == 0.3
    });
    assert_eq!(
        editor.read_with(cx, |view, _| bank(view).routes()[2].id),
        first.routes()[2].id
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| bank(view) == first);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes()[2].amount.get() == 0.3
    });
    visual.run_until_parked();
    click_modulator_control(
        &mut visual,
        format!("host-slot-map-mod-{}", mix_source.value()),
        false,
    );
    click(
        &mut visual,
        format!("map-target-{}-{}", device.value(), GAIN.value()),
        false,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 4);
    let mapped = editor.read_with(cx, |view, _| {
        let mapped = bank(view);
        assert_eq!(mapped.sources(), first.sources());
        assert_eq!(mapped.routes()[2].amount.get(), 0.3);
        for (index, parameter) in [mix::INPUT_A, mix::INPUT_B, mix::BLEND]
            .into_iter()
            .enumerate()
        {
            assert_eq!(mapped.routes()[index].source, slots.sources()[index].id);
            assert_eq!(
                mapped.routes()[index].destination,
                ModulationDestination::Modulator {
                    source: mix_source,
                    module_type: mix::TYPE_ID,
                    parameter
                }
            );
        }
        assert_eq!(mapped.routes()[3].source, mix_source);
        assert!(matches!(
            mapped.routes()[3].destination,
            ModulationDestination::Device {
                target: DeviceAutomationTarget::Parameter(GAIN),
                ..
            }
        ));
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(device).unwrap().state(), &base);
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(&reopened, project.as_ref());
        mapped
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes() == &mapped.routes()[..3]
    });
}

#[gpui::test]
fn modulation_panel_maps_an_lfo_into_a_macro_and_then_a_device_parameter(cx: &mut TestAppContext) {
    use hex_devices::utility::parameter;
    use hex_project::{DeviceModulation, ModulationDestination};
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    for (index, kind) in ["lfo", "macro"].into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let slots = editor.read_with(cx, |view, _| bank(view));
    let lfo = slots.sources()[0].id;
    let manual = slots.sources()[1].id;
    click_modulator_control(
        &mut visual,
        format!("host-slot-map-mod-{}", lfo.value()),
        false,
    );
    click_modulator_control(
        &mut visual,
        format!("map-macro-{}-{}", device.value(), manual.value()),
        true,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 1);
    visual.run_until_parked();
    click_modulator_control(
        &mut visual,
        format!("host-slot-map-macro-{}", manual.value()),
        false,
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("map-macro-{}-{}", device.value(), manual.value()).into_boxed_str()
            ))
            .is_none()
    );
    click_modulator_control(
        &mut visual,
        format!("map-target-{}-{}", device.value(), parameter::GAIN.value()),
        false,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 2);
    let mapped = editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let mapped = bank(view);
        assert_eq!(mapped.routes()[0].source, lfo);
        assert_eq!(
            mapped.routes()[0].destination,
            ModulationDestination::Modulator {
                source: manual,
                module_type: hex_devices::modulation::macro_value::TYPE_ID,
                parameter: hex_devices::modulation::macro_value::VALUE_PARAMETER,
            }
        );
        assert_eq!(mapped.routes()[1].source, manual);
        assert_eq!(mapped.sources(), slots.sources());
        let loaded = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(loaded.device(device).unwrap().modulation(), &mapped);
        mapped
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes() == &mapped.routes()[..1]
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| bank(view) == mapped);
    visual.run_until_parked();
    click_modulator_control(
        &mut visual,
        format!("host-slot-action-mod-{}", lfo.value()),
        false,
    );
    click_modulator_control(&mut visual, format!("lfo-{}-remove", lfo.value()), true);
    pump_until(&editor, cx, |view| {
        let bank = bank(view);
        bank.sources() == &mapped.sources()[1..] && bank.routes() == &mapped.routes()[1..]
    });
}

#[gpui::test]
fn modulation_panel_maps_both_lfo_rate_modes_and_preserves_assignments_on_sync(
    cx: &mut TestAppContext,
) {
    use hex_devices::modulation::lfo;
    use hex_devices::utility::parameter;
    use hex_project::{DeviceModulation, ModulationDestination};

    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    for (index, kind) in ["lfo", "lfo", "macro"].into_iter().enumerate() {
        add_modulator_from_menu(&mut visual, device, kind);
        pump_until(&editor, cx, |view| bank(view).sources().len() == index + 1);
        visual.run_until_parked();
    }
    let slots = editor.read_with(cx, |view, _| bank(view));
    let [free, synced, manual] = std::array::from_fn(|index| slots.sources()[index].id);
    let rate_key = |source: hex_project::ModulationSourceId| {
        format!("map-lfo-rate-{}-{}", device.value(), source.value())
    };
    click_modulator_control(
        &mut visual,
        format!("host-slot-action-mod-{}", synced.value()),
        false,
    );
    click(&mut visual, format!("lfo-{}-sync", synced.value()), true);
    pump_until(&editor, cx, |view| {
        matches!(
            lfo::Settings::decode(&bank(view).sources()[1].state)
                .unwrap()
                .rate,
            lfo::Rate::BeatsPerCycle(_)
        )
    });
    visual.run_until_parked();

    click_modulator_control(
        &mut visual,
        format!("host-slot-map-macro-{}", manual.value()),
        false,
    );
    for (index, target) in [synced, free].into_iter().enumerate() {
        click(&mut visual, rate_key(target), true);
        pump_until(&editor, cx, |view| bank(view).routes().len() == index + 1);
        visual.run_until_parked();
    }
    click(&mut visual, rate_key(free), true);
    assert!(
        editor.read_with(cx, |view, _| {
            !view.edit_pending() && bank(view).routes().len() == 2
        }),
        "clicking an assigned input keeps its single route"
    );
    click(&mut visual, format!("macro-{}-map", manual.value()), true);
    let synced_rate = |view: &EditorView| {
        lfo::Settings::decode(&bank(view).sources()[1].state)
            .unwrap()
            .rate
    };
    click_modulator_control(
        &mut visual,
        format!("host-slot-action-mod-{}", synced.value()),
        false,
    );
    let original_synced = editor.read_with(cx, |view, _| synced_rate(view));
    let assigned = editor.read_with(cx, |view, _| bank(view).routes().to_vec());
    for is_free in [true, false] {
        click(&mut visual, format!("lfo-{}-sync", synced.value()), true);
        pump_until(&editor, cx, |view| {
            matches!(synced_rate(view), lfo::Rate::Hertz(_)) == is_free
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(bank(view).routes(), assigned);
            let project = &view.state.as_ref().unwrap().project;
            let version = if is_free {
                hex_storage::LFO_RATE_ROUTE_SCHEMA_VERSION
            } else {
                hex_storage::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION
            };
            assert_eq!(
                hex_storage::schema_version_for(project),
                hex_storage::AUTO_FIRST_SECTION_SCHEMA_VERSION.max(version)
            );
        });
        visual.run_until_parked();
    }
    assert_eq!(
        editor.read_with(cx, |view, _| synced_rate(view)),
        original_synced
    );
    let rate_route = editor.read_with(cx, |view, _| bank(view).routes()[0]);
    assert_eq!(rate_route.source, manual);
    assert_eq!(
        rate_route.destination,
        ModulationDestination::Modulator {
            source: synced,
            module_type: lfo::TYPE_ID,
            parameter: lfo::RATE_PARAMETER,
        }
    );
    click_modulator_control(
        &mut visual,
        format!("host-slot-action-macro-{}", manual.value()),
        false,
    );
    for expected in [0.05, 0.0, -0.05] {
        drag_modulator_field(
            &mut visual,
            format!("modulation-route-{}-depth", rate_route.id.value()),
            -5.0,
        );
        pump_until(&editor, cx, |view| {
            (bank(view).routes()[0].amount.get() - expected).abs() < 1e-6
        });
        visual.run_until_parked();
    }

    click_modulator_control(
        &mut visual,
        format!("host-slot-map-mod-{}", synced.value()),
        false,
    );
    assert!(
        visual
            .debug_bounds(Box::leak(rate_key(synced).into_boxed_str()))
            .is_none(),
        "self-route"
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("map-macro-{}-{}", device.value(), manual.value()).into_boxed_str()
            ))
            .is_none(),
        "cycle"
    );
    click(
        &mut visual,
        format!("map-target-{}-{}", device.value(), parameter::GAIN.value()),
        false,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 3);
    let mapped = editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let mapped = bank(view);
        assert_eq!(mapped.routes()[2].source, synced);
        assert_eq!(mapped.sources()[0], slots.sources()[0]);
        assert_eq!(
            hex_storage::schema_version_for(project),
            hex_storage::AUTO_FIRST_SECTION_SCHEMA_VERSION
                .max(hex_storage::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION)
                .max(hex_storage::GAIN_MODULATION_SCHEMA_VERSION)
        );
        let loaded = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(loaded.device(device).unwrap().modulation(), &mapped);
        mapped
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bank(view).routes() == &mapped.routes()[..2]
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| bank(view) == mapped);
}

#[gpui::test]
fn modulation_panel_adds_and_maps_seeded_random(cx: &mut TestAppContext) {
    assert_modulation_mapping(
        cx,
        hex_devices::utility::UTILITY_TYPE_ID,
        "random",
        hex_devices::modulation::random_hold::TYPE_ID,
        &[hex_devices::utility::parameter::GAIN],
    );
}

#[gpui::test]
fn modulation_panel_maps_and_toggles_a_button(cx: &mut TestAppContext) {
    use hex_devices::utility::{UTILITY_TYPE_ID, parameter::GAIN};
    assert_modulation_mapping(
        cx,
        UTILITY_TYPE_ID,
        "button",
        hex_devices::modulation::button::TYPE_ID,
        &[GAIN],
    );
}

#[gpui::test]
fn modulation_panel_maps_and_toggles_two_independent_buttons(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    use hex_devices::modulation::buttons;
    use hex_devices::utility::parameter::GAIN;
    use hex_project::{DeviceModulation, ModulationOutputId};

    let (service, state, track, device, _, _) = actor_utility_fixture();
    let base = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    let bank = |view: &EditorView| -> DeviceModulation {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let switches = |view: &EditorView| {
        buttons::Settings::decode(&bank(view).sources()[0].state)
            .unwrap()
            .on
    };
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "buttons");
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    visual.run_until_parked();
    let source = editor.read_with(cx, |view, _| {
        assert_eq!(switches(view), [false, false]);
        bank(view).sources()[0].id
    });
    type_modulator_field(
        &mut visual,
        format!("buttons-{}-smooth", source.value()),
        "35",
    );
    let time = |view: &EditorView| {
        buttons::Settings::decode(&bank(view).sources()[0].state)
            .unwrap()
            .smoothing_micros
    };
    pump_until(&editor, cx, |view| time(view) == 35_000);
    visual.run_until_parked();
    let target = format!("map-target-{}-{}", device.value(), GAIN.value());
    for output in 1..=2 {
        click(
            &mut visual,
            format!("buttons-{}-{output}-map", source.value()),
            true,
        );
        click(&mut visual, target.clone(), false);
        pump_until(&editor, cx, |view| bank(view).routes().len() == output);
        visual.run_until_parked();
    }
    let mapped = editor.read_with(cx, |view, _| {
        let mapped = bank(view);
        assert_eq!(mapped.routes()[0].output, ModulationOutputId::MAIN);
        assert_eq!(
            mapped.routes()[1].output,
            ModulationOutputId::new(2).unwrap()
        );
        assert_eq!(
            mapped.routes()[0].destination,
            mapped.routes()[1].destination
        );
        mapped
    });
    for (output, expected) in [(1, [true, false]), (2, [true, true])] {
        click(
            &mut visual,
            format!("buttons-{}-{output}-toggle", source.value()),
            true,
        );
        pump_until(&editor, cx, |view| switches(view) == expected);
        visual.run_until_parked();
    }
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(device).unwrap().state(), &base);
        assert_eq!(bank(view).routes(), mapped.routes());
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(&reopened, project.as_ref());
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| switches(view) == [true, false]);
    assert_eq!(editor.read_with(cx, |view, _| time(view)), 35_000);
}

#[gpui::test]
fn modulation_panel_edits_shared_source_effect_on_receiver_and_contributor(
    cx: &mut TestAppContext,
) {
    use hex_project::{DeviceAutomationTarget, DeviceOwner, ModulationDestination};

    let service = Service::new(48_000, 8, 8_000_000).unwrap();
    receive_service_event(&service);
    let edit = |command| {
        service.submit(Request::Edit(command)).unwrap();
        let event = receive_service_event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let add_track = |name: &str| {
        let Some(Created::Track(track)) =
            edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: name.into(),
            }))
            .created
        else {
            panic!("track fixture");
        };
        track
    };
    let receiver = add_track("receiver");
    let contributor = add_track("contributor");
    let device_type = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    let base = hex_engine::default_native_device_state(device_type).unwrap();
    let created = edit(Command::from(
        hex_project::LinkedSourceEdit::CreateNativeSource {
            name: "shared".into(),
            devices: vec![hex_project::test_instrument_state().unwrap(), base.clone()],
            instrument_index: 0,
        },
    ));
    let Some(Created::NativeSource(source)) = created.created else {
        panic!("source fixture");
    };
    let device = created
        .state
        .project
        .native_source(source)
        .unwrap()
        .post_instrument_effects()[0]
        .id();
    assert!(!hex_engine::project_device_host_gain_modulation_supported(
        &created.state.project,
        device
    ));
    edit(Command::from(
        hex_project::LinkedSourceEdit::BindTrackSource {
            track: receiver,
            source: Some(source),
        },
    ));
    let bound = edit(Command::from(
        hex_project::LinkedSourceEdit::BindTrackSource {
            track: contributor,
            source: Some(source),
        },
    ));
    assert!(hex_engine::project_device_host_gain_modulation_supported(
        &bound.state.project,
        device
    ));
    let gain = hex_lattice_contract::ParameterId::from_static(1);
    assert!(hex_engine::project_device_modulation_target_supported(
        &bound.state.project,
        device,
        gain,
    ));
    assert!(!hex_engine::project_device_modulation_target_supported(
        &bound.state.project,
        device,
        hex_lattice_contract::ParameterId::from_static(11),
    ));

    let bound = edit(Command::from(hex_project::DeviceCommand::InsertDevice {
        track: contributor,
        before: None,
        state: base.clone(),
    }));

    let (handle, editor) = actor_editor_window(cx, service, bound.state, receiver);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector: &'static str =
        Box::leak(format!("source-effect-modulation-{}", device.value()).into_boxed_str());
    let compact = visual
        .debug_bounds(selector)
        .expect("source effect on its receiver");
    let click = |visual: &mut VisualTestContext, key: String| {
        let key = Box::leak(key.into_boxed_str());
        let element = visual
            .debug_bounds(key)
            .unwrap_or_else(|| panic!("missing {key}"));
        let bounds = visual
            .debug_bounds(selector)
            .expect("current source effect");
        assert!(
            bounds.contains(&element.center()),
            "{key} outside source effect: control {element:?}, card {bounds:?}, compact {compact:?}"
        );
        visual.simulate_click(element.center(), Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual, "device-modulator-toggle".into());
    let bounds = visual
        .debug_bounds(selector)
        .expect("expanded source effect");
    let panel = visual
        .debug_bounds("device-modulator-panel")
        .expect("open modulator panel");
    assert_eq!(bounds.size.width, compact.size.width + panel.size.width);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.device_panel.chain_window.source_effect_width(device),
            f32::from(bounds.size.width)
        )
    });
    click(&mut visual, "device-modulator-toggle".into());
    assert_eq!(
        visual.debug_bounds(selector).unwrap().size.width,
        compact.size.width
    );
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.device_panel.chain_window.source_effect_width(device),
            f32::from(compact.size.width)
        )
    });
    click(&mut visual, "device-modulator-toggle".into());
    click(&mut visual, format!("add-modulator-{}", device.value()));
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let source_slot = |view: &EditorView| {
        view.state
            .as_ref()?
            .project
            .device(device)?
            .modulation()
            .sources()
            .first()
            .map(|slot| slot.id)
    };
    pump_until(&editor, cx, |view| source_slot(view).is_some());
    let slot = editor.read_with(cx, |view, _| source_slot(view).unwrap());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let device = project.device(device).unwrap();
        assert!(!super::super::modulators::source_utility_gain_available(
            project, device
        ));
    });
    let gain_control = Box::leak(
        format!("device-{}-parameter-{}-value", device.value(), gain.value()).into_boxed_str(),
    );
    assert!(visual.debug_bounds(gain_control).is_none());
    let balance_control =
        Box::leak(format!("device-{}-parameter-2-value", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(balance_control).is_none());
    let width_control =
        Box::leak(format!("device-{}-parameter-3-value", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(width_control).is_none());
    let mid_side_control =
        Box::leak(format!("device-{}-parameter-10-value", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(mid_side_control).is_none());
    click(&mut visual, format!("host-slot-map-mod-{}", slot.value()));
    // The source detail column appears with the first source.
    let bounds = visual.debug_bounds(selector).unwrap();
    let panel = visual.debug_bounds("device-modulator-panel").unwrap();
    assert_eq!(bounds.size.width, compact.size.width + panel.size.width);
    let mut mapping_targets = 0;
    for parameter in 1..=10 {
        let key = Box::leak(format!("map-target-{}-{parameter}", device.value()).into_boxed_str());
        if let Some(target) = visual.debug_bounds(key) {
            mapping_targets += 1;
            if !bounds.contains(&target.center()) {
                visual.simulate_event(gpui::ScrollWheelEvent {
                    position: point(bounds.right() - px(16.0), bounds.bottom() - px(14.0)),
                    delta: gpui::ScrollDelta::Pixels(point(
                        px(0.0),
                        bounds.center().y - target.center().y,
                    )),
                    ..Default::default()
                });
                visual.run_until_parked();
            }
            let target = visual.debug_bounds(key).unwrap();
            assert!(
                bounds.contains(&target.center()),
                "mapping target {parameter} unreachable: {target:?} vs {bounds:?}"
            );
        }
    }
    assert!(mapping_targets > 1);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: point(bounds.right() - px(16.0), bounds.bottom() - px(14.0)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(1000.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    click_modulator_control(
        &mut visual,
        format!("map-output-gain-{}", device.value()),
        true,
    );

    let route_count = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .routes()
            .len()
    };
    let dispatched = |cx: &mut TestAppContext, expected| {
        editor.read_with(cx, |view, _| {
            view.worker_requests_pending > 0
                || !view.pending_requests.is_empty()
                || route_count(view) == expected
        })
    };
    assert!(dispatched(cx, 1), "source output trim did not dispatch");
    pump_until(&editor, cx, |view| route_count(view) == 1);
    visual.run_until_parked();
    click(
        &mut visual,
        format!("map-target-{}-{}", device.value(), gain.value()),
    );
    assert!(dispatched(cx, 2), "source provider gain did not dispatch");
    pump_until(&editor, cx, |view| route_count(view) == 2);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let location = project.device_location(device).unwrap();
        assert_eq!(location.owner, DeviceOwner::Source(source));
        assert_eq!(location.device.state(), &base);
        let route = location.device.modulation().routes()[0];
        assert_eq!(route.source, slot);
        assert!(matches!(
            route.destination,
            ModulationDestination::Device {
                target: DeviceAutomationTarget::HostOutputGain,
                ..
            }
        ));
        let matrix_route = location.device.modulation().routes()[1];
        assert_eq!(matrix_route.source, slot);
        assert!(
            matches!(matrix_route.destination, ModulationDestination::Device {
            target: DeviceAutomationTarget::Parameter(id), ..
        } if id == gain)
        );
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(
            reopened.device(device).unwrap().modulation().routes(),
            &[route, matrix_route]
        );
    });

    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| route_count(view) == 1);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| route_count(view) == 2);
    visual.run_until_parked();
    let last_target = Box::leak(format!("map-target-{}-10", device.value()).into_boxed_str());
    let target = visual
        .debug_bounds(last_target)
        .expect("last supported Utility target");
    if !bounds.contains(&target.center()) {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: point(bounds.right() - px(16.0), bounds.bottom() - px(14.0)),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), bounds.center().y - target.center().y)),
            ..Default::default()
        });
        visual.run_until_parked();
    }
    let target = visual.debug_bounds(last_target).unwrap();
    assert!(bounds.contains(&target.center()));
    visual.simulate_click(target.center(), Modifiers::default());
    visual.run_until_parked();
    pump_until(&editor, cx, |view| route_count(view) == 3);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| route_count(view) == 2);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: point(bounds.right() - px(16.0), bounds.bottom() - px(14.0)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(1000.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    editor.update(cx, |view, cx| {
        view.selected_track = Some(contributor);
        cx.notify();
    });
    visual.run_until_parked();
    visual
        .debug_bounds(selector)
        .expect("shared source effect on contributor");
    let (receiver_local, contributor_local) = editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        (
            project.track(receiver).unwrap().devices().to_vec(),
            project.track(contributor).unwrap().devices().to_vec(),
        )
    });
    assert!(!contributor_local.is_empty());
    add_modulator_from_menu(&mut visual, device, "lfo");
    let sources = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .sources()
            .len()
    };
    pump_until(&editor, cx, |view| sources(view) == 2);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.device_location(device).unwrap().owner,
            DeviceOwner::Source(source)
        );
        assert_eq!(project.track(receiver).unwrap().source_id(), Some(source));
        assert_eq!(
            project.track(contributor).unwrap().source_id(),
            Some(source)
        );
        assert_eq!(project.track(receiver).unwrap().devices(), receiver_local);
        assert_eq!(
            project.track(contributor).unwrap().devices(),
            contributor_local
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| sources(view) == 1);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| sources(view) == 2);
    editor.update(cx, |view, cx| {
        view.selected_track = Some(receiver);
        cx.notify();
    });
    visual.run_until_parked();
    visual
        .debug_bounds(selector)
        .expect("same source effect on receiver");
    editor.read_with(cx, |view, _| assert_eq!(sources(view), 2));
}

fn snapshot_keyboard_fixture(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    gpui::Entity<EditorView>,
    DeviceId,
    hex_project::ModulationSourceId,
    hex_lattice_contract::NativeDeviceState,
) {
    use hex_devices::operator_state::{OPERATOR_METADATA, parameter};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    use hex_project::TrackDeviceSlot;
    cx.update(hex_widgets::bind_numeric_control_keys);
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    let base_state = OPERATOR_METADATA
        .patch_parameter(
            &OPERATOR_METADATA.default_state().unwrap(),
            parameter::oscillator_level(1),
            ParameterValue::Float(2.0),
        )
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "vector".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: base_state.clone(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Some(Created::Track(track)) = event.created else {
        panic!("vector track: {:?}", event.error);
    };
    let device = event
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();

    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.0), px(700.0)));
    visual.run_until_parked();

    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };

    // Open modulator strip and add `note snapshots` from the instrument menu.
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    click_modulator_control(
        &mut visual,
        format!("add-modulator-{}", device.value()),
        false,
    );
    let menu_index = editor.read_with(cx, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|item| item.label == "note snapshots")
            .expect("note snapshots in instrument modulator menu")
    });
    for _ in 0..menu_index {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    visual.run_until_parked();

    let source_id = editor.read_with(cx, |view, _| bank(view).sources()[0].id);

    (visual, editor, device, source_id, base_state)
}

#[gpui::test]
fn full_keyboard_shows_only_the_current_octave_and_edits_the_last_key(cx: &mut TestAppContext) {
    use hex_devices::modulation::note_snapshots;
    let (mut visual, editor, device, source, _) = snapshot_keyboard_fixture(cx);
    let read = |view: &EditorView| {
        let dev = view.state.as_ref().unwrap().project.device(device).unwrap();
        note_snapshots::Settings::decode(&dev.modulation().sources()[0].state).unwrap()
    };
    let mut full = note_snapshots::Settings::default();
    for pitch in 0u8..=127 {
        full.set_offset(pitch, 0, (f32::from(pitch) - 64.) / 64.)
            .unwrap();
    }
    editor.update(cx, |v, _| {
        let dev = v.state.as_ref().unwrap().project.device(device).unwrap();
        let mut sources = dev.modulation().sources().to_vec();
        sources[0].state = full.encode().unwrap();
        let modulation = hex_project::DeviceModulation::new(sources, vec![]).unwrap();
        assert!(v.enqueue(Request::Edit(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation }.into()
        )));
    });
    pump_until(&editor, cx, |view| read(view) == full);
    visual.run_until_parked();
    let key = |name: &str| format!("note snapshots-{}-{name}", source.value());
    let chip = |pitch: u8| -> &'static str {
        Box::leak(key(&format!("note-{pitch}-remove")).into_boxed_str())
    };
    let (middle, top) = (chip(60), chip(127));
    assert!(visual.debug_bounds(middle).is_some());
    assert!(visual.debug_bounds(top).is_none());
    for _ in 0..5 {
        click_modulator_control(&mut visual, key("octave-up"), true);
    }
    assert!(visual.debug_bounds(middle).is_none());
    assert!(visual.debug_bounds(top).is_some());
    click_modulator_control(&mut visual, key("key-127"), true);
    click_modulator_control(&mut visual, key("clear-key"), true);
    assert!(full.remove_note(127));
    pump_until(&editor, cx, |view| read(view) == full);
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let recalled = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(
            recalled.device(device).unwrap().modulation(),
            project.device(device).unwrap().modulation()
        );
    });
}

#[gpui::test]
fn note_snapshots_click_to_map_and_copy_two_offsets_between_octaves(cx: &mut TestAppContext) {
    use hex_devices::{modulation::note_snapshots, operator_state::parameter};
    use hex_lattice_contract::ParameterValue;
    let (mut visual, editor, device, source, base) = snapshot_keyboard_fixture(cx);
    let click = |v: &mut VisualTestContext, name: &str| {
        click_modulator_control(v, format!("note snapshots-{}-{name}", source.value()), true)
    };
    let read = |view: &EditorView| {
        let dev = view.state.as_ref().unwrap().project.device(device).unwrap();
        assert_eq!(dev.state(), &base);
        note_snapshots::Settings::decode(&dev.modulation().sources()[0].state).unwrap()
    };
    click(&mut visual, "key-61");
    for i in [1, 2] {
        editor.update(cx, |v, _| {
            super::super::gesture_adapter::dispatch_bound_numeric_gesture(
                v,
                hex_session::device_gesture::GestureTarget::DeviceParameter {
                    device,
                    parameter: parameter::oscillator_level(i),
                },
                &Default::default(),
                hex_widgets::NumericEventPhase::Commit,
                ParameterValue::Float(4.0),
            )
            .unwrap();
        });
        pump_until(&editor, cx, |v| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .modulation()
                .routes()
                .len()
                == i as usize
        });
        visual.run_until_parked();
    }
    let first = editor.read_with(cx, |v, _| read(v));
    assert_eq!(first.snapshots[0].pitch, 61);
    assert!((first.offset_for(61, 0).unwrap() - 0.25).abs() < 0.001);
    click(&mut visual, "copy-key");
    click(&mut visual, "octave-up");
    click(&mut visual, "key-72");
    click(&mut visual, "paste-key");
    pump_until(&editor, cx, |v| read(v).snapshots.len() == 2);
    visual.run_until_parked();
    let both = editor.read_with(cx, |v, _| read(v));
    assert_eq!(both.snapshots[1].pitch, 72);
    assert_eq!(both.snapshots[1].offsets, first.snapshots[0].offsets);
    click(&mut visual, "clear-key");
    pump_until(&editor, cx, |v| read(v) == first);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| read(v) == both);
    visual.run_until_parked();
    click(&mut visual, "map-notes");
    editor.read_with(cx, |v, _| {
        assert!(v.device_panel.note_snapshot_mapping.is_none())
    });
}

#[gpui::test]
fn note_snapshot_last_output_icon_arms_its_own_channel(cx: &mut TestAppContext) {
    let (mut visual, editor, device, source, _) = snapshot_keyboard_fixture(cx);
    click_modulator_control(
        &mut visual,
        format!("note snapshots-{}-8-map", source.value()),
        true,
    );
    editor.read_with(cx, |v, _| {
        let (owner, output) = v.device_panel.mapping_source.unwrap();
        assert_eq!(owner, device);
        assert_eq!(output.source, source);
        assert!(v.device_panel.note_snapshot_mapping.is_none());
    });
    let selector = format!("host-slot-done-mod-{}", source.value());
    let done = visual
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .unwrap();
    assert!(
        visual.update(|window, _| window.accessibility_nodes().any(|node| node
            .descriptor
            .name
            .as_ref()
            == "stop mapping note snapshots · output 8"
            && node.bounds.contains(&done.center())))
    );
    visual.simulate_click(done.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |v, _| assert!(v.device_panel.mapping_source.is_none()));
}

#[gpui::test]
fn note_snapshots_escape_and_folding_the_keyboard_end_mapping(cx: &mut TestAppContext) {
    let (mut visual, editor, device, source, _) = snapshot_keyboard_fixture(cx);
    let active = |cx: &mut TestAppContext| {
        editor.read_with(cx, |v, _| {
            super::super::modulators::note_snapshot_capture::is_active_for(v, device)
        })
    };
    let select = |visual: &mut VisualTestContext| {
        click_modulator_control(
            visual,
            format!("note snapshots-{}-key-63", source.value()),
            true,
        )
    };
    select(&mut visual);
    assert!(active(cx));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!active(cx));
    select(&mut visual);
    assert!(active(cx));
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    visual.run_until_parked();
    assert!(!active(cx));
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    select(&mut visual);
    click_modulator_control(&mut visual, "device-macro-toggle".into(), false);
    assert!(active(cx));
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("device-modulator-panel").is_none());
    assert!(!active(cx));
}

#[gpui::test]
fn note_snapshots_live_keyboard_mapping_captures_relative_offsets_preserves_base_and_roundtrips(
    cx: &mut TestAppContext,
) {
    use hex_devices::modulation::note_snapshots;
    use hex_devices::operator_state::parameter;
    use hex_lattice_contract::ParameterValue;
    use hex_project::{DeviceAutomationTarget, ModulationDestination};
    let (mut visual, editor, device, source_id, base_state) = snapshot_keyboard_fixture(cx);
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };

    // Enter Note Mapping Mode via the UI button.
    click_modulator_control(
        &mut visual,
        format!("note snapshots-{}-map-notes", source_id.value()),
        true,
    );
    assert_eq!(
        editor.read_with(cx, |view, _| view.device_panel.note_snapshot_mapping),
        Some((device, source_id))
    );

    // Hold C3 ('a' with default base_pitch = 60) on ComputerKeyboard and commit
    // a parameter move to 4.0 (on level 0.0..=8.0) -> captures +0.25 normalized
    // offset without modifying base 2.0.
    editor.update(cx, |view, cx| {
        view.recording.computer_keyboard.enabled = true;
        assert!(view.recording.computer_keyboard.key_down("a", false));
        let lease = super::super::gesture_adapter::NumericGestureLease::default();
        super::super::gesture_adapter::dispatch_bound_numeric_gesture(
            view,
            hex_session::device_gesture::GestureTarget::DeviceParameter {
                device,
                parameter: parameter::oscillator_level(1),
            },
            &lease,
            hex_widgets::NumericEventPhase::Commit,
            ParameterValue::Float(4.0),
        )
        .unwrap();
        cx.notify();
    });
    pump_until(&editor, cx, |view| bank(view).routes().len() == 1);
    visual.run_until_parked();

    editor.read_with(cx, |view, _| {
        let dev = view.state.as_ref().unwrap().project.device(device).unwrap();
        // Base preset parameter MUST remain untouched!
        assert_eq!(dev.state(), &base_state);
        let bank = dev.modulation();
        assert_eq!(bank.routes().len(), 1);
        assert_eq!(bank.routes()[0].source, source_id);
        assert_eq!(bank.routes()[0].amount.get(), 1.0);
        assert_eq!(
            bank.routes()[0].destination,
            ModulationDestination::Device {
                device_type: dev.state().type_id(),
                target: DeviceAutomationTarget::Parameter(parameter::oscillator_level(1)),
                vst3_class: None,
            }
        );
        let settings = note_snapshots::Settings::decode(&bank.sources()[0].state).unwrap();
        assert_eq!(settings.snapshots.len(), 1);
        assert!((settings.offset_for(60, 0).unwrap() - 0.25).abs() < 1e-3);
    });

    // Release C3 (if still held), hold E3 ('d' = MIDI 64), and capture -0.25 normalized offset (target 0.0).
    editor.update(cx, |view, cx| {
        let _ = view.recording.computer_keyboard.key_up("a");
        assert!(view.recording.computer_keyboard.key_down("d", false));
        let lease = super::super::gesture_adapter::NumericGestureLease::default();
        super::super::gesture_adapter::dispatch_bound_numeric_gesture(
            view,
            hex_session::device_gesture::GestureTarget::DeviceParameter {
                device,
                parameter: parameter::oscillator_level(1),
            },
            &lease,
            hex_widgets::NumericEventPhase::Commit,
            ParameterValue::Float(0.0),
        )
        .unwrap();
        cx.notify();
    });
    pump_until(&editor, cx, |view| {
        note_snapshots::Settings::decode(&bank(view).sources()[0].state)
            .is_ok_and(|s| s.snapshots.len() == 2)
    });
    visual.run_until_parked();

    // Increase glide time via UI control (0 -> 5 ms).
    type_modulator_field(
        &mut visual,
        format!("note snapshots-{}-glide", source_id.value()),
        "5",
    );
    pump_until(&editor, cx, |view| {
        note_snapshots::Settings::decode(&bank(view).sources()[0].state)
            .is_ok_and(|s| s.glide_micros == 5_000)
    });
    visual.run_until_parked();

    // Verify schema 138 save/reopen preserves both snapshots, glide, route, and untouched base.
    let before_remove = editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.device(device).unwrap().state(), &base_state);
        let settings = note_snapshots::Settings::decode(&bank(view).sources()[0].state).unwrap();
        assert!((settings.offset_for(60, 0).unwrap() - 0.25).abs() < 1e-3);
        assert!((settings.offset_for(64, 0).unwrap() + 0.25).abs() < 1e-3);
        assert_eq!(settings.glide_micros, 5_000);
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(reopened.device(device).unwrap().modulation(), &bank(view));
        bank(view)
    });

    // Remove note 60 (C3) via UI chip, then Undo and Redo.
    click_modulator_control(
        &mut visual,
        format!("note snapshots-{}-note-60-remove", source_id.value()),
        true,
    );
    pump_until(&editor, cx, |view| {
        note_snapshots::Settings::decode(&bank(view).sources()[0].state)
            .is_ok_and(|s| s.snapshots.len() == 1 && s.snapshots[0].pitch == 64)
    });
    let after_remove = editor.read_with(cx, |view, _| bank(view));
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| bank(view) == before_remove);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| bank(view) == after_remove);
}

#[gpui::test]
fn browser_modulators_follow_selection_scale_and_remap_in_one_edit(cx: &mut TestAppContext) {
    use hex_devices::utility::parameter::{GAIN, WIDTH};
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(950.0)));
    editor.update(cx, |view, cx| {
        view.browser.open = true;
        view.browser.width = 380.0;
        cx.notify();
    });
    visual.run_until_parked();
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "lfo");
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    let source = editor.update(cx, |view, cx| {
        view.device_panel.select_only(Some(device));
        cx.notify();
        bank(view).sources()[0].id
    });
    visual.run_until_parked();
    click_modulator_control(&mut visual, "browser-modulators".into(), false);
    click_modulator_control(
        &mut visual,
        format!("browser-map-{}-1", source.value()),
        false,
    );
    click_modulator_control(
        &mut visual,
        format!("browser-destination-parameter-{}", GAIN.value()),
        false,
    );
    pump_until(&editor, cx, |view| bank(view).routes().len() == 1);
    visual.run_until_parked();
    let first = editor.read_with(cx, |view, _| bank(view).routes()[0]);
    let key = Box::leak(format!("browser-depth-{}", first.id.value()).into_boxed_str());
    let start = visual.debug_bounds(key).unwrap().center();
    let end = point(start.x, start.y + px(40.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |view, _| bank(view).routes()[0]),
        first
    );
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        bank(view).routes()[0].amount != first.amount
    });
    visual.run_until_parked();
    let scaled = editor.read_with(cx, |view, _| bank(view));
    assert!((scaled.routes()[0].amount.get() + 0.3).abs() < 0.001);
    let remap = format!("browser-remap-{}", first.id.value());
    click_modulator_control(&mut visual, remap.clone(), false);
    click_modulator_control(&mut visual, "browser-remap-cancel".into(), false);
    assert_eq!(editor.read_with(cx, |view, _| bank(view)), scaled);
    click_modulator_control(&mut visual, remap, false);
    click_modulator_control(
        &mut visual,
        format!("browser-destination-parameter-{}", WIDTH.value()),
        false,
    );
    pump_until(&editor, cx, |view| bank(view) != scaled);
    editor.read_with(cx, |view, _| {
        let mut expected = scaled.routes()[0];
        let hex_project::ModulationDestination::Device { target, .. } = &mut expected.destination
        else {
            panic!()
        };
        *target = hex_project::DeviceAutomationTarget::Parameter(WIDTH);
        assert!(expected.amount.is_gain_depth());
        expected.amount = hex_project::ModulationAmount::new(expected.amount.get()).unwrap();
        assert_eq!(bank(view).routes(), &[expected]);
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| bank(view) == scaled);
    editor.update(cx, |view, cx| {
        view.device_panel.select_only(None);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(key).is_none());
}

#[gpui::test]
fn modulation_panel_exposes_local_pitch_and_curve_restarts_on_vector(cx: &mut TestAppContext) {
    exercise_vector_source(cx, VectorSourceFixture::Curve);
}

#[gpui::test]
fn modulation_panel_paints_curve_and_discards_cancelled_strokes(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let click = click_modulator_control;
    click(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "curve");
    let bank = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    pump_until(&editor, cx, |view| bank(view).sources().len() == 1);
    visual.run_until_parked();
    let original = editor.read_with(cx, |view, _| bank(view));
    let edit = format!("curve-{}-edit", original.sources()[0].id.value());
    for apply in [false, true] {
        click(&mut visual, edit.clone(), true);
        let area = visual.debug_bounds("curve-paint").unwrap();
        visual.simulate_click(
            point(area.center().x, area.top() + px(10.)),
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_eq!(editor.read_with(cx, |view, _| bank(view)), original);
        if apply {
            click(&mut visual, "curve-apply".into(), false);
        } else {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert!(visual.debug_bounds("curve-paint").is_none());
        }
    }
    pump_until(&editor, cx, |view| bank(view) != original);
    let edited = editor.read_with(cx, |view, _| bank(view));
    let settings =
        hex_devices::modulation::curve::Settings::decode(&edited.sources()[0].state).unwrap();
    assert!(settings.points[32] > 100);
    let key = |name| format!("curve-{}-{name}", edited.sources()[0].id.value());
    let read = |view: &EditorView| {
        hex_devices::modulation::curve::Settings::decode(&bank(view).sources()[0].state).unwrap()
    };
    let mut expected = settings;
    for (field, text) in [
        ("phase", "90"),
        ("swing", "60"),
        ("rate", "1.5"),
        ("slew", "25"),
    ] {
        visual.run_until_parked();
        type_modulator_field(&mut visual, key(field), text);
        pump_until(&editor, cx, |v| !v.edit_pending());
        match field {
            "phase" => expected.options.phase_tenths = 900,
            "swing" => expected.options.swing_percent = 60,
            "rate" => expected.options.rate_milli = 1500,
            "slew" => expected.options.smoothing_micros = 25000,
            _ => unreachable!(),
        }
        assert_eq!(editor.read_with(cx, |v, _| read(v)), expected);
    }
    click(&mut visual, key("polarity"), true);
    expected.options.positive = true;
    pump_until(&editor, cx, |v| read(v).options.positive);
    assert_eq!(editor.read_with(cx, |v, _| read(v)), expected);
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let reopened = hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap();
        assert_eq!(&reopened, project.as_ref());
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| !read(v).options.positive);
    expected.options.positive = false;
    assert_eq!(editor.read_with(cx, |v, _| read(v)), expected);
    for unit in [
        hex_devices::modulation::curve::Unit::Hertz,
        hex_devices::modulation::curve::Unit::Kilohertz,
        hex_devices::modulation::curve::Unit::Hold,
    ] {
        visual.run_until_parked();
        click(&mut visual, key("unit"), true);
        pump_until(&editor, cx, |v| read(v).options.unit == unit);
    }
}

#[gpui::test]
fn audio_rate_input_menu_routes_a_named_track_and_restores_local_input(cx: &mut TestAppContext) {
    let (service, _, track, device) =
        actor_native_effect_fixture(hex_devices::utility::UTILITY_TYPE_ID);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrack {
                name: "Key Pulse".into(),
                before_track: None,
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Created::Track(input) = event.created.unwrap() else {
        panic!("input track")
    };
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(640.)));
    visual.run_until_parked();
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "audio rate");
    let source = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .sources()
            .get(1)
            .cloned()
    };
    pump_until(&editor, cx, |v| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .sources()
            .len()
            == 1
    });
    visual.run_until_parked();
    add_modulator_from_menu(&mut visual, device, "audio rate");
    pump_until(&editor, cx, |view| source(view).is_some());
    let original = editor.read_with(cx, |v, _| source(v).unwrap());
    assert_eq!(original.input_track, None);
    let key = format!("audio rate-{}-input", original.id.value());
    let open = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        click_modulator_control(visual, key.clone(), true);
        visual
            .debug_bounds("context-menu-panel")
            .expect("input picker");
    };
    open(&mut visual);
    editor.read_with(cx, |v, _| {
        let menu = v.interaction.context_menu.as_ref().unwrap();
        assert_eq!(menu.items.len(), 2, "must exclude the effect's own track");
        assert!(menu.items[0].checked);
        assert!(
            crate::editor::context_menu::context_item_label(&menu.items[1]).contains("Key Pulse")
        );
    });
    visual.simulate_keystrokes("down enter");
    pump_until(&editor, cx, |v| {
        source(v).is_some_and(|s| s.input_track == Some(input))
    });
    editor.read_with(cx, |v, _| {
        assert!(v.state.as_ref().unwrap().project.sidechains().is_empty());
        assert_eq!(source(v).unwrap().id, original.id);
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .modulation()
                .sources()[0]
                .input_track,
            None
        );
    });
    open(&mut visual);
    editor.read_with(cx, |v, _| {
        let menu = v.interaction.context_menu.as_ref().unwrap();
        assert_eq!(menu.selected, 1);
        assert!(menu.items[1].checked);
    });
    visual.simulate_keystrokes("up enter");
    pump_until(&editor, cx, |v| source(v).as_ref() == Some(&original));
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| {
        source(v).is_some_and(|s| s.input_track == Some(input))
    });
}
