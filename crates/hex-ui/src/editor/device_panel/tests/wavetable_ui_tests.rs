use super::*;

#[gpui::test]
fn wavetable_scan_drag_commits_once_and_expands_in_place(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, _, track, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(
            hex_project::DeviceCommand::RemoveInstrument { track }.into(),
        ))
        .unwrap();
    let _ = receive_service_event(&service);
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Instrument,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.instrument.wavetable",
            )),
            before: None,
        })
        .unwrap();
    let state = receive_service_event(&service).state;
    let instrument = state.project.track(track).unwrap().instrument().unwrap();
    let device = instrument.id();
    let original = instrument.state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(620.)));
    visual.run_until_parked();
    let stack = visual
        .debug_bounds("wavetable-scan")
        .expect("wavetable stack");
    let second = visual
        .debug_bounds("wavetable-scan-b")
        .expect("oscillator b stack");
    assert!(second.left() >= stack.right());
    assert!(second.size.width >= px(150.));
    for name in [
        "wavetable-bank-a",
        "wavetable-warp-a",
        "wavetable-bank-b",
        "wavetable-warp-b",
    ] {
        let control = visual.debug_bounds(name).expect("oscillator selector");
        assert!(control.size.width >= px(48.) && control.size.height >= px(12.));
        assert!(control.bottom() <= stack.top());
    }
    let initial_b = visual.debug_bounds("wavetable-scan-marker-b").unwrap();
    let initial = visual
        .debug_bounds("wavetable-scan-marker")
        .expect("scan marker");
    let start = stack.center();
    let moved = point(start.x, start.y - px(32.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let preview = visual.debug_bounds("wavetable-scan-marker").unwrap();
    assert_eq!(
        visual.debug_bounds("wavetable-scan-marker-b").unwrap(),
        initial_b
    );
    assert!(preview.left() > initial.left());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    // Hold service events until multiple repaints have completed.
    for _ in 0..3 {
        editor.update(cx, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("wavetable-scan-marker").unwrap(),
            preview
        );
        editor.read_with(cx, |v, _| {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &original
            )
        });
    }
    visual.run_until_parked();
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture.snapshot().is_none()
            && v.device_panel.gesture_barriers.is_empty()
    });
    let current = |cx: &mut TestAppContext| {
        editor.read_with(cx, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                .clone()
        })
    };
    let edited = current(cx);
    assert_ne!(edited, original);
    assert!(visual.debug_bounds("wavetable-inline-filter-1").is_none());
    let expand = visual.debug_bounds("wavetable-expand").unwrap().center();
    visual.simulate_click(expand, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("wavetable-scan").unwrap().size.width > stack.size.width);
    for (request, expected) in [(Request::Undo, original), (Request::Redo, edited)] {
        editor.update(cx, |v, _| assert!(v.enqueue(request)));
        pump_until(&editor, cx, |v| {
            v.worker_requests_pending == 0 && v.pending_requests.is_empty()
        });
        assert_eq!(current(cx), expected);
    }

    let [first, second] = ["wavetable-inline-filter-1", "wavetable-inline-filter-2"]
        .map(|name| visual.debug_bounds(name).expect("expanded filter plot"));
    assert!(first.left() >= visual.debug_bounds("wavetable-scan").unwrap().right());
    assert!(first.right() <= visual.debug_bounds("wavetable-scan-b").unwrap().left());
    assert!(first.right() <= px(1400.));
    assert!(first.bottom() <= second.top() && second.size.height > px(20.));
    let cutoff = |cx: &mut TestAppContext| {
        use hex_devices::wavetable as wt;
        use hex_lattice_contract::NativeDeviceMetadata;
        wt::WAVETABLE_DEFINITION
            .read_parameter(&current(cx), wt::F1_CUTOFF)
            .unwrap()
    };
    let initial = cutoff(cx);
    let drag = |visual: &mut VisualTestContext,
                cx: &mut TestAppContext,
                start: gpui::Point<gpui::Pixels>,
                delta| {
        let end = point(start.x, start.y + px(delta));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        pump_until(&editor, cx, |v| {
            v.worker_requests_pending == 0
                && v.pending_requests.is_empty()
                && v.device_panel.gesture.snapshot().is_none()
        });
    };
    drag(&mut visual, cx, first.center(), 16.);
    let adjusted = cutoff(cx);
    assert_ne!(initial, adjusted);

    let before_b = hex_devices::wavetable::WavetableState::from_native(&current(cx)).unwrap();
    let start = visual.debug_bounds("wavetable-scan-b").unwrap().center();
    drag(&mut visual, cx, start, -16.);
    let after_b = hex_devices::wavetable::WavetableState::from_native(&current(cx)).unwrap();
    assert_eq!(before_b.table_position, after_b.table_position);
    assert_ne!(before_b.mix, after_b.mix);

    visual.simulate_resize(size(px(720.), px(530.)));
    visual.run_until_parked();
    let bounds = visual.debug_bounds("wavetable-scan").unwrap();
    let start = bounds.center();
    let end = point(start.x, start.y - px(15.));
    let before = current(cx);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture.snapshot().is_none()
    });
    assert_eq!(current(cx), before);
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture.snapshot().is_none()
    });
    assert_ne!(current(cx), before);

    let before = current(cx);
    let switch = visual
        .debug_bounds("wavetable-filter-tab")
        .expect("filter tab")
        .center();
    visual.simulate_click(switch, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(cutoff(cx), adjusted);
    assert!(visual.debug_bounds("wavetable-inline-filter-1").is_none());
    let first = visual.debug_bounds("wavetable-filter-1").expect("filter 1");
    let second = visual.debug_bounds("wavetable-filter-2").expect("filter 2");
    assert!(first.size.height > px(20.) && first.right() <= second.left());
    let start = first.center();
    drag(&mut visual, cx, start, 25.);
    assert_ne!(current(cx), before);

    let envelopes = visual
        .debug_bounds("wavetable-env-tab")
        .expect("envelopes page")
        .center();
    visual.simulate_click(envelopes, Modifiers::default());
    visual.run_until_parked();
    let [a, b, c] = ["wavetable-amp", "wavetable-env2", "wavetable-env3"]
        .map(|name| visual.debug_bounds(name).expect("envelope display"));
    assert!(a.size.height > px(20.) && a.right() <= b.left() && b.right() <= c.left());
    let return_tab = visual.debug_bounds("wavetable-osc-tab").unwrap().center();
    visual.simulate_click(return_tab, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("wavetable-scan").is_some());

    let matrix = visual
        .debug_bounds("wavetable-matrix-tab")
        .expect("matrix page")
        .center();
    visual.simulate_click(matrix, Modifiers::default());
    visual.run_until_parked();
    for tag in [
        "wavetable-lfo-1",
        "wavetable-lfo-2",
        "wavetable-route-1",
        "wavetable-route-8",
    ] {
        let region = visual.debug_bounds(tag).expect("motion controls");
        assert!(region.size.width > px(100.) && region.size.height >= px(12.));
    }

    let voices = visual
        .debug_bounds("wavetable-voice-tab")
        .expect("voice page")
        .center();
    visual.simulate_click(voices, Modifiers::default());
    visual.run_until_parked();
    let spread = visual
        .debug_bounds("wavetable-spread")
        .expect("voice spread");
    assert!(spread.size.width > px(150.) && spread.size.height > px(20.));

    let menu = visual
        .debug_bounds(Box::leak(
            format!("device-preset-menu-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(menu.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |v, _| {
        let items = &v.interaction.context_menu.as_ref().unwrap().items;
        assert!(items.iter().any(|i| i.label == "bass · undertow"));
        assert!(items.iter().any(|i| i.label == "init · basic shapes"));
    });
}
