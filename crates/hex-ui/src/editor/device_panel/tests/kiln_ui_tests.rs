use super::*;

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
        for i in 0..3 {
            let plot = visual
                .debug_bounds(Box::leak(
                    format!("kiln-curve-{}-{i}", id.value()).into_boxed_str(),
                ))
                .expect("transfer curve");
            assert!(plot.size.width >= px(60.) && plot.size.height >= px(60.));
            assert!(plot.right() <= body.right() && plot.bottom() <= body.bottom());
        }
        for parameter in 1..=42 {
            let control = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}", id.value()).into_boxed_str(),
                ))
                .expect("shared control");
            assert!(control.origin.y >= body.origin.y);
            assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
            assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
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
