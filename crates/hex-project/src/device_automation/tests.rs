use super::*;
use crate::{Command, Editor, TrackSelectionIds};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
pub(super) fn state() -> NativeDeviceState {
    NativeDeviceState::new(DeviceTypeId::new("test.automation").unwrap(), 1, vec![1, 2]).unwrap()
}
fn point(quarters: u32, value: f32, outgoing: AutomationInterpolation) -> AutomationPoint {
    AutomationPoint {
        beat: BeatTime::from_quarters(quarters.into()).unwrap(),
        value: AutomationValue::new(value).unwrap(),
        outgoing,
    }
}
pub(super) fn points() -> Vec<AutomationPoint> {
    vec![
        point(1, 0.25, AutomationInterpolation::Linear),
        point(3, 0.75, AutomationInterpolation::Step),
    ]
}
pub(super) fn fixture() -> (Editor, crate::TrackId, DeviceId) {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = e
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "automation".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = e
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (e, track, device)
}
#[test]
fn straight_and_curved_host_trim_share_control_travel() {
    let mut lane = DeviceAutomation {
        touch: Vec::new(),
        vst3_class: None,
        read_selection: AutomationReadSelection::Authored,
        target: DeviceAutomationTarget::HostOutputGain,
        points: vec![
            point(0, 0.0, AutomationInterpolation::Linear),
            point(2, 1.0, AutomationInterpolation::Step),
        ],
    };
    // Unity is halfway up this asymmetric trim.
    for shape in [
        AutomationInterpolation::Linear,
        AutomationInterpolation::Curve(CurveTension::LINEAR),
    ] {
        lane.points[0].outgoing = shape;
        assert!((lane.value_at(BeatTime::ONE).unwrap().get() - 60.0 / 84.0).abs() < 1e-6);
    }
    lane.points[0].outgoing =
        AutomationInterpolation::Curve(CurveTension::from_millis(500).unwrap());
    // At halfway, the bow reaches 27.5% of the control, 55% of the way from -60 dB to unity.
    let expected = 0.55 * 60.0 / 84.0;
    assert!((lane.value_at(BeatTime::ONE).unwrap().get() - expected).abs() < 1e-6);
}

#[test]
fn normalized_values_and_envelope_evaluation_have_explicit_boundaries() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.01, 1.01] {
        assert!(AutomationValue::new(value).is_err());
    }
    assert_eq!(
        AutomationValue::new(-0.0).unwrap(),
        AutomationValue::new(0.0).unwrap()
    );
    let mut lane = DeviceAutomation {
        touch: Vec::new(),
        vst3_class: None,
        read_selection: crate::AutomationReadSelection::Authored,
        target: hex_lattice_contract::DeviceAutomationTarget::Parameter(ParameterId::from_static(
            1,
        )),
        points: points(),
    };
    for (beat, expected) in [(0, 0.25), (1, 0.25), (2, 0.5), (3, 0.75), (4, 0.75)] {
        assert_eq!(
            lane.value_at(BeatTime::from_quarters(beat).unwrap())
                .unwrap()
                .get(),
            expected
        );
    }
    lane.points[0].outgoing = AutomationInterpolation::Step;
    assert_eq!(
        lane.value_at(BeatTime::from_quarters(2).unwrap())
            .unwrap()
            .get(),
        0.25
    );
    assert_eq!(
        lane.value_at(BeatTime::from_quarters(3).unwrap())
            .unwrap()
            .get(),
        0.75
    );
    lane.points.clear();
    assert_eq!(lane.value_at(BeatTime::ZERO), None);
}
#[test]
fn edits_are_atomic_target_stable_and_clear_restores_no_override() {
    let (mut e, track, device) = fixture();
    let parameter = ParameterId::from_static(7);
    assert!(!e.project().has_device_automation());
    let original = e.project().device(device).unwrap().state().clone();
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points: points(),
        },
    ))
    .unwrap();
    let authored = e.project().clone();
    assert_eq!(authored.device(device).unwrap().state(), &original);
    let mut duplicate = points();
    duplicate[1].beat = duplicate[0].beat;
    duplicate.push(duplicate[1]);
    assert!(
        e.execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: duplicate
            }
        ))
        .is_err()
    );
    assert_eq!(e.project(), &authored);
    let Created::Track(other) = e
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "other".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    e.execute(Command::from(crate::DeviceCommand::MoveDevice {
        device,
        track: other,
        before: None,
    }))
    .unwrap();
    assert!(e.project().track(track).unwrap().devices().is_empty());
    assert_eq!(
        e.project().track(other).unwrap().devices()[0].automation()[0].points,
        points()
    );
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points: vec![],
        },
    ))
    .unwrap();
    assert!(!e.project().has_device_automation());
    assert!(e.undo());
    assert!(e.project().has_device_automation());
    assert!(e.redo());
    assert!(!e.project().has_device_automation());
    e.execute(Command::from(crate::DeviceCommand::RemoveDevice(device)))
        .unwrap();
    assert!(
        e.execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: points()
            }
        ))
        .is_err()
    );
}
#[test]
fn snapshots_and_track_duplication_preserve_envelopes_with_independent_device_identity() {
    let (mut e, track, device) = fixture();
    let parameter = ParameterId::from_static(1);
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points: points(),
        },
    ))
    .unwrap();
    let source = e.project().snapshot();
    assert_eq!(
        Project::from_snapshot(source.clone()).unwrap().snapshot(),
        source
    );
    e.execute(Command::from(crate::TrackCommand::DuplicateTracks {
        tracks: TrackSelectionIds::new(&[track]).unwrap(),
        without_clips: true,
    }))
    .unwrap();
    let copied = &e.project().tracks()[1].devices()[0];
    assert_ne!(copied.id(), device);
    assert_eq!(copied.automation_lane(parameter).unwrap().points, points());
    let before = e.project().clone();
    let mut snapshot = before.snapshot();
    let duplicate = snapshot.tracks[0].devices[0].automation[0].clone();
    snapshot.tracks[0].devices[0].automation.push(duplicate);
    assert!(Project::from_snapshot(snapshot).is_err());
}
#[test]
fn source_main_and_return_envelopes_are_canonical_and_survive_history() {
    let (mut e, track, _) = fixture();
    let Created::Device(instrument) = e
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let Created::Device(main) = e
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("main")
    };
    let Created::ReturnTrack(return_track) = e
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    let Created::Device(ret) = e
        .execute(Command::from(crate::DeviceCommand::InsertReturnDevice {
            return_track,
            before: None,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("return device")
    };
    for device in [instrument, main, ret] {
        e.execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: ParameterId::from_static(1),
                points: points(),
            },
        ))
        .unwrap();
    }
    assert_eq!(
        e.project()
            .automation_devices()
            .filter(|d| !d.automation().is_empty())
            .count(),
        3
    );
    assert_eq!(
        e.project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .automation(),
        e.project().device(instrument).unwrap().automation()
    );
    assert_eq!(
        Project::from_snapshot(e.project().snapshot()).unwrap(),
        *e.project()
    );
    let mut snapshot = e.project().snapshot();
    assert!(Project::from_legacy_snapshot(snapshot.clone()).is_err());
    let injected = e
        .project()
        .device(instrument)
        .unwrap()
        .automation()
        .to_vec();
    snapshot.tracks[0].instrument.as_mut().unwrap().automation = injected;
    assert!(Project::from_snapshot(snapshot).is_err());
    e.execute(Command::from(crate::TrackCommand::RemoveTrack(track)))
        .unwrap();
    assert!(
        e.project()
            .device(instrument)
            .unwrap()
            .automation_lane(ParameterId::from_static(1))
            .is_some()
    );
}

