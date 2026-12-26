use super::*;
use hex_devices::{external_audio_effect as effect, external_instrument as instrument};

fn check_layout(visual: &mut VisualTestContext, device: DeviceId, count: u32) {
    let mut bounds = |name: String| {
        visual
            .debug_bounds(Box::leak(name.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let body = bounds(format!("device-body-{}", device.value()));
    let mut occupied = vec![bounds(format!("saved-ports-{}", device.value()))];
    for id in 1..=count {
        let field = bounds(format!("device-{}-parameter-{id}", device.value()));
        assert!(
            field.left() >= body.left()
                && field.right() <= body.right()
                && field.top() >= body.top()
                && field.bottom() <= body.bottom(),
            "{field:?} outside {body:?}"
        );
        assert!(
            occupied.iter().all(|other| !field.intersects(other)),
            "overlap at {field:?}"
        );
        occupied.push(field);
    }
}

#[gpui::test]
fn external_effect_keeps_both_switches_and_edits_mix_in_percent(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) =
        actor_native_effect_fixture(effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    check_layout(&mut visual, device, 6);
    let mix = effect::parameter::DRY_WET;
    enter_typed_value(&mut visual, device, mix, "35%");
    visual.simulate_keystrokes("enter");
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, mix)
            == ParameterValue::Float(0.35)
    });
    let guard = effect::parameter::FEEDBACK_GUARD_ENABLED;
    click_toggle(&mut visual, device, guard);
    pump_until(&editor, cx, |view| {
        !bool_value(view.state.as_ref().unwrap(), track, device, guard)
    });
    editor.read_with(cx, |view, _| {
        assert!(bool_value(
            view.state.as_ref().unwrap(),
            track,
            device,
            effect::parameter::LATENCY_COMPENSATION_ENABLED
        ));
    });
}

#[gpui::test]
fn external_instrument_program_accepts_off_and_undo_restores_the_number(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let service = Service::new(48000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "hardware".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instrument::ExternalInstrumentState::default()
                    .encode_state()
                    .unwrap(),
            }
            .into(),
        ))
        .unwrap();
    let event = receive_service_event(&service);
    let Some(Created::Track(track)) = event.created else {
        panic!("{:?}", event.error)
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
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let program = instrument::parameter::PROGRAM_CHANGE;
    editor.read_with(cx, |view, app| {
        for (parameter, expected) in [(program, "off"), (instrument::parameter::MIDI_CHANNEL, "1")]
        {
            let ParameterControl::Float { entity, .. } =
                &view.device_panel.controls[&ParameterKey { device, parameter }]
            else {
                panic!("MIDI number")
            };
            assert_eq!(entity.read(app).display_text(), expected);
        }
    });
    check_layout(&mut visual, device, 5);
    let current = |view: &EditorView| {
        let state = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state();
        instrument::decode_state(state).unwrap().program_change
    };
    for (input, expected) in [("42", Some(42)), ("off", None)] {
        enter_typed_value(&mut visual, device, program, input);
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            current(view) == expected && view.worker_requests_pending == 0
        });
        visual.run_until_parked();
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| current(view) == Some(42));
}
