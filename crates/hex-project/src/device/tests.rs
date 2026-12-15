use super::reorder::move_device;
use super::*;
use hex_lattice_contract::DeviceTypeId;

fn state(payload: Vec<u8>) -> NativeDeviceState {
    NativeDeviceState::new(DeviceTypeId::new("test.device").unwrap(), 1, payload).unwrap()
}
fn track_id(editor: &mut crate::Editor, name: &str) -> TrackId {
    match editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: name.into(),
            before_track: None,
            slot: crate::TrackDeviceSlot::Instrument,
            state: crate::default_instrument_state().unwrap(),
        }))
        .unwrap()
    {
        crate::Created::Track(id) => id,
        other => panic!("unexpected edit result: {other:?}"),
    }
}
fn device_id(editor: &mut crate::Editor, track: TrackId) -> DeviceId {
    match editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state(vec![7]),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        other => panic!("unexpected edit result: {other:?}"),
    }
}

#[test]
fn pad_preview_keys_are_distinct_and_never_reserve_project_identities() {
    let project = Project::new(48000).unwrap();
    let before = project.next_identity();
    let preview = |note, slot| {
        project
            .preview_pad_device(note, slot, state(vec![1]))
            .unwrap()
            .id()
    };
    assert_ne!(preview(36, 1), preview(37, 1));
    assert_ne!(preview(36, 1), preview(36, 2));
    assert_eq!(preview(36, 1), preview(36, 1));
    assert!(project.device(preview(36, 1)).is_none());
    assert_eq!(project.next_identity(), before);
}

#[test]
fn device_preview_matches_canonical_edit_without_history_or_identity_changes() {
    let mut editor = crate::Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "preview");
    let device = device_id(&mut editor, track);
    let original = editor.project().clone();
    let command = Command::from(crate::DeviceCommand::ReplaceDeviceState {
        device,
        state: state(vec![4, 2]),
    });
    let preview = original.preview_device_edit(&command).unwrap();
    assert_eq!(editor.project(), &original);
    editor.execute(command).unwrap();
    assert_eq!(editor.project(), &preview);
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
    assert!(
        original
            .preview_device_edit(&Command::from(crate::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state(vec![]),
            }))
            .is_err()
    );
    assert!(
        original
            .preview_device_edit(&Command::from(crate::TrackCommand::Gain {
                track,
                gain: 0.25
            }))
            .is_err()
    );
    let mut missing = original.clone();
    missing
        .apply(Command::from(crate::DeviceCommand::RemoveDevice(device)))
        .unwrap();
    assert!(
        missing
            .preview_device_edit(&Command::from(crate::DeviceCommand::ReplaceDeviceState {
                device,
                state: state(vec![]),
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &original);
}

#[test]
fn opaque_identity_reservation_slot_switch_refuses_before_prepare() {
    let mut editor = crate::Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "track");
    let device = device_id(&mut editor, track);
    let command = Command::from(
        crate::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            automation: None,
            device,
            expected_state: editor.project().device(device).unwrap().state().clone(),
            expected_variant: crate::DeviceVariant::A,
            state: state(vec![9]),
            expected_next_id: editor.project().next_identity(),
            reserved_ids: 1,
        },
    );
    editor
        .execute(Command::from(crate::DeviceCommand::CompareDevice {
            device,
            expected: crate::DeviceVariant::A,
            action: crate::DeviceComparisonAction::Switch,
        }))
        .unwrap();
    let before = editor.project().snapshot();
    let calls = std::cell::Cell::new(0);
    let result = editor.execute_prepared(command, |_| {
        calls.set(calls.get() + 1);
        Ok::<(), Invalid>(())
    });
    assert!(
        result.is_err(),
        "an A-origin edit must not retarget identical B"
    );
    assert_eq!(calls.get(), 0, "refuse before preparation");
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(device).unwrap().active_variant(),
        crate::DeviceVariant::A
    );
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), before);
    // A fresh B-owned capture remains a valid identity-reserving edit.
    let entry = editor.project().device(device).unwrap();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                automation: None,
                device,
                expected_state: entry.state().clone(),
                expected_variant: entry.active_variant(),
                state: state(vec![9]),
                expected_next_id: editor.project().next_identity(),
                reserved_ids: 1,
            },
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(device).unwrap().active_variant(),
        crate::DeviceVariant::B
    );
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &state(vec![9])
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &state(vec![7])
    );
}