#[test]
fn provider_replacement_refuses_to_reinterpret_existing_parameter_ids() {
    let (mut e, _, device) = fixture();
    let parameter = ParameterId::from_static(7);
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points: points(),
        },
    ))
    .unwrap();
    let original = e.project().clone();
    let replacement =
        NativeDeviceState::new(DeviceTypeId::new("test.other").unwrap(), 1, vec![]).unwrap();
    for command in [
        Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device,
            state: replacement.clone(),
        }),
        Command::from(crate::DeviceCommand::ReplaceDeviceComparison {
            device,
            state: replacement.clone(),
            comparison: None,
        }),
        Command::from(
            crate::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                automation: None,
                device,
                expected_state: state(),
                expected_variant: crate::DeviceVariant::A,
                state: replacement.clone(),
                expected_next_id: original.snapshot().next_id,
                reserved_ids: 1,
            },
        ),
    ] {
        assert!(e.execute(command).is_err());
        assert_eq!(e.project(), &original);
    }
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points: vec![],
        },
    ))
    .unwrap();
    e.execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
        device,
        state: replacement,
    }))
    .unwrap();
    assert!(e.project().device(device).unwrap().automation().is_empty());
}
#[test]
fn resizing_still_refuses_without_separating_envelopes_from_music() {
    let (mut e, track, device) = fixture();
    let Created::ArrangementSection(section) = e
        .execute(Command::from(
            crate::SectionCommand::AddArrangementSection {
                name: "section".into(),
                color: crate::ElementColor::Cyan,
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(4).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: ParameterId::from_static(1),
            points: points(),
        },
    ))
    .unwrap();
    let original = e.project().clone();
    let range = crate::TimeRange::new(vec![track], 0, 48_000).unwrap();
    assert_eq!(
        e.project().capture_time_range(&range).unwrap().duration(),
        48_000
    );
    let resize = Command::from(crate::SectionCommand::ResizeArrangementSection {
        section,
        edge: crate::TrimEdge::Right,
        length: BeatTime::from_quarters(8).unwrap(),
    });
    assert_eq!(
        e.execute(resize).unwrap_err().0,
        crate::AUTOMATION_EDIT_UNSUPPORTED
    );
    assert_eq!(e.project(), &original);
}

#[test]
fn section_replacement_carries_device_envelopes_in_both_directions() {
    use crate::SectionCommand;
    use AutomationInterpolation::{Linear, Step};
    let (mut editor, _, device) = fixture();
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let mut add = |name: &str, start, end| {
        let Created::ArrangementSection(id) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: name.into(),
                    color: crate::ElementColor::Blue,
                    start: beat(start),
                    end: beat(end),
                },
            ))
            .unwrap()
        else {
            panic!("section")
        };
        id
    };
    let early = add("early", 2, 6);
    let late = add("late", 8, 11);
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![
                    point(0, 0.0, Linear),
                    point(8, 1.0, Step),
                    point(8, 0.25, Linear),
                    point(12, 0.75, Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![DeviceAutomationTouchSpan {
                    start: beat(5),
                    end: beat(9),
                    steps: vec![DeviceAutomationTouchStep {
                        beat: beat(5),
                        value: AutomationValue::new(0.125).unwrap(),
                    }],
                }],
            },
        ))
        .unwrap();
    let lane = |editor: &Editor| {
        editor
            .project()
            .device(device)
            .unwrap()
            .automation_target(target)
            .unwrap()
            .clone()
    };
    let original = lane(&editor);
    let replace = |source, target, copy| SectionCommand::ReplaceArrangementSection {
        source,
        target,
        copy,
    };
    // Each entry names the original quarter heard in that output quarter.
    let cases: [(SectionCommand, &[u64]); 6] = [
        (
            replace(early, late, true),
            &[0, 1, 2, 3, 4, 5, 6, 7, 2, 3, 4, 5, 11, 12],
        ),
        (
            replace(late, early, true),
            &[0, 1, 8, 9, 10, 6, 7, 8, 9, 10, 11, 12],
        ),
        (
            replace(early, late, false),
            &[0, 1, 6, 7, 2, 3, 4, 5, 11, 12],
        ),
        (replace(late, early, false), &[0, 1, 8, 9, 10, 6, 7, 11, 12]),
        (
            SectionCommand::ReorderSectionAfter {
                section: early,
                after: late,
            },
            &[0, 1, 6, 7, 8, 9, 10, 2, 3, 4, 5, 11, 12],
        ),
        (
            SectionCommand::ReorderSectionBefore {
                section: late,
                before: early,
            },
            &[0, 1, 8, 9, 10, 2, 3, 4, 5, 6, 7, 11, 12],
        ),
    ];
    let base = |lane: &DeviceAutomation, time| {
        base_sample(target, &lane.points, time, false)
            .unwrap()
            .0
            .get()
    };
    for (command, quarters) in cases {
        editor.execute(Command::from(command)).unwrap();
        let edited = lane(&editor);
        for (index, &quarter) in quarters.iter().enumerate() {
            for offset in [0, BeatTime::ONE.raw() / 2, BeatTime::ONE.raw() - 1] {
                let from = BeatTime::from_raw(beat(quarter).raw() + offset);
                let to = BeatTime::from_raw(beat(index as u64).raw() + offset);
                assert_eq!(touch_value(&edited, to), touch_value(&original, from));
                assert!(
                    (base(&edited, to) - base(&original, from)).abs() < 1e-6,
                    "beat {index} from {quarter}"
                );
            }
        }
        assert!(editor.undo());
        assert_eq!(lane(&editor), original);
        assert!(editor.redo());
        assert_eq!(lane(&editor), edited);
        assert!(editor.undo());
    }
}

