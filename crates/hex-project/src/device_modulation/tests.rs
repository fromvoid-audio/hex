use super::*;
use crate::{Command, Editor};

fn source(id: u64) -> Modulator {
    Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: ModulationSourceId::new(id).unwrap(),
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("test.modulator"),
            2,
            vec![0, 255, 1],
        )
        .unwrap(),
    }
}
fn route(id: u64, from: u64, destination: ModulationDestination) -> DeviceModulationRoute {
    DeviceModulationRoute {
        id: ModulationRouteId::new(id).unwrap(),
        source: ModulationSourceId::new(from).unwrap(),
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(-0.25).unwrap(),
        range: ModulationRange {
            start: ModulationAmount::new(0.0).unwrap(),
            end: ModulationAmount::new(1.0).unwrap(),
        },
        enabled: true,
    }
}
fn fixture() -> (Editor, DeviceId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(id) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (editor, id)
}
fn bank_at(first: u64) -> DeviceModulation {
    let destination = ModulationDestination::Device {
        device_type: crate::TEST_INSTRUMENT_TYPE_ID,
        target: DeviceAutomationTarget::HostOutputGain,
        vst3_class: None,
    };
    DeviceModulation::new(
        vec![source(first + 1), source(first)],
        vec![
            route(first + 2, first, destination),
            route(first + 3, first + 1, destination),
        ],
    )
    .unwrap()
}

fn bank() -> DeviceModulation {
    bank_at(2)
}

#[test]
fn authored_banks_survive_history_snapshots_recoloring_and_reordering_without_retargeting() {
    let (mut editor, id) = fixture();
    let mut empty = editor.project().snapshot();
    let expected = bank();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: expected.clone(),
            },
        ))
        .unwrap();
    let saved = editor.project().snapshot();
    empty.next_id = saved.next_id;
    assert_eq!(
        Project::from_snapshot(saved.clone())
            .unwrap()
            .device(id)
            .unwrap()
            .modulation(),
        &expected
    );
    let mut order = expected.sources().to_vec();
    let colored_slot = order[0].id;
    order[0].color = ElementColor::Violet;
    order.reverse();
    let reordered = DeviceModulation::new(order, expected.routes().to_vec()).unwrap();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: reordered.clone(),
            },
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(id).unwrap().modulation(),
        &reordered
    );
    assert_eq!(reordered.routes(), expected.routes());
    assert_eq!(reordered.sources()[1].id, colored_slot);
    assert_eq!(reordered.sources()[1].color, ElementColor::Violet);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), saved);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), empty);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), saved);
    assert!(editor.redo());
    assert_eq!(
        editor.project().device(id).unwrap().modulation(),
        &reordered
    );
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveDevice(id)))
        .unwrap();
    assert!(editor.project().device(id).is_none());
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(id).unwrap().modulation(),
        &reordered
    );
}

#[test]
fn reusing_a_slot_id_with_a_new_provider_cannot_retarget_its_existing_routes() {
    let (mut editor, device) = fixture();
    let original = bank();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: original.clone(),
            },
        ))
        .unwrap();
    let saved = editor.project().snapshot();
    let mut slots = original.sources().to_vec();
    slots[0].state =
        NativeDeviceState::new(DeviceTypeId::from_static("test.other"), 1, vec![]).unwrap();
    let replacement = DeviceModulation::new(slots, original.routes().to_vec()).unwrap();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: replacement
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), saved);
}

#[test]
fn source_ancestors_include_transitive_feeds_but_exclude_disabled_routes() {
    let destination = |id| ModulationDestination::Modulator {
        source: ModulationSourceId::new(id).unwrap(),
        module_type: DeviceTypeId::from_static("test.modulator"),
        parameter: ParameterId::from_static(1),
    };
    let mut disabled = route(8, 4, destination(1));
    disabled.enabled = false;
    let bank = DeviceModulation::new(
        (1..=4).map(source).collect(),
        vec![
            route(5, 1, destination(2)),
            route(6, 2, destination(3)),
            disabled,
        ],
    )
    .unwrap();
    let ids = bank
        .source_route_ancestors(ModulationSourceId::new(3).unwrap())
        .map(ModulationSourceId::value)
        .collect::<Vec<_>>();
    assert_eq!(ids, [3, 2, 1]);
    assert!(
        bank.source_route_ancestors(ModulationSourceId::new(5).unwrap())
            .next()
            .is_none()
    );
}

