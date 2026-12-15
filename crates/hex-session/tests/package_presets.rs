//! Keep process-lifetime package registration isolated from other session tests.
#![cfg(target_os = "macos")]
mod common;
use hex_device_packages::InstalledPackageEffect;
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
use hex_project::{Command, Created, DeviceCommand, TrackCommand};
use hex_session::service::{Request, Service, preset::Owner};

#[test]
fn package_preset_preserves_host_trim_and_is_one_undo_step() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/hex-device-abi-qual");
    let dir = std::env::temp_dir().join(format!("hex-preset-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let lib = dir.join("utility.dylib");
    assert!(
        std::process::Command::new("clang")
            .arg("-dynamiclib")
            .arg("-I")
            .arg(source.join("include"))
            .arg(source.join("fixtures/utility_v1.c"))
            .arg("-o")
            .arg(&lib)
            .status()
            .unwrap()
            .success()
    );
    let definition =
        InstalledPackageEffect::load_on_control(&lib, "hex.factory", [0x42; 32]).unwrap();
    std::fs::remove_file(lib).unwrap();
    std::fs::remove_dir(dir).unwrap();
    let state = definition.default_state().unwrap();
    let preset = definition
        .patch_parameter(
            &state,
            ParameterId::from_static(1),
            ParameterValue::Float(2.),
        )
        .unwrap();
    let type_id = state.type_id();
    hex_devices::publish_effect_on_control(
        definition,
        hex_devices::InstalledPresentation {
            name: "utility".into(),
            panel: None,
            presets: vec![("boost".into(), preset.clone())],
        },
    )
    .unwrap();
    let service = Service::new(48000, 16, 0).unwrap();
    common::wait(&service);
    let send = |request| {
        service.submit(request).unwrap();
        common::wait(&service)
    };
    let added = send(Request::Edit(Command::from(TrackCommand::AddTrack {
        name: "track".into(),
    })));
    let Created::Track(track) = added.created.unwrap() else {
        panic!("track")
    };
    let original = state.with_output_gain_millidb(-3000).unwrap();
    let inserted = send(Request::Edit(Command::from(DeviceCommand::InsertDevice {
        track,
        before: None,
        state: original.clone(),
    })));
    let Created::Device(device) = inserted.created.unwrap() else {
        panic!("device")
    };
    let owner = Owner {
        project_generation: 0,
        revision: inserted.state.revision,
        device,
        class: NativeDeviceClass::Effect,
        type_id,
    };
    let loaded = send(Request::LoadPackagePreset { owner, index: 0 });
    assert_eq!(
        loaded.state.project.device(device).unwrap().state(),
        &preset.with_output_gain_millidb(-3000).unwrap()
    );
    assert_eq!(
        send(Request::Undo)
            .state
            .project
            .device(device)
            .unwrap()
            .state(),
        &original
    );
    assert_eq!(
        send(Request::Redo).state.project.snapshot(),
        loaded.state.project.snapshot()
    );
}
