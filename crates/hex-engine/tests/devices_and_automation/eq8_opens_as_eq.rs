//! EQ replaced EQ8. A song that holds an EQ8 opens with an EQ that sounds the
//! same, or the conversion names the track whose sound can differ.
use hex_devices::eq::eq8::{EQ8_TYPE_ID, Eq8State};
use hex_devices::eq::{EQ_TYPE_ID, EqState, NodeId, NodeKind, NodeParameter};
use hex_engine::eq8_conversion::{Eq8Conversion, project_with_eq, unit_with_eq};
use hex_engine::{Audio, Frame, PreparedRevision, SessionPlayback, SessionPlaybackCommand};
use hex_lattice_contract::{
    DeviceAutomationTarget as Target, NativeDeviceState, ParameterId, ParameterValue as V,
};
use hex_project::{
    AssetId, AutomationInterpolation as Curve, AutomationPoint, AutomationReadSelection,
    AutomationValue, BeatTime, ClipCommand, Command, Created, DeviceAutomation, DeviceCommand,
    DeviceComparison, DeviceId, DeviceModulation, DeviceModulationRoute, DeviceSnapshot,
    DeviceVariant, Editor, ElementColor, ModulationAmount, ModulationDestination,
    ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator, Project,
    TrackDeviceAutomationSnapshot, TrackId,
};
use std::{collections::BTreeMap, sync::Arc};

const RATE: u32 = 8_000;
const FRAMES: usize = 8_000;
/// `eq8_recordings.txt` holds every 41st frame that the last EQ8 rendered.
const STRIDE: usize = 41;

struct Song {
    editor: Editor,
    track: TrackId,
    asset: AssetId,
    device: DeviceId,
}

/// Parameter numbers of EQ8, as older projects store them.
mod p {
    use super::ParameterId;

    const fn band(bank: u32, band: u32, field: u32) -> ParameterId {
        ParameterId::from_static(bank * 40 + band * 5 + field + 1)
    }
    pub const fn enabled(bank: u32, index: u32) -> ParameterId {
        band(bank, index, 0)
    }
    pub const fn kind(bank: u32, index: u32) -> ParameterId {
        band(bank, index, 1)
    }
    pub const fn frequency(bank: u32, index: u32) -> ParameterId {
        band(bank, index, 2)
    }
    pub const fn gain(bank: u32, index: u32) -> ParameterId {
        band(bank, index, 3)
    }
    pub const fn q(bank: u32, index: u32) -> ParameterId {
        band(bank, index, 4)
    }
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(202);
}

fn eq8(values: &[(ParameterId, V)]) -> NativeDeviceState {
    let mut state = Eq8State::default();
    for &(id, value) in values {
        let index = id.value() as usize - 1;
        let band = &mut state.banks[index / 40][index % 40 / 5];
        match (index % 5, value) {
            (0, V::Bool(value)) => band.enabled = value,
            (1, V::Choice(value)) => band.kind = value as u8,
            (2, V::Float(value)) => band.frequency_hz = value,
            (3, V::Float(value)) => band.gain_db = value,
            (4, V::Float(value)) => band.q = value,
            _ => panic!("not a band parameter"),
        }
    }
    state.encode().unwrap()
}

/// One band of every type, all switched on.
fn every_type() -> NativeDeviceState {
    let mut values = Vec::new();
    for band in 0..8 {
        values.extend([
            (p::enabled(0, band), V::Bool(true)),
            (p::kind(0, band), V::Choice(band)),
            (p::frequency(0, band), V::Float(150.0 + 300.0 * band as f32)),
            (p::gain(0, band), V::Float(4.0)),
            (p::q(0, band), V::Float(0.8)),
        ]);
    }
    // The cuts would leave next to nothing to compare at their own places.
    for (band, hz) in [(3, 60.0), (4, 40.0), (5, 3_000.0), (6, 3_500.0)] {
        values.push((p::frequency(0, band), V::Float(hz)));
    }
    eq8(&values)
}