#[test]
fn cycles_missing_sources_stale_providers_and_invalid_values_refuse_atomically() {
    let target = |id| ModulationDestination::Modulator {
        source: ModulationSourceId::new(id).unwrap(),
        module_type: DeviceTypeId::from_static("test.modulator"),
        parameter: ParameterId::from_static(1),
    };
    assert!(DeviceModulation::new(vec![source(1)], vec![route(1, 1, target(1))]).is_err());
    assert!(
        DeviceModulation::new(
            vec![source(1), source(2)],
            vec![route(1, 1, target(2)), route(2, 2, target(1))]
        )
        .is_err()
    );
    assert!(DeviceModulation::new(vec![source(1)], vec![route(1, 1, target(2))]).is_err());
    let mut disabled = route(2, 2, target(1));
    disabled.enabled = false;
    assert!(
        DeviceModulation::new(
            vec![source(1), source(2)],
            vec![route(1, 1, target(2)), disabled]
        )
        .is_ok()
    );
    for value in [f32::NAN, f32::INFINITY, -1.01, 1.01] {
        assert!(ModulationAmount::new(value).is_err());
    }
    let (mut editor, id) = fixture();
    let original = bank();
    let mut routes = original.routes().to_vec();
    routes[0].destination = ModulationDestination::Device {
        device_type: crate::TEST_INSTRUMENT_TYPE_ID,
        target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
        vst3_class: None,
    };
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: DeviceModulation::new(original.sources().to_vec(), routes).unwrap(),
            },
        ))
        .unwrap();
    let before = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
                device: id,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("test.replacement"),
                    1,
                    vec![]
                )
                .unwrap()
            }))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device: DeviceId(u64::MAX),
                    modulation: bank()
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn retained_instrument_has_one_canonical_modulation_bank_and_borrowed_bindings() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "source".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(id) = editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let expected = bank_at(editor.project().snapshot().next_id);
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: expected.clone(),
            },
        ))
        .unwrap();
    let snapshot = editor.project().snapshot();
    assert!(
        snapshot.tracks[0]
            .instrument
            .as_ref()
            .unwrap()
            .modulation
            .is_empty()
    );
    assert_eq!(snapshot.native_sources[0].devices[0].modulation, expected);
    let restored = Project::from_snapshot(snapshot).unwrap();
    assert_eq!(
        restored
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .modulation(),
        &expected
    );
    let mut invalid = restored.snapshot();
    invalid.tracks[0].instrument.as_mut().unwrap().modulation = expected;
    assert!(Project::from_snapshot(invalid).is_err());
}

#[test]
fn device_copy_and_move_preserve_local_mapping_identity_and_host_targets() {
    let (mut editor, id) = fixture();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: bank(),
            },
        ))
        .unwrap();
    let clipboard = std::sync::Arc::new(
        editor
            .project()
            .capture_devices(
                crate::DeviceChainOwner::Main,
                &crate::DeviceSelectionIds::new(&[id]).unwrap(),
            )
            .unwrap(),
    );
    editor
        .execute(Command::from(crate::DeviceCommand::PasteDevices {
            clipboard,
            owner: crate::DeviceChainOwner::Main,
            before: None,
        }))
        .unwrap();
    let copied = editor.project().main_devices()[1].id();
    assert_ne!(copied, id);
    assert_eq!(
        editor.project().device(copied).unwrap().modulation(),
        &bank()
    );
    editor
        .execute(Command::from(crate::DeviceCommand::MoveMainDevice {
            device: copied,
            before: Some(id),
        }))
        .unwrap();
    assert_eq!(editor.project().main_devices()[0].id(), copied);
    assert_eq!(
        editor.project().device(copied).unwrap().modulation(),
        &bank()
    );
    // Intrinsic host trim targets remain meaningful across provider changes.
    editor
        .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device: copied,
            state: NativeDeviceState::new(DeviceTypeId::from_static("test.replacement"), 1, vec![])
                .unwrap(),
        }))
        .unwrap();
    assert_eq!(
        editor.project().device(copied).unwrap().modulation(),
        &bank()
    );
    assert_eq!(
        editor.project().device(id).unwrap().state().type_id(),
        crate::TEST_INSTRUMENT_TYPE_ID
    );
}

