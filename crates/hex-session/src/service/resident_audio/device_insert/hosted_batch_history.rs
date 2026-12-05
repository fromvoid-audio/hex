//! Exact history for single-chain hosted device batches (multi-device remove and paste).
use super::GraphEditOperation;
use hex_lattice_contract::VST3_DEVICE_TYPE_ID;
use hex_project::{
    Command, Device, DeviceChainOwner, DeviceId, DeviceSelectionIds, Editor, Invalid, Project,
    StagedProjectHistory,
};

enum ChainDiff {
    Unchanged,
    Added {
        roots: Vec<DeviceId>,
        has_vst3: bool,
    },
    Incompatible,
}

pub(super) fn stage(
    editor: &mut Editor,
    redo: bool,
) -> Result<Option<(StagedProjectHistory, GraphEditOperation)>, Invalid> {
    let Some((owner, selected, operation)) =
        editor.inspect_history(redo, batch_membership).flatten()
    else {
        return Ok(None);
    };
    let Some(edge) = editor.stage_history(redo)? else {
        return Ok(None);
    };
    let (without, with) = if operation == GraphEditOperation::InsertDevice {
        (editor.project(), edge.project())
    } else {
        (edge.project(), editor.project())
    };
    let mut stripped = Editor::new(with.clone(), 2)?;
    if stripped
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevices {
            owner,
            selected,
        }))
        .is_err()
    {
        return Ok(None);
    }
    if stripped.project() != without
        && let DeviceChainOwner::Track(track) = owner
        && let Some(source) = with.track(track).and_then(|track| track.source_id())
        && without.native_source(source).is_none()
        && stripped
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveNativeSource(source),
            ))
            .is_err()
    {
        return Ok(None);
    }
    Ok((stripped.project() == without).then_some((edge, operation)))
}

fn batch_membership(
    before: &Project,
    after: &Project,
) -> Option<(DeviceChainOwner, DeviceSelectionIds, GraphEditOperation)> {
    added_batch(before, after)
        .map(|(owner, selected)| (owner, selected, GraphEditOperation::InsertDevice))
        .or_else(|| {
            added_batch(after, before)
                .map(|(owner, selected)| (owner, selected, GraphEditOperation::RemoveDevice))
        })
}

fn added_batch(
    without: &Project,
    with: &Project,
) -> Option<(DeviceChainOwner, DeviceSelectionIds)> {
    if without.tracks().len() != with.tracks().len()
        || without.return_tracks().len() != with.return_tracks().len()
    {
        return None;
    }
    let mut found: Option<(DeviceChainOwner, Vec<DeviceId>, bool)> = None;
    let mut record = |owner: DeviceChainOwner, diff: ChainDiff| -> bool {
        match diff {
            ChainDiff::Unchanged => true,
            ChainDiff::Incompatible => false,
            ChainDiff::Added { roots, has_vst3 } => {
                if found.is_some() {
                    return false;
                }
                found = Some((owner, roots, has_vst3));
                true
            }
        }
    };
    for (old, new) in without.tracks().iter().zip(with.tracks()) {
        if old.id() != new.id() {
            return None;
        }
        let diff = classify_chain(
            without,
            old.instrument(),
            new.instrument(),
            old.devices(),
            new.devices(),
        );
        if !record(DeviceChainOwner::Track(old.id()), diff) {
            return None;
        }
    }
    for (old, new) in without.return_tracks().iter().zip(with.return_tracks()) {
        if old.id() != new.id() {
            return None;
        }
        let diff = classify_chain(without, None, None, old.devices(), new.devices());
        if !record(DeviceChainOwner::Return(old.id()), diff) {
            return None;
        }
    }
    let main_diff = classify_chain(
        without,
        None,
        None,
        without.main_devices(),
        with.main_devices(),
    );
    if !record(DeviceChainOwner::Main, main_diff) {
        return None;
    }
    let (owner, roots, has_vst3) = found?;
    if !has_vst3 {
        return None;
    }
    let selected = DeviceSelectionIds::new(&roots).ok()?;
    Some((owner, selected))
}

