use crate::audio_preparation::*;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
#[test]
fn serial_parent_power_reaches_prepared_flags_and_matrices_without_mutating_authored_state() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "chain".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let definition = &hex_devices::utility::UTILITY_DEFINITION;
    let state = definition
        .patch_parameter(
            &definition.default_state().unwrap(),
            hex_devices::utility::parameter::GAIN,
            ParameterValue::Float(2.0),
        )
        .unwrap();
    for _ in 0..3 {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state.clone(),
            }))
            .unwrap();
    }
    let mut snapshot = editor.project().snapshot();
    snapshot.tracks[0].devices[1].parent = Some(snapshot.tracks[0].devices[0].id);
    snapshot.tracks[0].devices[0].bypassed = true;
    let project = Project::from_snapshot(snapshot).unwrap();
    let authored = project.snapshot();
    let devices = project.track(track).unwrap().devices();
    let mut custody = super::ChainCustody::default();
    let prepared = custody.prepare(devices, track, 48_000).unwrap();
    assert_eq!(
        prepared.iter().map(|d| d.bypassed).collect::<Vec<_>>(),
        [true, true, false]
    );
    // Bypassed stages retain their authored matrix so live bypass handoffs can
    // crossfade dry <-> wet, while settled bypassed processing passes dry audio.
    assert_eq!(prepared[0].matrix, prepared[2].matrix);
    assert_eq!(prepared[1].matrix, prepared[2].matrix);
    assert_ne!(prepared[2].matrix, hex_lattice::StereoMatrix::identity());
    let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared.to_vec()).unwrap();
    let mut frames = [[0.25_f32, -0.5_f32]; 4];
    chain.begin_block();
    chain.process_block(&mut frames).unwrap();
    chain.commit_block();
    assert_eq!(frames, [[0.5, -1.0]; 4]);
    assert_eq!(
        prepared.iter().map(|d| d.device_id).collect::<Vec<_>>(),
        devices.iter().map(|d| d.id().value()).collect::<Vec<_>>()
    );
    assert!(!devices[1].bypassed());
    assert_eq!(project.snapshot(), authored);
    custody.bytes(&prepared).unwrap();
}
#[test]
fn reverb_feedback_live_input_uses_scoped_closed_factory_and_tail_quote() {
    use hex_devices::reverb::{REVERB_DEFINITION as D, parameter as p};
    use hex_lattice_contract::DeviceAutomationTarget;
    let (project, _) = crate::audio_preparation::tests::fixture(2);
    let mut snapshot = project.snapshot();
    let id = snapshot.next_id;
    snapshot.next_id += 1;
    snapshot.tracks[0]
        .devices
        .push(hex_project::DeviceSnapshot {
            modulation: Default::default(),
            parent: None,
            id,
            bypassed: false,
            comparison: None,
            automation: vec![],
            state: D.default_state().unwrap(),
        });
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = &project.tracks()[0];
    let device = &track.devices()[0];
    let registry = hex_devices::native_registry().unwrap();
    for target in [None, Some(p::DECAY), Some(p::FREEZE), Some(p::SMOOTH)] {
        let input = target.map(|parameter| {
            crate::device_automation::native_parameter_input_target(
                &project,
                device.id(),
                DeviceAutomationTarget::Parameter(parameter),
            )
            .unwrap()
        });
        let mut custody = super::ChainCustody::default();
        let (quoted, overlap) = custody
            .quote_with_input(track.devices(), project.sample_rate(), input)
            .unwrap();
        let chain = custody
            .prepare_with_effects_and_input(
                track.devices(),
                hex_lattice::ProcessorChainOwner::Track(track.id().value()),
                project.sample_rate(),
                Some(&registry),
                input,
                None,
            )
            .unwrap();
        assert!(custody.bytes(&chain).unwrap() <= quoted);
        assert!(custody.construction_overlap() <= overlap);
        let factory = chain[0].definition.as_ref().unwrap();
        assert_eq!(
            factory.supports_parameter_automation(p::DECAY),
            target == Some(p::DECAY)
        );
        assert_eq!(
            factory.supports_parameter_automation(p::FREEZE),
            target == Some(p::FREEZE)
        );
        assert_eq!(
            factory.supports_parameter_automation(p::SMOOTH),
            target == Some(p::SMOOTH)
        );
        assert_eq!(
            factory.output_tail(),
            if target == Some(p::FREEZE) {
                hex_lattice::OutputTail::Unbounded
            } else {
                hex_lattice::OutputTail::Finite {
                    max_tail_frames: u64::from(project.sample_rate())
                        * (if target == Some(p::DECAY) { 181 } else { 8 })
                        + u64::from(project.sample_rate()).div_ceil(10),
                }
            }
        );
    }
}
#[test]
fn armed_utility_provider_and_host_use_quoted_existing_chain_custody_without_points() {
    use hex_lattice_contract::DeviceAutomationTarget;
    let (project, _) = crate::audio_preparation::tests::fixture(2);
    let mut snapshot = project.snapshot();
    let id = snapshot.next_id;
    snapshot.next_id += 1;
    snapshot.tracks[0]
        .devices
        .push(hex_project::DeviceSnapshot {
            modulation: Default::default(),
            parent: None,
            id,
            bypassed: false,
            comparison: None,
            automation: Vec::new(),
            state: hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
        });
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = &project.tracks()[0];
    let device = &track.devices()[0];
    let registry = hex_devices::native_registry().unwrap();
    for target in [
        DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN),
        DeviceAutomationTarget::HostInputGain,
    ] {
        let input =
            crate::device_automation::native_parameter_input_target(&project, device.id(), target)
                .unwrap();
        let mut custody = super::ChainCustody::default();
        let (quoted, overlap) = custody
            .quote_with_input(track.devices(), project.sample_rate(), Some(input))
            .unwrap();
        let chain = custody
            .prepare_with_effects_and_input(
                track.devices(),
                hex_lattice::ProcessorChainOwner::Track(track.id().value()),
                project.sample_rate(),
                Some(&registry),
                Some(input),
                None,
            )
            .unwrap();
        assert!(custody.bytes(&chain).unwrap() <= quoted);
        assert!(custody.construction_overlap() <= overlap);
        assert_eq!(chain[0].automation.input_target(), Some(target));
        assert_eq!(
            chain[0].automation.parameter_ids(),
            target.provider_parameter().as_slice()
        );
        if !target.is_host() {
            assert!(chain[0].definition.is_some());
        }
        assert!(device.automation().is_empty());
    }
}
#[test]
fn sealed_native_graphs_match_canonical_pcm_report_nested_payload_and_recover_original_bank() {
    if !crate::audio_storage_constructor_layout_supported() {
        return;
    }
    for family in 0..3 {
        let saturator = family == 1;
        let auto_pan = family == 2;
        let mut static_bytes = None;
        for reading in [
            None,
            Some(hex_project::AutomationReadSelection::Authored),
            Some(hex_project::AutomationReadSelection::Base),
        ] {
            let automated = reading.is_some();
            let selection = reading.unwrap_or(hex_project::AutomationReadSelection::Authored);
            let (project, mut bank) = crate::audio_preparation::tests::fixture(2);
            bank.reservation.handle_obligations = 32;
            let original = bank.sources.as_ptr();
            let original_capacity = bank.sources.capacity();
            let mut snapshot = project.snapshot();
            snapshot.tracks[0].gain = 0.5;
            snapshot.tracks[0].balance = -0.25;
            let state = if auto_pan {
                hex_devices::auto_pan::AUTO_PAN_DEFINITION
                    .default_state()
                    .unwrap()
            } else if saturator {
                let definition = &hex_devices::saturator::SATURATOR_DEFINITION;
                definition
                    .patch_parameter(
                        &definition.default_state().unwrap(),
                        hex_devices::saturator::parameter::DRIVE,
                        ParameterValue::Float(12.0),
                    )
                    .unwrap()
            } else {
                let definition = &hex_devices::utility::UTILITY_DEFINITION;
                definition
                    .patch_parameter(
                        &definition.default_state().unwrap(),
                        hex_devices::utility::parameter::DC_REMOVE,
                        ParameterValue::Bool(true),
                    )
                    .unwrap()
            }
            .with_input_gain_millidb(-6000)
            .unwrap()
            .with_output_gain_millidb(3000)
            .unwrap();
            snapshot.tracks[0]
                .devices
                .push(hex_project::DeviceSnapshot {
                    modulation: Default::default(),
                    parent: None,
                    automation: if automated {
                        vec![hex_project::DeviceAutomation {
                            touch: Vec::new(),
                            vst3_class: None,
                            read_selection: selection,
                            target: hex_lattice_contract::DeviceAutomationTarget::Parameter(
                                if auto_pan {
                                    hex_devices::auto_pan::parameter::AMOUNT
                                } else if saturator {
                                    hex_devices::saturator::parameter::DRIVE
                                } else {
                                    hex_devices::utility::parameter::GAIN
                                },
                            ),
                            points: vec![
                                hex_project::AutomationPoint {
                                    beat: hex_project::BeatTime::ZERO,
                                    value: hex_project::AutomationValue::new(
                                        if saturator || auto_pan { 0.5 } else { 0.005 },
                                    )
                                    .unwrap(),
                                    outgoing: hex_project::AutomationInterpolation::Linear,
                                },
                                hex_project::AutomationPoint {
                                    beat: hex_project::BeatTime::from_raw(1 << 26),
                                    value: hex_project::AutomationValue::new(
                                        if saturator || auto_pan { 0.75 } else { 0.015 },
                                    )
                                    .unwrap(),
                                    outgoing: hex_project::AutomationInterpolation::Step,
                                },
                            ],
                        }]
                    } else {
                        Vec::new()
                    },
                    comparison: None,
                    id: snapshot.next_id,
                    bypassed: false,
                    state,
                });
            if automated {
                let device = snapshot.tracks[0].devices.last_mut().unwrap();
                for target in [
                    hex_lattice_contract::DeviceAutomationTarget::HostInputGain,
                    hex_lattice_contract::DeviceAutomationTarget::HostOutputGain,
                ] {
                    device.automation.push(hex_project::DeviceAutomation {
                        touch: Vec::new(),
                        vst3_class: None,
                        read_selection: selection,
                        target,
                        points: vec![
                            hex_project::AutomationPoint {
                                beat: hex_project::BeatTime::ZERO,
                                value: hex_project::AutomationValue::new(0.65).unwrap(),
                                outgoing: hex_project::AutomationInterpolation::Linear,
                            },
                            hex_project::AutomationPoint {
                                beat: hex_project::BeatTime::from_raw(1 << 26),
                                value: hex_project::AutomationValue::new(0.75).unwrap(),
                                outgoing: hex_project::AutomationInterpolation::Step,
                            },
                        ],
                    });
                }
            }
            snapshot.next_id += 1;
            let project = hex_project::Project::from_snapshot(snapshot).unwrap();
            let mut media = std::collections::BTreeMap::new();
            let (asset, source) = &bank.sources[0];
            let SourceKind::Resident(audio) = &source.kind else {
                panic!("resident fixture")
            };
            media.insert(*asset, audio.clone());
            let reference = crate::PreparedRevision::prepare(
                &project,
                &media,
                std::sync::Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap();
            let mut reference =
                crate::SessionPlayback::new(std::sync::Arc::new(reference)).unwrap();
            let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
            let registry = hex_devices::native_registry().unwrap();
            let input =
                AudioArrangementInput::new(&project, 11, bank).with_audio_prepared_revision();
            let input = if saturator || auto_pan {
                input.with_effect_registry(&registry)
            } else {
                input
            };
            let token = custody
                .begin_input_on_control(input)
                .unwrap_or_else(|refusal| panic!("native root preflight: {:?}", refusal.reason));
            let mut ledger = crate::AudioRootStorageLedger::try_new_on_control(
                crate::AudioStorageLedgerReservation {
                    data_rows: 1024,
                    handle_rows: 256,
                    root_rows: 8,
                    max_retained_bytes: usize::MAX,
                    max_construction_peak_bytes: usize::MAX,
                },
            )
            .unwrap();
            ledger
                .borrow_custody_on_control(&custody, crate::AudioStorageRole::Current)
                .unwrap();
            let summary = ledger.summary().unwrap();
            assert_eq!(summary.unknown_storage, 0);
            if automated {
                let program_bytes =
                    crate::device_automation::quote(&project.tracks()[0].devices()[0]).unwrap();
                assert!(
                    summary.data_bytes >= static_bytes.unwrap() + program_bytes,
                    "closed program backing is charged in physical inventory"
                );
            } else {
                static_bytes = Some(summary.data_bytes);
            }
            assert!(summary.require_complete().is_err());
            drop(ledger);
            let mut owner = crate::AudioCandidateOwner::try_new_on_control(custody, token)
                .ok()
                .unwrap();
            owner
                .test_apply_action(crate::PlaybackAction::Transport(
                    crate::PlaybackCommand::Play,
                ))
                .unwrap();
            reference
                .apply(crate::SessionPlaybackCommand::Play)
                .unwrap();
            let mut actual = [[0.0; 2]; 256];
            let mut expected = actual;
            owner.test_render(&mut actual).unwrap();
            reference.render(&mut expected).unwrap();
            assert_eq!(actual, expected);
            if saturator {
                // The oversampled Saturator delays its output and drains
                // within its declared finite tail after the 16-frame input.
                use hex_lattice::PreparedNativeProcessor as _;
                let prepared = hex_devices::saturator::SaturatorDefinition::prepare_owned(
                    project.tracks()[0].devices()[0].state(),
                    project.sample_rate(),
                    &[],
                )
                .unwrap();
                let hex_lattice::OutputTail::Finite { max_tail_frames } = prepared.output_tail()
                else {
                    panic!("finite saturator tail")
                };
                let end = 16 + usize::try_from(max_tail_frames).unwrap();
                assert!(actual[..16].iter().any(|frame| frame[0] != 0.0));
                assert!(
                    actual[16..end].iter().any(|frame| frame[0] != 0.0),
                    "the delayed output continues past the input"
                );
                assert!(
                    actual[end..].iter().all(|frame| *frame == [0.0; 2]),
                    "Saturator output ends within its declared tail"
                );
            } else if auto_pan {
                assert!(actual[..16].iter().any(|frame| frame[0] != 0.0));
                assert!(
                    actual[16..].iter().all(|frame| *frame == [0.0; 2]),
                    "memoryless Auto Pan has no output tail"
                );
            } else {
                assert!(actual[16..].iter().any(|f| f[0] != 0.0));
            }
            owner.dispose_on_control().unwrap();
            let inputs = owner.recover_inputs_on_control().unwrap();
            assert_eq!(inputs.sources.as_ptr(), original);
            assert_eq!(inputs.sources.capacity(), original_capacity);
        }
    }
}

#[test]
fn declick_catalog_insert_prepares_owned_track_effect_and_aligned_bypass() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "repair".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let id = hex_devices::declick::TYPE_ID;
    assert!(
        crate::native_device_catalog()
            .unwrap()
            .iter()
            .any(|entry| entry.type_id == id)
    );
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(id).unwrap(),
        }))
        .unwrap();

    let devices = editor.project().track(track).unwrap().devices();
    let mut custody = super::ChainCustody::default();
    let (quoted, overlap) = custody.quote_with_input(devices, 48_000, None).unwrap();
    let prepared = custody.prepare(devices, track, 48_000).unwrap();
    assert!(custody.bytes(&prepared).unwrap() <= quoted);
    assert!(custody.construction_overlap() <= overlap);
    let factory = prepared[0].definition.as_ref().unwrap();
    assert_eq!(factory.algorithmic_latency_frames(), Some(16));
    let mut input = [[0.125; 2]; 96];
    input[32][0] = 0.875;
    for bypassed in [false, true] {
        let mut prepared = prepared.to_vec();
        prepared[0].bypassed = bypassed;
        let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared).unwrap();
        let mut output = input;
        chain.begin_block();
        chain.process_block(&mut output).unwrap();
        chain.commit_block();
        assert_eq!(output[..16], [[0.0; 2]; 16]);
        assert_eq!(output[48], if bypassed { input[32] } else { [0.125; 2] });
        assert_eq!(output[64], input[48]);
    }
}

