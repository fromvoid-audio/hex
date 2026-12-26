//! Exercise the standard row renderer with trusted locally built packages.
use super::*;
use hex_lattice_contract::DeviceTypeId;
use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};

macro_rules! panel {
    ($name:ident, $class:ident) => {
        #[gpui::test]
        #[ignore = "requires locally built effect and instrument packages"]
        fn $name(cx: &mut TestAppContext) {
            exercise(cx, stringify!($name), NativeDeviceClass::$class);
        }
    };
}

panel!(filter_delay, Effect);
panel!(multiband_dynamics, Effect);
panel!(sine, Instrument);
panel!(wavetable, Instrument);

fn exercise(cx: &mut TestAppContext, name: &str, class: NativeDeviceClass) {
    let (env, prefix) = if class == NativeDeviceClass::Effect {
        ("HEX_TEST_EFFECTS", "hex")
    } else {
        ("HEX_TEST_INSTRUMENTS", "hex.instrument")
    };
    let kit = std::path::PathBuf::from(std::env::var_os(env).unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("HEX_TEST_LIBRARY").unwrap()).join(name);
    let InstallOutcome::Installed(record) =
        PendingDeviceInstall::inspect(&kit.join(format!("{name}.hexdevice")))
            .unwrap()
            .install_approved(&root)
            .unwrap()
    else {
        panic!("fresh library")
    };
    activate_installed(&root, &record).unwrap();
    let package = DeviceTypeId::new(&record.type_id).unwrap();
    let stock = DeviceTypeId::new(&format!("{prefix}.{name}")).unwrap();
    let metadata = |id| {
        let state = hex_engine::default_native_device_state_for_class(class, id).unwrap();
        hex_engine::native_device_view_for_class(class, &state).unwrap()
    };
    let native = metadata(stock);
    let actual = metadata(package);
    assert_eq!(actual.type_id, package);
    assert_eq!(actual.ports, native.ports);
    assert_eq!(actual.parameters.len(), native.parameters.len());
    for (index, expected) in native.parameters.iter().enumerate() {
        let control = &actual.parameters[index];
        assert_eq!(control.descriptor, expected.descriptor);
        assert_eq!(control.value, expected.value);
        assert_eq!(
            control.enabled, expected.enabled,
            "{:?}",
            expected.descriptor.id
        );
    }
    let render = |cx: &mut TestAppContext, id| {
        let (service, state, track, device) = if class == NativeDeviceClass::Effect {
            actor_native_effect_fixture(id)
        } else {
            let service = Service::new(48000, 8, 8_000_000).unwrap();
            let _ = receive_service_event(&service);
            service
                .submit(Request::Edit(Command::from(
                    hex_project::TrackCommand::InsertTrackWithDevice {
                        name: "rows".into(),
                        before_track: None,
                        slot: hex_project::TrackDeviceSlot::Instrument,
                        state: hex_engine::default_native_device_state_for_class(class, id)
                            .unwrap(),
                    },
                )))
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
            (service, event.state, track, device)
        };
        let (handle, editor) = actor_editor_window(cx, service, state, track);
        if name == "filter_delay" && id == stock {
            // Compare the same generic layout with the installed provider.
            parameter_rows_tests::show_generic_effect(&editor, cx);
        }
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1500.), px(850.)));
        visual.run_until_parked();
        let mut bounds = |name: String| visual.debug_bounds(Box::leak(name.into_boxed_str()));
        assert!(bounds(format!("device-shell-{}", device.value())).is_some());
        if native.parameters.is_empty() {
            return None;
        }
        if name == "multiband_dynamics" && id == stock {
            return Some(
                bounds(format!("multiband-lane-{}-0", device.value()))
                    .expect("stock low band")
                    .size,
            );
        }
        if name == "wavetable" && id == stock {
            return Some(bounds("wavetable-scan".into()).expect("stock stack").size);
        }
        Some(
            bounds(format!("device-row-{}-0", device.value()))
                .expect("first control row")
                .size,
        )
    };
    let native_size = render(&mut cx.new_app(), stock);
    let package_size = render(cx, package);
    if matches!(name, "wavetable" | "multiband_dynamics") {
        for size in [native_size, package_size] {
            let size = size.unwrap();
            assert!(size.width > px(0.) && size.height > px(0.));
        }
    } else {
        assert_eq!(native_size, package_size);
    }
    if class == NativeDeviceClass::Instrument {
        let registry = hex_devices::native_instrument_registry().unwrap();
        let pitch = |id| registry.definition(id).unwrap().supports_per_note_pitch();
        assert_eq!(pitch(package), pitch(stock));
        if name == "wavetable" {
            let installed = registry.definition(package).unwrap();
            let builtin = registry.definition(stock).unwrap();
            let base = installed.default_state().unwrap();
            let reference = builtin.default_state().unwrap();
            assert!(hex_engine::instrument_modulation_supported(&base));
            for control in &native.parameters {
                let id = control.descriptor.id;
                assert_eq!(
                    installed.parameter_semantics_for_state(&base, id).unwrap(),
                    builtin
                        .parameter_semantics_for_state(&reference, id)
                        .unwrap(),
                    "{id:?}"
                );
            }
            if let Some(zone) = actual.parameters.get(native.parameters.len()) {
                assert_eq!(
                    installed
                        .parameter_semantics_for_state(&base, zone.descriptor.id)
                        .unwrap(),
                    None
                );
            }
        }
    }
}
