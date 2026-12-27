//! Clip follow actions: when the next clip starts and what cancels it.
use super::*;
use crate::{Audio, Frame, PreparedRevision, SineTable};
use hex_project::{
    AssetId, ClipCommand, ClipFollowAction, ClipFollowTarget, Command, Created, Editor,
    MidiCommand, Project, SessionAudioLoop,
};
use std::{collections::BTreeMap, sync::Arc};

pub(super) const RATE: u32 = 48_000;
/// Clip lengths in frames, unequal and away from every block size.
const LENGTHS: [u64; 3] = [1_000, 1_537, 700];

/// Three looping audio clips on one track and a looping clip on another.
pub(super) struct Fixture {
    pub(super) editor: Editor,
    pub(super) media: BTreeMap<AssetId, Audio>,
    pub(super) scenes: [SceneId; 3],
    pub(super) clips: [ClipId; 3],
    pub(super) other: ClipId,
}

pub(super) fn run(editor: &mut Editor, command: ClipCommand) -> Created {
    editor.execute(Command::from(command)).unwrap()
}

pub(super) fn level(index: usize) -> f32 {
    [0.25, 0.5, -0.75, 0.125][index]
}

pub(super) fn audio_clip(
    editor: &mut Editor,
    media: &mut BTreeMap<AssetId, Audio>,
    (track, scene): (TrackId, SceneId),
    frames: u64,
    level: f32,
) -> ClipId {
    let add_asset = ClipCommand::AddAsset {
        path: format!("{level}.wav").into(),
        sample_rate: RATE,
        frames,
    };
    let Created::Asset(asset) = run(editor, add_asset) else {
        panic!("asset")
    };
    let sound = vec![[level; 2]; frames as usize];
    media.insert(asset, Audio::new(RATE, sound).unwrap());
    let create = ClipCommand::CreateSessionAudioClip {
        track,
        scene,
        name: "clip".into(),
        asset,
        source_start: 0,
        source_end: frames,
    };
    let Created::SessionClip(clip) = run(editor, create) else {
        panic!("clip")
    };
    set_loop(editor, clip, Some(frames));
    clip
}

pub(super) fn set_loop(editor: &mut Editor, clip: ClipId, frames: Option<u64>) {
    let loop_range = frames.map(|frames| SessionAudioLoop::new(0, frames).unwrap());
    let command = ClipCommand::SetSessionAudioClipLoop { clip, loop_range };
    run(editor, command);
}

fn follow(editor: &mut Editor, clip: ClipId, passes: u16, target: ClipFollowTarget) {
    let action = Some(ClipFollowAction::new(passes, target).unwrap());
    run(editor, ClipCommand::SetClipFollowAction { clip, action });
}

pub(super) fn fixture() -> Fixture {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 64).unwrap();
    let mut media = BTreeMap::new();
    let [track, second] = ["one", "two"].map(|name| {
        let add = hex_project::TrackCommand::AddTrack { name: name.into() };
        let Created::Track(track) = editor.execute(Command::from(add)).unwrap() else {
            panic!("track")
        };
        track
    });
    let scenes = ["a", "b", "c"].map(|name| {
        let Created::Scene(scene) = run(&mut editor, ClipCommand::AddScene { name: name.into() })
        else {
            panic!("scene")
        };
        scene
    });
    let clips = [0, 1, 2].map(|index| {
        let place = (track, scenes[index]);
        audio_clip(&mut editor, &mut media, place, LENGTHS[index], level(index))
    });
    let place = (second, scenes[0]);
    let other = audio_clip(&mut editor, &mut media, place, 911, level(3));
    Fixture {
        editor,
        media,
        scenes,
        clips,
        other,
    }
}

impl Fixture {
    pub(super) fn playback(&self) -> SessionPlayback {
        let table = Arc::new(SineTable::new());
        let revision =
            PreparedRevision::prepare(self.editor.project(), &self.media, table, None).unwrap();
        SessionPlayback::new(Arc::new(revision)).unwrap()
    }

    /// Both tracks playing from the first scene.
    pub(super) fn playing(&self) -> SessionPlayback {
        let mut playback = self.playback();
        let launch = SessionPlaybackCommand::LaunchScene {
            scene: self.scenes[0],
            quantization: LaunchQuantization::Immediate,
        };
        playback.apply(launch).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback
    }
}