#[test]
fn catalog_effects_prepare_owned_track_processors() {
    for id in [
        hex_devices::alloy::TYPE_ID,
        hex_devices::bond::TYPE_ID,
        hex_devices::transient_shaper::TYPE_ID,
        hex_devices::wave_bank::TYPE_ID,
        hex_devices::drum_bus::TYPE_ID,
    ] {
        use hex_project::{Command, Created, Editor, Project};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "test effect".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };

        assert!(
            crate::native_device_catalog()
                .unwrap()
                .iter()
                .any(|entry| entry.type_id == id)
        );
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(id).unwrap(),
            }))
            .unwrap();

        let devices = editor.project().track(track).unwrap().devices();
        let mut custody = super::ChainCustody::default();
        let (quoted, overlap) = custody.quote_with_input(devices, 48_000, None).unwrap();
        let prepared = custody.prepare(devices, track, 48_000).unwrap();
        assert!(custody.bytes(&prepared).unwrap() <= quoted);
        assert!(custody.construction_overlap() <= overlap);
        let factory = prepared[0].definition.as_ref().unwrap();
        assert_eq!(factory.algorithmic_latency_frames(), Some(0));
        let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared.to_vec()).unwrap();
        let input = [[0.125; 2]; 96];
        let mut output = input;
        chain.begin_block();
        chain.process_block(&mut output).unwrap();
        chain.commit_block();
        if id == hex_devices::wave_bank::TYPE_ID
            || id == hex_devices::alloy::TYPE_ID
            || id == hex_devices::bond::TYPE_ID
        {
            assert!(output.iter().flatten().all(|s| s.is_finite()));
            assert_ne!(output, input);
        } else {
            assert_eq!(output, input);
        }
    }
}

