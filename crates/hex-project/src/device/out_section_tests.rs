use crate::{
    Command, Created, DeviceChainOutSectionSnapshot, DeviceChainOwner, DeviceChainOwnerSnapshot,
    DeviceChainSection, DeviceCommand, DeviceId, DeviceSelectionIds, Editor, Project, TrackCommand,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use std::sync::Arc;

fn fx(label: &str) -> NativeDeviceState {
    NativeDeviceState::new(
        DeviceTypeId::new("hex.utility").unwrap(),
        1,
        label.as_bytes().to_vec(),
    )
    .unwrap()
}

fn instrument_state() -> NativeDeviceState {
    crate::test_instrument_state().unwrap()
}

fn editor_with_track_and_return() -> (Editor, crate::TrackId, crate::ReturnId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    (editor, track, ret)
}

fn insert_section(
    editor: &mut Editor,
    owner: DeviceChainOwner,
    section: DeviceChainSection,
    before: Option<DeviceId>,
    label: &str,
) -> DeviceId {
    let Created::Device(id) = editor
        .execute(Command::from(DeviceCommand::InsertDeviceInSection {
            owner,
            section,
            before,
            state: fx(label),
        }))
        .unwrap()
    else {
        panic!("expected device");
    };
    id
}

#[test]
fn main_appends_stay_before_locked_out_section_on_all_owners() {
    let (mut editor, track, ret) = editor_with_track_and_return();

    for owner in [
        DeviceChainOwner::Track(track),
        DeviceChainOwner::Return(ret),
        DeviceChainOwner::Main,
    ] {
        let out1 = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "eq");
        let main1 = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "comp");
        let out2 = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "util");
        // Ordinary InsertDevice / InsertMainDevice / InsertReturnDevice with before=None
        // must append to Main, before Out.
        let main2 = match owner {
            DeviceChainOwner::Track(t) => {
                let Created::Device(id) = editor
                    .execute(Command::from(DeviceCommand::InsertDevice {
                        track: t,
                        before: None,
                        state: fx("delay"),
                    }))
                    .unwrap()
                else {
                    panic!("expected track device");
                };
                id
            }
            DeviceChainOwner::Return(r) => {
                let Created::Device(id) = editor
                    .execute(Command::from(DeviceCommand::InsertReturnDevice {
                        return_track: r,
                        before: None,
                        state: fx("delay"),
                    }))
                    .unwrap()
                else {
                    panic!("expected return device");
                };
                id
            }
            DeviceChainOwner::Main => {
                let Created::Device(id) = editor
                    .execute(Command::from(DeviceCommand::InsertMainDevice {
                        before: None,
                        state: fx("delay"),
                    }))
                    .unwrap()
                else {
                    panic!("expected main device");
                };
                id
            }
        };

        let project = editor.project();
        assert_eq!(project.chain_out_device_count(owner), Some(2));
        let (all, main_slice, out_slice): (Vec<_>, Vec<_>, Vec<_>) = match owner {
            DeviceChainOwner::Track(t) => {
                let tr = project.track(t).unwrap();
                (
                    tr.devices().iter().map(|d| d.id()).collect(),
                    tr.main_devices().iter().map(|d| d.id()).collect(),
                    tr.out_devices().iter().map(|d| d.id()).collect(),
                )
            }
            DeviceChainOwner::Return(r) => {
                let rt = project
                    .return_tracks()
                    .iter()
                    .find(|rt| rt.id() == r)
                    .unwrap();
                (
                    rt.devices().iter().map(|d| d.id()).collect(),
                    rt.main_devices().iter().map(|d| d.id()).collect(),
                    rt.out_devices().iter().map(|d| d.id()).collect(),
                )
            }
            DeviceChainOwner::Main => (
                project.main_devices().iter().map(|d| d.id()).collect(),
                project
                    .main_section_devices(DeviceChainSection::Main)
                    .iter()
                    .map(|d| d.id())
                    .collect(),
                project
                    .main_section_devices(DeviceChainSection::Out)
                    .iter()
                    .map(|d| d.id())
                    .collect(),
            ),
        };
        assert_eq!(all, vec![main1, main2, out1, out2]);
        assert_eq!(main_slice, vec![main1, main2]);
        assert_eq!(out_slice, vec![out1, out2]);
        assert_eq!(
            project.device_section(owner, main1),
            Some(DeviceChainSection::Main)
        );
        assert_eq!(
            project.device_section(owner, out1),
            Some(DeviceChainSection::Out)
        );
    }
}

