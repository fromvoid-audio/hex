//! Exercise the real approved-package path in a process with its own registry.
//! Only use a locally built SDK MIDI velocity example with its quiet preset.
use hex_devices::device_view::{
    NativeDeviceClass, native_device_catalog_for_class, native_device_view_for_class,
};
use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
use hex_project::{Command, Created, Editor, MidiCommand, Project};
use hex_session::package_ingress::{
    InstallOutcome, PackageCategory, PackageInsertDestination, PendingDeviceInstall,
    activate_installed, discover_installed_packages, insert_discovered_package,
};
use std::path::PathBuf;

#[test]
#[ignore = "executes the explicitly supplied signed SDK velocity example"]
fn signed_processor_install_insert_history_and_reopen() {
    let path = PathBuf::from(std::env::var_os("HEX_MIDI_EXAMPLE").expect("local SDK build"));
    let root = std::env::temp_dir().join(format!("hex-midi-ingress-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let pending = PendingDeviceInstall::inspect(&path).unwrap();
    assert_eq!(pending.type_id(), "example.velocity");
    let id = DeviceTypeId::new(pending.type_id()).unwrap();
    let before = hex_devices::native_midi_processor_registry().unwrap();
    let InstallOutcome::Installed(record) = pending.install_approved(&root).unwrap() else {
        panic!("expected new generation")
    };
    activate_installed(&root, &record).unwrap();
    activate_installed(&root, &record).unwrap();
    assert!(before.definition(id).is_none());
    let registry = hex_devices::native_midi_processor_registry().unwrap();
    let class = NativeDeviceClass::MidiProcessor;
    let entries = discover_installed_packages(&root).unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.category, PackageCategory::MidiProcessor);
    assert!(entry.matches_query("midi"));
    let catalog = native_device_catalog_for_class(class).unwrap();
    assert!(
        catalog
            .iter()
            .any(|e| e.type_id == id && e.name == entry.display_name)
    );
    let state = registry.default_state(id).unwrap();
    let view = native_device_view_for_class(class, &state).unwrap();
    assert_eq!(view.parameters.len(), 1);
    let presentation = hex_devices::installed_presentation(id).unwrap();
    let (name, preset) = &presentation.presets[0];
    assert_eq!(name, "quiet");
    assert_eq!(
        registry
            .definition(id)
            .unwrap()
            .read_parameter(preset, ParameterId::new(1).unwrap())
            .unwrap(),
        ParameterValue::Float(0.25)
    );
    registry.prepare_midi_processor(preset, 48000).unwrap();
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("midi track")
    };
    let insert = |editor: &mut Editor, before_device| {
        insert_discovered_package(
            editor,
            1,
            2,
            entry,
            preset.clone(),
            PackageInsertDestination {
                project_generation: 1,
                revision: 2,
                track,
                before_device,
                replace_instrument: None,
            },
            false,
        )
    };
    let mut ids = Vec::new();
    for _ in 0..hex_project::MAX_MIDI_PROCESSORS_PER_TRACK {
        let id = insert(&mut editor, None).unwrap();
        assert!(!ids.contains(&id));
        ids.push(id);
    }
    assert!(
        insert(&mut editor, None)
            .unwrap_err()
            .contains("track midi processor limit")
    );
    let check_chain = |project: &Project, count: usize| {
        let chain = project.track(track).unwrap().midi_processors();
        assert_eq!(chain.len(), count);
        for (processor, id) in chain.iter().zip(&ids) {
            assert_eq!(processor.id(), *id);
            assert_eq!(processor.state(), preset);
        }
    };
    check_chain(editor.project(), ids.len());
    assert!(editor.undo());
    check_chain(editor.project(), ids.len() - 1);
    assert!(
        insert(&mut editor, Some(ids[0]))
            .unwrap_err()
            .contains("choose the midi processor slot")
    );
    // A refused insertion must leave the redo entry intact.
    assert!(editor.redo());
    for _ in 0..ids.len() {
        assert!(editor.undo());
    }
    check_chain(editor.project(), 0);
    for _ in 0..ids.len() {
        assert!(editor.redo());
    }
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    check_chain(&reopened, ids.len());
    for processor in reopened.track(track).unwrap().midi_processors() {
        registry
            .prepare_midi_processor(processor.state(), 44100)
            .unwrap();
    }
    std::fs::remove_dir_all(&root).unwrap();
}
