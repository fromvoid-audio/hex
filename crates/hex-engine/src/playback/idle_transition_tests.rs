//! Pulse #4558 for `Playback::from_shared` running through `SessionPlayback`:
//! a paused predecessor renders no device chains, so a full live-transition
//! capacity could never drain. The handoff settles the inaudible transitions
//! instead of deferring; a playing predecessor still defers, and an
//! `Unavailable` candidate refuses explicitly.
use super::*;
use hex_lattice::conformance::transition_fixture::{self, CAPACITY, Probe};

fn project_with_main_fixture(mode: u8, probe: &Arc<Probe>) -> Arc<crate::Project> {
    let mut project = crate::Project::new(48_000, Vec::new()).expect("empty project");
    project.main_device_chain = Arc::from([transition_fixture::instance(
        hex_lattice::ProcessorChainOwner::Main,
        9,
        48_000,
        mode,
        probe,
    )
    .expect("fixture instance")]);
    Arc::new(project)
}

/// A playing `Playback::from_shared` predecessor whose Main fixture holds
/// `CAPACITY` live transitions, and a candidate whose mode change would need one more.
fn saturated(probe: &Arc<Probe>) -> (Playback, Playback) {
    let mut mode = 0;
    let mut previous = Playback::from_shared(project_with_main_fixture(mode, probe));
    assert_eq!(previous.session_capability(), SessionCapability::Available);
    previous.apply(PlaybackCommand::Play);
    for _ in 0..CAPACITY {
        mode = 1 - mode;
        let mut next = Playback::from_shared(project_with_main_fixture(mode, probe));
        next.try_inherit_runtime_from(&mut previous)
            .expect("saturating transition handoff");
        previous = next;
    }
    let candidate = Playback::from_shared(project_with_main_fixture(1 - mode, probe));
    (previous, candidate)
}

#[test]
fn paused_from_shared_predecessor_settles_and_playing_one_defers() {
    let probe = Arc::new(Probe::default());
    let (mut previous, mut candidate) = saturated(&probe);
    assert!(matches!(
        candidate.try_inherit_runtime_from(&mut previous),
        Err(PlaybackHandoffError::Session(
            crate::SessionPlaybackError::DeviceTransitionBusy
        ))
    ));
    assert_eq!(probe.settled_transitions(), 0);

    previous.apply(PlaybackCommand::Pause);
    assert!(!previous.playing());
    for _ in 0..16 {
        previous.render(&mut [[0.0; 2]; 64]).expect("paused render");
    }
    candidate
        .try_inherit_runtime_from(&mut previous)
        .expect("a paused predecessor settles instead of deferring");
    // Both twins held (and settled) the same CAPACITY transitions.
    assert_eq!(probe.settled_transitions(), 2 * CAPACITY as u32);
    assert_eq!(probe.dropped_transitions(), 0);
    assert!(
        !candidate
            .test_main_chain()
            .expect("session main chain")
            .committed_range_is_quiescent(0..1),
        "the candidate keeps exactly its own new transition"
    );
}

#[test]
fn unavailable_playback_refuses_render_and_handoff_explicitly() {
    let project = Arc::new(crate::Project::new(48_000, Vec::new()).expect("empty project"));
    let revision = Arc::new(PreparedRevision::from_arrangement(Arc::clone(&project)).unwrap());
    let error = crate::SessionPlaybackError::RevisionTrackMismatch;
    let mut unavailable = Playback::from_prepared_with_session_unavailable(revision, error);
    assert_eq!(
        unavailable.session_capability(),
        SessionCapability::Unavailable(error)
    );
    assert_eq!(
        unavailable.session_capability_status(),
        SessionCapabilityStatus::RevisionMismatch
    );
    let mut output = [[0.25; 2]; 16];
    assert!(unavailable.render(&mut output).is_err());
    assert_eq!(output, [[0.25; 2]; 16]);

    let mut active = Playback::from_shared(project);
    assert_eq!(active.session_capability(), SessionCapability::Available);
    assert_eq!(
        unavailable.try_inherit_runtime_from(&mut active),
        Err(PlaybackHandoffError::Session(error))
    );
    assert_eq!(
        active.try_inherit_runtime_from(&mut unavailable),
        Err(PlaybackHandoffError::Session(error))
    );
}
