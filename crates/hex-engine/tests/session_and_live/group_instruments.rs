//! An instrument on a group sounds like one track holding all the notes of the
//! tracks inside, and those tracks keep their own mute, solo and mixer path.
use hex_devices::SineTable;
use hex_engine::{Frame, LaunchQuantization, PreparedRevision};
use hex_engine::{SessionPlayback, SessionPlaybackCommand};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{
    BeatTime, Command, Created, DeviceCommand, Editor, MidiCommand, Project, TrackCommand, TrackId,
    TrackSelectionIds,
};
use std::{collections::BTreeMap, sync::Arc};

const FRAMES: usize = 6_000;

struct Song {
    editor: Editor,
}

impl Song {
    fn new() -> Self {
        Self {
            editor: Editor::new(Project::new(8_000).unwrap(), 64).unwrap(),
        }
    }
    fn run(&mut self, command: impl Into<Command>) -> Created {
        self.editor.execute(command.into()).unwrap()
    }
    fn track(&mut self, notes: &[(u64, u8)]) -> TrackId {
        let Created::Track(track) = self.run(TrackCommand::AddTrack {
            name: "track".into(),
        }) else {
            panic!("track")
        };
        if !notes.is_empty() {
            let Created::Clip(clip) = self.run(MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }) else {
                panic!("clip")
            };
            for &(quarter, pitch) in notes {
                self.run(MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::from_quarters(quarter).unwrap(),
                    duration: BeatTime::ONE,
                    pitch,
                    channel: 0,
                    velocity: 100,
                });
            }
        }
        track
    }
    fn instrument(&mut self, track: TrackId) {
        let state = hex_project::test_instrument_state().unwrap();
        self.run(DeviceCommand::InsertInstrument { track, state });
    }
    /// A synth that keeps running state, unlike the default instrument.
    fn operator(&mut self, track: TrackId) {
        let state = hex_devices::operator_state::OPERATOR_METADATA
            .default_state()
            .unwrap();
        self.run(DeviceCommand::InsertInstrument { track, state });
    }
    fn group(&mut self, tracks: &[TrackId]) -> TrackId {
        let Created::Track(group) = self.run(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(tracks).unwrap(),
            name: "group".into(),
        }) else {
            panic!("group")
        };
        group
    }
    fn gain(&mut self, track: TrackId, gain: f32) {
        self.run(TrackCommand::Gain { track, gain });
    }
    fn playback(&self) -> SessionPlayback {
        let revision = PreparedRevision::prepare(
            self.editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap();
        SessionPlayback::new(Arc::new(revision)).unwrap()
    }
    fn render(&self) -> Vec<Frame> {
        let mut playback = self.playback();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        render(&mut playback)
    }
}

fn render(playback: &mut SessionPlayback) -> Vec<Frame> {
    let mut output = vec![[0.0; 2]; FRAMES];
    for chunk in output.chunks_mut(64) {
        playback.render(chunk).unwrap();
    }
    output
}

fn assert_same(actual: &[Frame], expected: &[Frame]) {
    assert!(
        expected.iter().any(|frame| frame[0].abs() > 0.01),
        "the reference is silent"
    );
    for (index, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4,
            "frame {index}: {a:?} expected {b:?}"
        );
    }
}

/// One ordinary track with these notes at a fader level.
fn reference(notes: &[(u64, u8)], gain: f32) -> Vec<Frame> {
    let mut song = Song::new();
    let track = song.track(notes);
    song.instrument(track);
    song.gain(track, gain);
    song.render()
}

fn grouped() -> (Song, TrackId, TrackId, TrackId) {
    let mut song = Song::new();
    let a = song.track(&[(0, 60), (1, 62)]);
    let b = song.track(&[(0, 67)]);
    let group = song.group(&[a, b]);
    song.instrument(group);
    song.gain(group, 0.5);
    (song, a, b, group)
}