#[test]
fn cross_section_reorder_and_boundary_moves_preserve_undo_and_refuse_instruments() {
    let (mut editor, track, _) = editor_with_track_and_return();
    let owner = DeviceChainOwner::Track(track);

    let Created::Device(inst) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: instrument_state(),
        }))
        .unwrap()
    else {
        panic!("expected instrument");
    };
    let a = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "a");
    let b = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "b");
    let c = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "c");

    // Refuses moving instrument into Out.
    assert!(
        editor
            .execute(Command::from(DeviceCommand::ReorderDevicesInSection {
                owner,
                section: DeviceChainSection::Out,
                selected: DeviceSelectionIds::new(&[inst]).unwrap(),
                before: None,
            }))
            .is_err()
    );

    // Move last Main device (b) across the boundary to start of Out (before c).
    // Signal order stays [a, b, c], while b transitions from Main to Out!
    editor
        .execute(Command::from(DeviceCommand::ReorderDevicesInSection {
            owner,
            section: DeviceChainSection::Out,
            selected: DeviceSelectionIds::new(&[b]).unwrap(),
            before: Some(c),
        }))
        .unwrap();
    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.main_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![a]
    );
    assert_eq!(
        tr.out_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![b, c]
    );

    // Move b back across the boundary to end of Main (before: None, section: Main).
    editor
        .execute(Command::from(DeviceCommand::ReorderDevicesInSection {
            owner,
            section: DeviceChainSection::Main,
            selected: DeviceSelectionIds::new(&[b]).unwrap(),
            before: None,
        }))
        .unwrap();
    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.main_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![a, b]
    );
    assert_eq!(
        tr.out_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![c]
    );

    // Undo restores b in Out.
    assert!(editor.undo());
    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.out_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![b, c]
    );
    // Redo puts b back in Main.
    assert!(editor.redo());
    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.main_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![a, b]
    );
}

#[test]
fn nested_units_and_removal_preserve_out_section_boundary() {
    let (mut editor, track, _) = editor_with_track_and_return();
    let owner = DeviceChainOwner::Track(track);

    let main_root = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "m");
    let out_root = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "o");

    // Adding a nested child to the last Main device must stay in Main!
    let Created::Device(main_child) = editor
        .execute(Command::from(DeviceCommand::InsertNestedDevice {
            parent: main_root,
            state: fx("mc"),
        }))
        .unwrap()
    else {
        panic!("expected child");
    };
    // Adding a nested child to an Out device must stay in Out!
    let Created::Device(out_child) = editor
        .execute(Command::from(DeviceCommand::InsertNestedDevice {
            parent: out_root,
            state: fx("oc"),
        }))
        .unwrap()
    else {
        panic!("expected child");
    };

    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.main_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![main_root, main_child]
    );
    assert_eq!(
        tr.out_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![out_root, out_child]
    );

    // Removing out_root drains its whole subtree and resets out_device_count to 0.
    editor
        .execute(Command::from(DeviceCommand::RemoveDevice(out_root)))
        .unwrap();
    let tr = editor.project().track(track).unwrap();
    assert_eq!(tr.out_device_count(), 0);
    assert_eq!(
        tr.main_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![main_root, main_child]
    );
}

