//! Lead-in clips: when they start, and what drops them.
use super::clip_follow_tests::{
    Fixture, RATE, advance, audio_clip, fixture, level, playing_clip, run, set_loop,
};
use super::*;
use crate::Frame;
use hex_project::{ClipCommand, Command, Created};

/// Longer than a quarter note of 24,000 frames.
const RISER: u64 = 30_000;
/// A frame inside the first quarter note.
const QUEUED_AT: u64 = 1_000;
const BOUNDARY: u64 = 48_000;

struct LeadIn {
    fixture: Fixture,
    riser: ClipId,
}

/// The second scene, with one clip on the first track, has a lead-in that sits
/// on a third track in a scene of its own.
fn lead_in() -> LeadIn {
    let mut fixture = fixture();
    let add = hex_project::TrackCommand::AddTrack { name: "fx".into() };
    let Created::Track(track) = fixture.editor.execute(Command::from(add)).unwrap() else {
        panic!("track")
    };
    let add = ClipCommand::AddScene { name: "fx".into() };
    let Created::Scene(scene) = run(&mut fixture.editor, add) else {
        panic!("scene")
    };
    let riser = audio_clip(
        &mut fixture.editor,
        &mut fixture.media,
        (track, scene),
        RISER,
        0.0625,
    );
    set_loop(&mut fixture.editor, riser, None);
    let set = ClipCommand::SetSceneLeadIn {
        scene: fixture.scenes[1],
        clip: Some(riser),
    };
    run(&mut fixture.editor, set);
    LeadIn { fixture, riser }
}

fn launch(scene: SceneId) -> SessionPlaybackCommand {
    SessionPlaybackCommand::LaunchScene {
        scene,
        quantization: LaunchQuantization::Quarter,
    }
}

impl LeadIn {
    /// Playing the first scene, with the second one queued.
    fn queued(&self) -> SessionPlayback {
        let mut playback = self.fixture.playing();
        advance(&mut playback, QUEUED_AT);
        playback.apply(launch(self.fixture.scenes[1])).unwrap();
        playback
    }

    /// Nothing new starts on the first and third track.
    fn assert_unchanged(&self, playback: &mut SessionPlayback) {
        advance(playback, 2 * BOUNDARY);
        assert_eq!(playing_clip(playback, 0), Some(self.fixture.clips[0]));
        assert_eq!(playing_clip(playback, 2), None);
    }
}

#[test]
fn the_lead_in_ends_where_its_scene_starts_in_every_block_size() {
    let lead_in = lead_in();
    let [a, b, _] = lead_in.fixture.clips;
    let mut playback = lead_in.queued();
    let clips = |playback: &SessionPlayback| [0, 1, 2].map(|track| playing_clip(playback, track));
    let other = Some(lead_in.fixture.other);
    let start = BOUNDARY - RISER;
    advance(&mut playback, start - QUEUED_AT);
    assert_eq!(clips(&playback), [Some(a), other, None]);
    advance(&mut playback, 1);
    assert_eq!(clips(&playback), [Some(a), other, Some(lead_in.riser)]);
    advance(&mut playback, RISER - 1);
    assert_eq!(playing_clip(&playback, 0), Some(a));
    advance(&mut playback, 1);
    assert_eq!(playing_clip(&playback, 0), Some(b));
    assert_eq!(playing_clip(&playback, 1), other);

    let render = |size: usize| -> Vec<Frame> {
        let mut playback = lead_in.queued();
        let mut output = vec![[0.0; 2]; BOUNDARY as usize + 2_000];
        for block in output.chunks_mut(size) {
            playback.render(block).unwrap();
        }
        output
    };
    let whole = render(4_096);
    let at = |frame: u64| whole[(frame - QUEUED_AT) as usize][0];
    assert_eq!(at(start - 1), level(0) + level(3));
    assert_eq!(at(BOUNDARY - 1_000), level(0) + level(3) + 0.0625);
    assert_eq!(at(BOUNDARY + 1_500), level(1) + level(3));
    for size in [1, 113, 509] {
        assert!(render(size) == whole, "blocks of {size}");
    }
}