fn classify_chain(
    without: &Project,
    before_inst: Option<&Device>,
    after_inst: Option<&Device>,
    before_fx: &[Device],
    after_fx: &[Device],
) -> ChainDiff {
    if let Some(old_inst) = before_inst
        && after_inst.map(Device::id) != Some(old_inst.id())
    {
        return ChainDiff::Incompatible;
    }
    if before_fx
        .iter()
        .any(|old| !after_fx.iter().any(|new| new.id() == old.id()))
    {
        return ChainDiff::Incompatible;
    }
    let mut roots = Vec::new();
    let mut has_vst3 = false;
    if let Some(new_inst) = after_inst
        && before_inst.is_none()
    {
        if is_attached_device(without, new_inst.id()) {
            return ChainDiff::Incompatible;
        }
        has_vst3 |= new_inst.state().type_id() == VST3_DEVICE_TYPE_ID;
        roots.push(new_inst.id());
    }
    for device in after_fx {
        if before_fx.iter().any(|old| old.id() == device.id()) {
            continue;
        }
        if is_attached_device(without, device.id()) {
            return ChainDiff::Incompatible;
        }
        has_vst3 |= device.state().type_id() == VST3_DEVICE_TYPE_ID;
        let is_root = device
            .parent()
            .is_none_or(|parent| before_fx.iter().any(|old| old.id() == parent));
        if is_root {
            roots.push(device.id());
        }
    }
    if roots.is_empty() {
        ChainDiff::Unchanged
    } else {
        ChainDiff::Added { roots, has_vst3 }
    }
}