#[test]
fn opaque_identity_reservation_rejects_stale_edits_and_undo_never_reuses_ids() {
    let mut editor = crate::Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "track");
    let device = device_id(&mut editor, track);
    let expected = editor.project().device(device).unwrap().state().clone();
    let first = editor.project().next_identity();
    let command = Command::from(
        crate::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            automation: None,
            device,
            expected_state: expected.clone(),
            expected_variant: crate::DeviceVariant::A,
            state: state(vec![9]),
            expected_next_id: first,
            reserved_ids: 41,
        },
    );
    editor.execute(command.clone()).unwrap();
    assert_eq!(editor.project().next_identity(), first + 41);
    assert!(editor.execute(command).is_err());
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &state(vec![9])
    );
    assert!(editor.undo());
    assert_eq!(editor.project().device(device).unwrap().state(), &expected);
    assert_eq!(editor.project().next_identity(), first + 41);
    let snapshot = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                    automation: None,
                    device,
                    expected_state: expected,
                    expected_variant: crate::DeviceVariant::A,
                    state: state(vec![10]),
                    expected_next_id: first + 41,
                    reserved_ids: u64::MAX
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), snapshot);
}

#[test]
fn generic_device_commands_allocate_stable_ids_and_order() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "track");
    let first = device_id(&mut editor, track);
    let second = match editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: Some(first),
            state: state(vec![8]),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        _ => panic!("expected device"),
    };
    editor
        .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device: first,
            state: state(vec![9]),
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .track(track)
            .unwrap()
            .devices()
            .iter()
            .map(Device::id)
            .collect::<Vec<_>>(),
        [second, first]
    );
    assert_eq!(
        editor.project().device(first).unwrap().state().payload(),
        [9]
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(first).unwrap().state().payload(),
        [7]
    );
    assert!(editor.redo());
    assert_eq!(
        editor.project().device(first).unwrap().state().payload(),
        [9]
    );
}

#[test]
fn device_move_bypass_removal_and_failed_edits_are_atomic() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let first_track = track_id(&mut editor, "first");
    let second_track = track_id(&mut editor, "second");
    let first = device_id(&mut editor, first_track);
    let second = device_id(&mut editor, first_track);
    editor
        .execute(Command::from(crate::DeviceCommand::MoveDevice {
            device: first,
            track: second_track,
            before: None,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
            device: first,
            bypassed: true,
        }))
        .unwrap();
    assert!(editor.project().device(first).unwrap().bypassed());
    assert_eq!(
        editor.project().track(first_track).unwrap().devices()[0].id(),
        second
    );
    assert_eq!(
        editor.project().track(second_track).unwrap().devices()[0].id(),
        first
    );
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::MoveDevice {
                device: first,
                track: first_track,
                before: Some(DeviceId(u64::MAX))
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track: first_track,
                before: Some(DeviceId(u64::MAX)),
                state: state(vec![10])
            }))
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveDevice(first)))
        .unwrap();
    assert!(editor.project().device(first).is_none());
    assert!(editor.undo());
    assert!(editor.project().device(first).is_some());
}

#[test]
fn legacy_move_preflights_same_track_anchor_before_mutating_project() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let track = track_id(&mut editor, "legacy move");
    let first = device_id(&mut editor, track);
    let second = device_id(&mut editor, track);
    let mut candidate = editor.project().clone();
    let before = candidate.clone();

    assert!(move_device(&mut candidate, second, track, Some(DeviceId(u64::MAX))).is_err());
    assert_eq!(candidate, before);
    assert!(move_device(&mut candidate, second, track, Some(second)).is_ok());
    assert_eq!(candidate, before);
    assert_eq!(candidate.track(track).unwrap().devices()[0].id(), first);
}