#[test]
fn per_device_and_project_capacity_refusals_preserve_the_last_valid_project() {
    assert!(
        DeviceModulation::new(Vec::with_capacity(MAX_MODULATORS_PER_DEVICE + 1), vec![]).is_err()
    );
    assert!(
        DeviceModulation::new(
            vec![],
            Vec::with_capacity(MAX_MODULATION_ROUTES_PER_DEVICE + 1)
        )
        .is_err()
    );
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let mut devices = Vec::new();
    for _ in 0..=MAX_PROJECT_MODULATORS / MAX_MODULATORS_PER_DEVICE {
        let Created::Device(id) = editor
            .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
                before: None,
                state: crate::test_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("device")
        };
        devices.push(id);
    }
    let full = |first| {
        DeviceModulation::new(
            (first..first + MAX_MODULATORS_PER_DEVICE as u64)
                .map(source)
                .collect(),
            vec![],
        )
        .unwrap()
    };
    for &device in &devices[..devices.len() - 1] {
        let modulation = full(editor.project().snapshot().next_id);
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let before = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device: *devices.last().unwrap(),
                    modulation: full(editor.project().snapshot().next_id)
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn removed_source_and_route_ids_cannot_be_reused_after_edits_or_history_branching() {
    let (mut editor, device) = fixture();
    let old = bank();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: old.clone(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::default(),
            },
        ))
        .unwrap();
    let removed = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: old
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), removed);
    let fresh = bank_at(removed.next_id);
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: fresh.clone(),
            },
        ))
        .unwrap();
    let next = editor.project().snapshot().next_id;
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().next_id, next);
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: fresh.clone()
                }
            ))
            .is_err()
    );
    assert!(editor.redo());
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &fresh
    );
    let mut invalid = editor.project().snapshot();
    invalid.next_id = fresh.sources()[0].id.value();
    assert!(Project::from_snapshot(invalid).is_err());
}

#[test]
fn duplicating_a_slot_reserves_new_ids_and_copies_only_its_assignments() {
    let (mut editor, device) = fixture();
    let first = editor.project().next_identity();
    let original = bank_at(first);
    let id = original.sources()[1].id;
    let inbound = ModulationDestination::Modulator {
        source: id,
        module_type: original.sources()[1].state.type_id(),
        parameter: ParameterId::from_static(1),
    };
    let mut routes = original.routes().to_vec();
    routes.push(route(first + 4, first + 1, inbound));
    let original = DeviceModulation::new(original.sources().to_vec(), routes).unwrap();
    let replace = |modulation| {
        Command::from(crate::DeviceCommand::ReplaceDeviceModulation { device, modulation })
    };
    editor.execute(replace(original.clone())).unwrap();
    let next = editor.project().next_identity();
    let copy = original.duplicate_source(id, next).unwrap();
    let new_source = copy.sources()[2].id;
    assert_eq!(new_source.value(), next);
    assert_eq!(copy.sources()[..2], *original.sources());
    assert!(!copy.sources()[2].enabled);
    assert_eq!(copy.sources()[2].state, original.sources()[1].state);
    assert_eq!(copy.routes()[..3], *original.routes());
    assert_eq!(
        copy.routes()[3],
        DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: new_source,
            ..original.routes()[0]
        }
    );
    assert_eq!(
        copy.routes()[4],
        DeviceModulationRoute {
            id: ModulationRouteId::new(next + 2).unwrap(),
            destination: ModulationDestination::Modulator {
                source: new_source,
                module_type: original.sources()[1].state.type_id(),
                parameter: ParameterId::from_static(1),
            },
            ..original.routes()[2]
        }
    );

    editor.execute(replace(copy.clone())).unwrap();
    let restored = |editor: &Editor| {
        editor
            .project()
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    assert_eq!(restored(&editor), copy);
    assert!(editor.undo());
    assert_eq!(restored(&editor), original);
    assert!(editor.redo());
    assert_eq!(restored(&editor), copy);
    assert!(original.duplicate_source(new_source, next).is_err());
    assert!(original.duplicate_source(id, u64::MAX).is_err());
    let full = DeviceModulation::new(
        (1..=MAX_MODULATORS_PER_DEVICE as u64).map(source).collect(),
        vec![],
    )
    .unwrap();
    assert!(full.duplicate_source(full.sources()[0].id, 100).is_err());
}