pub(super) fn advance(playback: &mut SessionPlayback, frames: u64) {
    let mut left = frames as usize;
    let mut block = [[0.0; 2]; 256];
    while left > 0 {
        let count = left.min(block.len());
        playback.render(&mut block[..count]).unwrap();
        left -= count;
    }
}

pub(super) fn playing_clip(playback: &SessionPlayback, track: usize) -> Option<ClipId> {
    match playback.route_status(track).unwrap().owner {
        SessionPlaybackOwner::Session { clip } => Some(clip),
        _ => None,
    }
}

/// Render `frames` and list when each clip of the first track took over.
fn starts(playback: &mut SessionPlayback, frames: u64) -> Vec<(u64, Option<ClipId>)> {
    let mut held = playing_clip(playback, 0);
    let mut found = Vec::new();
    for frame in 0..frames {
        advance(playback, 1);
        let now = playing_clip(playback, 0);
        if now != held {
            found.push((frame, now));
            held = now;
        }
    }
    found
}

#[test]
fn the_next_clip_starts_after_whole_passes_in_every_block_size() {
    let mut fixture = fixture();
    let [a, b, c] = fixture.clips;
    follow(&mut fixture.editor, a, 2, ClipFollowTarget::Next);
    follow(&mut fixture.editor, b, 1, ClipFollowTarget::Next);
    follow(&mut fixture.editor, c, 3, ClipFollowTarget::Clip(a));
    let first = 2 * LENGTHS[0];
    let second = first + LENGTHS[1];
    let third = second + 3 * LENGTHS[2];
    let mut playback = fixture.playing();
    let found = starts(&mut playback, third + 10);
    assert_eq!(
        found,
        [(first, Some(b)), (second, Some(c)), (third, Some(a))]
    );
    assert_eq!(playing_clip(&playback, 1), Some(fixture.other));

    let frames = third as usize + 1_500;
    let render = |blocks: &[usize]| -> Vec<Frame> {
        let mut playback = fixture.playing();
        let mut output = vec![[0.0; 2]; frames];
        let mut sizes = blocks.iter().cycle();
        let mut rest = output.as_mut_slice();
        while !rest.is_empty() {
            let count = (*sizes.next().unwrap()).min(rest.len());
            let (block, tail) = rest.split_at_mut(count);
            playback.render(block).unwrap();
            rest = tail;
        }
        output
    };
    let whole = render(&[4_096]);
    for (frame, index) in [
        (first - 1, 0),
        (first + 600, 1),
        (second + 600, 2),
        (third + 600, 0),
    ] {
        assert_eq!(whole[frame as usize], [level(index) + level(3); 2]);
    }
    for blocks in [[1, 7, 13].as_slice(), &[64, 113], &[256, 509, 2_048]] {
        assert_eq!(render(blocks), whole);
    }
}

#[test]
fn a_clip_that_plays_once_is_followed_at_its_end() {
    let mut fixture = fixture();
    let [a, b, _] = fixture.clips;
    set_loop(&mut fixture.editor, a, None);
    follow(&mut fixture.editor, a, 4, ClipFollowTarget::Next);
    let mut playback = fixture.playing();
    let found = starts(&mut playback, 6 * LENGTHS[0]);
    assert_eq!(found, [(LENGTHS[0], Some(b))]);
}