#[test]
fn canonical_chain_moves_effects_and_instrument_across_the_persisted_gap() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let track = track_id(&mut editor, "chain");
    let instrument = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let first = device_id(&mut editor, track);
    let second = device_id(&mut editor, track);
    let move_before = |editor: &mut crate::Editor, device, before| {
        editor
            .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
                device,
                track,
                before,
            }))
            .unwrap();
    };
    let chain_ids = |editor: &crate::Editor| {
        editor
            .project()
            .track(track)
            .unwrap()
            .ordered_device_chain()
            .map(|node| match node {
                crate::TrackDeviceRef::MidiProcessor(device)
                | crate::TrackDeviceRef::Instrument(device)
                | crate::TrackDeviceRef::Effect(device) => device.id(),
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(chain_ids(&editor), [instrument, first, second]);
    move_before(&mut editor, instrument, Some(second));
    assert_eq!(chain_ids(&editor), [first, instrument, second]);
    assert_eq!(
        editor.project().track(track).unwrap().instrument_position(),
        Some(1)
    );
    move_before(&mut editor, second, Some(instrument));
    assert_eq!(chain_ids(&editor), [first, second, instrument]);
    move_before(&mut editor, first, None);
    assert_eq!(chain_ids(&editor), [second, instrument, first]);
    assert_eq!(
        editor.project().track(track).unwrap().instrument_position(),
        Some(1)
    );
    move_before(&mut editor, instrument, Some(second));
    assert_eq!(chain_ids(&editor), [instrument, second, first]);
    move_before(&mut editor, first, Some(instrument));
    assert_eq!(chain_ids(&editor), [first, instrument, second]);

    let before_noop = editor.project().snapshot();
    let can_undo_before_noop = editor.can_undo();
    move_before(&mut editor, first, Some(instrument));
    assert_eq!(editor.project().snapshot(), before_noop);
    assert_eq!(editor.can_undo(), can_undo_before_noop);
    assert!(editor.undo());
    assert_eq!(chain_ids(&editor), [instrument, second, first]);

    let destination = track_id(&mut editor, "destination");
    let destination_instrument = editor
        .project()
        .track(destination)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: first,
            track: destination,
            before: Some(destination_instrument),
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .track(destination)
            .unwrap()
            .instrument_position(),
        Some(1)
    );
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
                device: instrument,
                track: destination,
                before: None,
            }))
            .is_err()
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveInstrument {
            track: destination,
        }))
        .unwrap();
    let destination_effect = device_id(&mut editor, destination);
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: instrument,
            track: destination,
            before: Some(first),
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert_eq!(
        editor
            .project()
            .track(destination)
            .unwrap()
            .instrument_position(),
        Some(0)
    );
    assert_eq!(
        editor
            .project()
            .track(destination)
            .unwrap()
            .ordered_device_chain()
            .map(|node| match node {
                crate::TrackDeviceRef::MidiProcessor(device)
                | crate::TrackDeviceRef::Instrument(device)
                | crate::TrackDeviceRef::Effect(device) => device.id(),
            })
            .collect::<Vec<_>>(),
        [instrument, first, destination_effect]
    );
    assert!(
        editor.project().device(destination_instrument).is_some(),
        "unlink retains the original source device"
    );
    assert!(
        editor
            .project()
            .native_sources()
            .iter()
            .any(|source| source.instrument().id() == destination_instrument)
    );
    let before_failure = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
                device: first,
                track: destination,
                before: Some(DeviceId(u64::MAX)),
            }))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before_failure);
}

