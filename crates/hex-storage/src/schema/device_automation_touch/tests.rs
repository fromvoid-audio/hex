use super::*;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{Command, Created, Editor};

#[test]
fn native_instrument_touch_wraps_prior_codecs_without_widening_them() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "source".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("test.instrument"),
                    1,
                    vec![7],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument track")
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let parameter = ParameterId::new(29).unwrap();
    let target = DeviceAutomationTarget::Parameter(parameter);
    let Created::Device(effect) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: NativeDeviceState::new(DeviceTypeId::from_static("test.effect"), 1, vec![8])
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("main effect")
    };
    let span = DeviceAutomationTouchSpan {
        start: BeatTime::ZERO,
        end: BeatTime::ONE,
        steps: vec![DeviceAutomationTouchStep {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(0.75).unwrap(),
        }],
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                device: effect,
                target: DeviceAutomationTarget::HostInputGain,
                vst3_class: None,
                spans: vec![span.clone()],
            },
        ))
        .unwrap();
    let prior = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION
    );
    assert!(
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                    device,
                    target: DeviceAutomationTarget::HostInputGain,
                    vst3_class: None,
                    spans: vec![span.clone()],
                }
            ))
            .is_err()
    );
    assert_eq!(crate::encode(editor.project()).unwrap(), prior);
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![span],
            },
        ))
        .unwrap();
    let recorded = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&recorded).unwrap(), *editor.project());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), prior);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), recorded);

    let value: Value = serde_json::from_slice(&recorded).unwrap();
    let row = value["native_instrument_touch"][0].clone();
    let mut old: Value = serde_json::from_slice(&prior).unwrap();
    let rows = old["device_automation_touch"].as_array_mut().unwrap();
    rows.push(row);
    rows.sort_by_key(|row| row["device"].as_u64().unwrap());
    assert!(matches!(
        crate::decode(&serde_json::to_vec(&old).unwrap()),
        Err(StorageError::Invalid(
            "historical schema does not support native source touches"
        ))
    ));
    let mut wrong_owner = value;
    wrong_owner["native_instrument_touch"][0]["device"] = effect.value().into();
    assert!(matches!(
        crate::decode(&serde_json::to_vec(&wrong_owner).unwrap()),
        Err(StorageError::Invalid(
            "native instrument touch owner no longer exists"
        ))
    ));
}

#[test]
fn extended_touch_format_keeps_the_original_combined_limit_strict() {
    use hex_project::{AutomationInterpolation, AutomationPoint};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: NativeDeviceState::new(DeviceTypeId::from_static("test.effect"), 1, vec![8])
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("effect")
    };
    let target = DeviceAutomationTarget::Parameter(ParameterId::new(1).unwrap());
    let value = AutomationValue::new(0.75).unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: (0..MAX_DEVICE_AUTOMATION_POINTS_PER_LANE - 1)
                    .map(|index| AutomationPoint {
                        beat: BeatTime::from_raw(index as u64),
                        value,
                        outgoing: AutomationInterpolation::Step,
                    })
                    .collect(),
            },
        ))
        .unwrap();
    let mut span = DeviceAutomationTouchSpan {
        start: BeatTime::ONE,
        end: BeatTime::from_quarters(3).unwrap(),
        steps: vec![DeviceAutomationTouchStep {
            beat: BeatTime::ONE,
            value,
        }],
    };
    let splice = |span| {
        Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![span],
            },
        )
    };
    editor.execute(splice(span.clone())).unwrap();
    let prior = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&prior).unwrap(), *editor.project());
    let second = BeatTime::from_quarters(2).unwrap();
    let mut malformed: Value = serde_json::from_slice(&prior).unwrap();
    malformed["device_automation_touch"][0]["spans"][0]["steps"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "beat_raw": second.raw(),
            "value": 0.25,
        }));
    assert!(matches!(
        crate::decode(&serde_json::to_vec(&malformed).unwrap()),
        Err(StorageError::Invalid(
            "device automation touch length disagrees with project format"
        ))
    ));
    span.steps.push(DeviceAutomationTouchStep {
        beat: second,
        value: AutomationValue::new(0.25).unwrap(),
    });
    editor.execute(splice(span)).unwrap();
    let encoded = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&encoded).unwrap(), *editor.project());
    let mut false_extension: Value = serde_json::from_slice(&encoded).unwrap();
    false_extension["extended_automation_touch"][0]["spans"][0]["steps"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(crate::decode(&serde_json::to_vec(&false_extension).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), prior);
}

