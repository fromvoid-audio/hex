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

panel!(filter, "filter");
panel!(gate, "gate");
panel!(compressor, "compressor");
panel!(limiter, "limiter");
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

panel!(auto_pan, "auto-pan");
panel!(shifter, "shifter");
panel!(reverb, "reverb");
panel!(overdrive, "overdrive");
panel!(saturator, "saturator");
panel!(delay, "delay");

use hex_lattice_contract::DeviceTypeId;

fn install(name: &str) -> (DeviceTypeId, u64) {
    use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
    let kit = std::path::PathBuf::from(std::env::var_os("HEX_TEST_EFFECTS").unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("HEX_TEST_LIBRARY").unwrap());
    let root = root.join(name);

    let path = kit.join(format!("{name}.hexdevice"));
    let InstallOutcome::Installed(record) = PendingDeviceInstall::inspect(&path)
        .unwrap()
        .install_approved(&root)
        .unwrap()
    else {
        panic!("fresh library")
    };
    let package = DeviceTypeId::new(&record.type_id).unwrap();
    if matches!(name, "filter" | "eq8") {
        assert!(!hex_audio::spectrum_target::supports_spectrum(package));
    }
    activate_installed(&root, &record).unwrap();
    (package, record.manifest.capabilities)
}

fn signed_eq8() -> (DeviceTypeId, bool) {
    static EQ8: std::sync::OnceLock<(DeviceTypeId, u64)> = std::sync::OnceLock::new();
    let (package, caps) = *EQ8.get_or_init(|| install("eq8"));
    (
        package,
        caps & hex_lattice_contract::package_abi::CAP_AUDITION != 0,
    )
}

#[gpui::test]
#[ignore = "requires locally built signed effects"]
fn eq8_graph(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (package, audition) = signed_eq8();
    eq8_marquee_tests::exercise_graph(cx, package, audition);
}

#[gpui::test]
#[ignore = "requires locally built signed effects"]
fn eq8_owners(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (package, _) = signed_eq8();
    selection_and_reorder_tests::exercise_eq8_owners(cx, package);
}

#[test]
#[ignore = "requires locally built signed effects"]
fn eq8_conditional_gain() {
    let (package, _) = signed_eq8();
    let band_kind = hex_devices::eq8::parameter::kind(0, 0);
    let gain = hex_devices::eq8::parameter::gain(0, 0);
    for kind in [0, 3] {
        let edited = |id| {
            let base = hex_engine::default_native_device_state(id).unwrap();
            hex_engine::patch_native_device_parameter(
                &base,
                band_kind,
                ParameterValue::Choice(kind),
            )
            .unwrap()
        };
        let signed = edited(package);
        let stock = edited(hex_devices::eq8::EQ8_TYPE_ID);
        assert_eq!(
            hex_devices::device_previews::effect_preview_state(&signed).unwrap(),
            stock
        );
        let metadata = hex_engine::native_device_view(&signed).unwrap();
        assert_eq!(
            metadata
                .parameters
                .iter()
                .find(|p| p.descriptor.id == gain)
                .unwrap()
                .enabled,
            kind == 0
        );
    }
}