#[test]
fn track_effect_replacement_preserves_the_instrument_gap_and_history() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "chain");
    let other = track_id(&mut editor, "other");
    let instrument = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let first = device_id(&mut editor, track);
    let old = device_id(&mut editor, track);
    let last = device_id(&mut editor, track);
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: instrument,
            track,
            before: Some(last),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
            device: old,
            bypassed: true,
        }))
        .unwrap();
    let original = editor.project().clone();
    let replaced_state = state(vec![19]);
    let replace = |track, replacing| {
        Command::from(crate::DeviceCommand::ReplaceTrackDevice {
            track,
            replacing,
            state: replaced_state.clone(),
        })
    };
    assert!(editor.execute(replace(other, old)).is_err());
    assert!(editor.execute(replace(track, instrument)).is_err());
    assert_eq!(editor.project(), &original);

    let crate::Created::Device(fresh) = editor.execute(replace(track, old)).unwrap() else {
        panic!("expected a fresh effect id");
    };
    assert_eq!(fresh.value(), original.next_identity());
    let replaced = editor.project().clone();
    let original_track = original.track(track).unwrap();
    let replaced_track = replaced.track(track).unwrap();
    assert_eq!(replaced_track.source_id(), original_track.source_id());
    assert_eq!(replaced_track.instrument_position(), Some(2));
    assert_eq!(replaced.native_sources(), original.native_sources());
    assert_eq!(
        replaced_track
            .ordered_device_chain()
            .map(|node| match node {
                crate::TrackDeviceRef::MidiProcessor(device)
                | crate::TrackDeviceRef::Instrument(device)
                | crate::TrackDeviceRef::Effect(device) => device.id(),
            })
            .collect::<Vec<_>>(),
        [first, fresh, instrument, last],
    );
    assert_eq!(replaced.device(first), original.device(first));
    assert_eq!(replaced.device(last), original.device(last));
    assert_eq!(replaced.device(instrument), original.device(instrument));
    assert_eq!(replaced.device(fresh).unwrap().state(), &replaced_state);
    assert!(!replaced.device(fresh).unwrap().bypassed());
    assert!(replaced.device(old).is_none());
    assert!(editor.execute(replace(track, old)).is_err());
    assert_eq!(editor.project(), &replaced);
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), original.tracks());
    assert!(editor.redo());
    assert_eq!(editor.project().tracks(), replaced.tracks());
}

#[test]
fn effect_insert_remove_and_instrument_recreate_keep_gap_consistent() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "gap edits");
    let instrument = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let first = match editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: Some(instrument),
            state: state(vec![1]),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        _ => panic!("expected first effect"),
    };
    let second = match editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: Some(instrument),
            state: state(vec![2]),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        _ => panic!("expected second effect"),
    };
    let track_view = editor.project().track(track).unwrap();
    assert_eq!(track_view.instrument_position(), Some(2));
    assert_eq!(
        track_view
            .ordered_device_chain()
            .map(|node| match node {
                crate::TrackDeviceRef::MidiProcessor(device)
                | crate::TrackDeviceRef::Instrument(device)
                | crate::TrackDeviceRef::Effect(device) => device.id(),
            })
            .collect::<Vec<_>>(),
        [first, second, instrument]
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveDevice(first)))
        .unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().instrument_position(),
        Some(1)
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveInstrument {
            track,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().instrument_position(),
        None
    );
    let new_instrument = match editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: crate::default_instrument_state().unwrap(),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        _ => panic!("expected instrument"),
    };
    assert_eq!(
        editor.project().track(track).unwrap().instrument_position(),
        Some(0)
    );
    assert_eq!(
        editor.project().track(track).unwrap().devices()[0].id(),
        second
    );
    assert_ne!(new_instrument, instrument);
}

#[test]
fn device_limit_and_allocator_high_water_are_enforced() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 128).unwrap();
    let track = track_id(&mut editor, "track");
    for _ in 0..MAX_DEVICES_PER_TRACK {
        device_id(&mut editor, track);
    }
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state(vec![])
            }))
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    let mut snapshot = editor.project().snapshot();
    snapshot.next_id = u64::MAX;
    let mut exhausted = crate::Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    let before = exhausted.project().clone();
    assert!(
        exhausted
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state(vec![])
            }))
            .is_err()
    );
    assert_eq!(*exhausted.project(), before);
}