#[test]
fn modulator_slots_retain_their_historical_envelope_limit() {
    use hex_lattice_contract::{MAX_VST3_DEVICE_STATE_BYTES, VST3_DEVICE_TYPE_ID};
    let mut slot = source(1);
    for size in [MAX_VST3_DEVICE_STATE_BYTES, MAX_VST3_DEVICE_STATE_BYTES + 1] {
        slot.state = NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![3; size]).unwrap();
        assert_eq!(
            DeviceModulation::new(vec![slot.clone()], vec![]).is_ok(),
            size == MAX_VST3_DEVICE_STATE_BYTES
        );
    }
}

#[test]
fn removing_a_slot_modulator_removes_all_its_mappings_in_one_undoable_edit() {
    let (mut editor, device) = fixture();
    let dest = ModulationDestination::Device {
        device_type: crate::TEST_INSTRUMENT_TYPE_ID,
        target: DeviceAutomationTarget::HostOutputGain,
        vst3_class: None,
    };
    let s1 = ModulationSourceId::new(2).unwrap();
    let s2 = ModulationSourceId::new(3).unwrap();
    let cross_dest = ModulationDestination::Modulator {
        source: s1,
        module_type: DeviceTypeId::from_static("test.modulator"),
        parameter: ParameterId::from_static(1),
    };
    let initial = DeviceModulation::new(
        vec![source(2), source(3)],
        vec![
            route(4, 2, dest),       // outgoing from s1
            route(5, 3, cross_dest), // incoming to s1
            route(6, 3, dest),       // unrelated route on s2
        ],
    )
    .unwrap();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: initial.clone(),
            },
        ))
        .unwrap();

    let after_remove = initial.remove_source(s1).unwrap();
    assert_eq!(after_remove.sources().len(), 1);
    assert_eq!(after_remove.sources()[0].id, s2);
    assert_eq!(after_remove.routes().len(), 1);
    assert_eq!(after_remove.routes()[0].id.value(), 6);
    assert!(after_remove.remove_source(s1).is_err());

    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: after_remove.clone(),
            },
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &after_remove
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &initial
    );
    assert!(editor.redo());
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &after_remove
    );
}