fn exercise(cx: &mut TestAppContext, name: &str) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (package, _) = install(name);
    if name == "filter" {
        filter_ui_tests::exercise_filter(cx, package);
        return;
    }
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
        match name {
            "auto-pan" => assert!(
                auto_pan_panel::cached_preview(view, device)
                    .unwrap()
                    .is_ok()
            ),
            "overdrive" => assert!(overdrive_panel::cached_curve(view, device).is_some()),
            "saturator" => assert!(saturator_panel::cached_curve(view, device).is_some()),
            "delay" => assert!(view.device_panel.delay_panels[&device].has_preview()),
            "reverb" => assert!(view.device_panel.reverb_previews[&device].has_preview()),
            "shifter" => assert!(view.device_panel.shifter_previews[&device].has_preview()),
            _ => return,
        }
        let stock = hex_engine::default_native_device_state(builtin).unwrap();
        let metadata = hex_engine::native_device_view(&original).unwrap();
        let (id, value) = metadata
            .parameters
            .iter()
            .find_map(|parameter| {
                let hex_lattice_contract::ParameterKind::Float { min, max, .. } =
                    parameter.descriptor.kind
                else {
                    return None;
                };
                let value = ParameterValue::Float(min + (max - min) * 0.33);
                (value != parameter.value).then_some((parameter.descriptor.id, value))
            })
            .unwrap();
        let edited = hex_engine::patch_native_device_parameter(&original, id, value).unwrap();
        assert_eq!(edited.type_id(), package);
        assert_eq!(
            hex_devices::device_previews::effect_preview_state(&edited).unwrap(),
            hex_engine::patch_native_device_parameter(&stock, id, value).unwrap()
        );
    });
    if matches!(name, "limiter" | "reverb") {
        let stock = hex_engine::default_native_device_state(builtin).unwrap();
        let enabled = |state: &hex_lattice_contract::NativeDeviceState| {
            hex_engine::native_device_view(state)
                .unwrap()
                .parameters
                .iter()
                .map(|p| (p.descriptor.id, p.enabled))
                .collect::<Vec<_>>()
        };
        assert_eq!(enabled(&original), enabled(&stock));
        let switch = if name == "limiter" {
            hex_devices::limiter::parameter::MAXIMIZE
        } else {
            hex_devices::reverb::parameter::LO_CUT
        };
        let ParameterValue::Bool(on) =
            hex_engine::native_device_parameter(&original, switch).unwrap()
        else {
            panic!("switch")
        };
        let toggle = |state: &hex_lattice_contract::NativeDeviceState| {
            hex_engine::patch_native_device_parameter(state, switch, ParameterValue::Bool(!on))
                .unwrap()
        };
        assert_ne!(enabled(&stock), enabled(&toggle(&stock)));
        assert_eq!(enabled(&toggle(&original)), enabled(&toggle(&stock)));
    }
    if matches!(name, "compressor" | "gate") {
        let selector = |prefix: &str| -> &'static str {
            Box::leak(format!("{prefix}-{}", device.value()).into_boxed_str())
        };
        let graph = if name == "compressor" {
            let toggle = visual
                .debug_bounds(selector("compressor-toggle-sidechain"))
                .expect("signed compressor sidechain disclosure");
            visual.simulate_click(toggle.center(), gpui::Modifiers::default());
            visual.run_until_parked();
            "compressor-transfer"
        } else {
            "gate-activity"
        };
        assert!(visual.debug_bounds(selector(graph)).is_some());
        assert!(
            visual
                .debug_bounds(selector(&format!("{name}-sidechain")))
                .is_some()
        );
    }
    if name == "limiter" {
        let ceiling = hex_lattice_contract::ParameterId::from_static(2);
        enter_typed_value(&mut visual, device, ceiling, "-6");
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            let state = view.state.as_ref().unwrap();
            let edited = state.project.device(device).unwrap().state();
            assert_eq!(edited.type_id(), package);
            matches!(parameter_value(state, track, device, ceiling), ParameterValue::Float(v) if (v + 6.0).abs() < 0.0001)
        });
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
    }
    if name == "delay" {
        use hex_devices::delay::{LINK, RIGHT_TIME, TIME};
        let mut installed = original.clone();
        let mut stock = hex_engine::default_native_device_state(builtin).unwrap();
        for (parameter, value) in [
            (RIGHT_TIME, ParameterValue::Float(550.0)),
            (LINK, ParameterValue::Bool(false)),
            (TIME, ParameterValue::Float(200.0)),
            (RIGHT_TIME, ParameterValue::Float(300.0)),
            (LINK, ParameterValue::Bool(true)),
        ] {
            installed =
                hex_engine::patch_native_device_parameter(&installed, parameter, value).unwrap();
            stock = hex_engine::patch_native_device_parameter(&stock, parameter, value).unwrap();
            for id in [TIME, RIGHT_TIME, LINK] {
                assert_eq!(
                    hex_engine::native_device_parameter(&installed, id).unwrap(),
                    hex_engine::native_device_parameter(&stock, id).unwrap()
                );
            }
            assert_eq!(
                hex_devices::device_previews::effect_preview_state(&installed).unwrap(),
                stock
            );
        }
    }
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