fn is_attached_device(project: &Project, id: DeviceId) -> bool {
    project.tracks().iter().any(|track| {
        track.instrument().is_some_and(|inst| inst.id() == id)
            || track.devices().iter().any(|device| device.id() == id)
    }) || project
        .return_tracks()
        .iter()
        .any(|bus| bus.devices().iter().any(|device| device.id() == id))
        || project
            .main_devices()
            .iter()
            .any(|device| device.id() == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
    use hex_project::{Created, TrackSelectionIds};

    fn vst3_state(tag: u8) -> NativeDeviceState {
        NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![tag]).unwrap()
    }

    fn utility_state() -> NativeDeviceState {
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap()
    }

    fn assert_batch_undo_and_redo(editor: &mut Editor, original: &Project, after_remove: &Project) {
        let (undo, op) = stage(editor, false)
            .unwrap()
            .expect("multi-device VST3 undo must stage");
        assert_eq!(op, GraphEditOperation::InsertDevice);
        assert_eq!(undo.project(), original);
        editor.commit_staged_history(undo).unwrap();

        let (redo, op) = stage(editor, true)
            .unwrap()
            .expect("multi-device VST3 redo must stage");
        assert_eq!(op, GraphEditOperation::RemoveDevice);
        assert_eq!(redo.project(), after_remove);
        editor.commit_staged_history(redo).unwrap();
    }

    #[test]
    fn track_multi_device_vst3_removal_and_paste_stage_exact_history() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: vst3_state(1),
                },
            ))
            .unwrap();
        let inst = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let Created::Device(fx1) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: vst3_state(2),
            }))
            .unwrap()
        else {
            panic!("fx1");
        };
        let Created::Device(kept) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("kept");
        };

        let original = editor.project().clone();
        let selected = DeviceSelectionIds::new(&[inst, fx1]).unwrap();
        let clipboard = editor
            .project()
            .capture_devices(DeviceChainOwner::Track(track), &selected)
            .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevices {
                owner: DeviceChainOwner::Track(track),
                selected,
            }))
            .unwrap();
        let after_remove = editor.project().clone();
        assert_eq!(after_remove.track(track).unwrap().devices()[0].id(), kept);
        assert_batch_undo_and_redo(&mut editor, &original, &after_remove);

        // Paste the captured VST3 instrument + effect back onto the empty track (creating a fresh source).
        editor
            .execute(Command::from(hex_project::DeviceCommand::PasteDevices {
                clipboard: std::sync::Arc::new(clipboard),
                owner: DeviceChainOwner::Track(track),
                before: Some(kept),
            }))
            .unwrap();
        let pasted = editor.project().clone();
        let (undo_paste, op) = stage(&mut editor, false)
            .unwrap()
            .expect("undoing multi-device VST3 paste must stage");
        assert_eq!(op, GraphEditOperation::RemoveDevice);
        assert!(
            undo_paste
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .is_none()
        );
        assert_eq!(
            undo_paste.project().track(track).unwrap().devices().len(),
            1
        );
        assert_eq!(
            undo_paste.project().track(track).unwrap().devices()[0].id(),
            kept
        );
        assert_eq!(
            undo_paste.project().native_sources().len(),
            after_remove.native_sources().len()
        );
        editor.commit_staged_history(undo_paste).unwrap();
        let (redo_paste, op) = stage(&mut editor, true)
            .unwrap()
            .expect("redoing multi-device VST3 paste must stage");
        assert_eq!(op, GraphEditOperation::InsertDevice);
        assert_eq!(redo_paste.project(), &pasted);
    }

    #[test]
    fn return_and_main_multi_device_vst3_removal_stage_and_compound_or_native_only_refuse() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "wet".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        let Created::Device(r_vst) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: vst3_state(1),
                },
            ))
            .unwrap()
        else {
            panic!("return vst");
        };
        let Created::Device(r_native) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: utility_state(),
                },
            ))
            .unwrap()
        else {
            panic!("return native");
        };
        let before_return_remove = editor.project().clone();
        editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevices {
                owner: DeviceChainOwner::Return(bus),
                selected: DeviceSelectionIds::new(&[r_vst, r_native]).unwrap(),
            }))
            .unwrap();
        let after_return_remove = editor.project().clone();
        assert_batch_undo_and_redo(&mut editor, &before_return_remove, &after_return_remove);

        // Main chain with two VST3 effects.
        let Created::Device(m1) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: vst3_state(3),
                },
            ))
            .unwrap()
        else {
            panic!("m1");
        };
        let Created::Device(m2) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: vst3_state(4),
                },
            ))
            .unwrap()
        else {
            panic!("m2");
        };
        let before_main_remove = editor.project().clone();
        editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevices {
                owner: DeviceChainOwner::Main,
                selected: DeviceSelectionIds::new(&[m1, m2]).unwrap(),
            }))
            .unwrap();
        let after_main_remove = editor.project().clone();
        assert_batch_undo_and_redo(&mut editor, &before_main_remove, &after_main_remove);

        // Compound edit (batch removal + tempo change) must be refused.
        let Created::Device(c1) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: vst3_state(5),
                },
            ))
            .unwrap()
        else {
            panic!("c1");
        };
        let Created::Device(c2) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: utility_state(),
                },
            ))
            .unwrap()
        else {
            panic!("c2");
        };
        editor
            .execute_many_prepared(
                vec![
                    Command::from(hex_project::DeviceCommand::RemoveDevices {
                        owner: DeviceChainOwner::Main,
                        selected: DeviceSelectionIds::new(&[c1, c2]).unwrap(),
                    }),
                    Command::from(hex_project::TrackCommand::SetProjectTempo {
                        tempo: hex_project::Tempo::new(131_000_000).unwrap(),
                    }),
                ],
                |_, _| Ok::<_, Invalid>(()),
            )
            .unwrap();
        assert!(stage(&mut editor, false).unwrap().is_none());

        // Pure native multi-device removal must not stage as hosted history.
        let Created::Device(n1) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: utility_state(),
                },
            ))
            .unwrap()
        else {
            panic!("n1");
        };
        let Created::Device(n2) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: utility_state(),
                },
            ))
            .unwrap()
        else {
            panic!("n2");
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevices {
                owner: DeviceChainOwner::Main,
                selected: DeviceSelectionIds::new(&[n1, n2]).unwrap(),
            }))
            .unwrap();
        assert!(stage(&mut editor, false).unwrap().is_none());
    }
}
