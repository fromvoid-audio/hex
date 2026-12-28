//! Canonical ownership/value validation and exact input preparation charges.
use super::*;
use hex_devices::utility::{UTILITY_DEFINITION, parameter};
use hex_lattice_contract::{HostGain, NativeDeviceMetadata, ParameterKind, ParameterValue};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Command, Created, DeviceId, Editor, Project,
};

fn fixture() -> (Editor, hex_project::TrackId, DeviceId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (editor, track, device)
}

#[test]
fn older_effect_settings_prepare_the_same_automation_inputs_as_current_settings() {
    use hex_devices::kiln::{KILN_DEFINITION, KILN_TYPE_ID};

    let (mut editor, track, device) = fixture();
    // Kiln v1 stored 42 controls, before the three band mutes were added.
    let mut bytes = KILN_DEFINITION.default_state().unwrap().payload()[..42 * 4].to_vec();
    bytes[8..12].copy_from_slice(&7_f32.to_le_bytes());
    let saved = NativeDeviceState::new(KILN_TYPE_ID, 1, bytes).unwrap();
    let replace =
        |state| Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state });
    editor.execute(replace(saved.clone())).unwrap();
    let project = editor.project();
    let targets = global_native_parameter_targets(project).unwrap();
    let drive = ParameterId::from_static(3);
    let input =
        native_parameter_input_target(project, device, DeviceAutomationTarget::Parameter(drive))
            .unwrap();
    assert!(targets.contains(&input));
    assert_eq!(
        armed_track_native_parameter_targets(project, &[track]).unwrap(),
        targets
    );
    assert_eq!(
        effect_chain_targets(
            project,
            project.tracks()[0].devices(),
            ProcessorChainOwner::Track(track.value())
        )
        .unwrap(),
        targets
    );
    let revision = crate::PreparedRevision::prepare_with_armed_automation_tracks(
        project,
        &Default::default(),
        std::sync::Arc::new(crate::SineTable::new()),
        None,
        &Default::default(),
        &[track],
    )
    .unwrap();
    assert!(revision.supports_native_parameter_input(input));
    assert!(
        build_live_parameter_preview_batch(
            project,
            Some(&revision),
            device,
            &[(drive, ParameterValue::Float(5.))]
        )
        .unwrap()
        .is_some()
    );
    assert_eq!(project.device(device).unwrap().state(), &saved);

    editor
        .execute(replace(KILN_DEFINITION.migrate_state(&saved).unwrap()))
        .unwrap();
    assert_eq!(
        global_native_parameter_targets(editor.project()).unwrap(),
        targets
    );
}

#[test]
fn older_effect_settings_must_pass_the_device_migration() {
    let (mut editor, _, device) = fixture();
    let state = NativeDeviceState::new(hex_devices::kiln::KILN_TYPE_ID, 1, vec![0; 4]).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    assert!(global_native_parameter_targets(editor.project()).is_err());
}

