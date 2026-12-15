//! Exercise signed local hardware fixtures in a dedicated registry process.
use hex_devices::SineTable;
use hex_devices::device_view::{
    NativeDeviceClass, native_device_catalog_for_class, native_device_ports_for_class,
};
use hex_engine::{PreparedRevision, default_native_device_state_for_class};
use hex_lattice_contract::DeviceTypeId;
use hex_project::{Command, Created, Editor, MidiCommand, Project};
use hex_session::package_ingress::{
    InstallOutcome, PackageCategory, PackageInsertDestination, PendingDeviceInstall,
    activate_installed, discover_installed_packages, insert_discovered_package,
};
use std::{path::PathBuf, sync::Arc};

#[test]
#[ignore = "requires signed external_audio and external_instrument SDK fixtures"]
fn installed_hardware_keeps_canonical_routing_after_reopen() {
    let dir = PathBuf::from(std::env::var_os("HEX_HARDWARE_FIXTURES").unwrap());
    let root = std::env::temp_dir().join(format!("hex-hardware-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    for (file, class, category) in [
        (
            "external_audio",
            NativeDeviceClass::Effect,
            PackageCategory::Effect,
        ),
        (
            "external_instrument",
            NativeDeviceClass::Instrument,
            PackageCategory::Instrument,
        ),
    ] {
        let pending =
            PendingDeviceInstall::inspect(&dir.join(format!("{file}.hexdevice"))).unwrap();
        let id = DeviceTypeId::new(pending.type_id()).unwrap();
        let InstallOutcome::Installed(record) = pending.install_approved(&root).unwrap() else {
            panic!("expected installation")
        };
        activate_installed(&root, &record).unwrap();
        activate_installed(&root, &record).unwrap();
        let entry = discover_installed_packages(&root)
            .unwrap()
            .into_iter()
            .find(|e| e.type_id == record.type_id)
            .unwrap();
        assert_eq!(entry.category, category);
        let catalog = native_device_catalog_for_class(class).unwrap();
        assert_eq!(
            catalog
                .iter()
                .filter(|e| e.type_id == id && e.name == entry.display_name)
                .count(),
            1
        );
        let state = default_native_device_state_for_class(class, id).unwrap();
        assert_ne!(state.type_id(), id);
        assert!(
            default_native_device_state_for_class(NativeDeviceClass::MidiProcessor, id).is_err()
        );
        assert_eq!(
            native_device_ports_for_class(class, id).unwrap(),
            native_device_ports_for_class(class, state.type_id()).unwrap()
        );
        let template = hex_devices::installed_template(id).unwrap();
        assert!(
            hex_devices::publish_template_on_control(hex_devices::InstalledTemplate {
                id,
                identity: template.identity.clone(),
                name: entry.display_name.clone(),
                class,
                state: state.clone()
            })
            .is_err()
        );
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("expected track")
        };
        let mut insert = |item| {
            insert_discovered_package(
                &mut editor,
                1,
                2,
                item,
                state.clone(),
                PackageInsertDestination {
                    project_generation: 1,
                    revision: 2,
                    track,
                    before_device: None,
                    replace_instrument: None,
                },
                false,
            )
        };
        let mut stale = entry.clone();
        stale.package_sha256.clear();
        assert!(insert(&stale).is_err());
        insert(&entry).unwrap();
        assert!(editor.undo());
        assert!(editor.redo());
        let reopened =
            hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
        let target = reopened.track(track).unwrap();
        if class == NativeDeviceClass::Effect {
            let saved = target.devices()[0].state();
            assert_eq!(saved, &state);
            let fx = hex_devices::external_audio_effect::decode_state(saved).unwrap();
            assert!(fx.feedback_guard_enabled);
            assert_eq!(fx.send.port_id, "Rack send");
            assert_eq!(fx.send.channel_pair, 3);
            assert_eq!(fx.dry_wet, 0.5);
            assert_eq!(fx.hardware_latency_ms, 12.5);
        } else {
            let saved = target.instrument().unwrap().state();
            assert_eq!(saved, &state);
            let inst = hex_devices::external_instrument::decode_state(saved).unwrap();
            assert_eq!(inst.midi_out.port_id, "Keys");
            assert_eq!(inst.midi_out.channel, 16);
            assert_eq!(inst.program_change, Some(77));
            assert_eq!(inst.audio_return.port_id, "Rack input");
            assert_eq!(inst.hardware_latency_ms, 12.5);
        }
        let prepared = PreparedRevision::prepare(
            &reopened,
            &Default::default(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap();
        assert!(prepared.has_active_external_hardware_devices());
    }
    std::fs::remove_dir_all(&root).unwrap();
}
