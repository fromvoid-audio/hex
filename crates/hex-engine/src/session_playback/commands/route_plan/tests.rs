use super::*;
use hex_project::{Command, Editor, Project, TrackCommand};
use std::collections::BTreeMap;

fn running(count: usize) -> SessionPlayback {
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 4).unwrap();
    for index in 0..count {
        editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: format!("input {index}"),
            }))
            .unwrap();
    }
    let prepared = PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(crate::SineTable::new()),
        None,
    )
    .unwrap();
    let mut session = SessionPlayback::new(Arc::new(prepared)).unwrap();
    session.apply(SessionPlaybackCommand::Play).unwrap();
    session.render(&mut [[0.0; 2]; 37]).unwrap();
    session
}

#[test]
fn pending_last_route_preserves_every_sounding_owner_and_existing_launch() {
    let mut session = running(3);
    let tracks = [0, 1, 2].map(|i| session.route_status(i).unwrap().track);
    session
        .apply(SessionPlaybackCommand::StopTrack {
            track: tracks[2],
            quantization: LaunchQuantization::OneBar,
        })
        .unwrap();
    let before = [0, 1, 2].map(|i| session.route_status(i).unwrap());
    let generation = session.route_state_generation();
    let request = tracks.map(|track| track.value());
    assert!(
        session
            .transfer_recording_routes(&request, LaunchQuantization::Immediate)
            .is_err()
    );
    assert_eq!([0, 1, 2].map(|i| session.route_status(i).unwrap()), before);
    assert_eq!(session.route_state_generation(), generation);
    assert_eq!(session.performance_frame(), 37);
}

#[test]
fn requested_routes_transfer_on_one_line_in_one_generation() {
    let mut session = running(3);
    let track = [2, 0].map(|i| session.route_status(i).unwrap().track.value());
    let unaffected = session.route_status(1);
    let generation = session.route_state_generation();
    session
        .transfer_recording_routes(&track, LaunchQuantization::ThirtySecond)
        .unwrap();
    assert_eq!(session.route_state_generation(), generation + 1);
    for index in [0, 2] {
        let status = session.route_status(index).unwrap();
        assert_eq!(status.owner, SessionPlaybackOwner::Arrangement);
        assert_eq!(status.pending.unwrap().performance_frame, 500);
    }
    for n in [37, 64, 128, 234] {
        session.render(&mut [[0.0; 2]; 234][..n]).unwrap();
    }
    assert_eq!(session.performance_frame(), 500);
    session.render(&mut [[0.0; 2]; 1]).unwrap();
    for index in [0, 2] {
        assert_eq!(
            session.route_status(index).unwrap().owner,
            SessionPlaybackOwner::Silence
        );
    }
    assert_eq!(session.route_status(1), unaffected);
}

#[test]
fn invalid_recording_sets_leave_no_partial_cut() {
    let mut session = running(MAX_RECORDED_TRACKS + 1);
    let all: Vec<_> = (0..session.route_count())
        .map(|i| session.route_status(i).unwrap().track.value())
        .collect();
    let generation = session.route_state_generation();
    for request in [&[][..], &[all[0], all[0]], &[all[1], u64::MAX], &all] {
        assert!(
            session
                .transfer_recording_routes(request, LaunchQuantization::Immediate)
                .is_err()
        );
        assert_eq!(session.route_state_generation(), generation);
    }
    session
        .transfer_recording_routes(&all[1..], LaunchQuantization::Immediate)
        .unwrap();
    assert_eq!(session.route_state_generation(), generation + 1);
    assert_eq!(
        session.route_status(0).unwrap().owner,
        SessionPlaybackOwner::Arrangement
    );
    for i in 1..all.len() {
        assert_eq!(
            session.route_status(i).unwrap().owner,
            SessionPlaybackOwner::Silence
        );
    }
}

#[test]
fn a_new_punch_never_completes_a_stop_or_releases_an_insert_cut() {
    use crate::{PlaybackAction, PlaybackCommand, playback::Playback};
    let session = running(2);
    let tracks = [0, 1].map(|i| session.route_status(i).unwrap().track.value());
    let mut playback =
        Playback::try_from_prepared_with_session(Arc::clone(session.prepared_revision())).unwrap();
    let punch =
        |p: &mut Playback| p.transfer_recording_routes(&tracks, LaunchQuantization::Immediate);
    assert!(punch(&mut playback).is_err());
    playback.apply(PlaybackCommand::Play);
    assert!(playback.begin_device_insert_cut());
    assert!(punch(&mut playback).is_err());
    assert!(playback.device_insert_cut_pending());
    playback.release_device_insert_cut();
    let stop = PlaybackAction::Transport(PlaybackCommand::Stop);
    playback.try_apply_declicked_action(stop).unwrap();
    assert!(punch(&mut playback).is_err());
    assert_eq!(playback.pending_transport_fade(), Some(stop));
    for index in [0, 1] {
        assert_eq!(
            playback.session_route_status(index).unwrap().owner,
            SessionPlaybackOwner::Arrangement
        );
    }
    playback.finish_transport_fade();
    assert!(!playback.playing());
    playback.apply(PlaybackCommand::Play);
    punch(&mut playback).unwrap();
    assert_eq!(
        playback.session_route_status(1).unwrap().owner,
        SessionPlaybackOwner::Silence
    );
}

#[test]
fn an_immediate_counted_punch_leaves_the_previous_owner_until_the_cut() {
    let mut session = running(1);
    let id = session.route_status(0).unwrap().track.value();
    let start = crate::session_playback::recording_clock::Start {
        grid: LaunchQuantization::Immediate,
        earliest: 61,
    };
    session.transfer_recording_routes(&[id], start).unwrap();
    let route = session.route_status(0).unwrap();
    assert_eq!(route.pending.unwrap().performance_frame, 61);
    session.render(&mut [[0.0; 2]; 24]).unwrap();
    assert_eq!(
        session.route_status(0).unwrap().owner,
        SessionPlaybackOwner::Arrangement
    );
    session.render(&mut [[0.0; 2]; 1]).unwrap();
    assert_eq!(
        session.route_status(0).unwrap().owner,
        SessionPlaybackOwner::Silence
    );
}