#[test]
fn global_record_prepares_rattle_drive_after_more_than_4096_other_targets() {
    let (mut editor, track, _) = fixture();
    // The sampler's compatible saved state must not prevent arming other tracks.
    let Created::Track(midi) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("midi track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: midi,
                state: hex_devices::sampler::state::empty_state().unwrap(),
            },
        ))
        .unwrap();
    // Fill four chains with 17 controls per utility, leaving the final
    // slot for Drive. Insert as batches so fixture setup stays cheap.
    let mut owner = track;
    for chain in 0..4 {
        if chain > 0 {
            let Created::Track(next) = editor
                .execute(
                    hex_project::TrackCommand::AddTrack {
                        name: format!("chain {chain}"),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("track")
            };
            owner = next;
        }
        let commands = (0..62)
            .map(|_| {
                hex_project::DeviceCommand::InsertDevice {
                    track: owner,
                    before: None,
                    state: UTILITY_DEFINITION.default_state().unwrap(),
                }
                .into()
            })
            .collect();
        editor
            .execute_many_prepared(commands, |_, _| Ok::<_, hex_project::Invalid>(()))
            .unwrap();
    }
    let Created::Device(rattle) = editor
        .execute(
            hex_project::DeviceCommand::InsertDevice {
                track: owner,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.rattle"))
                    .unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("rattle")
    };
    let project = editor.project();
    let targets = global_native_parameter_targets(project).unwrap();
    for target in &targets {
        assert_eq!(
            native_parameter_input_target(project, target.device(), target.target()).unwrap(),
            *target
        );
    }
    let drive = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let input = native_parameter_input_target(project, rattle, drive).unwrap();
    assert!(targets.iter().skip(4096).any(|target| *target == input));
    quote_with_inputs_and_external(project.device(rattle).unwrap(), None, &targets).unwrap();
    let program = prepare_with_registry_inputs_and_external(
        project.device(rattle).unwrap(),
        &hex_devices::native_registry().unwrap(),
        None,
        &targets,
    )
    .unwrap();
    assert!(program.supports_transient_input(drive));
}

#[test]
fn external_reading_union_keeps_live_arm_and_distinct_provider_and_host_slots() {
    let (editor, _, device) = fixture();
    let target = |target| native_parameter_input_target(editor.project(), device, target).unwrap();
    let gain = target(DeviceAutomationTarget::Parameter(parameter::GAIN));
    let mute = target(DeviceAutomationTarget::Parameter(parameter::MUTE));
    let host = target(DeviceAutomationTarget::HostOutputGain);
    let registry = hex_devices::native_registry().unwrap();
    let current = editor.project().device(device).unwrap();
    let program = prepare_with_registry_inputs_and_external(
        current,
        &registry,
        Some(gain),
        &[gain, mute, host],
    )
    .unwrap();
    assert_eq!(program.input_target(), Some(gain.target()));
    assert!(program.parameter_ids().contains(&parameter::GAIN));
    assert!(program.parameter_ids().contains(&parameter::MUTE));
    assert_eq!(program.parameter_ids().len(), 2);
    assert!(program.has_host_target(DeviceAutomationTarget::HostOutputGain));
    assert!(
        program.storage_vectors().2.is_empty(),
        "external targets do not add authored points"
    );
    let quote = quote_with_inputs_and_external(current, Some(gain), &[gain, mute, host]).unwrap();
    assert!(quote >= program.storage_bytes().unwrap());
    let live_only = prepare_with_registry_and_input(current, &registry, Some(gain)).unwrap();
    let growth =
        input_and_external_growth_overlap(current, Some(gain), &[gain, mute, host]).unwrap();
    assert!(
        growth >= live_only.storage_bytes().unwrap(),
        "old reading vectors coexist during growth"
    );
    assert!(
        prepare_with_registry_inputs_and_external(current, &registry, None, &[gain, gain]).is_err()
    );
    assert!(quote_with_inputs_and_external(current, None, &[gain, gain]).is_err());
    let over_limit = vec![gain; prepare::MAX_DEVICE_TARGETS + 1];
    assert!(
        prepare_with_registry_inputs_and_external(current, &registry, None, &over_limit).is_err()
    );
    assert_eq!(
        quote_with_inputs_and_external(current, None, &over_limit),
        Err(crate::AudioStorageError::Capacity)
    );
}

#[test]
fn ordinary_factory_prepares_external_provider_union_with_live_arm() {
    let (editor, _, device) = fixture();
    let target = |target| native_parameter_input_target(editor.project(), device, target).unwrap();
    let gain = target(DeviceAutomationTarget::Parameter(parameter::GAIN));
    let mute = target(DeviceAutomationTarget::Parameter(parameter::MUTE));
    let host = target(DeviceAutomationTarget::HostOutputGain);
    let registry = hex_devices::native_registry().unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    let media = std::collections::BTreeMap::new();
    let (compiled, _) = crate::compile::project_with_source_bank(
        editor.project(),
        crate::compile::SourceBank::Resident(&media),
        crate::compile::CompileOptions {
            sine_table: Some(std::sync::Arc::new(crate::SineTable::new())),
            native_input: Some(gain),
            external_inputs: &[mute, host],
            ..crate::compile::CompileOptions::new(&registry, &instruments)
        },
    )
    .unwrap();
    let prepared = &compiled.tracks()[0].device_chain;
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].automation.input_target(), Some(gain.target()));
    assert!(
        prepared[0]
            .automation
            .parameter_ids()
            .contains(&parameter::GAIN)
    );
    assert!(
        prepared[0]
            .automation
            .parameter_ids()
            .contains(&parameter::MUTE)
    );
    assert!(
        prepared[0]
            .automation
            .has_host_target(DeviceAutomationTarget::HostOutputGain)
    );
    let chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared.to_vec()).unwrap();
    assert_eq!(
        chain.len(),
        1,
        "the actual factory admits the complete provider union"
    );
}
/// Live playback readies every parameter of a device, however many it has.
#[test]
fn an_eq_with_every_node_prepares_all_of_its_live_parameters() {
    use hex_devices::eq::{EqState, MAX_NODES, Node, NodeId};
    let mut eq = EqState::default();
    for id in 1..=MAX_NODES as u64 {
        eq.add(Node::new(NodeId::new(id).unwrap(), 1_000.0, 3.0, 0).unwrap())
            .unwrap();
    }
    let (mut editor, _, device) = fixture();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: eq.encode().unwrap(),
            },
        ))
        .unwrap();
    let targets = global_native_parameter_targets(editor.project()).unwrap();
    let parameters = targets
        .iter()
        .filter(|target| matches!(target.target(), DeviceAutomationTarget::Parameter(_)))
        .count();
    let registry = hex_devices::native_registry().unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    let media = std::collections::BTreeMap::new();
    let program = prepare_with_registry_inputs_and_external(
        editor.project().device(device).unwrap(),
        &registry,
        None,
        &targets,
    )
    .unwrap();
    assert_eq!(program.parameter_ids().len(), parameters);
    crate::compile::project_with_source_bank(
        editor.project(),
        crate::compile::SourceBank::Resident(&media),
        crate::compile::CompileOptions {
            sine_table: Some(std::sync::Arc::new(crate::SineTable::new())),
            external_inputs: &targets,
            ..crate::compile::CompileOptions::new(&registry, &instruments)
        },
    )
    .unwrap();
}

