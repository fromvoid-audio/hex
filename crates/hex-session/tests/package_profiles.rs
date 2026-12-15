//! Exercise signed local host profile fixtures in a dedicated registry process.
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
#[ignore = "requires signed hardware and rack fixtures"]
fn installed_profile_keeps_canonical_routing_after_reopen() {
    let dir = PathBuf::from(std::env::var_os("HEX_PROFILE_FIXTURES").unwrap());
    let root = std::env::temp_dir().join(format!("hex-profiles-{}", std::process::id()));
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
        (
            "drum_rack",
            NativeDeviceClass::Instrument,
            PackageCategory::Instrument,
        ),
        (
            "midi_rack",
            NativeDeviceClass::MidiProcessor,
            PackageCategory::MidiProcessor,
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
        let wrong_class = if class == NativeDeviceClass::MidiProcessor {
            NativeDeviceClass::Instrument
        } else {
            NativeDeviceClass::MidiProcessor
        };
        assert!(default_native_device_state_for_class(wrong_class, id).is_err());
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
                class: hex_devices::TemplateClass::Device(class),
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
        if file == "midi_rack" {
            let saved = target.midi_processor().unwrap().state();
            assert_eq!(saved, &state);
            hex_devices::native_midi_processor_registry()
                .unwrap()
                .prepare_midi_processor(saved, 48000)
                .unwrap();
        } else if file == "drum_rack" {
            let saved = target.instrument().unwrap().state();
            assert_eq!(saved, &state);
            let pads = hex_devices::drum_rack_drop::pad_summaries(saved).unwrap();
            assert_eq!(pads[1].receive_note, 37);
            assert_eq!(pads[1].play_note, 48);
            assert_eq!(pads[1].effect_ids, [1]);
        } else if class == NativeDeviceClass::Effect {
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
        assert_eq!(
            prepared.has_active_external_hardware_devices(),
            file.starts_with("external_")
        );
    }
    std::fs::remove_dir_all(&root).unwrap();
}