impl Song {
    fn new(state: NativeDeviceState) -> Self {
        let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(ClipCommand::ImportPreparedAudioTrack {
                name: "bass".into(),
                path: "bass.wav".into(),
                source_sample_rate: RATE,
                source_frames: FRAMES as u64,
                playback_frames: FRAMES as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Device(device) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("device")
        };
        Self {
            editor,
            track,
            asset,
            device,
        }
    }
    fn edit(&mut self, edit: impl FnOnce(&mut DeviceSnapshot, &mut u64)) {
        let mut snapshot = self.editor.project().snapshot();
        let mut next = snapshot.next_id;
        edit(&mut snapshot.tracks[0].devices[0], &mut next);
        snapshot.next_id = next;
        self.editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
    }
    fn convert(&self) -> (Project, Eq8Conversion) {
        project_with_eq(self.editor.project()).unwrap().unwrap()
    }
    fn render(&self, project: &Project) -> Vec<Frame> {
        let mut seed = 1u32;
        let noise = (0..FRAMES)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let value = (seed >> 16) as f32 / 65_536.0 - 0.5;
                [value * 0.25, value * -0.125]
            })
            .collect();
        let media = BTreeMap::from([(self.asset, Audio::new(RATE, noise).unwrap())]);
        let revision = PreparedRevision::prepare(
            project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap();
        let mut playback = SessionPlayback::new(Arc::new(revision)).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut output = vec![[0.0; 2]; FRAMES];
        for block in output.chunks_mut(64) {
            playback.render(block).unwrap();
        }
        output
    }
    /// The difference from the recorded EQ8, relative to its level. Moving controls glide for a
    /// few milliseconds, where the two devices are not identical.
    fn difference(&self, recording: &str) -> f32 {
        let old: Vec<f32> = include_str!("eq8_recordings.txt")
            .lines()
            .find_map(|line| line.strip_prefix(recording)?.strip_prefix(' '))
            .expect("recording")
            .split(' ')
            .map(|word| f32::from_bits(u32::from_str_radix(word, 16).unwrap()))
            .collect();
        let new: Vec<f32> = self
            .render(&self.convert().0)
            .into_iter()
            .step_by(STRIDE)
            .flatten()
            .collect();
        assert_eq!(old.len(), new.len());
        let level = |values: &[f32]| {
            (values.iter().map(|v| v * v).sum::<f32>() / values.len() as f32).sqrt()
        };
        let song = level(&old);
        assert!(song > 0.01);
        let difference: Vec<_> = old.iter().zip(&new).map(|(a, b)| a - b).collect();
        level(&difference) / song
    }
}

/// Points at sixteenths of the two beats that the song lasts.
fn lane(target: Target, points: &[(u64, f32, Curve)]) -> DeviceAutomation {
    DeviceAutomation {
        read_selection: AutomationReadSelection::Authored,
        target,
        vst3_class: None,
        points: points
            .iter()
            .map(|&(sixteenth, value, outgoing)| AutomationPoint {
                beat: BeatTime::from_ratio(sixteenth, 4).unwrap(),
                value: AutomationValue::new(value).unwrap(),
                outgoing,
            })
            .collect(),
        touch: Vec::new(),
    }
}

fn set_lanes(device: &mut DeviceSnapshot, mut lanes: Vec<DeviceAutomation>) {
    lanes.sort_by_key(|lane| lane.target);
    device.automation = lanes;
}

fn modulate(next: &mut u64, destination: ModulationDestination) -> DeviceModulation {
    let source = ModulationSourceId::new(*next).unwrap();
    let route = ModulationRouteId::new(*next + 1).unwrap();
    *next += 2;
    DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: ElementColor::default(),
            enabled: true,
            state: hex_devices::modulation::curve::Settings::default()
                .encode()
                .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: route,
            source,
            output: ModulationOutputId::MAIN,
            destination,
            amount: ModulationAmount::new(0.3).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap()
}

fn own(target: ParameterId) -> ModulationDestination {
    ModulationDestination::Device {
        device_type: EQ8_TYPE_ID,
        target: Target::Parameter(target),
        vst3_class: None,
    }
}