#[test]
fn section_delete_ripples_base_and_touch_automation_with_two_sided_join() {
    use AutomationInterpolation::{Linear, Step};

    let (mut editor, _, device) = fixture();
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            crate::SectionCommand::AddArrangementSection {
                name: "cut".into(),
                color: crate::ElementColor::Cyan,
                start: beat(2),
                end: beat(6),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![
                    point(1, 0.25, Linear),
                    point(3, 0.75, Step),
                    point(4, 0.125, Step),
                    point(6, 0.875, Linear),
                    point(8, 0.625, Step),
                    point(10, 0.5, Step),
                ],
            },
        ))
        .unwrap();
    let step = |at, value| DeviceAutomationTouchStep {
        beat: beat(at),
        value: AutomationValue::new(value).unwrap(),
    };
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![DeviceAutomationTouchSpan {
                    start: beat(1),
                    end: beat(9),
                    steps: vec![step(1, 0.75), step(3, 0.9), step(5, 0.4), step(7, 0.2)],
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target,
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();

    let before = editor.project().snapshot();
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementSection(section),
        ))
        .unwrap();
    let project = editor.project();
    assert!(project.arrangement_section(section).is_none());
    let lane = project
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    assert_eq!(lane.read_selection, AutomationReadSelection::Base);
    assert_eq!(
        lane.points,
        [
            point(1, 0.25, Linear),
            point(2, 0.5, Step),
            point(2, 0.875, Linear),
            point(4, 0.625, Step),
            point(6, 0.5, Step),
        ]
    );
    assert_eq!(
        lane.touch,
        [
            DeviceAutomationTouchSpan {
                start: beat(1),
                end: beat(2),
                steps: vec![step(1, 0.75)],
            },
            DeviceAutomationTouchSpan {
                start: beat(2),
                end: beat(5),
                steps: vec![step(2, 0.4), step(3, 0.2)],
            },
        ]
    );
    let after = project.snapshot();
    assert_eq!(
        Project::from_snapshot(after.clone()).unwrap().snapshot(),
        after
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn section_copies_carry_base_and_touch_automation_at_the_final_insertion() {
    use AutomationInterpolation::{Linear, Step};

    let (mut editor, _, device) = fixture();
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let mut add = |name: &str, start, end| {
        let Created::ArrangementSection(id) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: name.into(),
                    color: crate::ElementColor::Cyan,
                    start: beat(start),
                    end: beat(end),
                },
            ))
            .unwrap()
        else {
            panic!("section")
        };
        id
    };
    let early = add("early", 0, 2);
    let section = add("source", 2, 6);
    let later = add("later", 6, 10);
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![
                    point(1, 0.25, Linear),
                    point(6, 0.875, Step),
                    point(6, 0.25, Linear),
                    point(9, 0.625, Step),
                    point(13, 0.5, Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![DeviceAutomationTouchSpan {
                    start: beat(4),
                    end: beat(8),
                    steps: vec![
                        DeviceAutomationTouchStep {
                            beat: beat(4),
                            value: AutomationValue::new(1.0).unwrap(),
                        },
                        DeviceAutomationTouchStep {
                            beat: beat(7),
                            value: AutomationValue::new(0.0).unwrap(),
                        },
                    ],
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target,
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();

    let snapshot = editor.project().snapshot();
    let lane = |project: &Project| {
        project
            .device(device)
            .unwrap()
            .automation_target(target)
            .unwrap()
            .clone()
    };
    let original = lane(editor.project());
    let mut original_base = original.clone();
    original_base.touch.clear();
    for (insertion, command) in [
        (
            6,
            Command::from(crate::SectionCommand::DuplicateArrangementSection(section)),
        ),
        (
            0,
            Command::from(crate::SectionCommand::DuplicateArrangementSectionAt {
                section,
                target: early,
                after: false,
            }),
        ),
        (
            10,
            Command::from(crate::SectionCommand::DuplicateArrangementSectionAt {
                section,
                target: later,
                after: true,
            }),
        ),
        (
            12,
            Command::from(crate::SectionCommand::AppendArrangementSectionCopy {
                section,
                start: beat(12),
                gap_name: "gap".into(),
                gap_color: crate::ElementColor::Cyan,
            }),
        ),
    ] {
        let mut editor = Editor::new(Project::from_snapshot(snapshot.clone()).unwrap(), 4).unwrap();
        let Created::ArrangementSection(copy) = editor.execute(command).unwrap() else {
            panic!("section copy")
        };
        let copy = editor.project().arrangement_section(copy).unwrap();
        assert_eq!(
            (copy.start(), copy.end()),
            (beat(insertion), beat(insertion + 4))
        );
        let copied = lane(editor.project());
        assert_eq!(copied.read_selection, AutomationReadSelection::Base);
        let mut copied_base = copied.clone();
        copied_base.touch.clear();
        let times = (0..=38)
            .map(|n| BeatTime::from_ratio(n, 2).unwrap().raw())
            .chain([beat(insertion + 4).raw() - 1]);
        for time in times {
            let old_time = if time < beat(insertion).raw() {
                time
            } else if time < beat(insertion + 4).raw() {
                beat(2).raw() + time - beat(insertion).raw()
            } else {
                time - beat(4).raw()
            };
            for (before, after) in [(&original, &copied), (&original_base, &copied_base)] {
                let expected = before.value_at(BeatTime::from_raw(old_time)).unwrap().get();
                let actual = after.value_at(BeatTime::from_raw(time)).unwrap().get();
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "copy at {insertion}, time {time}: {actual} != {expected}"
                );
            }
        }
        let result = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(result.clone()).unwrap().snapshot(),
            result
        );
        assert!(editor.undo());
        assert_eq!(lane(editor.project()), original);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), result);
    }
}