#[test]
fn replace_track_instrument_preserves_source_effects_and_exact_history() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "keys");
    let first = device_id(&mut editor, track);
    let _second = device_id(&mut editor, track);
    let original = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: original,
            track,
            before: None,
        }))
        .unwrap();
    let before = editor.project().clone();
    let replace = |replacing| {
        Command::from(crate::DeviceCommand::ReplaceTrackInstrument {
            track,
            replacing,
            state: state(vec![3]),
        })
    };
    assert!(editor.execute(replace(first)).is_err());
    assert_eq!(editor.project(), &before);
    let crate::Created::Device(new) = editor.execute(replace(original)).unwrap() else {
        panic!("replacement identity")
    };
    assert_eq!(new.value(), before.next_identity());
    let changed = editor.project().track(track).unwrap();
    let previous = before.track(track).unwrap();
    assert_eq!(changed.source_id(), previous.source_id());
    assert_eq!(changed.devices(), previous.devices());
    assert_eq!(changed.instrument_position(), Some(0));
    assert_eq!(changed.instrument().unwrap().id(), new);
    assert!(editor.project().device(original).is_none());
    let after = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project().track(track), Some(previous));
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn instrument_slot_state_bypass_remove_insert_and_undo_are_atomic() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "keys");
    let original = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    assert_eq!(
        editor.project().device(original).unwrap().state(),
        &crate::default_instrument_state().unwrap()
    );

    let custom = state(vec![3, 9, 1]);
    editor
        .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device: original,
            state: custom.clone(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
            device: original,
            bypassed: true,
        }))
        .unwrap();
    assert!(editor.project().device(original).unwrap().bypassed());
    assert_eq!(editor.project().device(original).unwrap().state(), &custom);
    assert!(editor.undo());
    assert!(!editor.project().device(original).unwrap().bypassed());
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(original).unwrap().state(),
        &crate::default_instrument_state().unwrap()
    );

    editor
        .execute(Command::from(crate::DeviceCommand::RemoveInstrument {
            track,
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        original
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveInstrument {
            track,
        }))
        .unwrap();
    let replacement = match editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: custom.clone(),
        }))
        .unwrap()
    {
        crate::Created::Device(id) => id,
        other => panic!("unexpected edit result: {other:?}"),
    };
    assert!(replacement > original);
    assert_eq!(
        editor.project().device(replacement).unwrap().state(),
        &custom
    );
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );

    let before = editor.project().clone();
    let mut snapshot = before.snapshot();
    snapshot.next_id = u64::MAX;
    let mut exhausted = crate::Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    let before_exhausted = exhausted.project().clone();
    assert!(
        exhausted
            .execute(Command::from(crate::DeviceCommand::InsertInstrument {
                track,
                state: custom,
            }))
            .is_err()
    );
    assert_eq!(*exhausted.project(), before_exhausted);
    assert!(!exhausted.can_undo());
}