#[test]
fn touch_only_lane_round_trips_and_older_project_keeps_original_layout() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("test.recorded"),
                    1,
                    vec![7],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device");
    };
    let legacy = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::CURRENT_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&legacy).unwrap(), *editor.project());
    let target = DeviceAutomationTarget::HostInputGain;
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device,
                target,
                spans: vec![DeviceAutomationTouchSpan {
                    start: BeatTime::ZERO,
                    end: BeatTime::ONE,
                    steps: vec![DeviceAutomationTouchStep {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.25).unwrap(),
                    }],
                }],
            },
        ))
        .unwrap();
    let path = crate::test_temp::TempFile::new("hex-touch-roundtrip", "hex");
    crate::files::save_new(&path, editor.project()).unwrap();
    let reopened = crate::files::load(&path);
    drop(path);
    let reopened = reopened.unwrap();
    assert_eq!(&reopened, editor.project());
    assert_eq!(
        crate::schema_version_for(&reopened),
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION
    );
    let bytes = crate::encode(&reopened).unwrap();
    let mut corrupted: Value = serde_json::from_slice(&bytes).unwrap();
    corrupted["device_automation_touch"][0]["spans"][0]["end_raw"] = 0.into();
    assert!(crate::decode(&serde_json::to_vec(&corrupted).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), legacy);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
}

#[test]
fn schema77_vst3_and_native_curve_survive_a_mixed_touch_round_trip() {
    use hex_project::{AutomationInterpolation, AutomationPoint};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([9; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [6; 32],
                info_sha256: [7; 32],
            },
        },
        component: Some(&[42; 12]),
        controller: Some(&[]),
    })
    .unwrap();
    let Created::Device(foreign) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("foreign device");
    };
    let Created::Device(native) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("test.recorded"),
                    1,
                    vec![7],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("native device");
    };
    let target = DeviceAutomationTarget::HostOutputGain;
    for (device, target) in [
        (foreign, DeviceAutomationTarget::Vst3 { parameter: 0 }),
        (native, target),
    ] {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target,
                    points: vec![AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.25).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
    }
    let previous = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::VST3_AUTOMATION_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&previous).unwrap(), *editor.project());
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device: native,
                target,
                spans: vec![DeviceAutomationTouchSpan {
                    start: BeatTime::ZERO,
                    end: BeatTime::ONE,
                    steps: vec![DeviceAutomationTouchStep {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.875).unwrap(),
                    }],
                }],
            },
        ))
        .unwrap();
    let reopened = crate::decode(&crate::encode(editor.project()).unwrap()).unwrap();
    assert_eq!(&reopened, editor.project());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), previous);
}
#[test]
fn grouped_vst3_touch_commits_both_lanes_and_rejects_a_partial_candidate() {
    use hex_project::{AutomationInterpolation, AutomationPoint};
    let class = [3; 16];
    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new(class).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [4; 32],
                info_sha256: [5; 32],
            },
        },
        component: Some(&[1]),
        controller: None,
    })
    .unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("vst3 device")
    };
    let target = |parameter| DeviceAutomationTarget::Vst3 { parameter };
    for (id, value) in [(0, 0.25), (11, 0.5), (23, 0.625)] {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: target(id),
                    points: vec![AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(value).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
    }
    let before = editor.project().clone();
    let touch = |value| {
        vec![DeviceAutomationTouchSpan {
            start: BeatTime::ONE,
            end: BeatTime::from_quarters(2).unwrap(),
            steps: vec![DeviceAutomationTouchStep {
                beat: BeatTime::ONE,
                value: AutomationValue::new(value).unwrap(),
            }],
        }]
    };
    let lanes = vec![(0, touch(0.75)), (11, touch(0.125))];
    let command = |class, lanes| {
        Command::from(
            hex_project::AutomationCommand::SpliceVst3AutomationTouchGroup {
                device,
                class,
                lanes,
            },
        )
    };
    assert!(editor.execute(command([1; 16], lanes.clone())).is_err());
    assert!(
        editor
            .execute(command(class, vec![(0, touch(0.75)), (0, touch(0.125))]))
            .is_err()
    );
    assert!(
        editor
            .execute(command(class, vec![(0, touch(0.75)), (11, Vec::new())]))
            .is_err()
    );
    assert!(
        editor
            .execute_validated::<hex_project::Invalid>(command(class, lanes.clone()), |_| Err(
                hex_project::Invalid("rejected playback preparation")
            ),)
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    editor.execute(command(class, lanes)).unwrap();
    let recorded = editor.project().clone();
    let actual = recorded.device(device).unwrap();
    let original = before.device(device).unwrap();
    for (id, value) in [(0, 0.75), (11, 0.125)] {
        let lane = actual.automation_target(target(id)).unwrap();
        assert_eq!(
            lane.points,
            original.automation_target(target(id)).unwrap().points
        );
        assert_eq!(lane.value_at(BeatTime::ONE).unwrap().get(), value);
    }
    assert_eq!(
        actual.automation_target(target(23)),
        original.automation_target(target(23))
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &recorded);
    assert_eq!(
        crate::schema_version_for(&recorded),
        crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION
    );
    let bytes = crate::encode(&recorded).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), recorded);
}