#[test]
fn section_copy_keeps_all_dense_points_without_spending_capacity_on_holds() {
    let (mut editor, _, device) = fixture();
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            crate::SectionCommand::AddArrangementSection {
                name: "dense".into(),
                color: crate::ElementColor::Cyan,
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(4).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    let parameter = ParameterId::from_static(1);
    let length = BeatTime::from_quarters(4).unwrap().raw();
    for offset in [0, length * 2] {
        let points = (0..1_024)
            .map(|tick| AutomationPoint {
                beat: BeatTime::from_raw(offset + tick as u64),
                ..point(0, 0.5, AutomationInterpolation::Step)
            })
            .collect();
        editor
            .execute(Command::from(
                crate::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter,
                    points,
                },
            ))
            .unwrap();
        let mut before = editor.project().snapshot();
        editor
            .execute(Command::from(
                crate::SectionCommand::DuplicateArrangementSection(section),
            ))
            .unwrap();
        let lane = &editor.project().device(device).unwrap().automation()[0];
        if offset == 0 {
            assert!(lane.points.len() >= 2_048);
            // Undo keeps the new section ID reserved.
            before.next_id += 1;
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), before);
        } else {
            assert_eq!(lane.points.len(), 1_024);
            assert_eq!(lane.points[0].beat.raw(), offset + length);
        }
    }
}

#[test]
fn devices_and_lanes_share_one_checked_automation_budget() {
    let (editor, _, _) = fixture();
    let mut snapshot = editor.project().snapshot();
    let one = point(0, 0.5, AutomationInterpolation::Step);
    let rows: Vec<_> = (1..=257)
        .map(|id| DeviceAutomation {
            touch: Vec::new(),
            vst3_class: None,
            read_selection: AutomationReadSelection::Authored,
            target: DeviceAutomationTarget::Parameter(ParameterId::new(id).unwrap()),
            points: (0..if id <= 65 { 1_025 } else { 1 })
                .map(|tick| AutomationPoint {
                    beat: BeatTime::from_raw(tick),
                    ..one
                })
                .collect(),
        })
        .collect();
    let bytes = size_of_val(rows.as_slice()) + (65 * 1_025 + 192) * size_of::<AutomationPoint>();
    let mut remaining = bytes;
    validate_inventory(&rows[..65], &mut remaining).unwrap();
    validate_inventory(&rows[65..], &mut remaining).unwrap();
    assert_eq!(remaining, 0);
    let mut short = bytes - 1;
    assert!(validate_inventory(&rows, &mut short).is_err());
    snapshot.tracks[0].devices[0].automation = rows;
    assert_eq!(
        Project::from_snapshot(snapshot.clone()).unwrap().snapshot(),
        snapshot
    );
}
#[test]
fn clearing_an_unassigned_parameter_preserves_redo_and_does_not_assign_a_lane() {
    let (mut e, _, device) = fixture();
    e.execute(Command::from(crate::TrackCommand::RenameTrack {
        track: e.project().tracks()[0].id(),
        name: "renamed".into(),
    }))
    .unwrap();
    assert!(e.undo());
    assert!(e.can_redo());
    let original = e.project().clone();
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: ParameterId::from_static(7),
            points: vec![],
        },
    ))
    .unwrap();
    assert_eq!(e.project(), &original);
    assert!(e.can_redo());
    assert!(e.project().device(device).unwrap().automation().is_empty());
}

#[test]
fn shared_source_snapshots_keep_only_one_canonical_envelope_copy() {
    let (mut e, track, _) = fixture();
    let Created::Device(instrument) = e
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let source = e.project().track(track).unwrap().source_id().unwrap();
    for name in ["shared one", "shared two"] {
        let Created::Track(shared) = e
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: shared,
            source: Some(source),
        }))
        .unwrap();
    }
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomation {
            device: instrument,
            parameter: ParameterId::from_static(7),
            points: points(),
        },
    ))
    .unwrap();
    let snapshot = e.project().snapshot();
    assert_eq!(
        snapshot
            .tracks
            .iter()
            .filter(|track| track.instrument.is_some())
            .count(),
        3
    );
    assert!(
        snapshot
            .tracks
            .iter()
            .filter_map(|track| track.instrument.as_ref())
            .all(|instrument| instrument.automation.is_empty())
    );
    assert_eq!(
        snapshot.native_sources[0].devices[0].automation[0].points,
        points()
    );
    assert_eq!(
        Project::from_snapshot(snapshot.clone()).unwrap().snapshot(),
        snapshot
    );
    let mut injected = snapshot;
    injected.tracks[1].instrument.as_mut().unwrap().automation =
        injected.native_sources[0].devices[0].automation.clone();
    assert!(
        Project::from_snapshot(injected).is_err(),
        "even an identical envelope is not a valid binding projection"
    );
}

#[test]
fn typed_host_targets_share_history_bounds_and_keep_identity_across_provider_replacement() {
    let (mut e, _, device) = fixture();
    let initial = e.project().clone();
    for target in [
        DeviceAutomationTarget::HostInputGain,
        DeviceAutomationTarget::HostOutputGain,
    ] {
        e.execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: points(),
            },
        ))
        .unwrap();
    }
    let authored = e.project().clone();
    assert_eq!(authored.device(device).unwrap().automation().len(), 2);
    assert!(
        authored
            .device(device)
            .unwrap()
            .automation_lane(ParameterId::from_static(1))
            .is_none()
    );
    assert_eq!(
        Project::from_snapshot(authored.snapshot()).unwrap(),
        authored
    );
    let replacement =
        NativeDeviceState::new(DeviceTypeId::from_static("test.other-provider"), 1, vec![3])
            .unwrap();
    e.execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
        device,
        state: replacement,
    }))
    .unwrap();
    assert_eq!(
        e.project().device(device).unwrap().automation(),
        authored.device(device).unwrap().automation()
    );
    assert!(e.undo());
    assert_eq!(*e.project(), authored);
    assert!(e.undo());
    assert!(e.undo());
    assert_eq!(*e.project(), initial);
    assert!(e.redo());
    assert!(e.redo());
    assert_eq!(*e.project(), authored);
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target: DeviceAutomationTarget::HostInputGain,
            points: Vec::new(),
        },
    ))
    .unwrap();
    assert!(
        e.project()
            .device(device)
            .unwrap()
            .automation_target(DeviceAutomationTarget::HostInputGain)
            .is_none()
    );
}