fn on_control(run: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn both_tracks_play_the_group_instrument_through_its_fader() {
    on_control(|| {
        let (song, ..) = grouped();
        assert_same(
            &song.render(),
            &reference(&[(0, 60), (0, 67), (1, 62)], 0.5),
        );
    });
}

#[test]
fn mute_and_solo_inside_the_group_affect_only_that_tracks_notes() {
    on_control(|| {
        let (mut song, a, b, group) = grouped();
        let only_a = reference(&[(0, 60), (1, 62)], 0.5);
        song.run(TrackCommand::Mute {
            track: b,
            muted: true,
        });
        assert_same(&song.render(), &only_a);
        song.run(TrackCommand::Mute {
            track: b,
            muted: false,
        });
        song.run(TrackCommand::ToggleSolo {
            track: a,
            exclusive: false,
        });
        assert_same(&song.render(), &only_a);
        song.run(TrackCommand::ToggleSolo {
            track: a,
            exclusive: false,
        });
        song.run(TrackCommand::ToggleSolo {
            track: group,
            exclusive: false,
        });
        assert_same(
            &song.render(),
            &reference(&[(0, 60), (0, 67), (1, 62)], 0.5),
        );
        song.run(TrackCommand::ToggleSolo {
            track: group,
            exclusive: false,
        });
        song.run(TrackCommand::Mute {
            track: group,
            muted: true,
        });
        assert!(song.render().iter().all(|frame| *frame == [0.0; 2]));
    });
}

#[test]
fn a_track_with_its_own_instrument_still_feeds_the_group() {
    on_control(|| {
        let (mut song, _, b, _) = grouped();
        song.instrument(b);
        song.gain(b, 0.5);
        let own = reference(&[(0, 67)], 0.25);
        let expected: Vec<Frame> = reference(&[(0, 60), (1, 62)], 0.5)
            .iter()
            .zip(&own)
            .map(|(a, b)| [a[0] + b[0], a[1] + b[1]])
            .collect();
        assert_same(&song.render(), &expected);
    });
}

#[test]
fn console_clips_inside_the_group_play_its_instrument() {
    on_control(|| {
        let mut song = Song::new();
        let a = song.track(&[]);
        let b = song.track(&[]);
        let group = song.group(&[a, b]);
        song.instrument(group);
        let Created::Scene(scene) = song.run(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }) else {
            panic!("scene")
        };
        for (track, pitch) in [(a, 60), (b, 67)] {
            let Created::SessionClip(clip) =
                song.run(hex_project::ClipCommand::CreateSessionMidiClip {
                    scene,
                    track,
                    name: "clip".into(),
                    source_length: BeatTime::from_quarters(4).unwrap(),
                })
            else {
                panic!("clip")
            };
            song.run(MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch,
                channel: 0,
                velocity: 100,
            });
        }
        let mut playback = song.playback();
        playback
            .apply(SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        assert_same(&render(&mut playback), &reference(&[(0, 60), (0, 67)], 1.0));
    });
}