#[test]
fn canonical_input_target_resolves_each_effect_owner_and_exact_current_value_domains() {
    let (mut editor, track, device) = fixture();
    let target = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
    )
    .unwrap();
    assert_eq!(target.device(), device);
    assert_eq!(
        target.identity(),
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(track.value()), device.value())
            .unwrap()
    );
    assert_eq!(target.device_type(), UTILITY_DEFINITION.type_id());
    let Created::ReturnTrack(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    let Created::Device(return_device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let Created::Device(main_device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    for (device, owner) in [
        (return_device, ProcessorChainOwner::Return(bus.value())),
        (main_device, ProcessorChainOwner::Main),
    ] {
        let target = native_parameter_input_target(
            editor.project(),
            device,
            DeviceAutomationTarget::HostOutputGain,
        )
        .unwrap();
        assert_eq!(
            target.identity(),
            ProcessorInstanceIdentity::new(owner, device.value()).unwrap()
        );
        let value = NativeTransientValue::HostOutputGain(HostGain::from_millidb(-6_001).unwrap());
        assert_eq!(target.validate_set(editor.project(), value).unwrap(), value);
        assert!(
            target
                .validate_set(
                    editor.project(),
                    NativeTransientValue::HostInputGain(HostGain::ZERO)
                )
                .is_err()
        );
    }
    for descriptor in UTILITY_DEFINITION.descriptors() {
        let target = native_parameter_input_target(
            editor.project(),
            device,
            DeviceAutomationTarget::Parameter(descriptor.id),
        )
        .unwrap();
        let set = |value| NativeTransientValue::Parameter {
            id: descriptor.id,
            value,
        };
        assert_eq!(
            target
                .validate_set(editor.project(), set(descriptor.default))
                .unwrap(),
            set(descriptor.default)
        );
        match descriptor.kind {
            ParameterKind::Float { min, max, .. } => {
                for value in [min, max] {
                    assert!(
                        target
                            .validate_set(editor.project(), set(ParameterValue::Float(value)))
                            .is_ok()
                    );
                }
                for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                    assert!(
                        target
                            .validate_set(editor.project(), set(ParameterValue::Float(value)))
                            .is_err()
                    );
                }
                assert!(
                    target
                        .validate_set(editor.project(), set(ParameterValue::Bool(true)))
                        .is_err()
                );
            }
            ParameterKind::Bool => {
                for value in [false, true] {
                    assert!(
                        target
                            .validate_set(editor.project(), set(ParameterValue::Bool(value)))
                            .is_ok()
                    );
                }
                assert!(
                    target
                        .validate_set(editor.project(), set(ParameterValue::Float(1.0)))
                        .is_err()
                );
            }
            ParameterKind::Choice { labels } => {
                assert!(
                    target
                        .validate_set(
                            editor.project(),
                            set(ParameterValue::Choice(
                                u32::try_from(labels.len() - 1).unwrap()
                            ))
                        )
                        .is_ok()
                );
                assert!(
                    target
                        .validate_set(
                            editor.project(),
                            set(ParameterValue::Choice(u32::try_from(labels.len()).unwrap()))
                        )
                        .is_err()
                );
            }
        }
    }
    let before = editor.project().snapshot();
    assert!(
        target
            .validate_set(
                editor.project(),
                NativeTransientValue::Parameter {
                    id: parameter::MUTE,
                    value: ParameterValue::Bool(true)
                }
            )
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
        .unwrap();
    assert!(
        target
            .validate_set(
                editor.project(),
                NativeTransientValue::Parameter {
                    id: parameter::GAIN,
                    value: ParameterValue::Float(1.0)
                }
            )
            .is_err()
    );
}

#[test]
fn native_input_refuses_unsupported_foreign_and_source_owners() {
    let (mut editor, track, _) = fixture();
    for state in [
        hex_devices::limiter::DEFINITION.default_state().unwrap(),
        NativeDeviceState::new(DeviceTypeId::from_static("test.foreign"), 1, vec![]).unwrap(),
    ] {
        let unsupported = state.type_id() == hex_devices::limiter::TYPE_ID;
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("device")
        };
        assert!(
            native_parameter_input_target(
                editor.project(),
                device,
                DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(
                    13
                ))
            )
            .is_err()
        );
        // Implemented host gain staging is independent of provider scalar support.
        assert_eq!(
            native_parameter_input_target(
                editor.project(),
                device,
                DeviceAutomationTarget::HostInputGain
            )
            .is_ok(),
            unsupported
        );
    }
    let Created::NativeSource(source) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "shared".into(),
                devices: vec![
                    hex_project::test_instrument_state().unwrap(),
                    UTILITY_DEFINITION.default_state().unwrap(),
                ],
                instrument_index: 0,
            },
        ))
        .unwrap()
    else {
        panic!("source")
    };
    let native = editor.project().native_source(source).unwrap();
    let effect = native
        .devices()
        .find(|device| device.state().type_id() == UTILITY_DEFINITION.type_id())
        .unwrap()
        .id();
    let before = editor.project().snapshot();
    for device in [effect, native.instrument().id()] {
        for target in [
            DeviceAutomationTarget::Parameter(parameter::GAIN),
            DeviceAutomationTarget::HostOutputGain,
        ] {
            assert!(native_parameter_input_target(editor.project(), device, target).is_err());
        }
    }
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn input_quote_preparation_share_reading_slot_growth_and_host_only_laws() {
    let (mut editor, _, device) = fixture();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: parameter::GAIN,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.5).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let registry = hex_devices::native_registry().unwrap();
    let missing = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(parameter::MUTE),
    )
    .unwrap();
    let current = editor.project().device(device).unwrap();
    let baseline = prepare_with_registry(current, &registry).unwrap();
    assert_eq!(quote(current).unwrap(), baseline.storage_bytes().unwrap());
    assert_eq!(
        input_construction_growth_overlap(current, Some(missing)).unwrap(),
        baseline
            .provider_input_growth_overlap_bytes(parameter::MUTE)
            .unwrap()
    );
    let armed = prepare_with_registry_and_input(current, &registry, Some(missing)).unwrap();
    assert_eq!(
        quote_with_input(current, Some(missing)).unwrap(),
        armed.storage_bytes().unwrap()
    );
    assert_eq!(armed.parameter_ids(), &[parameter::GAIN, parameter::MUTE]);
    assert_eq!(armed.storage_vectors().2, baseline.storage_vectors().2);
    let existing = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
    )
    .unwrap();
    assert_eq!(
        quote_with_input(current, Some(existing)).unwrap(),
        quote(current).unwrap()
    );
    assert_eq!(
        input_construction_growth_overlap(current, Some(existing)).unwrap(),
        0
    );
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target: existing.target(),
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();
    let current = editor.project().device(device).unwrap();
    let armed = prepare_with_registry_and_input(current, &registry, Some(existing)).unwrap();
    assert_eq!(
        armed.storage_vectors().2.len(),
        0,
        "retained overridden points are not duplicated into runtime fallback"
    );
    assert_eq!(armed.parameter_ids(), &[parameter::GAIN]);
    assert_eq!(
        quote_with_input(current, Some(existing)).unwrap(),
        armed.storage_bytes().unwrap()
    );
    let host = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::HostInputGain,
    )
    .unwrap();
    let armed = prepare_with_registry_and_input(current, &registry, Some(host)).unwrap();
    assert_eq!(armed.parameter_ids(), &[parameter::GAIN]);
    assert_eq!(armed.input_target(), Some(host.target()));
    assert_eq!(
        armed.storage_bytes(),
        Some(quote_with_input(current, Some(host)).unwrap())
    );
    assert!(
        input_construction_growth_overlap(current, Some(host)).unwrap()
            >= armed.storage_bytes().unwrap()
    );
}