#[test]
fn a_launch_or_a_stop_replaces_the_follow() {
    let mut fixture = fixture();
    let [a, _, c] = fixture.clips;
    follow(&mut fixture.editor, a, 2, ClipFollowTarget::Next);
    let track = fixture.editor.project().tracks()[0].id();

    let mut playback = fixture.playing();
    advance(&mut playback, 1_500);
    let launch = SessionPlaybackCommand::LaunchClip {
        clip: c,
        quantization: LaunchQuantization::OneBar,
    };
    playback.apply(launch).unwrap();
    let bar = u64::from(RATE) * 2;
    let found = starts(&mut playback, bar);
    assert_eq!(found, [(bar - 1_500, Some(c))]);

    // Calling a queued launch off brings the follow back at the next pass end.
    let mut playback = fixture.playing();
    advance(&mut playback, 1_500);
    playback.apply(launch).unwrap();
    advance(&mut playback, 1_000);
    let cancel = SessionPlaybackCommand::CancelPending { track: Some(track) };
    playback.apply(cancel).unwrap();
    let found = starts(&mut playback, 1_000);
    assert_eq!(found, [(500, Some(fixture.clips[1]))]);

    let mut playback = fixture.playing();
    advance(&mut playback, 1_500);
    let stop = SessionPlaybackCommand::StopAllClips {
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(stop).unwrap();
    assert_eq!(starts(&mut playback, 3_000), []);
    assert_eq!(playing_clip(&playback, 0), None);
}

#[test]
fn edits_while_playing_change_or_drop_the_follow() {
    let mut fixture = fixture();
    let [a, b, c] = fixture.clips;
    follow(&mut fixture.editor, a, 2, ClipFollowTarget::Clip(c));
    let mut old = fixture.playing();
    advance(&mut old, 1_500);

    // Later than the passes it asks for: the next pass end is used.
    follow(&mut fixture.editor, a, 1, ClipFollowTarget::Next);
    let mut edited = fixture.playback();
    edited.try_inherit_state_live_from(&mut old).unwrap();
    assert_eq!(starts(&mut edited, 1_000), [(500, Some(b))]);

    assert!(fixture.editor.undo());
    let mut old = fixture.playing();
    advance(&mut old, 1_500);
    let track = fixture.editor.project().tracks()[0].id();
    let scene = fixture.scenes[2];
    run(
        &mut fixture.editor,
        ClipCommand::ClearSessionCell { track, scene },
    );
    let mut without_target = fixture.playback();
    without_target
        .try_inherit_state_live_from(&mut old)
        .unwrap();
    assert_eq!(starts(&mut without_target, 4_000), []);
    assert_eq!(playing_clip(&without_target, 0), Some(a));
}

#[test]
fn midi_clips_follow_on_the_beat_through_a_tempo_change() {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 32).unwrap();
    let double = hex_project::TrackCommand::SetTempoPoint {
        beat: BeatTime::from_quarters(2).unwrap(),
        tempo: hex_project::Tempo::new(240_000_000).unwrap(),
    };
    editor.execute(Command::from(double)).unwrap();
    let add_track = MidiCommand::AddMidiTrack { name: "one".into() };
    let Created::Track(track) = editor.execute(Command::from(add_track)).unwrap() else {
        panic!("track")
    };
    let clips = [1, 2].map(|quarters| {
        let Created::Scene(scene) = run(&mut editor, ClipCommand::AddScene { name: "s".into() })
        else {
            panic!("scene")
        };
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "clip".into(),
            source_length: BeatTime::from_quarters(quarters).unwrap(),
        };
        let Created::SessionClip(clip) = run(&mut editor, create) else {
            panic!("clip")
        };
        clip
    });
    follow(&mut editor, clips[0], 3, ClipFollowTarget::Next);
    follow(&mut editor, clips[1], 2, ClipFollowTarget::Clip(clips[0]));
    let fixture = Fixture {
        scenes: [editor.project().scenes()[0].id(); 3],
        clips: [clips[0]; 3],
        other: clips[0],
        media: BTreeMap::new(),
        editor,
    };
    let mut playback = fixture.playing();
    // Two beats of 24,000 frames, then beats of 12,000.
    let found = starts(&mut playback, 48_000 + 5 * 12_000 + 1);
    assert_eq!(found, [(60_000, Some(clips[1])), (108_000, Some(clips[0]))]);
}