#[test]
fn schema79_vst3_touch_only_and_base_overlays_round_trip_and_78_stays_strict() {
    let class = [9; 16];
    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new(class).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [6; 32],
                info_sha256: [7; 32],
            },
        },
        component: Some(&[42; 12]),
        controller: Some(&[]),
    })
    .unwrap();
    for with_base in [false, true] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Device(device) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: state.clone(),
                },
            ))
            .unwrap()
        else {
            panic!("device")
        };
        let target = DeviceAutomationTarget::Vst3 { parameter: 0 };
        if with_base {
            editor
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target,
                        points: vec![
                            hex_project::AutomationPoint {
                                beat: BeatTime::ZERO,
                                value: AutomationValue::new(0.25).unwrap(),
                                outgoing: hex_project::AutomationInterpolation::Linear,
                            },
                            hex_project::AutomationPoint {
                                beat: BeatTime::from_quarters(2).unwrap(),
                                value: AutomationValue::new(0.5).unwrap(),
                                outgoing: hex_project::AutomationInterpolation::Step,
                            },
                        ],
                    },
                ))
                .unwrap();
        }
        let previous = crate::encode(editor.project()).unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                    device,
                    target,
                    vst3_class: Some(class),
                    spans: vec![DeviceAutomationTouchSpan {
                        start: BeatTime::ZERO,
                        end: BeatTime::ONE,
                        steps: vec![DeviceAutomationTouchStep {
                            beat: BeatTime::ZERO,
                            value: AutomationValue::new(0.875).unwrap(),
                        }],
                    }],
                },
            ))
            .unwrap();
        let bytes = crate::encode(editor.project()).unwrap();
        assert_eq!(
            crate::schema_version_for(editor.project()),
            crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION
        );
        assert_eq!(crate::decode(&bytes).unwrap(), *editor.project());
        let path = crate::test_temp::TempFile::new(&format!("hex-vst3-touch-{with_base}"), "hex");
        crate::files::save_new(&path, editor.project()).unwrap();
        let loaded = crate::files::load(&path);
        drop(path);
        assert_eq!(loaded.unwrap(), *editor.project());
        let original: Value = serde_json::from_slice(&bytes).unwrap();
        for version in [
            DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION,
            crate::NEWEST_SCHEMA_VERSION + 1,
        ] {
            let mut bad = original.clone();
            bad["version"] = version.into();
            let rejected = serde_json::to_vec(&bad).unwrap();
            let retained = rejected.clone();
            assert!(crate::decode(&rejected).is_err());
            assert_eq!(rejected, retained);
        }
        let mut bad = original.clone();
        bad["device_automation_touch"][0]["target"]["vst3"]["class"] =
            serde_json::to_value([2; 16]).unwrap();
        assert!(crate::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = original;
        bad["device_automation_touch"][0]["target"]["vst3"]["unknown"] = true.into();
        assert!(crate::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
        assert!(editor.undo());
        assert_eq!(crate::encode(editor.project()).unwrap(), previous);
        assert!(editor.redo());
        assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
        assert!(
            crate::decode(&bytes)
                .unwrap()
                .devices()
                .all(|device| device.parent().is_none())
        );
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: state.clone(),
                },
            ))
            .unwrap();
        let mut snapshot = editor.project().snapshot();
        snapshot.main_devices[1].parent = Some(snapshot.main_devices[0].id);
        let nested = Project::from_snapshot(snapshot).unwrap();
        let encoded = crate::encode(&nested).unwrap();
        let envelope: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(envelope["version"], crate::SERIAL_DEVICE_SCHEMA_VERSION);
        assert_eq!(
            envelope["serial_base_version"],
            crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION
        );
        assert_eq!(
            crate::decode(&encoded).unwrap().snapshot(),
            nested.snapshot()
        );
    }
}
