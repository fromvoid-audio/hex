//! Exercise the locally signed SDK source starters in an isolated process.
use hex_devices::{installed_modulators, installed_template, native_modulator_registry};
use hex_lattice_contract::{DeviceTypeId, modulator::BUILTIN_MODULATOR_TYPES};
use hex_project::{Command, Created, Editor, MidiCommand, Project};
use hex_session::package_ingress::{
    InstallOutcome, PackageBrowserEntry, PackageCategory, PackageInsertDestination,
    PendingDeviceInstall, activate_installed, insert_discovered_package,
};
use std::path::PathBuf;

#[test]
#[ignore = "requires all 17 locally built modulator starters"]
fn signed_modulators_match_canonical_sources_and_reject_track_insertion() {
    let dir = PathBuf::from(std::env::var_os("HEX_MODULATOR_FIXTURES").unwrap());
    let root = std::env::temp_dir().join(format!("hex-sources-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "test".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let registry = native_modulator_registry().unwrap();
    for source in BUILTIN_MODULATOR_TYPES {
        let name = source
            .as_str()
            .unwrap()
            .strip_prefix("hex.modulator.")
            .unwrap()
            .replace('-', "_");
        let pending =
            PendingDeviceInstall::inspect(&dir.join(format!("{name}.hexdevice"))).unwrap();
        let id = DeviceTypeId::new(pending.type_id()).unwrap();
        let InstallOutcome::Installed(record) = pending.install_approved(&root).unwrap() else {
            panic!("new package")
        };
        activate_installed(&root, &record).unwrap();
        activate_installed(&root, &record).unwrap();
        let entry = PackageBrowserEntry::from_record(&record);
        assert_eq!(entry.category, PackageCategory::Modulator);
        let template = installed_template(id).unwrap();
        assert_eq!(
            template.state,
            registry.default_state(source).unwrap(),
            "{name}"
        );
        let result = insert_discovered_package(
            &mut editor,
            1,
            1,
            &entry,
            template.state.clone(),
            PackageInsertDestination {
                project_generation: 1,
                revision: 1,
                track,
                before_device: None,
                replace_instrument: None,
            },
            false,
        );
        assert_eq!(
            result.unwrap_err(),
            "add a modulator from the device modulation panel"
        );
    }
    assert_eq!(
        installed_modulators().count(),
        BUILTIN_MODULATOR_TYPES.len()
    );
    std::fs::remove_dir_all(&root).unwrap();
}
