//! Launching a scene inside one track group.
use super::*;
use crate::{Audio, PreparedRevision, SineTable};
use hex_project::{
    AssetId, ClipCommand, Command, Created, Editor, Project, SceneId, TrackCommand,
    TrackSelectionIds,
};
use std::{collections::BTreeMap, sync::Arc};

const RATE: u32 = 48_000;

struct Fixture {
    editor: Editor,
    media: BTreeMap<AssetId, Audio>,
    /// Two tracks in a group, the second in a group of its own, and one outside.
    tracks: [TrackId; 3],
    outer: TrackId,
    nested: TrackId,
    scenes: [SceneId; 2],
}

fn fixture() -> Fixture {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 64).unwrap();
    let mut media = BTreeMap::new();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let tracks = ["hat", "clap", "kick"].map(|name| {
        let Created::Track(track) = run(TrackCommand::AddTrack { name: name.into() }.into()) else {
            panic!("track")
        };
        track
    });
    let scenes = ["a", "b"].map(|name| {
        let Created::Scene(scene) = run(ClipCommand::AddScene { name: name.into() }.into()) else {
            panic!("scene")
        };
        scene
    });
    // The second scene has a stop where the nested track is.
    for (index, (track, scene)) in [(0, 0), (1, 0), (2, 0), (0, 1), (2, 1)]
        .into_iter()
        .enumerate()
    {
        let add = ClipCommand::AddAsset {
            path: format!("{index}.wav").into(),
            sample_rate: RATE,
            frames: 9_000,
        };
        let Created::Asset(asset) = run(add.into()) else {
            panic!("asset")
        };
        let level = 0.1 * (index + 1) as f32;
        media.insert(asset, Audio::new(RATE, vec![[level; 2]; 9_000]).unwrap());
        run(ClipCommand::CreateSessionAudioClip {
            track: tracks[track],
            scene: scenes[scene],
            name: "clip".into(),
            asset,
            source_start: 0,
            source_end: 9_000,
        }
        .into());
    }
    run(ClipCommand::SetSessionStopCell {
        track: tracks[1],
        scene: scenes[1],
    }
    .into());
    let mut group = |ids: &[TrackId]| {
        let tracks = TrackSelectionIds::new(ids).unwrap();
        let name = "group".into();
        let Created::Track(group) = run(TrackCommand::GroupTracks { tracks, name }.into()) else {
            panic!("group")
        };
        group
    };
    let nested = group(&[tracks[1]]);
    let outer = group(&[tracks[0], nested]);
    Fixture {
        editor,
        media,
        tracks,
        outer,
        nested,
        scenes,
    }
}

impl Fixture {
    fn playback(&self, project: &Project) -> SessionPlayback {
        let table = Arc::new(SineTable::new());
        let revision = PreparedRevision::prepare(project, &self.media, table, None).unwrap();
        SessionPlayback::new(Arc::new(revision)).unwrap()
    }

    /// All three tracks playing the first scene since frame zero.
    fn playing(&self) -> SessionPlayback {
        let mut playback = self.playback(self.editor.project());
        let launch = SessionPlaybackCommand::LaunchScene {
            scene: self.scenes[0],
            quantization: LaunchQuantization::Immediate,
        };
        playback.apply(launch).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut [[0.0; 2]; 1_000]).unwrap();
        playback
    }

    fn launch(&self, scene: usize, group: TrackId) -> SessionPlaybackCommand {
        SessionPlaybackCommand::LaunchGroupScene {
            scene: self.scenes[scene],
            group,
            quantization: LaunchQuantization::Quarter,
            note_chase: crate::NoteChase::On,
        }
    }

    /// What each track plays, as a scene index, and since when.
    fn owners(&self, playback: &SessionPlayback) -> [Option<(usize, u64)>; 3] {
        let project = self.editor.project();
        self.tracks.map(|track| {
            let index = project.tracks().iter().position(|item| item.id() == track);
            let status = playback.route_status(index.unwrap()).unwrap();
            assert_eq!(status.track, track);
            let SessionPlaybackOwner::Session { clip } = status.owner else {
                return None;
            };
            let scene = self.scenes.iter().position(|&scene| {
                let cell = project.session_cell(track, scene);
                cell.and_then(hex_project::SessionCellContent::clip_id) == Some(clip)
            });
            Some((scene.unwrap(), status.audio_launch_frame.unwrap()))
        })
    }
}

#[test]
fn only_the_tracks_inside_the_group_change() {
    let fixture = fixture();
    assert_ne!(fixture.outer, fixture.nested);
    let mut playback = fixture.playing();
    playback.apply(fixture.launch(1, fixture.outer)).unwrap();
    let first = [Some((0, 0)), Some((0, 0)), Some((0, 0))];
    assert_eq!(fixture.owners(&playback), first);
    playback.render(&mut vec![[0.0; 2]; 24_000]).unwrap();
    // The stop cell of the nested group counts. The kick plays on unchanged.
    let second = [Some((1, 24_000)), None, Some((0, 0))];
    assert_eq!(fixture.owners(&playback), second);
    let mut launched = Vec::new();
    playback.drain_applied_route_transitions(|event| {
        if event.performance_frame == 24_000 {
            launched.push((event.track, event.scene));
        }
    });
    launched.sort_unstable();
    let mut expected =
        [fixture.tracks[0], fixture.tracks[1]].map(|id| (id, Some(fixture.scenes[1])));
    expected.sort_unstable();
    assert_eq!(launched, expected);

    // The inner group alone.
    playback.apply(fixture.launch(0, fixture.nested)).unwrap();
    playback.render(&mut vec![[0.0; 2]; 24_000]).unwrap();
    let third = [Some((1, 24_000)), Some((0, 48_000)), Some((0, 0))];
    assert_eq!(fixture.owners(&playback), third);
}

#[test]
fn a_canceled_or_refused_group_launch_changes_nothing() {
    let fixture = fixture();
    let before = [Some((0, 0)); 3];
    let mut playback = fixture.playing();
    playback.apply(fixture.launch(1, fixture.outer)).unwrap();
    playback
        .apply(SessionPlaybackCommand::CancelPending { track: None })
        .unwrap();
    playback.render(&mut vec![[0.0; 2]; 24_000]).unwrap();
    assert_eq!(fixture.owners(&playback), before);

    let mut removed = Editor::new(fixture.editor.project().clone(), 4).unwrap();
    let ungroup = TrackCommand::UngroupTrack(fixture.nested);
    removed.execute(ungroup.into()).unwrap();
    let mut without_group = fixture.playback(removed.project());
    let launch = fixture.launch(1, fixture.nested);
    let refused = without_group.apply(launch).unwrap_err();
    assert!(matches!(refused, SessionPlaybackError::UnknownTrack));
    // An ordinary track holds no others.
    playback
        .apply(fixture.launch(1, fixture.tracks[0]))
        .unwrap();
    playback.render(&mut vec![[0.0; 2]; 24_000]).unwrap();
    assert_eq!(fixture.owners(&playback), before);
}
