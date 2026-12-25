//! Bouncing tracks that play an instrument on their group must not change the
//! mix: the print lands inside the group, whose effects and fader stay live.
use super::*;
use hex_project::{BounceAdoption, TimeRange, TrackSelectionIds};

const FRAMES: usize = 24_000;

struct Song {
    folder: Folder,
    session: Session,
    a: TrackId,
    b: TrackId,
    group: TrackId,
}

fn note_track(session: &mut Session, name: &str, pitch: u8) -> TrackId {
    let Created::Track(track) = session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: name.into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = session
        .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ONE,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    session
        .command(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    track
}

fn song() -> Song {
    let mut session = Session::new(8_000, 64, 4_000_000).unwrap();
    let a = note_track(&mut session, "a", 60);
    let b = note_track(&mut session, "b", 67);
    let Created::Track(group) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[a, b]).unwrap(),
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    for command in [
        Command::from(hex_project::DeviceCommand::InsertInstrument {
            track: group,
            state: hex_project::default_instrument_state().unwrap(),
        }),
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.overdrive"),
            )
            .unwrap(),
        }),
        Command::from(hex_project::TrackCommand::Gain {
            track: group,
            gain: 0.5,
        }),
    ] {
        session.command(command).unwrap();
    }
    Song {
        folder: Folder::new(),
        session,
        a,
        b,
        group,
    }
}

impl Song {
    fn tap(&self) -> Vec<hex_engine::Frame> {
        let revision = self.session.compile_prepared_revision(None).unwrap();
        let latency = revision.arrangement().main_latency_frames() as usize;
        pcm(revision, FRAMES + latency).split_off(latency)
    }
    fn bounce(&mut self, target: BounceTarget, in_place: bool, adoption: BounceAdoption) {
        self.session
            .bounce_arrangement_adopting(
                target,
                in_place,
                adoption,
                &self.folder.0,
                &hex_export::ExportControl::default(),
                None,
            )
            .unwrap();
    }
    fn plays(&self, track: TrackId) -> bool {
        self.session.project().group_instrument_owner(track) == Some(self.group)
    }
}

fn assert_same(actual: &[hex_engine::Frame], expected: &[hex_engine::Frame]) {
    assert!(expected.iter().any(|frame| frame[0].abs() > 0.01), "silent");
    let worst = actual
        .iter()
        .zip(expected)
        .enumerate()
        .map(|(i, (a, b))| (i, (a[0] - b[0]).abs().max((a[1] - b[1]).abs())))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    assert!(worst.1 < 1e-4, "frame {} differs by {}", worst.0, worst.1);
}

#[test]
fn bouncing_one_track_in_place_keeps_the_mix_and_the_shared_instrument() {
    let mut song = song();
    let before = song.tap();
    song.bounce(BounceTarget::Track(song.a), true, BounceAdoption::NewTracks);
    assert!(!song.plays(song.a));
    assert!(song.plays(song.b));
    assert_same(&song.tap(), &before);
    assert!(song.session.undo());
    assert!(song.plays(song.a));
    assert_same(&song.tap(), &before);
}

#[test]
fn bouncing_every_track_leaves_the_instrument_on_the_group() {
    let mut song = song();
    let before = song.tap();
    song.bounce(
        BounceTarget::Tracks(vec![song.a, song.b]),
        true,
        BounceAdoption::NewTracks,
    );
    assert_same(&song.tap(), &before);
    let group = song.session.project().track(song.group).unwrap();
    assert!(group.instrument().is_some());
}

#[test]
fn a_tracks_own_effects_do_not_colour_its_printed_notes() {
    let mut song = song();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.overdrive"),
    )
    .unwrap();
    song.session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: song.a,
            before: None,
            state,
        }))
        .unwrap();
    let before = song.tap();
    song.bounce(BounceTarget::Track(song.a), true, BounceAdoption::NewTracks);
    assert_same(&song.tap(), &before);
}

#[test]
fn bouncing_a_range_to_a_new_track_and_muting_the_source_keeps_the_mix() {
    let mut song = song();
    let before = song.tap();
    let range = TimeRange::new(vec![song.a], 0, FRAMES as u64).unwrap();
    song.bounce(
        BounceTarget::Range(range),
        false,
        BounceAdoption::NewTracksMutingSources,
    );
    assert_same(&song.tap(), &before);
}

#[test]
fn merging_tracks_inside_the_group_keeps_the_mix() {
    let mut song = song();
    let before = song.tap();
    let range = TimeRange::new(vec![song.a, song.b], 0, FRAMES as u64).unwrap();
    song.bounce(
        BounceTarget::MergedRange {
            range,
            expand_groups: false,
        },
        false,
        BounceAdoption::NewTracksMutingSources,
    );
    assert_same(&song.tap(), &before);
}

#[test]
fn bouncing_the_group_in_place_replaces_it_and_its_instrument_with_audio() {
    let mut song = song();
    let before = song.tap();
    song.bounce(
        BounceTarget::Track(song.group),
        true,
        BounceAdoption::NewTracks,
    );
    let project = song.session.project();
    assert_eq!(project.tracks().len(), 1);
    assert!(project.tracks()[0].instrument().is_none());
    assert_same(&song.tap(), &before);
    assert!(song.session.undo());
    assert!(song.plays(song.a));
    assert_same(&song.tap(), &before);
}

#[test]
fn bouncing_an_inner_group_prints_the_outer_groups_instrument() {
    let mut song = song();
    let Created::Track(inner) = song
        .session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[song.a]).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("inner")
    };
    let before = song.tap();
    song.bounce(BounceTarget::Track(inner), true, BounceAdoption::NewTracks);
    assert!(song.plays(song.b));
    assert_same(&song.tap(), &before);
}

#[test]
fn freezing_one_track_keeps_the_mix() {
    let mut song = song();
    let before = song.tap();
    song.session
        .freeze_track(
            song.a,
            &song.folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_same(&song.tap(), &before);
}

#[test]
fn a_print_keeps_the_offsets_of_tracks_that_are_not_part_of_it() {
    use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue};
    let mut song = song();
    let group = song.session.project().track(song.group).unwrap();
    let sine = group.instrument().unwrap().id();
    // The instrument is what gets printed, so its own volume has to move.
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let volume =
        hex_engine::native_device_view_for_class(hex_engine::NativeDeviceClass::Instrument, &state)
            .unwrap()
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.label.as_str() == "volume")
            .unwrap()
            .descriptor
            .id;
    let Created::Device(device) = song
        .session
        .command(Command::from(
            hex_project::DeviceCommand::ReplaceTrackInstrument {
                track: song.group,
                replacing: sine,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("instrument")
    };
    let plain = song.tap();
    song.session
        .command(Command::from(
            hex_project::AutomationCommand::ReplaceGroupDeviceAutomation {
                track: song.b,
                device,
                target: hex_lattice_contract::DeviceAutomationTarget::Parameter(volume),
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.45).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let before = song.tap();
    assert!(
        before
            .iter()
            .zip(&plain)
            .any(|(a, b)| (a[0] - b[0]).abs() > 1e-3)
    );
    song.bounce(BounceTarget::Track(song.a), true, BounceAdoption::NewTracks);
    assert_same(&song.tap(), &before);
}