#[test]
fn midi_processor_slot_edits_undo_redo_and_snapshot_round_trip() {
    let pitch_type = DeviceTypeId::from_static("hex.midi.pitch");
    let pitch_0 = NativeDeviceState::new(pitch_type, 1, vec![0, 0, 127, 0]).unwrap();
    let pitch_7 = NativeDeviceState::new(pitch_type, 1, vec![7, 0, 127, 0]).unwrap();
    let pitch_12 = NativeDeviceState::new(pitch_type, 1, vec![12, 0, 127, 1]).unwrap();

    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let crate::Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };

    // Insert MIDI processor on ordinary track.
    let crate::Created::Device(proc_id) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track,
            state: pitch_0.clone(),
        }))
        .unwrap()
    else {
        panic!("expected device");
    };
    assert_eq!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .map(Device::id),
        Some(proc_id)
    );
    assert_eq!(
        editor.project().device_location(proc_id).unwrap().class,
        crate::DeviceUnitClass::MidiProcessor
    );
    // Ordered chain yields MIDI processor before instrument.
    assert!(matches!(
        editor
            .project()
            .track(track)
            .unwrap()
            .ordered_device_chain()
            .next(),
        Some(crate::TrackDeviceRef::MidiProcessor(d)) if d.id() == proc_id
    ));

    // State update, bypass, and snapshot round-trip.
    editor
        .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device: proc_id,
            state: pitch_7.clone(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
            device: proc_id,
            bypassed: true,
        }))
        .unwrap();
    let snap = editor.project().snapshot();
    assert_eq!(snap.track_midi_processors.len(), 1);
    let restored = Project::from_snapshot(snap).unwrap();
    assert_eq!(restored, *editor.project());

    // Atomic Undo/Redo through bypass, state, and insertion.
    assert!(editor.undo());
    assert!(!editor.project().device(proc_id).unwrap().bypassed());
    assert!(editor.undo());
    assert_eq!(editor.project().device(proc_id).unwrap().state(), &pitch_0);
    assert!(editor.redo());
    assert_eq!(editor.project().device(proc_id).unwrap().state(), &pitch_7);

    // ReplaceTrackMidiProcessor assigns fresh ID; RemoveDevice clears slot.
    let crate::Created::Device(replaced_id) = editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceTrackMidiProcessor {
                track,
                replacing: proc_id,
                state: pitch_12.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("expected replaced device");
    };
    assert!(replaced_id > proc_id);
    assert_eq!(
        editor.project().device(replaced_id).unwrap().state(),
        &pitch_12
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveDevice(
            replaced_id,
        )))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_none()
    );
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .map(Device::id),
        Some(replaced_id)
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveMidiProcessor {
            track,
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_none()
    );
}

#[test]
fn midi_processor_chain_insert_reorder_replace_limit_and_round_trip() {
    let pitch_type = DeviceTypeId::from_static("hex.midi.pitch");
    let pitch_0 = NativeDeviceState::new(pitch_type, 1, vec![0, 0, 127, 0]).unwrap();
    let pitch_7 = NativeDeviceState::new(pitch_type, 1, vec![7, 0, 127, 0]).unwrap();
    let pitch_12 = NativeDeviceState::new(pitch_type, 1, vec![12, 0, 127, 1]).unwrap();

    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let crate::Created::Track(track_a) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("track a");
    };
    let crate::Created::Track(track_b) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("track b");
    };

    let insert = |editor: &mut crate::Editor, track: TrackId, state: NativeDeviceState| {
        let crate::Created::Device(id) = editor
            .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
                track,
                state,
            }))
            .unwrap()
        else {
            panic!("expected midi processor");
        };
        id
    };

    let p1 = insert(&mut editor, track_a, pitch_0.clone());
    let p2 = insert(&mut editor, track_a, pitch_7.clone());
    let p3 = insert(&mut editor, track_a, pitch_12.clone());

    let chain_ids = |editor: &crate::Editor, track: TrackId| -> Vec<DeviceId> {
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processors()
            .iter()
            .map(Device::id)
            .collect()
    };
    assert_eq!(chain_ids(&editor, track_a), vec![p1, p2, p3]);
    assert_eq!(
        editor
            .project()
            .track(track_a)
            .unwrap()
            .ordered_device_chain()
            .map(|entry| match entry {
                crate::TrackDeviceRef::MidiProcessor(d) => d.id(),
                _ => panic!("expected midi processor"),
            })
            .collect::<Vec<_>>(),
        vec![p1, p2, p3]
    );

    // Reorder within track via MoveDevice: move p3 before p1 -> [p3, p1, p2].
    editor
        .execute(Command::from(crate::DeviceCommand::MoveDevice {
            device: p3,
            track: track_a,
            before: Some(p1),
        }))
        .unwrap();
    assert_eq!(chain_ids(&editor, track_a), vec![p3, p1, p2]);

    // Reorder within track via ReorderDevices: move p3 to end -> [p1, p2, p3].
    editor
        .execute(Command::from(crate::DeviceCommand::ReorderDevices {
            owner: crate::DeviceChainOwner::Track(track_a),
            selected: crate::DeviceSelectionIds::new(&[p3]).unwrap(),
            before: None,
        }))
        .unwrap();
    assert_eq!(chain_ids(&editor, track_a), vec![p1, p2, p3]);

    // Replace middle processor in place -> [p1, p2_new, p3].
    let crate::Created::Device(p2_new) = editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceTrackMidiProcessor {
                track: track_a,
                replacing: p2,
                state: pitch_12.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("expected replaced device");
    };
    assert_eq!(chain_ids(&editor, track_a), vec![p1, p2_new, p3]);

    // Snapshot round-trip preserves exact multi-stage chain order.
    let snap = editor.project().snapshot();
    assert_eq!(snap.track_midi_processors.len(), 3);
    let restored = Project::from_snapshot(snap).unwrap();
    assert_eq!(restored, *editor.project());

    // Move middle processor across tracks -> track_a: [p1, p3], track_b: [p2_new].
    editor
        .execute(Command::from(crate::DeviceCommand::MoveDevice {
            device: p2_new,
            track: track_b,
            before: None,
        }))
        .unwrap();
    assert_eq!(chain_ids(&editor, track_a), vec![p1, p3]);
    assert_eq!(chain_ids(&editor, track_b), vec![p2_new]);
    assert!(editor.undo());
    assert_eq!(chain_ids(&editor, track_a), vec![p1, p2_new, p3]);
    assert!(chain_ids(&editor, track_b).is_empty());

    // Fill track_a up to MAX_MIDI_PROCESSORS_PER_TRACK; one more refuses atomically.
    while editor
        .project()
        .track(track_a)
        .unwrap()
        .midi_processors()
        .len()
        < crate::MAX_MIDI_PROCESSORS_PER_TRACK
    {
        insert(&mut editor, track_a, pitch_0.clone());
    }
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
                track: track_a,
                state: pitch_7.clone(),
            }))
            .is_err()
    );
}