#[test]
fn explicit_manual_targets_override_only_touched_lanes_and_reenable_is_one_history_edge() {
    let (mut e, track, device) = fixture();
    let first = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let second = DeviceAutomationTarget::Parameter(ParameterId::from_static(2));
    let targets = [
        first,
        second,
        DeviceAutomationTarget::HostInputGain,
        DeviceAutomationTarget::HostOutputGain,
    ];
    for target in targets {
        e.execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: points(),
            },
        ))
        .unwrap();
    }
    let changed = NativeDeviceState::new(state().type_id(), 1, vec![3, 4]).unwrap();
    e.execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
        device,
        state: changed.clone(),
    }))
    .unwrap();
    assert!(
        !e.project().has_overridden_device_automation(),
        "ordinary state replacement is not a manual parameter touch"
    );
    let reading = e.project().clone();
    // Explicit touch of an unchanged base must still select Base for its lanes.
    e.execute(Command::from(crate::DeviceCommand::ManualDeviceEdit {
        device,
        state: changed.clone(),
        targets: vec![first, DeviceAutomationTarget::HostInputGain],
    }))
    .unwrap();
    let overridden = e.project().clone();
    assert_eq!(overridden.device(device).unwrap().state(), &changed);
    assert!(overridden.has_overridden_device_automation());
    for target in targets {
        let lane = overridden
            .device(device)
            .unwrap()
            .automation_target(target)
            .unwrap();
        assert_eq!(lane.points, points());
        assert_eq!(
            lane.read_selection,
            if [first, DeviceAutomationTarget::HostInputGain].contains(&target) {
                AutomationReadSelection::Base
            } else {
                AutomationReadSelection::Authored
            }
        );
    }
    let reading_targets: Vec<_> = overridden
        .device(device)
        .unwrap()
        .reading_automation()
        .map(|l| l.target)
        .collect();
    assert_eq!(
        reading_targets,
        [second, DeviceAutomationTarget::HostOutputGain]
    );
    assert!(e.undo());
    assert_eq!(e.project(), &reading);
    assert!(e.redo());
    assert_eq!(e.project(), &overridden);
    e.execute(Command::from(
        crate::AutomationCommand::SetDeviceAutomationReadSelection {
            device,
            target: first,
            selection: AutomationReadSelection::Authored,
        },
    ))
    .unwrap();
    let partial = e.project().clone();
    assert_eq!(
        partial
            .device(device)
            .unwrap()
            .automation_target(first)
            .unwrap()
            .read_selection,
        AutomationReadSelection::Authored
    );
    assert_eq!(
        partial
            .device(device)
            .unwrap()
            .automation_target(DeviceAutomationTarget::HostInputGain)
            .unwrap()
            .read_selection,
        AutomationReadSelection::Base
    );
    assert!(e.undo());
    assert_eq!(e.project(), &overridden);
    assert!(e.redo());
    assert_eq!(e.project(), &partial);
    let Created::Device(other) = e
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("other device")
    };
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomationTarget {
            device: other,
            target: first,
            points: points(),
        },
    ))
    .unwrap();
    e.execute(Command::from(crate::DeviceCommand::ManualDeviceEdit {
        device: other,
        state: state(),
        targets: vec![first],
    }))
    .unwrap();
    let before_global = e.project().clone();
    e.execute(Command::from(
        crate::AutomationCommand::ReenableDeviceAutomation,
    ))
    .unwrap();
    let resumed = e.project().clone();
    assert!(!resumed.has_overridden_device_automation());
    assert!(
        resumed
            .automation_devices()
            .flat_map(Device::automation)
            .all(|l| l.points == points())
    );
    assert!(e.undo());
    assert_eq!(e.project(), &before_global);
    assert!(e.redo());
    assert_eq!(e.project(), &resumed);
    // Re-enabling an already reading project is a no-op and preserves redo.
    e.execute(Command::from(crate::TrackCommand::RenameTrack {
        track,
        name: "temporary".into(),
    }))
    .unwrap();
    assert!(e.undo());
    assert!(e.can_redo());
    e.execute(Command::from(
        crate::AutomationCommand::ReenableDeviceAutomation,
    ))
    .unwrap();
    assert!(e.can_redo());
    assert_eq!(e.project(), &resumed);
}

#[test]
fn invalid_manual_target_sets_and_missing_lane_preserve_state_selection_and_redo_atomically() {
    let (mut e, track, device) = fixture();
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target,
            points: points(),
        },
    ))
    .unwrap();
    e.execute(Command::from(crate::TrackCommand::RenameTrack {
        track,
        name: "temporary".into(),
    }))
    .unwrap();
    assert!(e.undo());
    let before = e.project().clone();
    let changed = NativeDeviceState::new(state().type_id(), 1, vec![9, 9]).unwrap();
    for targets in [
        vec![],
        vec![target, target],
        vec![DeviceAutomationTarget::HostOutputGain, target],
        vec![DeviceAutomationTarget::Parameter(ParameterId::from_static(
            0,
        ))],
    ] {
        assert!(
            e.execute(Command::from(crate::DeviceCommand::ManualDeviceEdit {
                device,
                state: changed.clone(),
                targets
            }))
            .is_err()
        );
        assert_eq!(e.project(), &before);
        assert!(e.can_redo());
    }
    assert!(
        e.execute(Command::from(
            crate::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target: DeviceAutomationTarget::HostInputGain,
                selection: AutomationReadSelection::Base
            }
        ))
        .is_err()
    );
    assert_eq!(e.project(), &before);
    assert!(e.can_redo());
    let foreign =
        NativeDeviceState::new(DeviceTypeId::from_static("test.other-provider"), 1, vec![1])
            .unwrap();
    assert!(
        e.execute(Command::from(crate::DeviceCommand::ManualDeviceEdit {
            device,
            state: foreign,
            targets: vec![target]
        }))
        .is_err()
    );
    assert_eq!(e.project(), &before);
    assert!(e.can_redo());
}