#[test]
fn an_eq8_with_automation_and_modulation_opens_as_an_eq_that_sounds_the_same() {
    let state = every_type()
        .with_input_gain_millidb(1_500)
        .unwrap()
        .with_output_gain_millidb(-2_500)
        .unwrap();
    let mut song = Song::new(state);
    song.edit(|device, next| {
        set_lanes(
            device,
            vec![
                lane(
                    Target::Parameter(p::frequency(0, 1)),
                    &[(0, 0.3, Curve::Linear), (6, 0.7, Curve::Linear)],
                ),
                lane(
                    Target::Parameter(p::gain(0, 0)),
                    &[(0, 0.2, Curve::Linear), (4, 0.8, Curve::Linear)],
                ),
                lane(
                    Target::Parameter(p::OUTPUT_GAIN),
                    &[(0, 0.05, Curve::Linear), (4, 0.1, Curve::Linear)],
                ),
                lane(Target::HostOutputGain, &[(0, 0.5, Curve::Step)]),
            ],
        );
        device.modulation = modulate(next, own(p::q(0, 7)));
    });
    assert!(song.difference("moving") < 0.04);
    let (project, report) = song.convert();
    assert_eq!(report.converted, 1);
    assert!(report.changed_sound.is_empty());
    let device = project.device(song.device).unwrap();
    assert_eq!(device.state().type_id(), EQ_TYPE_ID);
    assert_eq!(device.state().input_gain_millidb(), 1_500);
    assert_eq!(device.state().output_gain_millidb(), -2_500);
    assert_eq!(device.automation().len(), 4);
    assert_eq!(EqState::decode(device.state()).unwrap().nodes.len(), 40);
    assert!(project_with_eq(&project).unwrap().is_none());
}

#[test]
fn both_ab_states_convert_with_the_same_node_identities() {
    let mut song = Song::new(every_type());
    song.edit(|device, _| {
        device.bypassed = true;
        device.comparison = Some(DeviceComparison::new(
            DeviceVariant::B,
            eq8(&[
                (p::enabled(0, 2), V::Bool(true)),
                (p::gain(0, 2), V::Float(9.0)),
            ]),
        ));
    });
    let (project, report) = song.convert();
    assert!(report.changed_sound.is_empty());
    let device = project.device(song.device).unwrap();
    assert!(device.bypassed());
    let comparison = device.comparison().unwrap();
    assert_eq!(comparison.active(), DeviceVariant::B);
    let active = EqState::decode(device.state()).unwrap();
    let stored = EqState::decode(comparison.inactive()).unwrap();
    let ids = |state: &EqState| state.nodes.iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids(&active), ids(&stored));
    assert_eq!(stored.nodes[2].gain_db, 9.0);
}

#[test]
fn automated_filter_types_play_the_same_types() {
    let mut song = Song::new(eq8(&[
        (p::enabled(0, 4), V::Bool(true)),
        (p::gain(0, 4), V::Float(6.0)),
    ]));
    let every = [0, 3, 4, 5, 6, 7];
    for (curve, recording) in [(Curve::Step, "types-step"), (Curve::Linear, "types-linear")] {
        let points: Vec<_> = every
            .iter()
            .enumerate()
            .map(|(index, &kind)| (index as u64, kind as f32 / 7.0, curve))
            .collect();
        song.edit(|device, _| {
            set_lanes(
                device,
                vec![lane(Target::Parameter(p::kind(0, 4)), &points)],
            );
        });
        assert!(song.difference(recording) < 0.04);
        let (project, report) = song.convert();
        assert!(report.changed_sound.is_empty());
        let lanes = project.device(song.device).unwrap().automation();
        // The type and its slope.
        assert_eq!(
            lanes.iter().map(|l| l.points.len()).collect::<Vec<_>>(),
            [every.len(); 2]
        );
    }
}

#[test]
fn an_eq8_that_does_not_move_sounds_identical() {
    assert_eq!(Song::new(every_type()).difference("still"), 0.0);
}

#[test]
fn a_shelf_that_moves_is_reported_and_keeps_its_authored_shape() {
    let shelf = eq8(&[
        (p::enabled(0, 1), V::Bool(true)),
        (p::kind(0, 1), V::Choice(1)),
        (p::frequency(0, 1), V::Float(600.0)),
        (p::gain(0, 1), V::Float(8.0)),
        (p::q(0, 1), V::Float(0.7)),
    ]);
    let mut song = Song::new(shelf.clone());
    let level = NodeParameter::Gain.normalized(V::Float(8.0)).unwrap();
    song.edit(|device, _| {
        set_lanes(
            device,
            vec![lane(
                Target::Parameter(p::gain(0, 1)),
                &[(0, level, Curve::Step)],
            )],
        );
    });
    let (project, report) = song.convert();
    assert_eq!(report.changed_sound, ["bass"]);
    assert_eq!(
        EqState::decode(project.device(song.device).unwrap().state())
            .unwrap()
            .nodes[1]
            .kind,
        NodeKind::LowShelf
    );
    // While the automation holds the authored gain, nothing changes.
    assert!(song.difference("held-shelf") < 0.04);

    // A band that is off never sounds, so it needs no mention.
    let mut off = Eq8State::decode(&shelf).unwrap();
    off.banks[0][1].enabled = false;
    song.edit(|device, _| device.state = off.encode().unwrap());
    assert!(song.convert().1.changed_sound.is_empty());
}