#[test]
fn a_late_launch_waits_for_the_next_boundary_with_enough_room() {
    let lead_in = lead_in();
    let mut playback = lead_in.fixture.playing();
    // Too close to the boundary at 48,000 for 30,000 frames.
    advance(&mut playback, 20_000);
    playback.apply(launch(lead_in.fixture.scenes[1])).unwrap();
    advance(&mut playback, 72_000 - 20_000);
    assert_eq!(playing_clip(&playback, 0), Some(lead_in.fixture.clips[0]));
    assert_eq!(playing_clip(&playback, 2), Some(lead_in.riser));
    advance(&mut playback, 1);
    assert_eq!(playing_clip(&playback, 0), Some(lead_in.fixture.clips[1]));
}

#[test]
fn canceling_or_replacing_the_scene_drops_the_lead_in() {
    let lead_in = lead_in();
    let [a, _, c] = lead_in.fixture.clips;
    let tracks: Vec<_> = lead_in.fixture.editor.project().tracks().iter().collect();

    for track in [None, Some(tracks[0].id())] {
        let mut playback = lead_in.queued();
        let cancel = SessionPlaybackCommand::CancelPending { track };
        playback.apply(cancel).unwrap();
        lead_in.assert_unchanged(&mut playback);
    }

    // The only clip of the queued scene gives way to another launch.
    let mut playback = lead_in.queued();
    let replace = SessionPlaybackCommand::LaunchClip {
        clip: a,
        quantization: LaunchQuantization::Quarter,
    };
    playback.apply(replace).unwrap();
    lead_in.assert_unchanged(&mut playback);

    let mut playback = lead_in.queued();
    playback.apply(launch(lead_in.fixture.scenes[2])).unwrap();
    advance(&mut playback, 2 * BOUNDARY);
    assert_eq!(playing_clip(&playback, 0), Some(c));
    assert_eq!(playing_clip(&playback, 2), None);

    // Calling off the lead-in alone keeps the scene.
    let mut playback = lead_in.queued();
    let track = Some(tracks[2].id());
    let cancel = SessionPlaybackCommand::CancelPending { track };
    playback.apply(cancel).unwrap();
    advance(&mut playback, BOUNDARY);
    assert_eq!(playing_clip(&playback, 0), Some(lead_in.fixture.clips[1]));
    assert_eq!(playing_clip(&playback, 2), None);
}

#[test]
fn deleting_the_scene_clip_or_the_lead_in_while_queued_starts_nothing_else() {
    for remove_riser in [false, true] {
        let mut lead_in = lead_in();
        let mut old = lead_in.queued();
        let project = lead_in.fixture.editor.project();
        let (track, scene) = if remove_riser {
            (project.tracks()[2].id(), project.scenes()[3].id())
        } else {
            (project.tracks()[0].id(), lead_in.fixture.scenes[1])
        };
        let clear = ClipCommand::ClearSessionCell { track, scene };
        run(&mut lead_in.fixture.editor, clear);
        let mut edited = lead_in.fixture.playback();
        edited.try_inherit_state_live_from(&mut old).unwrap();
        if remove_riser {
            advance(&mut edited, BOUNDARY);
            assert_eq!(playing_clip(&edited, 0), Some(lead_in.fixture.clips[1]));
            assert_eq!(playing_clip(&edited, 2), None);
        } else {
            lead_in.assert_unchanged(&mut edited);
        }
    }
}

#[test]
fn a_stopped_scene_starts_at_once_without_its_lead_in() {
    let lead_in = lead_in();
    let mut playback = lead_in.fixture.playback();
    playback.apply(launch(lead_in.fixture.scenes[1])).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    advance(&mut playback, u64::from(RATE));
    assert_eq!(playing_clip(&playback, 0), Some(lead_in.fixture.clips[1]));
    assert_eq!(playing_clip(&playback, 2), None);
}