#[test]
fn base_selection_retains_authored_evaluation_and_allows_a_longer_curve() {
    let (mut e, _, device) = fixture();
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let retained: Vec<_> = (0..1_024)
        .map(|i| AutomationPoint {
            beat: BeatTime::from_raw(i as u64),
            value: AutomationValue::new(0.5).unwrap(),
            outgoing: AutomationInterpolation::Step,
        })
        .collect();
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target,
            points: retained.clone(),
        },
    ))
    .unwrap();
    e.execute(Command::from(crate::DeviceCommand::ManualDeviceEdit {
        device,
        state: state(),
        targets: vec![target],
    }))
    .unwrap();
    let before = e.project().clone();
    let lane = before
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    assert_eq!(lane.read_selection, AutomationReadSelection::Base);
    assert_eq!(lane.points, retained);
    assert_eq!(
        lane.value_at(BeatTime::ZERO).unwrap().get(),
        0.5,
        "authored curve query is independent of reading selection"
    );
    assert_eq!(
        before.device(device).unwrap().reading_automation().count(),
        0
    );
    let mut extended = retained;
    extended.push(AutomationPoint {
        beat: BeatTime::from_raw(1_024),
        value: AutomationValue::new(0.75).unwrap(),
        outgoing: AutomationInterpolation::Step,
    });
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target,
            points: extended.clone(),
        },
    ))
    .unwrap();
    assert_eq!(
        e.project()
            .device(device)
            .unwrap()
            .automation_target(target)
            .unwrap()
            .points,
        extended
    );
    assert!(e.undo());
    assert_eq!(e.project(), &before);
}

#[test]
fn vst3_automation_uses_raw_ids_and_refuses_replacement_by_a_different_class() {
    let plugin = |class, state| {
        hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new(class).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: [4; 32],
                    info_sha256: [5; 32],
                },
            },
            component: Some(state),
            controller: None,
        })
        .unwrap()
    };
    let class = [1; 16];
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: plugin(class, &[1]),
        }))
        .unwrap()
    else {
        panic!("expected a vst3 device");
    };
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(
                crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: DeviceAutomationTarget::Vst3 {
                        parameter: u32::MAX
                    },
                    points: points(),
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    let zero = DeviceAutomationTarget::Vst3 { parameter: 0 };
    let entry = editor.project().device(device).unwrap();
    assert_eq!(entry.automation_target_class(zero).unwrap(), Some(class));
    assert_eq!(
        entry
            .automation_target_class(DeviceAutomationTarget::HostInputGain)
            .unwrap(),
        None
    );
    assert!(
        entry
            .automation_target_class(DeviceAutomationTarget::Vst3 {
                parameter: u32::MAX
            })
            .is_err()
    );
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: zero,
                points: points(),
            },
        ))
        .unwrap();
    let authored = editor.project().clone();
    assert_eq!(
        authored
            .device(device)
            .unwrap()
            .automation_target(zero)
            .unwrap()
            .points,
        points()
    );
    assert_eq!(
        authored
            .device(device)
            .unwrap()
            .automation_target(zero)
            .unwrap()
            .vst3_class,
        Some(class)
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &authored);
    assert!(
        editor
            .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
                device,
                state: plugin([2; 16], &[2]),
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &authored);
    editor
        .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device,
            state: plugin(class, &[2]),
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .device(device)
            .unwrap()
            .automation_target(zero)
            .is_some()
    );
}

#[test]
fn native_touch_splice_keeps_original_linear_base_and_untouched_recorded_fragments() {
    let (mut editor, _, device) = fixture();
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: points(),
            },
        ))
        .unwrap();
    let value = |n| AutomationValue::new(n).unwrap();
    let span = |start, end, v| DeviceAutomationTouchSpan {
        start: beat(start),
        end: beat(end),
        steps: vec![DeviceAutomationTouchStep {
            beat: beat(start),
            value: value(v),
        }],
    };
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device,
                target,
                spans: vec![span(2, 6, 0.125)],
            },
        ))
        .unwrap();
    let original = editor.project().clone();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device,
                target,
                spans: vec![span(3, 4, 1.0), span(5, 7, 0.0)],
            },
        ))
        .unwrap();
    let lane = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    assert_eq!(lane.points, points());
    for (at, v) in [
        (1, 0.25),
        (2, 0.125),
        (3, 1.0),
        (4, 0.125),
        (5, 0.0),
        (6, 0.0),
        (7, 0.75),
    ] {
        assert_eq!(lane.value_at(beat(at)), Some(value(v)));
    }
    let result = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
    assert!(editor.redo());
    assert_eq!(editor.project(), &result);
    assert!(
        editor
            .execute(Command::from(
                crate::AutomationCommand::SpliceDeviceAutomationTouch {
                    vst3_class: None,
                    device,
                    target,
                    spans: vec![span(3, 6, 1.0), span(5, 7, 0.0)]
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project(), &result);
}

#[test]
fn vst3_touch_splices_require_the_captured_class_and_preserve_history_and_base() {
    let class = [1; 16];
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
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("device")
    };
    let target = DeviceAutomationTarget::Vst3 { parameter: 0 };
    let base = points();
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: base.clone(),
            },
        ))
        .unwrap();
    let original = editor.project().clone();
    let spans = vec![DeviceAutomationTouchSpan {
        start: BeatTime::ONE,
        end: BeatTime::from_quarters(2).unwrap(),
        steps: vec![DeviceAutomationTouchStep {
            beat: BeatTime::ONE,
            value: AutomationValue::new(0.75).unwrap(),
        }],
    }];
    for stamp in [None, Some([2; 16])] {
        assert!(
            editor
                .execute(Command::from(
                    crate::AutomationCommand::SpliceDeviceAutomationTouch {
                        device,
                        target,
                        vst3_class: stamp,
                        spans: spans.clone()
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project(), &original);
    }
    editor
        .execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: Some(class),
                spans,
            },
        ))
        .unwrap();
    let recorded = editor.project().clone();
    let lane = recorded
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    assert_eq!(lane.vst3_class, Some(class));
    assert_eq!(lane.points, base);
    assert_eq!(lane.value_at(BeatTime::ONE).unwrap().get(), 0.75);
    let underlying = original
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    for beat in [
        BeatTime::ZERO,
        BeatTime::from_quarters(2).unwrap(),
        BeatTime::from_quarters(3).unwrap(),
    ] {
        assert_eq!(lane.value_at(beat), underlying.value_at(beat));
    }
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
    assert!(editor.redo());
    assert_eq!(editor.project(), &recorded);
}

