use super::*;

#[gpui::test]
fn kiln_fields_preserve_units_signed_fill_and_undo(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let original = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.run_until_parked();

    for (id, text, expected) in [(18, "-18", -18.), (19, "2.5 khz", 2500.), (21, "75%", 0.75)] {
        let parameter = hex_lattice_contract::ParameterId::from_static(id);
        enter_typed_value(&mut visual, device, parameter, text);
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, parameter)
                == ParameterValue::Float(expected)
        });
        visual.run_until_parked();
        if id == 18 {
            let mut bounds = |suffix| {
                visual
                    .debug_bounds(Box::leak(
                        format!("device-{}-parameter-18-{suffix}", device.value()).into_boxed_str(),
                    ))
                    .expect("motion slider")
            };
            let slider = bounds("slider");
            let fill = bounds("bar-fill");
            assert_eq!(fill.right(), slider.center().x);
            // The quarter point can round to a neighboring pixel at 1×.
            assert!((fill.size.width - slider.size.width * 0.25).abs() < px(1.));
        }
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                == &original
        });
        visual.run_until_parked();
    }
}

#[gpui::test]
fn kiln_all_controls_fit_on_track_and_return_cards(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "kiln".into(),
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
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static("hex.kiln")),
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
                name: "kiln return".into(),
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
        .expect("return kiln");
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
    assert_eq!(
        card.size.width,
        px(kiln_panel::FRAME_WIDTH + hex_widgets::DEVICE_FRAME_HEADER_WIDTH + device_meter::WIDTH)
    );
    assert_eq!(card.size.height, px(DEVICE_FRAME_HEIGHT));
    let check_panel = |visual: &mut VisualTestContext, id: hex_project::DeviceId| {
        let body = visual
            .debug_bounds(Box::leak(
                format!("device-body-{}", id.value()).into_boxed_str(),
            ))
            .expect("body");
        assert!(body.size.width <= px(780.), "compact Kiln body {body:?}");
        let scope = visual
            .debug_bounds(Box::leak(
                format!("device-{}-peak-history", id.value()).into_boxed_str(),
            ))
            .expect("inline input and output history");
        assert!(scope.size.width >= px(230.) && scope.size.height >= px(75.));
        let mut occupied = vec![scope];
        for i in 0..3 {
            let plot = visual
                .debug_bounds(Box::leak(
                    format!("kiln-curve-{}-{i}", id.value()).into_boxed_str(),
                ))
                .expect("transfer curve");
            assert!(plot.size.width >= px(90.) && plot.size.height >= px(60.));
            occupied.push(plot);
        }
        for parameter in 1..=42 {
            let control = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}", id.value()).into_boxed_str(),
                ))
                .expect("shared control");
            // Compact selectors have a 12 px face in a 14 px layout slot.
            // Numeric fields keep their full 18 px drag target.
            let (width, height) = match parameter {
                1 | 2 | 13..=15 | 23..=25 | 33..=35 => (64., 12.),
                16 | 26 | 36 => (
                    hex_widgets::COMPACT_DIAL_WIDTH,
                    hex_widgets::COMPACT_DIAL_HEIGHT,
                ),
                _ => (60., 18.),
            };
            assert!(
                control.size.width >= px(width) && control.size.height >= px(height),
                "undersized parameter {parameter}: {control:?}"
            );
            occupied.push(control);
        }
        for (i, a) in occupied.iter().enumerate() {
            assert!(a.left() >= body.left() && a.top() >= body.top());
            assert!(a.right() <= body.right() && a.bottom() <= body.bottom());
            for b in &occupied[..i] {
                assert!(
                    a.right() <= b.left()
                        || b.right() <= a.left()
                        || a.bottom() <= b.top()
                        || b.bottom() <= a.top(),
                    "overlap between {a:?} and {b:?}"
                );
            }
        }
    };
    check_panel(&mut visual, device);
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

    assert_eq!(return_card.size, card.size);
    check_panel(&mut visual, return_device);
}
