use super::*;
use crate::{
    AutomationCommand, Command, DeviceCommand, Editor, TrackCommand, TrackSelectionIds,
    default_instrument_state,
};
use hex_lattice_contract::ParameterId;

const LEVEL: DeviceAutomationTarget =
    DeviceAutomationTarget::Parameter(match ParameterId::new(1) {
        Ok(id) => id,
        Err(_) => panic!(),
    });
const SWITCH: DeviceAutomationTarget = DeviceAutomationTarget::HostBypass;

/// A made-up catalogue: every parameter rests at 0.25, switches cannot add up.
fn reader(_: &Device, target: DeviceAutomationTarget) -> Option<ParameterReading> {
    matches!(target, DeviceAutomationTarget::Parameter(_)).then_some(ParameterReading {
        value: 0.25,
        scale: AutomationScale::IDENTITY,
    })
}

struct Fixture {
    editor: Editor,
    a: TrackId,
    b: TrackId,
    group: TrackId,
    device: DeviceId,
}

fn beat(quarters: u64) -> BeatTime {
    BeatTime::from_quarters(quarters).unwrap()
}

fn point(quarter: u64, value: f32, outgoing: AutomationInterpolation) -> AutomationPoint {
    AutomationPoint {
        beat: beat(quarter),
        value: AutomationValue::new(value).unwrap(),
        outgoing,
    }
}

fn ramp(from: f32, to: f32) -> Vec<AutomationPoint> {
    vec![
        point(0, from, AutomationInterpolation::Linear),
        point(4, to, AutomationInterpolation::Step),
    ]
}

fn hold(value: f32) -> Vec<AutomationPoint> {
    vec![point(0, value, AutomationInterpolation::Step)]
}