#[test]
fn recorded_native_source_effect_lanes_remain_dormant_without_a_receiver() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: "source".into(),
            before_track: None,
            slot: crate::TrackDeviceSlot::Instrument,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("receiver");
    };
    let receiver = editor.project().track(track).unwrap();
    let source = receiver.source_id().unwrap();
    let instrument = receiver.instrument().unwrap().id();
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track,
            source: None,
        }))
        .unwrap();
    let Created::Device(effect) = editor
        .execute(Command::from(crate::DeviceCommand::InsertNestedDevice {
            parent: instrument,
            state: state(),
        }))
        .unwrap()
    else {
        panic!("source effect");
    };
    let target = DeviceAutomationTarget::HostOutputGain;
    let splice = |device| {
        Command::from(crate::AutomationCommand::SpliceDeviceAutomationTouch {
            device,
            target,
            vst3_class: None,
            spans: vec![DeviceAutomationTouchSpan {
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
                steps: vec![DeviceAutomationTouchStep {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.5).unwrap(),
                }],
            }],
        })
    };
    let unbound = editor.project().clone();
    assert!(editor.execute(splice(effect)).is_err());
    assert_eq!(editor.project(), &unbound);
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track,
            source: Some(source),
        }))
        .unwrap();
    assert!(
        editor.execute(splice(instrument)).is_err(),
        "host trims remain an effect contract"
    );
    let before = editor.project().clone();
    editor.execute(splice(effect)).unwrap();
    let recorded = editor.project().clone();
    assert_eq!(
        recorded
            .device(effect)
            .unwrap()
            .automation_target(target)
            .unwrap()
            .touch
            .len(),
        1
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &recorded);
    editor
        .execute(Command::from(
            crate::LinkedSourceEdit::SetNativeSourceReceiver {
                source,
                track: None,
            },
        ))
        .unwrap();
    let reopened = Project::from_snapshot(editor.project().snapshot()).unwrap();
    assert_eq!(
        reopened.device(effect).unwrap().automation(),
        recorded.device(effect).unwrap().automation()
    );
}

#[test]
fn shared_beat_ends_the_incoming_ramp_and_owns_the_outgoing_value() {
    use AutomationInterpolation::Linear;
    let (mut editor, _, device) = fixture();
    let parameter = ParameterId::from_static(7);
    let points = vec![
        point(0, 0.0, Linear),
        point(2, 1.0, Linear),
        point(2, 0.25, Linear),
        point(4, 0.75, Linear),
    ];
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: points.clone(),
            },
        ))
        .unwrap();
    let lane = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(DeviceAutomationTarget::Parameter(parameter))
        .unwrap();
    assert_eq!(lane.points, points);
    for (quarters, expected) in [(1, 0.5), (2, 0.25), (3, 0.5)] {
        assert_eq!(
            lane.value_at(BeatTime::from_quarters(quarters).unwrap())
                .unwrap()
                .get(),
            expected
        );
    }
}

#[test]
fn host_bypass_automation_works_on_all_device_classes_overrides_atomically_and_refuses_modulation()
{
    use crate::{
        AutomationReadSelection, DeviceModulation, DeviceModulationRoute, ElementColor,
        ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId, ModulationSourceId, Modulator,
    };
    use AutomationInterpolation::Step;

    let (mut editor, track, track_effect) = fixture();
    let Created::ReturnTrack(return_track) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("return track");
    };
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        1,
        vec![],
    )
    .unwrap();
    let Created::Device(return_effect) = editor
        .execute(Command::from(crate::DeviceCommand::InsertReturnDevice {
            return_track,
            before: None,
            state: state.clone(),
        }))
        .unwrap()
    else {
        panic!("return effect");
    };
    let Created::Device(main_effect) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: state.clone(),
        }))
        .unwrap()
    else {
        panic!("main effect");
    };
    let Created::Track(midi_track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    let Created::Device(instrument) = editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track: midi_track,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument");
    };
    let Created::Device(midi_proc) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track: midi_track,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi processor");
    };
    let vst3_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([7; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [1; 32],
                info_sha256: [2; 32],
            },
        },
        component: Some(b"vst3"),
        controller: None,
    })
    .unwrap();
    let Created::Device(vst3_effect) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: vst3_state,
        }))
        .unwrap()
    else {
        panic!("vst3 effect");
    };

    let points = vec![point(0, 0.0, Step), point(1, 1.0, Step)];
    for device in [
        track_effect,
        return_effect,
        main_effect,
        instrument,
        midi_proc,
        vst3_effect,
    ] {
        editor
            .execute(Command::from(
                crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: DeviceAutomationTarget::HostBypass,
                    points: points.clone(),
                },
            ))
            .unwrap();
        let entry = editor.project().device(device).unwrap();
        assert!(entry.has_reading_host_bypass_automation());
        assert_eq!(
            entry
                .automation_target(DeviceAutomationTarget::HostBypass)
                .unwrap()
                .vst3_class,
            None
        );
    }

    // Manual ToggleDeviceBypass switches HostBypass lane to Base atomically and Undo restores both.
    let before_toggle = editor.project().clone();
    editor
        .execute(Command::from(crate::DeviceCommand::ToggleDeviceBypass {
            device: track_effect,
        }))
        .unwrap();
    let toggled = editor.project().device(track_effect).unwrap();
    assert!(toggled.bypassed());
    assert!(!toggled.has_reading_host_bypass_automation());
    assert_eq!(
        toggled
            .automation_target(DeviceAutomationTarget::HostBypass)
            .unwrap()
            .read_selection,
        AutomationReadSelection::Base
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before_toggle);
    assert!(editor.redo());
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReenableDeviceAutomation,
        ))
        .unwrap();
    assert!(
        editor
            .project()
            .device(track_effect)
            .unwrap()
            .has_reading_host_bypass_automation()
    );

    // Modulation must explicitly refuse HostBypass as a destination.
    let source = ModulationSourceId::new(1).unwrap();
    let bad_modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: ElementColor::Cyan,
            enabled: true,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.mod.lfo"),
                1,
                vec![],
            )
            .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: editor
                    .project()
                    .device(track_effect)
                    .unwrap()
                    .state()
                    .type_id(),
                target: DeviceAutomationTarget::HostBypass,
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    );
    assert!(bad_modulation.is_err());
}