#[test]
fn daw_wide_peer_device_and_mixer_routes_validate_reject_cycles_and_prune_on_delete() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("expected track a");
    };
    let Created::Track(track_b) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("expected track b");
    };
    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "reverb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let effect_type = DeviceTypeId::from_static("hex.utility");
    let effect_state = NativeDeviceState::new(effect_type, 1, vec![0; 4]).unwrap();
    let Created::Device(dev_a) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: effect_state.clone(),
        }))
        .unwrap()
    else {
        panic!("expected dev_a");
    };
    let Created::Device(dev_b) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: track_b,
            before: None,
            state: effect_state,
        }))
        .unwrap()
    else {
        panic!("expected dev_b");
    };

    // Valid PeerDevice (dev_a -> dev_b) and all 6 Mixer targets.
    let next = editor.project().next_identity();
    let s_a = source(next);
    let peer_route = route(
        next + 1,
        next,
        ModulationDestination::PeerDevice {
            device: dev_b,
            device_type: effect_type,
            target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
            vst3_class: None,
        },
    );
    let mixer_routes = [
        route(
            next + 2,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::TrackGain(track_b)),
        ),
        route(
            next + 3,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::TrackPan(track_b)),
        ),
        route(
            next + 4,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::TrackSend {
                track: track_a,
                return_track: ret_a,
            }),
        ),
        route(
            next + 5,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::ReturnGain(ret_a)),
        ),
        route(
            next + 6,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::ReturnPan(ret_a)),
        ),
        route(
            next + 7,
            next,
            ModulationDestination::Mixer(MixerModulationTarget::MainGain),
        ),
    ];
    let mut all_routes = vec![peer_route];
    all_routes.extend(mixer_routes);
    let mod_a = DeviceModulation::new(vec![s_a], all_routes).unwrap();
    editor
        .execute(Command::from(
            crate::DeviceCommand::ReplaceDeviceModulation {
                device: dev_a,
                modulation: mod_a.clone(),
            },
        ))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        7
    );

    // Self-targeting PeerDevice must fail.
    let bad_next = editor.project().next_identity();
    let self_peer = DeviceModulation::new(
        vec![source(bad_next)],
        vec![route(
            bad_next + 1,
            bad_next,
            ModulationDestination::PeerDevice {
                device: dev_b,
                device_type: effect_type,
                target: DeviceAutomationTarget::HostOutputGain,
                vst3_class: None,
            },
        )],
    )
    .unwrap();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device: dev_b,
                    modulation: self_peer,
                },
            ))
            .is_err()
    );

    // Cross-device cycle (dev_b -> dev_a while dev_a -> dev_b is enabled) must fail.
    let cyc_next = editor.project().next_identity();
    let cycle_mod = DeviceModulation::new(
        vec![source(cyc_next)],
        vec![route(
            cyc_next + 1,
            cyc_next,
            ModulationDestination::PeerDevice {
                device: dev_a,
                device_type: effect_type,
                target: DeviceAutomationTarget::HostOutputGain,
                vst3_class: None,
            },
        )],
    )
    .unwrap();
    assert!(
        editor
            .execute(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation {
                    device: dev_b,
                    modulation: cycle_mod,
                },
            ))
            .is_err()
    );

    // Removing dev_b prunes only the PeerDevice route targeting dev_b, and Undo restores it.
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveDevice(dev_b)))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        6
    );
    assert!(editor.undo());
    assert_eq!(editor.project().device(dev_a).unwrap().modulation(), &mod_a);

    // Removing ret_a prunes TrackSend, ReturnGain, and ReturnPan (3 routes), leaving 4.
    editor
        .execute(Command::from(crate::TrackCommand::RemoveReturnTrack(ret_a)))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        4
    );
    assert!(editor.undo());
    assert_eq!(editor.project().device(dev_a).unwrap().modulation(), &mod_a);

    // Removing track_b prunes PeerDevice(dev_b), TrackGain(track_b), TrackPan(track_b) (3 routes).
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTracks(vec![
            track_b,
        ])))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        4
    );
    assert!(editor.undo());
    assert_eq!(editor.project().device(dev_a).unwrap().modulation(), &mod_a);
}

fn audio_slot(editor: &Editor, input: TrackId) -> Modulator {
    Modulator {
        input_track: Some(input),
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.audio-rate"),
            1,
            vec![],
        )
        .unwrap(),
        ..source(editor.project().next_identity())
    }
}
fn assign_audio_source(
    editor: &mut Editor,
    device: DeviceId,
    slot: Modulator,
) -> Result<Created, Invalid> {
    editor.execute(Command::from(
        crate::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(vec![slot], vec![])?,
        },
    ))
}
fn audio_destination(editor: &mut Editor) -> (TrackId, DeviceId) {
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "track".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (track, device)
}