#[test]
fn clipboard_paste_in_section_and_snapshot_validation() {
    let (mut editor, track, ret) = editor_with_track_and_return();
    let owner = DeviceChainOwner::Track(track);

    let m = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "m");
    let o = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "o");
    let _r_out = insert_section(
        &mut editor,
        DeviceChainOwner::Return(ret),
        DeviceChainSection::Out,
        None,
        "ro",
    );
    let _main_out = insert_section(
        &mut editor,
        DeviceChainOwner::Main,
        DeviceChainSection::Out,
        None,
        "mo",
    );

    let clip = Arc::new(
        editor
            .project()
            .capture_devices(owner, &DeviceSelectionIds::new(&[m]).unwrap())
            .unwrap(),
    );
    let Created::Device(pasted_out) = editor
        .execute(Command::from(DeviceCommand::PasteDevicesInSection {
            clipboard: clip,
            owner,
            section: DeviceChainSection::Out,
            before: None,
        }))
        .unwrap()
    else {
        panic!("expected pasted device");
    };
    let tr = editor.project().track(track).unwrap();
    assert_eq!(
        tr.out_devices().iter().map(|d| d.id()).collect::<Vec<_>>(),
        vec![o, pasted_out]
    );

    // Snapshot round-trip preserves all three owners' out_device_count.
    let snap = editor.project().snapshot();
    assert_eq!(snap.device_chain_out_sections.len(), 3);
    let restored = Project::from_snapshot(snap.clone()).unwrap();
    assert_eq!(&restored, editor.project());

    // Malformed snapshot: count exceeds devices.len().
    let mut bad_exceed = snap.clone();
    bad_exceed.device_chain_out_sections[0].count = 99;
    assert!(Project::from_snapshot(bad_exceed).is_err());

    // Malformed snapshot: zero count entry.
    let mut bad_zero = snap.clone();
    bad_zero.device_chain_out_sections[0].count = 0;
    assert!(Project::from_snapshot(bad_zero).is_err());

    // Malformed snapshot: unsorted/duplicate entries.
    let mut bad_dup = snap.clone();
    bad_dup
        .device_chain_out_sections
        .push(DeviceChainOutSectionSnapshot {
            owner: DeviceChainOwnerSnapshot::Main,
            count: 1,
        });
    assert!(Project::from_snapshot(bad_dup).is_err());

    // Malformed snapshot: boundary splitting a nested serial unit.
    let Created::Device(_child) = editor
        .execute(Command::from(DeviceCommand::InsertNestedDevice {
            parent: o,
            state: fx("nested"),
        }))
        .unwrap()
    else {
        panic!("expected child");
    };
    let mut bad_split = editor.project().snapshot();
    // Out devices are [o, child, pasted_out] (count=3). Setting count=2 splits o from child!
    for entry in &mut bad_split.device_chain_out_sections {
        if entry.owner == DeviceChainOwnerSnapshot::Track(track.value()) {
            entry.count = 2;
        }
    }
    assert!(Project::from_snapshot(bad_split).is_err());
}

#[test]
fn retain_device_chain_out_sections_after_projection_tracks_surviving_chains() {
    let (mut editor, track_a, ret) = editor_with_track_and_return();
    let Created::Track(track_b) = editor
        .execute(Command::from(TrackCommand::AddTrack { name: "b".into() }))
        .unwrap()
    else {
        panic!("expected track");
    };

    for owner in [
        DeviceChainOwner::Track(track_a),
        DeviceChainOwner::Track(track_b),
        DeviceChainOwner::Return(ret),
        DeviceChainOwner::Main,
    ] {
        insert_section(&mut editor, owner, DeviceChainSection::Out, None, "out");
    }

    // Removing track_b, return tracks, and main devices drops only their entries
    // while keeping track_a's out-section metadata intact.
    let mut projected = editor.project().snapshot();
    projected.tracks.retain(|track| track.id == track_a.value());
    projected.return_tracks.clear();
    projected.main_devices.clear();
    projected.retain_automatic_track_names_after_projection();
    projected.retain_device_chain_out_sections_after_projection();
    assert_eq!(
        projected.device_chain_out_sections,
        vec![DeviceChainOutSectionSnapshot {
            owner: DeviceChainOwnerSnapshot::Track(track_a.value()),
            count: 1,
        }]
    );
    let restored = Project::from_snapshot(projected.clone()).unwrap();
    assert_eq!(restored.track(track_a).unwrap().out_device_count(), 1);
    assert_eq!(restored.main_out_device_count(), 0);

    // Clearing a surviving track's device chain drops its out-section entry too.
    let mut cleared = projected.clone();
    cleared.tracks[0].devices.clear();
    cleared.retain_device_chain_out_sections_after_projection();
    assert!(cleared.device_chain_out_sections.is_empty());
    let restored_cleared = Project::from_snapshot(cleared).unwrap();
    assert_eq!(
        restored_cleared.track(track_a).unwrap().out_device_count(),
        0
    );

    // Projection is not a validation repair: an invalid count on a populated
    // chain stays untouched and is still rejected by Project::from_snapshot.
    let mut malformed = projected;
    malformed.device_chain_out_sections[0].count = 99;
    malformed.retain_device_chain_out_sections_after_projection();
    assert_eq!(malformed.device_chain_out_sections[0].count, 99);
    assert!(Project::from_snapshot(malformed).is_err());
}