#[test]
fn clipper_catalog_insert_prepares_an_owned_track_effect() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "test effect".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let id = hex_devices::clipper::TYPE_ID;
    assert!(
        crate::native_device_catalog()
            .unwrap()
            .iter()
            .any(|entry| entry.type_id == id)
    );
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(id).unwrap(),
        }))
        .unwrap();

    let devices = editor.project().track(track).unwrap().devices();
    let mut custody = super::ChainCustody::default();
    let (quoted, overlap) = custody.quote_with_input(devices, 48_000, None).unwrap();
    let prepared = custody.prepare(devices, track, 48_000).unwrap();
    assert!(custody.bytes(&prepared).unwrap() <= quoted);
    assert!(custody.construction_overlap() <= overlap);
    let factory = prepared[0].definition.as_ref().unwrap();
    assert_eq!(factory.algorithmic_latency_frames(), Some(11));
    let mut input = [[0.125; 2]; 96];
    input[24..72].fill([1.25, -1.25]);
    for bypassed in [false, true] {
        let mut prepared = prepared.to_vec();
        prepared[0].bypassed = bypassed;
        let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared).unwrap();
        let mut output = input;
        chain.begin_block();
        chain.process_block(&mut output).unwrap();
        chain.commit_block();
        assert_eq!(output[..11], [[0.0; 2]; 11]);
        assert_eq!(output[19], input[8]);
        let expected = if bypassed { 1.25 } else { 1.0 };
        assert!((output[60][0] - expected).abs() < 1e-5);
        assert_eq!(output[60][0], -output[60][1]);
    }
}