#[test]
fn a_filter_type_that_reaches_a_shelf_or_is_modulated_is_reported() {
    let state = eq8(&[(p::enabled(0, 1), V::Bool(true))]);
    let mut song = Song::new(state.clone());
    song.edit(|device, _| {
        set_lanes(
            device,
            vec![lane(
                Target::Parameter(p::kind(0, 1)),
                &[(0, 0.0, Curve::Step), (2, 1.0 / 7.0, Curve::Step)],
            )],
        );
    });
    assert_eq!(song.convert().1.changed_sound, ["bass"]);
    let mut song = Song::new(state);
    song.edit(|device, next| device.modulation = modulate(next, own(p::kind(0, 1))));
    let (project, report) = song.convert();
    assert_eq!(report.changed_sound, ["bass"]);
    song.render(&project);
}

#[test]
fn modulation_from_another_device_and_automation_in_a_group_follow_the_eq() {
    let mut song = Song::new(eq8(&[(p::enabled(0, 1), V::Bool(true))]));
    let utility = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let device = song.device;
    song.editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: song.track,
            before: Some(device),
            state: utility,
        }))
        .unwrap();
    song.edit(|utility, next| {
        utility.modulation = modulate(
            next,
            ModulationDestination::PeerDevice {
                device,
                device_type: EQ8_TYPE_ID,
                target: Target::Parameter(p::frequency(0, 1)),
                vst3_class: None,
            },
        );
    });
    assert!(song.difference("peer") < 0.04);

    // The same EQ8 on a group, with a lane that a track inside writes for it.
    let Created::Track(group) = song
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[song.track]).unwrap(),
            name: "band".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let mut snapshot = song.editor.project().snapshot();
    let player = snapshot
        .tracks
        .iter()
        .position(|track| track.id == song.track.value())
        .unwrap();
    let eq = snapshot.tracks[player].devices.pop().unwrap();
    snapshot.tracks[player].devices.clear();
    let owner = snapshot
        .tracks
        .iter()
        .position(|track| track.id == group.value())
        .unwrap();
    snapshot.tracks[owner].devices.push(eq);
    snapshot
        .group_device_automation
        .push(TrackDeviceAutomationSnapshot {
            track: song.track.value(),
            device: device.value(),
            lanes: vec![lane(
                Target::Parameter(p::frequency(0, 1)),
                &[(0, 0.5, Curve::Step)],
            )],
        });
    let project = Project::from_snapshot(snapshot).unwrap();
    let (converted, _) = project_with_eq(&project).unwrap().unwrap();
    let node = EqState::decode(converted.device(device).unwrap().state())
        .unwrap()
        .nodes[1]
        .id;
    assert_eq!(
        converted.snapshot().group_device_automation[0].lanes[0].target,
        Target::Parameter(node.parameter(NodeParameter::Frequency).unwrap())
    );
}

#[test]
fn a_stored_track_sound_keeps_the_node_identities_of_the_live_eq() {
    let mut song = Song::new(every_type());
    song.editor
        .execute(Command::from(DeviceCommand::CaptureTrackSound {
            track: song.track,
            slot: DeviceVariant::A,
            overwrite: false,
        }))
        .unwrap();
    let (project, _) = song.convert();
    let sound = project.track_sound(song.track, DeviceVariant::A).unwrap();
    assert_eq!(
        EqState::decode(&sound.unit.nodes()[0].state).unwrap(),
        EqState::decode(project.device(song.device).unwrap().state()).unwrap()
    );
}

#[test]
fn a_device_preset_opens_with_an_eq() {
    let mut song = Song::new(every_type());
    song.edit(|device, next| device.modulation = modulate(next, own(p::gain(0, 1))));
    let unit = song
        .editor
        .project()
        .capture_portable_device_unit(song.device)
        .unwrap();
    let unit = unit_with_eq(unit).unwrap();
    let state = EqState::decode(&unit.nodes()[0].state).unwrap();
    assert_eq!(state.nodes[0].id, NodeId::new(1).unwrap());
    assert!(matches!(
        unit.nodes()[0].modulation.routes()[0].destination,
        ModulationDestination::Device { device_type, target, .. }
            if device_type == EQ_TYPE_ID
                && target == Target::Parameter(
                    NodeId::new(2).unwrap().parameter(NodeParameter::Gain).unwrap()
                )
    ));
}