impl Fixture {
    fn new() -> Self {
        let project = Project::new(48_000).unwrap();
        let mut editor = Editor::new(project.with_parameter_reader(reader).unwrap(), 32).unwrap();
        let [a, b] = ["a", "b"].map(|name| {
            let command = TrackCommand::AddTrack { name: name.into() };
            match editor.execute(Command::from(command)).unwrap() {
                Created::Track(id) => id,
                other => panic!("{other:?}"),
            }
        });
        let Created::Track(group) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[a, b]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let Created::Device(device) = editor
            .execute(Command::from(DeviceCommand::InsertInstrument {
                track: group,
                state: default_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("instrument")
        };
        Self {
            editor,
            a,
            b,
            group,
            device,
        }
    }

    fn own(&mut self, target: DeviceAutomationTarget, points: Vec<AutomationPoint>) {
        let device = self.device;
        self.run(AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target,
            points,
        });
    }

    fn inside(
        &mut self,
        track: TrackId,
        target: DeviceAutomationTarget,
        points: Vec<AutomationPoint>,
    ) {
        let device = self.device;
        self.run(AutomationCommand::ReplaceGroupDeviceAutomation {
            track,
            device,
            target,
            points,
        });
    }

    fn run(&mut self, command: impl Into<Command>) {
        self.editor.execute(command.into()).unwrap();
    }

    fn heard(&self, target: DeviceAutomationTarget, quarter: u64) -> Option<f32> {
        let device = self.editor.project().device(self.device).unwrap();
        let lane = device.playback_automation_target(target)?;
        lane.value_at(beat(quarter)).map(AutomationValue::get)
    }

    #[track_caller]
    fn assert_heard(&self, expected: [f32; 3]) {
        for (quarter, expected) in [0, 2, 4].into_iter().zip(expected) {
            let heard = self.heard(LEVEL, quarter).unwrap();
            assert!(
                (heard - expected).abs() < 1e-6,
                "beat {quarter}: {heard} instead of {expected}"
            );
        }
    }
}

#[test]
fn offsets_of_two_tracks_add_to_the_group_lane() {
    let mut f = Fixture::new();
    f.own(LEVEL, ramp(0.2, 0.6));
    f.inside(f.a, LEVEL, hold(0.6));
    f.inside(f.b, LEVEL, ramp(0.5, 0.55));
    f.assert_heard([0.4, 0.65, 0.9]);
    // The lanes themselves stay as written.
    let project = f.editor.project();
    let own = project.device(f.device).unwrap().automation_target(LEVEL);
    assert_eq!(own.unwrap().points, ramp(0.2, 0.6));

    assert!(f.editor.undo());
    f.assert_heard([0.4, 0.6, 0.8]);
    assert!(f.editor.undo());
    f.assert_heard([0.2, 0.4, 0.6]);
    assert!(f.editor.redo());
    f.assert_heard([0.4, 0.6, 0.8]);
}

#[test]
fn without_a_group_lane_offsets_start_from_the_knob() {
    let mut f = Fixture::new();
    f.inside(f.a, LEVEL, ramp(0.5, 0.75));
    f.assert_heard([0.25, 0.5, 0.75]);
}

#[test]
fn a_sum_past_the_range_stops_at_its_end_without_bending_the_rest() {
    let mut f = Fixture::new();
    f.own(LEVEL, ramp(0.0, 1.0));
    f.inside(f.a, LEVEL, hold(0.75));
    // 0.5 at the start, reaches 1.0 at the second beat and stays there.
    f.assert_heard([0.5, 1.0, 1.0]);
    let quarter = f.heard(LEVEL, 1).unwrap();
    assert!((quarter - 0.75).abs() < 1e-6);
}

#[test]
fn a_bend_keeps_its_shape_and_two_bends_stay_close_to_their_sum() {
    let tension = crate::CurveTension::from_millis(700).unwrap();
    let bend = |from, to| {
        let mut points = ramp(from, to);
        points[0].outgoing = AutomationInterpolation::Curve(tension);
        points
    };
    let mut f = Fixture::new();
    f.own(LEVEL, bend(0.0, 0.4));
    f.inside(f.a, LEVEL, hold(0.6));
    let middle = tension.shape(0.5) as f32;
    f.assert_heard([0.2, 0.2 + 0.4 * middle, 0.6]);

    f.inside(f.b, LEVEL, bend(0.5, 0.6));
    f.assert_heard([0.2, 0.2 + 0.6 * middle, 0.8]);
    for step in 0..=64_u64 {
        let raw = beat(4).raw() * step / 64;
        let project = f.editor.project();
        let lane = project
            .device(f.device)
            .unwrap()
            .playback_automation_target(LEVEL)
            .unwrap();
        let heard = lane.value_at(BeatTime::from_raw(raw)).unwrap().get();
        let expected = 0.2 + 0.6 * tension.shape(step as f64 / 64.0) as f32;
        assert!(
            (heard - expected).abs() < 2e-3,
            "{step}: {heard} {expected}"
        );
    }
}

#[test]
fn a_switch_follows_the_group_and_else_the_topmost_track() {
    let mut f = Fixture::new();
    f.inside(f.b, SWITCH, hold(1.0));
    assert_eq!(f.heard(SWITCH, 0), Some(1.0));
    f.inside(f.a, SWITCH, hold(0.0));
    assert_eq!(f.heard(SWITCH, 0), Some(0.0));
    f.own(SWITCH, hold(1.0));
    assert_eq!(f.heard(SWITCH, 0), Some(1.0));
}

#[test]
fn lanes_only_count_while_the_track_plays_the_group() {
    let mut f = Fixture::new();
    f.inside(f.a, LEVEL, hold(0.75));
    assert_eq!(f.heard(LEVEL, 0), Some(0.75));
    let ids = TrackSelectionIds::new(&[f.a]).unwrap();
    let place = |parent_group| TrackCommand::ReparentTracks {
        tracks: ids.clone(),
        destination: crate::TrackDestination {
            parent_group,
            before: None,
        },
    };
    f.run(place(None));
    assert_eq!(f.heard(LEVEL, 0), None);
    assert!(f.editor.project().has_group_device_automation());
    f.run(place(Some(f.group)));
    assert_eq!(f.heard(LEVEL, 0), Some(0.75));

    let outside = AutomationCommand::ReplaceGroupDeviceAutomation {
        track: f.group,
        device: f.device,
        target: LEVEL,
        points: hold(0.5),
    };
    assert!(f.editor.execute(outside.into()).is_err());

    f.run(DeviceCommand::RemoveInstrument { track: f.group });
    let playing = f
        .editor
        .project()
        .devices()
        .find(|device| device.id() == f.device);
    assert!(playing.is_none_or(|device| device.combined_automation.is_none()));
    assert!(f.editor.undo());
    assert_eq!(f.heard(LEVEL, 0), Some(0.75));
}

#[test]
fn time_edits_on_one_track_change_only_its_own_lane() {
    let mut f = Fixture::new();
    f.own(LEVEL, ramp(0.0, 0.4));
    f.inside(f.a, LEVEL, ramp(0.5, 0.6));
    let range = crate::TimeRange::new(vec![f.a], 0, 48_000).unwrap();
    f.run(crate::ClipCommand::DeleteTimeRange { range });
    let project = f.editor.project();
    let own = project.device(f.device).unwrap().automation_target(LEVEL);
    assert_eq!(own.unwrap().points, ramp(0.0, 0.4));
    let lane = project.track(f.a).unwrap();
    let lane = lane.group_device_lane(f.device, LEVEL).unwrap();
    assert_ne!(lane.points, ramp(0.5, 0.6));
}

#[test]
fn a_duplicated_group_automates_its_own_instrument() {
    let mut f = Fixture::new();
    f.inside(f.a, LEVEL, hold(0.75));
    let clipboard = f
        .editor
        .project()
        .capture_tracks(&TrackSelectionIds::new(&[f.group]).unwrap(), false)
        .unwrap();
    f.run(TrackCommand::PasteTracks {
        clipboard: std::sync::Arc::new(clipboard),
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    });
    let project = f.editor.project();
    let copy = project
        .tracks()
        .iter()
        .filter(|track| track.is_group())
        .find(|track| track.id() != f.group)
        .unwrap();
    let device = copy.instrument().unwrap().id();
    assert_ne!(device, f.device);
    let player = project.group_instrument_players(copy.id()).next().unwrap();
    assert!(player.group_device_lane(device, LEVEL).is_some());
    assert!(player.group_device_lane(f.device, LEVEL).is_none());
}

#[test]
fn saving_keeps_the_lanes_and_a_bounce_keeps_the_sound() {
    let mut f = Fixture::new();
    f.own(LEVEL, ramp(0.2, 0.6));
    f.inside(f.a, LEVEL, hold(0.6));
    let project = f.editor.project();
    let restored = Project::from_snapshot(project.snapshot())
        .unwrap()
        .with_parameter_reader(reader)
        .unwrap();
    assert_eq!(&restored, project);

    let mut flat = project.snapshot_for_bounce();
    flat.retain_clip_aliases_after_projection();
    let flat = Project::from_snapshot(flat).unwrap();
    assert!(!flat.has_group_device_automation());
    let heard = |project: &Project| {
        let device = project.device(f.device).unwrap();
        device.playback_automation().to_vec()
    };
    assert_eq!(heard(&flat), heard(project));
}

#[test]
fn the_final_curve_follows_an_edit_before_it_lands() {
    let mut f = Fixture::new();
    let own = |f: &Fixture| {
        f.editor
            .project()
            .final_automation(f.device, LEVEL, None)
            .is_some()
    };
    f.own(LEVEL, ramp(0.2, 0.6));
    assert!(!own(&f), "no track changes the group's curve yet");
    f.inside(f.a, LEVEL, hold(0.6));
    assert!(own(&f));
    let tracks: Vec<_> = f
        .editor
        .project()
        .tracks_automating(f.device, LEVEL)
        .collect();
    assert_eq!(tracks, [f.a]);

    let shown = |f: &Fixture, track, points: &[AutomationPoint]| {
        f.editor
            .project()
            .final_automation(f.device, LEVEL, Some(EditedLane { track, points }))
            .map(|lane| lane.points.clone())
    };
    // Another track's first lane, a changed lane, and the group's own curve.
    let first = shown(&f, Some(f.b), &ramp(0.5, 0.55));
    f.inside(f.b, LEVEL, ramp(0.5, 0.55));
    assert_eq!(first, shown(&f, Some(f.b), &ramp(0.5, 0.55)));
    let lands = |f: &Fixture| {
        f.editor
            .project()
            .final_automation(f.device, LEVEL, None)
            .map(|lane| lane.points.clone())
    };
    assert_eq!(first, lands(&f));
    let moved = shown(&f, None, &ramp(0.1, 0.3));
    f.own(LEVEL, ramp(0.1, 0.3));
    assert_eq!(moved, lands(&f));
    // Deleting the last lane inside leaves only the group's own curve.
    f.inside(f.b, LEVEL, Vec::new());
    assert_eq!(shown(&f, Some(f.a), &[]), None);
}

#[test]
fn a_switch_with_its_own_group_lane_has_no_other_final_curve() {
    let mut f = Fixture::new();
    f.inside(f.a, SWITCH, hold(1.0));
    let project = f.editor.project();
    assert!(project.final_automation(f.device, SWITCH, None).is_some());
    f.own(SWITCH, hold(0.0));
    let project = f.editor.project();
    assert!(project.final_automation(f.device, SWITCH, None).is_none());
}