#[test]
fn kiln_catalog_insert_prepares_an_owned_track_effect() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "test effect".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let id = hex_devices::kiln::KILN_TYPE_ID;
    assert!(
        crate::native_device_catalog()
            .unwrap()
            .iter()
            .any(|entry| entry.type_id == id)
    );
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(id).unwrap(),
        }))
        .unwrap();

    let devices = editor.project().track(track).unwrap().devices();
    let mut custody = super::ChainCustody::default();
    let (quoted, overlap) = custody.quote_with_input(devices, 48_000, None).unwrap();
    let prepared = custody.prepare(devices, track, 48_000).unwrap();
    assert!(custody.bytes(&prepared).unwrap() <= quoted);
    assert!(custody.construction_overlap() <= overlap);
    let factory = prepared[0].definition.as_ref().unwrap();
    assert_eq!(factory.algorithmic_latency_frames(), Some(0));
    let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared.to_vec()).unwrap();
    let mut signal = [[0.2, -0.2]; 64];
    chain.begin_block();
    chain.process_block(&mut signal).unwrap();
    chain.commit_block();
    assert_ne!(signal[0], [0.2, -0.2]);
    assert!(signal.iter().all(|v| v[0].is_finite() && v[0] == -v[1]));
}

#[test]
fn container_group_chain_mixes_descendants_before_downstream_effects() {
    use hex_devices::utility::{UTILITY_DEFINITION as utility, parameter::GAIN};
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "chain".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let registry = hex_devices::native_registry().unwrap();
    let container = registry
        .default_state(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.container",
        ))
        .unwrap();
    let gain = utility
        .patch_parameter(
            &utility.default_state().unwrap(),
            GAIN,
            ParameterValue::Float(2.0),
        )
        .unwrap();
    for state in [container, gain.clone(), gain.clone(), gain] {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap();
    }
    let mut snapshot = editor.project().snapshot();
    let nodes = &mut snapshot.tracks[0].devices;
    nodes[1].parent = Some(nodes[0].id);
    nodes[2].parent = Some(nodes[1].id);
    let project = Project::from_snapshot(snapshot).unwrap();
    let devices = project.track(track).unwrap().devices();
    let mut custody = super::ChainCustody::default();
    let prepared = custody.prepare(devices, track, 48000).unwrap();
    custody.bytes(&prepared).unwrap();
    let mut chain = hex_lattice::NativeRuntimeChain::new_prepared(prepared.to_vec()).unwrap();
    let mut frames = [[0.125, -0.125]; 4];
    chain.begin_block();
    chain.process_block(&mut frames).unwrap();
    chain.commit_block();
    assert_eq!(frames, [[0.625, -0.625]; 4]);
}
