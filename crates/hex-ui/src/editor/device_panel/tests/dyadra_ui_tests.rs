use super::*;
use hex_devices::dyadra;
use hex_lattice_contract::NativeDeviceMetadata;

fn fixture(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    gpui::Entity<EditorView>,
    DeviceId,
    NativeDeviceState,
) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let service = Service::new(48000, 8, 8_000_000).unwrap();
    receive_service_event(&service);
    let mut matrix = dyadra::matrix::Matrix::default();
    assert!(matrix.set(1, 5, 16, -0.4));
    let original = matrix
        .write(&dyadra::DEFINITION.default_state().unwrap())
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "dyadra".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: original.clone(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Some(Created::Track(track)) = event.created else {
        panic!("dyadra fixture: {:?}", event.error)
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
    let visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(660.)));
    visual.run_until_parked();
    (visual, editor, device, original)
}

#[gpui::test]
fn dyadra_maps_shared_lfo_without_changing_voice_settings(cx: &mut TestAppContext) {
    let (mut visual, editor, device, original) = fixture(cx);
    let a = visual.debug_bounds("dyadra-a").expect("layer a");
    let b = visual.debug_bounds("dyadra-b").expect("layer b");
    assert!(a.bottom() <= b.top());
    assert!(visual.debug_bounds("dyadra-grid").is_none());
    click_modulator_control(&mut visual, "device-modulator-toggle".into(), false);
    add_modulator_from_menu(&mut visual, device, "lfo");
    let bank = |v: &EditorView| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    pump_until(&editor, cx, |v| !bank(v).is_empty());
    let source = editor.read_with(cx, |v, _| bank(v).sources()[0].id);
    click_modulator_control(&mut visual, format!("lfo-{}-map", source.value()), true);
    click_modulator_control(
        &mut visual,
        format!("map-target-{}-116", device.value()),
        false,
    );
    pump_until(&editor, cx, |v| bank(v).routes().len() == 1);
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let instrument = project.device(device).unwrap();
        assert_eq!(instrument.state(), &original);
        assert_eq!(instrument.modulation().routes()[0].source, source);
        assert_eq!(
            &hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap(),
            project.as_ref()
        );
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| bank(v).routes().is_empty());
}

#[gpui::test]
fn dyadra_edits_voice_depth_and_expands_matrix(cx: &mut TestAppContext) {
    let (mut visual, editor, device, original) = fixture(cx);
    for selector in ["dyadra-env", "dyadra-motion", "dyadra-play", "dyadra-voice"] {
        let target = visual.debug_bounds(selector).expect("dyadra navigation");
        visual.simulate_click(target.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("dyadra-layer b").is_some());
        assert!(visual.debug_bounds("dyadra-b").is_some());
    }
    let field = Box::leak(format!("dyadra-depth-{}-0-0-0", device.value()).into_boxed_str());
    let start = visual
        .debug_bounds(field)
        .expect("per voice depth")
        .center();
    let moved = point(start.x, start.y - px(28.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let changed = |v: &EditorView| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state()
            != &original
    };
    assert!(
        editor.read_with(cx, |v, _| v.worker_requests_pending > 0
            || !v.pending_requests.is_empty()
            || changed(v)),
        "depth drag at {start:?} did not submit"
    );
    pump_until(&editor, cx, changed);
    editor.read_with(cx, |v, _| {
        let current = v.state.as_ref().unwrap().project.device(device).unwrap();
        let m = dyadra::matrix::Matrix::read(current.state()).unwrap();
        assert_ne!(m.depth(0, 0, 0), Some(0.));
        assert_eq!(m.depth(1, 5, 16), Some(-0.4));
    });
    let expand = visual
        .debug_bounds("dyadra-expand matrix")
        .unwrap()
        .center();
    visual.simulate_click(expand, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("dyadra-grid").is_some());
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| !changed(v));
}