/// A key held on `track` while stopped or playing, with nothing else sounding.
fn live(song: &Song, track: TrackId, playing: bool) -> Vec<Frame> {
    use hex_engine::playback::{Playback, PlaybackCommand};
    let revision = PreparedRevision::prepare(
        song.editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    playback
        .prepare_computer_keyboard(song.editor.project(), track, Arc::clone(&input))
        .unwrap();
    if playing {
        playback.apply(PlaybackCommand::Play);
    }
    input.set_key(0, Some((64, 100, 1))).unwrap();
    let mut output = vec![[0.0; 2]; FRAMES];
    for chunk in output.chunks_mut(64) {
        playback.render(chunk).unwrap();
    }
    output
}

#[test]
fn live_keys_play_the_group_instrument_from_a_track_inside_and_from_the_group() {
    on_control(|| {
        let mut single = Song::new();
        let alone = single.track(&[]);
        single.instrument(alone);
        single.gain(alone, 0.5);

        let mut song = Song::new();
        let a = song.track(&[]);
        let b = song.track(&[]);
        let group = song.group(&[a, b]);
        song.instrument(group);
        song.gain(group, 0.5);

        for playing in [false, true] {
            let expected = live(&single, alone, playing);
            assert_same(&live(&song, a, playing), &expected);
            assert_same(&live(&song, group, playing), &expected);
        }
    });
}

#[test]
fn a_stateful_synth_on_the_group_plays_notes_and_live_keys() {
    on_control(|| {
        let mut single = Song::new();
        let alone = single.track(&[(0, 60), (0, 67)]);
        single.operator(alone);

        let mut song = Song::new();
        let a = song.track(&[(0, 60)]);
        let b = song.track(&[(0, 67)]);
        let group = song.group(&[a, b]);
        song.operator(group);

        assert_same(&song.render(), &single.render());
        for playing in [false, true] {
            let expected = live(&single, alone, playing);
            assert_same(&live(&song, a, playing), &expected);
            assert_same(&live(&song, group, playing), &expected);
        }
    });
}

#[test]
fn offsets_on_the_tracks_inside_play_like_one_lane_holding_their_sum() {
    use hex_lattice_contract::{AutomationScale, DeviceAutomationTarget};
    use hex_project::{
        AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue,
    };
    let target = DeviceAutomationTarget::HostOutputGain;
    let ramp = |from: f64, to: f64| {
        [(0, from), (2, to)]
            .map(|(quarter, value)| AutomationPoint {
                beat: BeatTime::from_quarters(quarter).unwrap(),
                value: AutomationValue::new(value as f32).unwrap(),
                outgoing: AutomationInterpolation::Linear,
            })
            .to_vec()
    };
    let level = |position| AutomationScale::HOST_GAIN.normalized(position);
    on_control(move || {
        let playing = |own: Vec<AutomationPoint>, inside: [Option<Vec<AutomationPoint>>; 2]| {
            let (mut song, a, b, group) = grouped();
            let project = song.editor.project().clone();
            let project = project
                .with_parameter_reader(hex_engine::read_offset_parameter)
                .unwrap();
            song.editor = Editor::new(project, 64).unwrap();
            let utility = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
            let Created::Device(device) = song.run(DeviceCommand::InsertDevice {
                track: group,
                before: None,
                state: hex_engine::default_native_device_state(utility).unwrap(),
            }) else {
                panic!("utility")
            };
            song.run(AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: own,
            });
            for (track, points) in [a, b].into_iter().zip(inside) {
                if let Some(points) = points {
                    song.run(AutomationCommand::ReplaceGroupDeviceAutomation {
                        track,
                        device,
                        target,
                        points,
                    });
                }
            }
            song.render()
        };
        // Two offsets of a tenth and a fifth of the travel, one of them moving.
        let summed = playing(
            ramp(level(0.4), level(0.5)),
            [Some(ramp(0.55, 0.55)), Some(ramp(0.5, 0.4))],
        );
        let single = playing(ramp(level(0.5), level(0.4)), [None, None]);
        let without = playing(ramp(level(0.4), level(0.5)), [None, None]);
        assert_same(&summed, &single);
        assert!(
            summed
                .iter()
                .zip(&without)
                .any(|(a, b)| (a[0] - b[0]).abs() > 1e-3)
        );
    });
}

#[test]
fn a_shared_instrument_sounds_the_same_after_it_moves_onto_a_group() {
    on_control(|| {
        let mut song = Song::new();
        let a = song.track(&[(0, 60), (1, 62)]);
        let b = song.track(&[(0, 67)]);
        let c = song.track(&[(1, 72)]);
        song.operator(b);
        let source = song.editor.project().track(b).unwrap().source_id();
        for track in [a, c] {
            song.run(hex_project::LinkedSourceEdit::BindTrackSource { track, source });
        }
        song.run(DeviceCommand::InsertDevice {
            track: b,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.overdrive"),
            )
            .unwrap(),
        });
        song.gain(b, 0.5);
        // A player's fader never touched the shared instrument.
        song.gain(a, 0.1);
        let same = |song: &Song| {
            let (project, report) = song
                .editor
                .project()
                .clone()
                .with_shared_sources_on_groups();
            assert_eq!(report.groups, [b]);
            let converted = Song {
                editor: Editor::new(project, 8).unwrap(),
            };
            assert_same(&converted.render(), &song.render());
        };
        same(&song);
        song.run(TrackCommand::ToggleSolo {
            track: b,
            exclusive: false,
        });
        same(&song);
        song.run(TrackCommand::ToggleSolo {
            track: b,
            exclusive: false,
        });
        song.run(TrackCommand::Mute {
            track: c,
            muted: true,
        });
        same(&song);
    });
}
