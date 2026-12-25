//! An edit never waits for a ringing tail whose group path it changed (Pulse #16959).
use super::*;
use crate::playback::Playback;
use hex_project::{Command, Created, DeviceCommand, DeviceId, Editor, TrackCommand, TrackId};
use std::collections::BTreeMap;

const CUT: usize = 6_000;

struct Song {
    editor: Editor,
    group: TrackId,
    reverb: DeviceId,
    media: BTreeMap<hex_project::AssetId, crate::Audio>,
    table: Arc<hex_devices::SineTable>,
}

/// One audio track with a reverb inside a group, optionally with a latent Main.
fn song(main_latency: bool) -> Song {
    let (mut editor, track, bus, reverb, media, table) = real_main_limiter_reverb_fixture();
    let state = editor.project().device(reverb).unwrap().state().clone();
    let limiter = editor.project().main_devices()[0].id();
    editor
        .execute(Command::from(TrackCommand::RemoveReturnTrack(bus)))
        .unwrap();
    if !main_latency {
        editor
            .execute(Command::from(DeviceCommand::RemoveDevice(limiter)))
            .unwrap();
    }
    let Created::Device(reverb) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("reverb")
    };
    let Created::Track(group) = editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    Song {
        editor,
        group,
        reverb,
        media,
        table,
    }
}

impl Song {
    fn playback(&self) -> Playback {
        let revision = PreparedRevision::prepare(
            self.editor.project(),
            &self.media,
            Arc::clone(&self.table),
            None,
        )
        .unwrap();
        Playback::from_prepared(Arc::new(revision))
    }

    fn remove_reverb(&mut self) {
        self.editor
            .execute(Command::from(DeviceCommand::RemoveDevice(self.reverb)))
            .unwrap();
    }

    fn change_group_path(&mut self) {
        self.editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track: self.group,
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            }))
            .unwrap();
    }
}

fn ringing(song: &Song) -> (Playback, Frame) {
    let mut playback = song.playback();
    playback.apply(crate::PlaybackCommand::Play);
    let mut output = vec![[0.0; 2]; CUT];
    playback.render(&mut output).unwrap();
    let last = output[CUT - 1];
    (playback, last)
}

fn assert_cut_without_a_click(next: &mut Playback, last: Frame) {
    assert!(next.playing());
    assert_eq!(next.position(), CUT as u64);
    let session = next.session_runtime().unwrap();
    assert!(session.tails.groups.iter().all(Option::is_none));
    let mut output = vec![[0.0; 2]; 512];
    next.render(&mut output).unwrap();
    let mut previous = last;
    for (index, frame) in output.iter().enumerate() {
        for lane in 0..2 {
            let step = (frame[lane] - previous[lane]).abs();
            assert!(step < 2e-3, "step {step} at {index}");
        }
        previous = *frame;
    }
    assert!(output[256..].iter().flatten().all(|v| v.abs() < 1e-6));
}

#[test]
fn an_edit_that_removes_a_ringing_effect_and_changes_its_group_applies_at_once() {
    for main_latency in [false, true] {
        let mut song = song(main_latency);
        let (mut old, last) = ringing(&song);
        assert!(last.iter().any(|sample| sample.abs() > 1e-5));
        song.remove_reverb();
        song.change_group_path();
        let mut next = song.playback();
        next.try_inherit_runtime_from(&mut old).unwrap();
        assert_cut_without_a_click(&mut next, last);
    }
}

#[test]
fn a_group_edit_applies_at_once_while_an_earlier_tail_still_rings() {
    let mut song = song(false);
    let (mut old, last) = ringing(&song);
    song.remove_reverb();
    let mut ringing_on = song.playback();
    ringing_on.try_inherit_runtime_from(&mut old).unwrap();
    let tails = &ringing_on.session_runtime().unwrap().tails;
    assert!(tails.groups.iter().any(Option::is_some));
    song.change_group_path();
    let mut next = song.playback();
    next.try_inherit_runtime_from(&mut ringing_on).unwrap();
    assert_cut_without_a_click(&mut next, last);
}

#[test]
fn ungrouping_applies_at_once_while_a_tail_rings() {
    let mut song = song(true);
    let (mut old, last) = ringing(&song);
    song.remove_reverb();
    song.editor
        .execute(Command::from(TrackCommand::UngroupTrack(song.group)))
        .unwrap();
    let mut next = song.playback();
    next.try_inherit_runtime_from(&mut old).unwrap();
    assert_cut_without_a_click(&mut next, last);
}
