use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{Command, Created, Editor, Project};

#[test]
fn toggle_is_ordered_and_undoable_for_all_device_owners() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let effect =
        || NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![]).unwrap();
    let Created::Device(instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument")
    };
    let Created::Device(local) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: effect(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    let Created::ReturnTrack(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    let Created::Device(return_effect) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: effect(),
            },
        ))
        .unwrap()
    else {
        panic!("return effect")
    };
    let Created::Device(main_effect) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: effect(),
            },
        ))
        .unwrap()
    else {
        panic!("main effect")
    };
    for device in [instrument, local, return_effect, main_effect] {
        let before = editor.project().device(device).unwrap().clone();
        assert!(!before.bypassed());
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass { device },
            ))
            .unwrap();
        assert!(editor.project().device(device).unwrap().bypassed());
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass { device },
            ))
            .unwrap();
        assert_eq!(editor.project().device(device).unwrap(), &before);
        assert!(editor.undo());
        assert!(editor.project().device(device).unwrap().bypassed());
        assert!(editor.undo());
        assert_eq!(editor.project().device(device).unwrap(), &before);
        assert!(editor.redo());
        assert!(editor.project().device(device).unwrap().bypassed());
        assert!(editor.redo());
        assert_eq!(editor.project().device(device).unwrap(), &before);
    }
}

#[test]
fn refused_or_stale_toggle_preserves_project_and_redo() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let state =
        NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![]).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let before = editor.project().clone();
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::DeviceCommand::ToggleDeviceBypass { device }),
                |_| Err::<(), _>(hex_project::Invalid("refused"))
            )
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
        .unwrap();
    let removed = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass { device }
            ))
            .is_err()
    );
    assert_eq!(editor.project(), &removed);
    assert!(editor.undo());
    assert!(editor.can_redo());
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::DeviceCommand::ToggleDeviceBypass { device }),
                |_| Err::<(), _>(hex_project::Invalid("refused"))
            )
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.can_redo());
}

#[test]
fn toggling_a_group_instrument_updates_every_track_inside_without_changing_identity() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(first) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(second) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[first, second]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: group,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument")
    };
    let source = editor.project().track(first).unwrap().source_id().unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device },
        ))
        .unwrap();
    for track in [first, second] {
        let row = editor.project().track(track).unwrap();
        assert_eq!(row.source_id(), Some(source));
        assert_eq!(row.instrument().unwrap().id(), device);
        assert!(row.instrument().unwrap().bypassed());
    }
    assert!(editor.undo());
    for track in [first, second] {
        assert!(
            !editor
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .bypassed()
        );
    }
}

#[test]
fn set_devices_bypass_updates_multiple_devices_atomically_with_single_undo_and_rejects_invalid() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "chain".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut devices = Vec::new();
    for _ in 0..3 {
        let Created::Device(id) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![])
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("device")
        };
        devices.push(id);
    }

    let Created::Device(removed) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![])
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            removed,
        )))
        .unwrap();

    // Empty, duplicate, and missing-device batches must reject without partial mutation.
    assert!(
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::SetDevicesBypass {
                    devices: Vec::new(),
                    bypassed: true,
                },
            ))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::SetDevicesBypass {
                    devices: vec![devices[0], devices[0]],
                    bypassed: true,
                },
            ))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::SetDevicesBypass {
                    devices: vec![devices[0], removed],
                    bypassed: true,
                },
            ))
            .is_err()
    );
    assert!(
        devices
            .iter()
            .all(|&id| !editor.project().device(id).unwrap().bypassed())
    );

    // Valid multi-device batch flips all 3 devices in one revision and one Undo step.
    let before_rev = editor.history_revision();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::SetDevicesBypass {
                devices: devices.clone(),
                bypassed: true,
            },
        ))
        .unwrap();
    assert_eq!(editor.history_revision(), before_rev + 1);
    assert!(
        devices
            .iter()
            .all(|&id| editor.project().device(id).unwrap().bypassed())
    );

    assert!(editor.undo());
    assert!(
        devices
            .iter()
            .all(|&id| !editor.project().device(id).unwrap().bypassed())
    );
    assert!(editor.redo());
    assert!(
        devices
            .iter()
            .all(|&id| editor.project().device(id).unwrap().bypassed())
    );
}