#[test]
fn bypass_preview_preserves_other_track_payloads() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let first = track_id(&mut editor, "first");
    device_id(&mut editor, first);
    let second = track_id(&mut editor, "second");
    let effect = device_id(&mut editor, second);
    let crate::Created::Device(main) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: state(vec![9]),
        }))
        .unwrap()
    else {
        panic!("main")
    };
    for device in [effect, main] {
        let preview = editor
            .stage_preview(Command::from(crate::DeviceCommand::ToggleDeviceBypass {
                device,
            }))
            .unwrap();
        assert!(preview.device(device).unwrap().bypassed());
        assert!(
            editor
                .project()
                .track(first)
                .unwrap()
                .ptr_eq(preview.track(first).unwrap())
        );
        assert_eq!(
            editor
                .project()
                .track(second)
                .unwrap()
                .ptr_eq(preview.track(second).unwrap()),
            device == main
        );
    }
}

#[test]
fn track_sound_banks_retain_identity_bypass_and_restore_on_undo() {
    use crate::{DeviceCommand as D, DeviceVariant as V};
    let mut editor = crate::Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let track = track_id(&mut editor, "keys");
    let device = device_id(&mut editor, track);
    let capture = |slot| {
        Command::from(D::CaptureTrackSound {
            track,
            slot,
            overwrite: false,
        })
    };
    editor.execute(capture(V::A)).unwrap();
    assert!(editor.execute(capture(V::A)).is_err());
    editor
        .execute(
            D::SetDeviceBypass {
                device,
                bypassed: true,
            }
            .into(),
        )
        .unwrap();
    editor.execute(capture(V::B)).unwrap();
    let p = editor.project().clone();
    assert!(!p.track_sound(track, V::A).unwrap().unit.nodes()[1].bypassed);
    assert!(p.track_sound(track, V::B).unwrap().unit.nodes()[1].bypassed);
    assert_eq!(Project::from_snapshot(p.snapshot()).unwrap(), p);
    let mut bad = p.snapshot();
    bad.track_sounds[0].devices[1] = device.value() + 100;
    assert!(Project::from_snapshot(bad).is_err());
    editor
        .execute(crate::TrackCommand::RemoveTrack(track).into())
        .unwrap();
    assert!(editor.project().track_sounds().is_empty());
    assert!(editor.undo());
    assert_eq!(editor.project(), &p);
}
