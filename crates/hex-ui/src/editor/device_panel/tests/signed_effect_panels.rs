//! Run against trusted build_device_kit.py output with HEX_TEST_EFFECTS set
//! to the effects folder and HEX_TEST_LIBRARY to a fresh scratch directory.
use super::*;

macro_rules! panel {
    ($test:ident, $name:literal) => {
        #[gpui::test]
        #[ignore = "requires locally built signed effects"]
        fn $test(cx: &mut TestAppContext) {
            exercise(cx, $name);
        }
    };
}

panel!(utility, "utility");
panel!(chorus, "chorus");
panel!(kiln, "kiln");
panel!(rattle, "rattle");
panel!(clipper, "clipper");
panel!(transient_shaper, "transient-shaper");
panel!(declick, "declick");
panel!(channel_eq, "channel_eq");
panel!(eq_three, "eq_three");
panel!(redux, "redux");
panel!(erosion, "erosion");
panel!(phaser_flanger, "phaser_flanger");

fn exercise(cx: &mut TestAppContext, name: &str) {
    use hex_lattice_contract::DeviceTypeId;
    use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
    let kit = std::path::PathBuf::from(std::env::var_os("HEX_TEST_EFFECTS").unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("HEX_TEST_LIBRARY").unwrap());
    let root = root.join(name);
    cx.update(hex_widgets::bind_numeric_control_keys);

    let path = kit.join(format!("{name}.hexdevice"));
    let InstallOutcome::Installed(record) = PendingDeviceInstall::inspect(&path)
        .unwrap()
        .install_approved(&root)
        .unwrap()
    else {
        panic!("fresh library")
    };
    activate_installed(&root, &record).unwrap();
    let package = DeviceTypeId::new(&record.type_id).unwrap();
    let builtin = DeviceTypeId::new(&format!("hex.{name}")).unwrap();
    let (service, state, track, device) = actor_native_effect_fixture(package);
    let original = state.project.track(track).unwrap().devices()[0]
        .state()
        .clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(850.)));
    visual.run_until_parked();
    assert_eq!(hex_devices::effect_panel_type(package), builtin);
    editor.read_with(cx, |view, _| {
        let width =
            |id| drop_targets::native_frame_width(view, NativeDeviceClass::Effect, device, id);
        assert_eq!(width(package), width(builtin), "{name}");
    });
    if name == "utility" {
        let selector = Box::leak(format!("utility-width-dial-{}", device.value()).into_boxed_str());
        assert!(visual.debug_bounds(selector).is_some());
        let gain = utility_panel::GAIN;
        enter_typed_value(&mut visual, device, gain, "6 db");
        editor.update(cx, |view, cx| assert!(super::finalize_controls(view, cx)));
        pump_until(&editor, cx, |view| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(
                state.project.track(track).unwrap().devices()[0]
                    .state()
                    .type_id(),
                package
            );
            matches!(parameter_value(state,track,device,gain),ParameterValue::Float(v) if (v-10f32.powf(0.3)).abs()<0.00001)
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()[0]
                .state()
                == &original
        });
    }
}