#[test]
fn section_delete_and_paste_preserve_curved_segment_limits_at_seams() {
    let beat = |q: u64| BeatTime::from_quarters(q).unwrap();
    let (mut editor, _track, device) = fixture();
    let target = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let curve = AutomationInterpolation::Curve(crate::CurveTension::from_millis(600).unwrap());
    let Created::ArrangementSection(s1) = editor
        .execute(Command::from(
            crate::SectionCommand::AddArrangementSection {
                name: "a".into(),
                color: crate::ElementColor::Cyan,
                start: beat(0),
                end: beat(4),
            },
        ))
        .unwrap()
    else {
        panic!("section a");
    };
    let Created::ArrangementSection(s2) = editor
        .execute(Command::from(
            crate::SectionCommand::AddArrangementSection {
                name: "b".into(),
                color: crate::ElementColor::Rose,
                start: beat(4),
                end: beat(8),
            },
        ))
        .unwrap()
    else {
        panic!("section b");
    };
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![
                    point(0, 0.0, curve),
                    point(4, 1.0, AutomationInterpolation::Step),
                    point(8, 0.2, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();

    // Delete [2, 6): the curved prefix [0, 2) must end at its exact curved limit
    // at beat 2 instead of ramping to beat 6's value across the seam.
    let expected_left_limit = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap()
        .value_at(beat(2))
        .unwrap();
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementTime {
                start: beat(2),
                end: beat(6),
            },
        ))
        .unwrap();
    let lane = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    // At beat 2 there must be a two-point seam: incoming curved limit + outgoing suffix (1.0).
    let at_seam: Vec<_> = lane.points.iter().filter(|p| p.beat == beat(2)).collect();
    assert_eq!(
        at_seam.len(),
        2,
        "curve seam must keep incoming and outgoing points"
    );
    assert_eq!(at_seam[0].value, expected_left_limit);
    assert_eq!(at_seam[1].value, AutomationValue::new(1.0).unwrap());
    assert!(editor.undo());

    // Capture s2 (constant 1.0) and paste at beat 2 inside the curved segment [0, 4):
    // prefix [0, 2) must end at expected_left_limit at beat 2, and [6, 8) holds the remainder.
    let clip = std::sync::Arc::new(editor.project().capture_arrangement_section(s2).unwrap());
    let _ = s1;
    editor
        .execute(Command::from(
            crate::SectionCommand::PasteArrangementSection {
                clipboard: clip,
                at: beat(2),
                gap_name: "gap".into(),
                gap_color: crate::ElementColor::Rose,
            },
        ))
        .unwrap();
    let lane = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    let at_paste_start: Vec<_> = lane.points.iter().filter(|p| p.beat == beat(2)).collect();
    assert_eq!(
        at_paste_start.len(),
        2,
        "paste into curved segment must preserve incoming curved limit at seam"
    );
    assert_eq!(at_paste_start[0].value, expected_left_limit);
    assert_eq!(at_paste_start[1].value, AutomationValue::new(1.0).unwrap());
}

#[test]
fn section_edits_preserve_partial_device_curves() {
    use crate::SectionCommand;
    let (mut editor, _, device) = fixture();
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(SectionCommand::AddArrangementSection {
            name: "arc".into(),
            color: crate::ElementColor::Cyan,
            start: beat(2),
            end: beat(6),
        }))
        .unwrap()
    else {
        panic!("section")
    };
    let curve = AutomationInterpolation::Curve(CurveTension::from_millis(800).unwrap());
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: ParameterId::from_static(1),
                points: vec![
                    point(0, 0.0, curve),
                    point(8, 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    let bypass = DeviceAutomationTarget::HostBypass;
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: bypass,
                points: vec![
                    point(0, 0.0, AutomationInterpolation::Linear),
                    point(8, 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    let power = |editor: &Editor| {
        editor
            .project()
            .device(device)
            .unwrap()
            .automation_target(bypass)
            .unwrap()
            .clone()
    };
    let original_power = power(&editor);
    let lane = |editor: &Editor| editor.project().device(device).unwrap().automation()[0].clone();
    let original = lane(&editor);
    let clipboard = std::sync::Arc::new(
        editor
            .project()
            .capture_arrangement_section(section)
            .unwrap(),
    );
    for command in [
        SectionCommand::DuplicateArrangementSection(section),
        SectionCommand::PasteArrangementSection {
            clipboard,
            at: beat(6),
            gap_name: "gap".into(),
            gap_color: crate::ElementColor::Cyan,
        },
        SectionCommand::DeleteArrangementSection(section),
    ] {
        let delete = matches!(command, SectionCommand::DeleteArrangementSection(_));
        editor.execute(Command::from(command)).unwrap();
        let edited = lane(&editor);
        let edited_power = power(&editor);
        for n in 0..=if delete { 4 } else { 12 } {
            let source = if delete && n >= 2 {
                n + 4
            } else if !delete && n >= 6 {
                n - 4
            } else {
                n
            };
            assert_eq!(
                edited_power.value_at(beat(n)),
                original_power.value_at(beat(source)),
                "power at beat {n}"
            );
            let actual = edited.value_at(beat(n)).unwrap().get();
            let expected = original.value_at(beat(source)).unwrap().get();
            // The retained shape is quantized to one millipart of tension.
            assert!(
                (actual - expected).abs() < 0.001,
                "beat {n}: {actual} vs {expected}"
            );
        }
        assert!(editor.undo());
        assert_eq!(lane(&editor), original);
        assert_eq!(power(&editor), original_power);
    }
}

#[test]
fn bypass_holds_between_switches_and_after_touch_release() {
    let at = |n| BeatTime::from_quarters(n).unwrap();
    let lane = DeviceAutomation {
        target: DeviceAutomationTarget::HostBypass,
        read_selection: AutomationReadSelection::Authored,
        vst3_class: None,
        points: vec![
            point(0, 0.0, AutomationInterpolation::Linear),
            point(4, 1.0, AutomationInterpolation::Step),
        ],
        touch: vec![DeviceAutomationTouchSpan {
            start: at(1),
            end: at(2),
            steps: vec![DeviceAutomationTouchStep {
                beat: at(1),
                value: AutomationValue::new(1.0).unwrap(),
            }],
        }],
    };
    for (beat, expected) in [(0, 0.0), (1, 1.0), (2, 0.0), (3, 0.0), (4, 1.0)] {
        assert_eq!(
            lane.value_at(at(beat)).unwrap().get(),
            expected,
            "beat {beat}"
        );
    }
}