#[test]
fn grouping_stays_inside_the_out_section() {
    let (mut editor, track, ret) = editor_with_track_and_return();
    for owner in [
        DeviceChainOwner::Track(track),
        DeviceChainOwner::Return(ret),
        DeviceChainOwner::Main,
    ] {
        let main = insert_section(&mut editor, owner, DeviceChainSection::Main, None, "main");
        let out = insert_section(&mut editor, owner, DeviceChainSection::Out, None, "out");
        assert!(
            !editor
                .project()
                .can_group_devices(&DeviceSelectionIds::new(&[main, out]).unwrap())
        );
        let Created::Device(group) = editor
            .execute(
                DeviceCommand::GroupDevices {
                    selected: DeviceSelectionIds::new(&[out]).unwrap(),
                    state: fx("host"),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("container")
        };
        assert_eq!(editor.project().chain_out_device_count(owner), Some(2));
        assert_eq!(editor.project().device(out).unwrap().parent(), Some(group));
    }
}

#[test]
fn inserting_before_a_nested_effect_keeps_its_siblings_and_section() {
    let (mut editor, track, ret) = editor_with_track_and_return();
    for owner in [
        DeviceChainOwner::Track(track),
        DeviceChainOwner::Return(ret),
        DeviceChainOwner::Main,
    ] {
        for section in [DeviceChainSection::Main, DeviceChainSection::Out] {
            let root = insert_section(&mut editor, owner, section, None, "root");
            let mut add_child = |parent| {
                let Created::Device(id) = editor
                    .execute(Command::from(DeviceCommand::InsertNestedDevice {
                        parent,
                        state: fx("child"),
                    }))
                    .unwrap()
                else {
                    panic!("expected child")
                };
                id
            };
            let first = add_child(root);
            let grandchild = add_child(first);
            let last = add_child(root);
            let mut before = editor.project().snapshot();
            let inserted = insert_section(&mut editor, owner, section, Some(last), "sibling");
            let deeper = insert_section(&mut editor, owner, section, Some(grandchild), "deep");
            let project = editor.project();
            let chain = match owner {
                DeviceChainOwner::Track(t) => project.track(t).unwrap().devices(),
                DeviceChainOwner::Main => project.main_devices(),
                DeviceChainOwner::Return(_) => project.return_tracks()[0].devices(),
            };
            let devices: Vec<_> = chain
                .iter()
                .filter(|d| project.device_section(owner, d.id()) == Some(section))
                .map(|d| (d.id(), d.parent()))
                .collect();
            assert_eq!(
                devices,
                [
                    (root, None),
                    (first, Some(root)),
                    (deeper, Some(first)),
                    (grandchild, Some(first)),
                    (inserted, Some(root)),
                    (last, Some(root)),
                ]
            );
            let after = project.snapshot();
            before.next_id = after.next_id;
            assert!(editor.undo() && editor.undo());
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.redo() && editor.redo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }
}