#[test]
fn stream_demand_covers_the_clip_that_follows() {
    let mut fixture = fixture();
    let [a, _, _] = fixture.clips;
    follow(&mut fixture.editor, a, 2, ClipFollowTarget::Next);
    let project = fixture.editor.project();
    let assets: Vec<_> = project.assets().map(|asset| asset.id()).collect();
    let sources: BTreeMap<_, _> = project
        .assets()
        .enumerate()
        .map(|(index, asset)| {
            let frames = asset.playback_frames();
            let metadata = crate::StreamedSourceMetadata::new(
                crate::StreamSourceKey::new(7, asset.id()),
                RATE,
                RATE,
                frames,
                frames,
                hex_project::IDENTITY_CONVERSION,
                [index as u8 + 1; 32],
            );
            let source = Arc::new(metadata.unwrap());
            (
                asset.id(),
                crate::compile::PreparedAudioSource::Streamed(source),
            )
        })
        .collect();
    let table = Arc::new(SineTable::new());
    let revision =
        PreparedRevision::prepare_with_prepared_audio_sources(project, &sources, 7, table, None);
    let mut playback = SessionPlayback::new(Arc::new(revision.unwrap())).unwrap();
    let launch = SessionPlaybackCommand::LaunchClip {
        clip: a,
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(launch).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    let next = crate::StreamResourceKey::Audio(crate::StreamSourceKey::new(7, assets[1]));
    playback.clocks.performance_frame = 1_900;
    let mut extents = Vec::new();
    let window = playback
        .visit_ordinary_stream_chunk(256, Some(true), &mut |extent| {
            extents.push(extent);
            Ok(())
        })
        .unwrap();
    assert_eq!(window.frames, 100);
    assert!(extents.iter().all(|extent| extent.source != next));

    let mut extents = Vec::new();
    let frames = playback
        .visit_current_stream_quantum(256, Some(true), true, &mut |extent| {
            extents.push(extent);
            Ok(())
        })
        .unwrap();
    assert_eq!(frames, 256);
    assert!(extents.iter().any(|extent| extent.source == next));

    playback.clocks.performance_frame = 2_000;
    let mut extents = Vec::new();
    playback
        .visit_ordinary_stream_chunk(256, Some(true), &mut |extent| {
            extents.push(extent);
            Ok(())
        })
        .unwrap();
    assert!(extents.iter().any(|extent| extent.source == next));
}

fn pool(fixture: &mut Fixture, members: &[usize], repeat: bool) {
    for &index in members {
        let clip = fixture.clips[index];
        follow(
            &mut fixture.editor,
            clip,
            1,
            ClipFollowTarget::Pool { repeat },
        );
    }
}

#[test]
fn a_pool_plays_only_its_members_and_no_clip_twice_in_a_row() {
    let mut fixture = fixture();
    pool(&mut fixture, &[0, 1, 2], false);
    let mut playback = fixture.playing();
    let found = starts(&mut playback, 60_000);
    let length = |clip| LENGTHS[fixture.clips.iter().position(|id| *id == clip).unwrap()];
    let mut due = LENGTHS[0];
    let mut held = fixture.clips[0];
    for &(frame, clip) in &found {
        // Each start is a new clip, right where the pass of the last one ended.
        assert_eq!(frame, due);
        held = clip.unwrap();
        due += length(held);
    }
    assert!(due > 60_000 - LENGTHS[1], "{held:?} follows on too");
    for clip in fixture.clips {
        let plays = found.iter().filter(|(_, next)| *next == Some(clip));
        assert!(plays.count() > found.len() / 6, "{found:?}");
    }
    assert_eq!(playing_clip(&playback, 1), Some(fixture.other));

    // The same start gives the same choices; the next run differs.
    assert_eq!(starts(&mut fixture.playing(), 60_000), found);
    playback.apply(SessionPlaybackCommand::Stop).unwrap();
    let launch = SessionPlaybackCommand::LaunchScene {
        scene: fixture.scenes[0],
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(launch).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    assert_ne!(starts(&mut playback, 60_000), found);
}

#[test]
fn a_pool_picks_the_same_clips_in_every_block_size() {
    let mut fixture = fixture();
    pool(&mut fixture, &[0, 1, 2], true);
    let render = |size: usize| -> Vec<Frame> {
        let mut playback = fixture.playing();
        let mut output = vec![[0.0; 2]; 30_000];
        for block in output.chunks_mut(size) {
            playback.render(block).unwrap();
        }
        output
    };
    let whole = render(4_096);
    for size in [1, 113, 512] {
        assert!(render(size) == whole, "blocks of {size}");
    }
}

#[test]
fn clips_outside_the_pool_never_start_and_a_lone_member_keeps_looping() {
    let mut fixture = fixture();
    pool(&mut fixture, &[0, 2], false);
    let [_, b, c] = fixture.clips;
    let mut playback = fixture.playing();
    let found = starts(&mut playback, 20_000);
    assert!(found.len() > 10);
    assert!(found.iter().all(|(_, clip)| *clip != Some(b)));

    // Muting the other member leaves nothing to start.
    let mute = ClipCommand::SetClipActive {
        clip: c,
        active: false,
    };
    run(&mut fixture.editor, mute);
    assert_eq!(starts(&mut fixture.playing(), 5_000), []);
    // A launch outside the pool ends the random series.
    let mut playback = fixture.playing();
    let launch = SessionPlaybackCommand::LaunchClip {
        clip: b,
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(launch).unwrap();
    advance(&mut playback, 10_000);
    assert_eq!(playing_clip(&playback, 0), Some(b));
}
