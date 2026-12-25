use crate::{
    Command, Created, DeviceCommand, DeviceId, Editor, Project, TrackCommand, TrackDestination,
    TrackId, TrackSelectionIds, default_instrument_state,
};

struct Fixture {
    editor: Editor,
    a: TrackId,
    b: TrackId,
    group: TrackId,
}

fn track(editor: &mut Editor, name: &str) -> TrackId {
    let Created::Track(id) = editor
        .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
        .unwrap()
    else {
        panic!("track")
    };
    id
}

fn group(editor: &mut Editor, tracks: &[TrackId]) -> TrackId {
    let Created::Track(id) = editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(tracks).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    id
}

fn instrument(editor: &mut Editor, track: TrackId) -> DeviceId {
    let Created::Device(id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: default_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    id
}

fn move_tracks(editor: &mut Editor, tracks: &[TrackId], parent: Option<TrackId>) {
    editor
        .execute(Command::from(TrackCommand::ReparentTracks {
            tracks: TrackSelectionIds::new(tracks).unwrap(),
            destination: TrackDestination {
                parent_group: parent,
                before: None,
            },
        }))
        .unwrap();
}

impl Fixture {
    fn new() -> Self {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let a = track(&mut editor, "a");
        let b = track(&mut editor, "b");
        let group = group(&mut editor, &[a, b]);
        Self {
            editor,
            a,
            b,
            group,
        }
    }
    fn owner(&self, track: TrackId) -> Option<TrackId> {
        self.editor.project().group_instrument_owner(track)
    }
    fn device(&self, track: TrackId) -> Option<DeviceId> {
        let track = self.editor.project().track(track).unwrap();
        track.instrument().map(crate::Device::id)
    }
}

#[test]
fn tracks_inside_play_the_group_instrument_and_undo_restores_them() {
    let mut f = Fixture::new();
    let id = instrument(&mut f.editor, f.group);
    let project = f.editor.project();
    let group = project.track(f.group).unwrap();
    assert!(group.receives_source_audio() && group.retained_source_path());
    assert_eq!(
        project
            .source_contributors(group.source_id().unwrap())
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        [f.a, f.b]
    );
    assert_eq!((f.owner(f.a), f.owner(f.b)), (Some(f.group), Some(f.group)));
    assert_eq!(f.device(f.a), Some(id));

    f.editor.undo();
    assert_eq!((f.device(f.group), f.device(f.a)), (None, None));
    f.editor.redo();
    assert_eq!(f.device(f.b), Some(id));

    f.editor
        .execute(Command::from(DeviceCommand::RemoveInstrument {
            track: f.group,
        }))
        .unwrap();
    assert_eq!((f.device(f.a), f.device(f.b)), (None, None));
    let group = f.editor.project().track(f.group).unwrap();
    assert!(!group.retained_source_path());
}

#[test]
fn a_track_with_its_own_instrument_keeps_it() {
    let mut f = Fixture::new();
    let own = instrument(&mut f.editor, f.a);
    let shared = instrument(&mut f.editor, f.group);
    assert_eq!((f.device(f.a), f.owner(f.a)), (Some(own), None));
    assert_eq!(f.device(f.b), Some(shared));
    // Adding one later takes the track off the group's instrument, and
    // removing it puts the track back.
    let later = instrument(&mut f.editor, f.b);
    assert_eq!((f.device(f.b), f.owner(f.b)), (Some(later), None));
    f.editor
        .execute(Command::from(DeviceCommand::RemoveInstrument {
            track: f.b,
        }))
        .unwrap();
    assert_eq!(f.device(f.b), Some(shared));
}

#[test]
fn nested_tracks_play_the_nearest_group_and_moves_follow() {
    let mut f = Fixture::new();
    let outer = instrument(&mut f.editor, f.group);
    let inner_group = group(&mut f.editor, &[f.b]);
    assert_eq!(f.device(f.b), Some(outer));
    let inner = instrument(&mut f.editor, inner_group);
    assert_eq!((f.device(f.a), f.device(f.b)), (Some(outer), Some(inner)));

    move_tracks(&mut f.editor, &[f.a], Some(inner_group));
    assert_eq!(f.device(f.a), Some(inner));
    move_tracks(&mut f.editor, &[f.a], None);
    assert_eq!(f.device(f.a), None);

    f.editor
        .execute(Command::from(TrackCommand::UngroupTrack(inner_group)))
        .unwrap();
    assert_eq!(f.device(f.b), Some(outer));
}

#[test]
fn moving_the_instrument_between_a_track_and_its_group_keeps_one_owner() {
    let mut f = Fixture::new();
    let id = instrument(&mut f.editor, f.a);
    let place = |f: &mut Fixture, track| {
        f.editor
            .execute(Command::from(DeviceCommand::MoveTrackDevice {
                device: id,
                track,
                before: None,
            }))
            .unwrap();
    };
    let to = f.group;
    place(&mut f, to);
    assert_eq!((f.owner(f.a), f.owner(f.b)), (Some(f.group), Some(f.group)));
    let to = f.a;
    place(&mut f, to);
    assert_eq!((f.device(f.a), f.owner(f.a)), (Some(id), None));
    assert_eq!((f.device(f.b), f.device(f.group)), (None, None));
}

#[test]
fn copies_play_the_group_they_land_in() {
    let mut f = Fixture::new();
    let id = instrument(&mut f.editor, f.group);
    let copy = |f: &mut Fixture, track, parent| {
        let selection = TrackSelectionIds::new(&[track]).unwrap();
        let clipboard = f
            .editor
            .project()
            .capture_tracks(&selection, false)
            .unwrap();
        let before: Vec<_> = f
            .editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect();
        f.editor
            .execute(Command::from(TrackCommand::PasteTracks {
                clipboard: std::sync::Arc::new(clipboard),
                destination: TrackDestination {
                    parent_group: parent,
                    before: None,
                },
            }))
            .unwrap();
        f.editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .filter(|id| !before.contains(id))
            .collect::<Vec<_>>()
    };
    let (a, group) = (f.a, f.group);
    let inside = copy(&mut f, a, Some(group));
    assert_eq!(f.device(inside[0]), Some(id));
    let outside = copy(&mut f, a, None);
    assert_eq!(f.device(outside[0]), None);

    let whole = copy(&mut f, group, None);
    let copied = f.device(whole[0]).unwrap();
    assert_ne!(copied, id);
    assert!(
        whole[1..]
            .iter()
            .all(|track| f.device(*track) == Some(copied))
    );
}

#[test]
fn deleting_the_group_track_rows_and_reopening_stay_consistent() {
    let mut f = Fixture::new();
    let id = instrument(&mut f.editor, f.group);
    let restored = Project::from_snapshot(f.editor.project().snapshot()).unwrap();
    assert_eq!(restored.group_instrument_owner(f.a), Some(f.group));
    assert_eq!(restored.track(f.b).unwrap().instrument().unwrap().id(), id);
    f.editor
        .execute(Command::from(TrackCommand::UngroupTrack(f.group)))
        .unwrap();
    assert_eq!((f.device(f.a), f.device(f.b)), (None, None));
}
