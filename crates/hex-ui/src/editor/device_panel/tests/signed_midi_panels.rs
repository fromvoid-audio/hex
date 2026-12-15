//! Run only with trusted MIDI packages and a new scratch library.
use super::*;
use hex_lattice_contract::DeviceTypeId;
use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};

macro_rules! panel {
    ($name:ident) => {
        #[gpui::test]
        #[ignore = "requires locally built signed MIDI processors"]
        fn $name(cx: &mut TestAppContext) {
            exercise(cx, stringify!($name));
        }
    };
}

panel!(pitch);
panel!(velocity);
panel!(chord);
panel!(scale);
panel!(random);
panel!(cc_control);
panel!(note_length);
panel!(arpeggiator);

fn exercise(cx: &mut TestAppContext, name: &str) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let kit = std::path::PathBuf::from(std::env::var_os("HEX_TEST_MIDI").unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("HEX_TEST_LIBRARY").unwrap()).join(name);
    let InstallOutcome::Installed(record) =
        PendingDeviceInstall::inspect(&kit.join(format!("{name}.hexdevice")))
            .unwrap()
            .install_approved(&root)
            .unwrap()
    else {
        panic!("fresh library")
    };
    let package = DeviceTypeId::new(&record.type_id).unwrap();
    let stock = DeviceTypeId::new(&format!("hex.midi.{name}")).unwrap();
    assert!(midi_processors::frame_width(package).is_none());
    activate_installed(&root, &record).unwrap();
    assert_eq!(hex_devices::midi_panel_type(package), stock);
    assert_eq!(
        midi_processors::frame_width(package),
        midi_processors::frame_width(stock)
    );
    let class = NativeDeviceClass::MidiProcessor;
    let base = hex_engine::default_native_device_state_for_class(class, package).unwrap();
    let original = hex_engine::default_native_device_state_for_class(class, stock).unwrap();
    let expected = hex_engine::native_device_view_for_class(class, &original).unwrap();
    let (service, _, track, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: base.clone(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let Some(Created::Device(device)) = event.created else {
        panic!("{:?}", event.error)
    };
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(900.)));
    visual.run_until_parked();
    let body = visual
        .debug_bounds(Box::leak(
            format!("device-body-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    for parameter in expected.parameters {
        let id = parameter.descriptor.id;
        let selector = Box::leak(
            format!("device-{}-parameter-{}", device.value(), id.value()).into_boxed_str(),
        );
        let control = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{name} {}", id.value()));
        assert!(
            control.left() >= body.left() && control.right() <= body.right(),
            "{name} {}: {control:?} in {body:?}",
            id.value()
        );
    }
    if name == "pitch" {
        let pitch = hex_devices::midi_pitch::parameter::PITCH;
        enter_typed_value(&mut visual, device, pitch, "7");
        editor.update(cx, |view, cx| assert!(super::finalize_controls(view, cx)));
        let current = |view: &EditorView| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_processors()[0]
                .state()
                .clone()
        };
        let edited = hex_engine::patch_native_device_parameter_for_class(
            class,
            &base,
            pitch,
            ParameterValue::Float(7.),
        )
        .unwrap();
        pump_until(&editor, cx, |view| current(view) == edited);
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| current(view) == base);
    }
}