#[test]
fn read_selection_changes_values_without_removing_retained_native_or_host_eligibility() {
    use hex_lattice::{NativeInstrumentClock, NativeParameterAutomation};
    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(0)
        }
        fn arrangement_beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(0)
        }
    }
    let (mut editor, _, device) = fixture();
    let targets = [
        DeviceAutomationTarget::Parameter(parameter::GAIN),
        DeviceAutomationTarget::HostInputGain,
    ];
    for target in targets {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target,
                    points: vec![AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.8).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
    }
    let saved = editor.project().device(device).unwrap().state().clone();
    let authored = prepare(editor.project().device(device).unwrap()).unwrap();
    let descriptor = authored.descriptor(parameter::GAIN);
    assert!(
        authored
            .block(Some(&Clock), 1)
            .value_at(parameter::GAIN, 0)
            .is_some()
    );
    for selection in [
        AutomationReadSelection::Base,
        AutomationReadSelection::Authored,
    ] {
        for target in targets {
            editor
                .execute(Command::from(
                    hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                        device,
                        target,
                        selection,
                    },
                ))
                .unwrap();
        }
        let current = editor.project().device(device).unwrap();
        let program = prepare(current).unwrap();
        assert_eq!(program.parameter_ids(), authored.parameter_ids());
        assert_eq!(program.descriptor(parameter::GAIN), descriptor);
        assert!(program.has_host_target(DeviceAutomationTarget::HostInputGain));
        assert_eq!(program.input_target(), None);
        assert_eq!(program.storage_bytes(), Some(quote(current).unwrap()));
        assert_eq!(current.state(), &saved);
        let values = program.block(Some(&Clock), 1);
        assert_eq!(
            values.value_at(parameter::GAIN, 0).is_some(),
            selection == AutomationReadSelection::Authored
        );
        assert_eq!(
            values
                .host_gain_at(DeviceAutomationTarget::HostInputGain, 0)
                .is_some(),
            selection == AutomationReadSelection::Authored
        );
        assert_eq!(
            program.storage_vectors().2.len(),
            if selection == AutomationReadSelection::Base {
                0
            } else {
                2
            }
        );
        assert!(
            current
                .automation()
                .iter()
                .all(|lane| lane.points.len() == 1)
        );
    }
}
#[test]
fn unread_slots_are_quoted_before_base_live_and_external_union_preparation() {
    let (mut editor, _, device) = fixture();
    let target = DeviceAutomationTarget::Parameter(parameter::GAIN);
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.7).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target,
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();
    let input = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(parameter::WIDTH),
    )
    .unwrap();
    let retained = native_parameter_input_target(editor.project(), device, target).unwrap();
    let host = native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    let current = editor.project().device(device).unwrap();
    let registry = hex_devices::native_registry().unwrap();
    let plain = prepare(current).unwrap();
    assert_eq!(plain.parameter_ids(), &[parameter::GAIN]);
    assert_eq!(quote(current).unwrap(), plain.storage_bytes().unwrap());
    let external = [retained, input, host];
    let program =
        prepare_with_registry_inputs_and_external(current, &registry, Some(input), &external)
            .unwrap();
    assert_eq!(
        program.parameter_ids(),
        &[parameter::GAIN, parameter::WIDTH]
    );
    assert!(program.storage_vectors().2.is_empty());
    assert_eq!(program.input_target(), Some(input.target()));
    assert_eq!(
        quote_with_inputs_and_external(current, Some(input), &external).unwrap(),
        program.storage_bytes().unwrap()
    );
    assert!(
        input_and_external_growth_overlap(current, Some(input), &external).unwrap()
            >= plain.storage_bytes().unwrap()
    );
}