#[test]
fn routed_audio_sources_reject_cycles_and_clear_only_missing_tracks_with_history() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let (a, fx) = audio_destination(&mut editor);
    let (b, other) = audio_destination(&mut editor);
    let slot = audio_slot(&editor, b);
    assign_audio_source(&mut editor, fx, slot.clone()).unwrap();
    let valid = editor.project().clone();
    assert!(valid.sidechains().is_empty());
    for input in [a, b, TrackId(99999)] {
        let invalid = audio_slot(&editor, input);
        assert!(
            assign_audio_source(&mut editor, other, invalid).is_err(),
            "accepted {input:?}"
        );
        assert_eq!(editor.project(), &valid);
    }
    let mut invalid = source(editor.project().next_identity());
    invalid.input_track = Some(a);
    assert!(assign_audio_source(&mut editor, other, invalid).is_err());
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTrack(b)))
        .unwrap();
    let read =
        |editor: &Editor| editor.project().device(fx).unwrap().modulation().sources()[0].clone();
    assert_eq!(
        read(&editor),
        Modulator {
            input_track: None,
            ..slot.clone()
        }
    );
    assert!(editor.undo());
    assert_eq!(read(&editor), slot);
    assert!(editor.redo());
    assert_eq!(read(&editor).input_track, None);
}

#[test]
fn routed_audio_slot_copies_keep_local_references_and_remap_tracks_pasted_together() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let (a, fx) = audio_destination(&mut editor);
    let (b, other) = audio_destination(&mut editor);
    let slot = audio_slot(&editor, a);
    assign_audio_source(&mut editor, other, slot.clone()).unwrap();
    let project = editor.project();
    let bank = project.device(other).unwrap().modulation();
    let copy = bank
        .duplicate_source(slot.id, project.next_identity())
        .unwrap();
    assert_eq!(copy.sources()[1].input_track, Some(a));
    assert_eq!(
        project.eligible_modulation_input_tracks(fx).unwrap(),
        Vec::<TrackId>::new()
    );
    assert_eq!(
        project.eligible_modulation_input_tracks(other).unwrap(),
        vec![a]
    );
    let portable = crate::device_unit_template::relative_modulation(bank).unwrap();
    assert_eq!(portable.sources()[0].input_track, None);
    for ids in [vec![b], vec![a, b]] {
        let tracks = crate::TrackSelectionIds::new(&ids).unwrap();
        let Created::Tracks { first, last } = editor
            .execute(Command::from(crate::TrackCommand::DuplicateTracks {
                tracks,
                without_clips: true,
            }))
            .unwrap()
        else {
            panic!("copied tracks")
        };
        let bank = editor.project().track(last).unwrap().devices()[0].modulation();
        assert_eq!(
            bank.sources()[0].input_track,
            Some(if ids.len() == 2 { first } else { a })
        );
        assert!(editor.undo());
    }
}

#[test]
fn routed_audio_track_binding_is_local_to_effects_and_project_projections() {
    let (mut editor, main) = fixture();
    let Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "control".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(instrument) = editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let slot = audio_slot(&editor, track);
    assert!(assign_audio_source(&mut editor, instrument, slot.clone()).is_err());
    assign_audio_source(&mut editor, main, slot).unwrap();
    let mut snapshot = editor.project().snapshot();
    assert_eq!(
        snapshot.main_devices[0].modulation.sources()[0].input_track,
        Some(track)
    );
    snapshot.tracks.clear();
    snapshot.retain_modulation_after_projection();
    assert_eq!(
        snapshot.main_devices[0].modulation.sources()[0].input_track,
        None
    );
    assert_eq!(editor.project().audio_modulation_inputs().count(), 1);
}
