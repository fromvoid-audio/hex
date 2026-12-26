use crate::{
    BeatTime, Command, Created, DeviceCommand, Editor, MidiCommand, Project, TrackCommand, TrackId,
    TrackOutputDestination, TrackSelectionIds, test_instrument_state,
};

struct Song {
    editor: Editor,
}

impl Song {
    fn new() -> Self {
        Self {
            editor: Editor::new(Project::new(48_000).unwrap(), 32).unwrap(),
        }
    }
    fn run(&mut self, command: impl Into<Command>) -> Created {
        self.editor.execute(command.into()).unwrap()
    }
    fn track(&mut self, name: &str) -> TrackId {
        let Created::Track(id) = self.run(TrackCommand::AddTrack { name: name.into() }) else {
            panic!("track")
        };
        self.run(MidiCommand::PlaceMidiClip {
            track: id,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        });
        id
    }
    /// `receiver` holds the instrument, `players` are linked to it.
    fn share(&mut self, receiver: TrackId, players: &[TrackId]) {
        self.run(DeviceCommand::InsertInstrument {
            track: receiver,
            state: test_instrument_state().unwrap(),
        });
        let source = self.project().track(receiver).unwrap().source_id();
        for &track in players {
            self.run(crate::LinkedSourceEdit::BindTrackSource { track, source });
        }
    }
    fn group(&mut self, tracks: &[TrackId]) -> TrackId {
        let Created::Track(id) = self.run(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(tracks).unwrap(),
            name: "strings".into(),
        }) else {
            panic!("group")
        };
        id
    }
    fn project(&self) -> &Project {
        self.editor.project()
    }
}

fn outline(project: &Project) -> Vec<(String, Option<String>)> {
    project
        .tracks()
        .iter()
        .map(|track| {
            let parent = track.parent_group().and_then(|id| project.track(id));
            (
                track.name().to_owned(),
                parent.map(|track| track.name().to_owned()),
            )
        })
        .collect()
}

fn row(name: &str, parent: Option<&str>) -> (String, Option<String>) {
    (name.into(), parent.map(Into::into))
}

#[test]
fn the_receiver_becomes_the_group_and_every_linked_track_moves_inside() {
    let mut song = Song::new();
    let [a, _, keys, _, b] = ["a", "drums", "keys", "bass", "b"].map(|name| song.track(name));
    song.share(keys, &[a, b]);
    song.run(TrackCommand::Gain {
        track: keys,
        gain: 0.5,
    });
    let (project, report) = song.project().clone().with_shared_sources_on_groups();
    assert_eq!(report.groups, [keys]);
    assert!(report.unconverted.is_empty());
    assert_eq!(
        outline(&project),
        [
            row("drums", None),
            row("keys", None),
            row("keys 2", Some("keys")),
            row("a", Some("keys")),
            row("b", Some("keys")),
            row("bass", None),
        ]
    );
    let group = project.track(keys).unwrap();
    assert!(group.is_group());
    assert_eq!(group.gain(), 0.5);
    assert!(project.has_own_instrument(group));
    let notes = &project.tracks()[2];
    assert_eq!((notes.gain(), notes.midi_clips().len()), (1.0, 1));
    assert_eq!(project.group_instrument_players(keys).count(), 3);

    // The result saves, reopens and stays put when opened again.
    let reopened = Project::from_snapshot(project.snapshot()).unwrap();
    let (again, report) = reopened.clone().with_shared_sources_on_groups();
    assert_eq!(report, Default::default());
    assert_eq!(again, reopened);

    let mut editor = Editor::new(project.clone(), 8).unwrap();
    editor
        .execute(Command::from(TrackCommand::Mute {
            track: a,
            muted: true,
        }))
        .unwrap();
    assert!(editor.undo());
    assert_eq!(*editor.project(), project);
}

#[test]
fn projects_without_shared_instruments_stay_as_they_are() {
    let mut song = Song::new();
    let a = song.track("a");
    let b = song.track("b");
    song.share(a, &[]);
    let group = song.group(&[b]);
    song.share(group, &[]);
    let before = song.project().clone();
    let (after, report) = before.clone().with_shared_sources_on_groups();
    assert_eq!(after, before);
    assert_eq!(report, Default::default());
}

#[test]
fn console_clips_and_inputs_follow_the_notes_and_soloing_too() {
    let mut song = Song::new();
    let keys = song.track("keys");
    let a = song.track("a");
    song.share(keys, &[a]);
    let Created::Scene(scene) = song.run(crate::ClipCommand::AddScene { name: "one".into() })
    else {
        panic!("scene")
    };
    song.run(crate::ClipCommand::CreateSessionMidiClip {
        track: keys,
        scene,
        name: "one".into(),
        source_length: BeatTime::ONE,
    });
    song.run(TrackCommand::ToggleSolo {
        track: keys,
        exclusive: false,
    });
    let (project, _) = song.project().clone().with_shared_sources_on_groups();
    let notes = &project.tracks()[1];
    assert_ne!(notes.id(), keys);
    assert!(notes.soloed() && !project.track(keys).unwrap().soloed());
    let cells: Vec<_> = project.session_cells().iter().map(|c| c.track()).collect();
    assert_eq!(cells, [notes.id()]);
}

#[test]
fn a_track_from_another_group_moves_and_keeps_its_own_audio_path() {
    let mut song = Song::new();
    let [keys, a, feeder] = ["keys", "a", "feeder"].map(|name| song.track(name));
    let strings = song.group(&[a]);
    song.share(keys, &[a]);
    song.run(crate::RoutingCommand::SetTrackOutput {
        track: feeder,
        destination: TrackOutputDestination::Track(a),
    });
    let (project, report) = song.project().clone().with_shared_sources_on_groups();
    assert_eq!(report.groups, [keys]);
    let moved = project.track(a).unwrap();
    assert_eq!(moved.parent_group(), Some(keys));
    assert_eq!(
        moved.output_destination(),
        TrackOutputDestination::Track(strings)
    );
}

#[test]
fn an_instrument_that_nothing_received_stays_silent() {
    let mut song = Song::new();
    let [keys, a, b] = ["keys", "a", "b"].map(|name| song.track(name));
    song.share(keys, &[a, b]);
    song.run(TrackCommand::RemoveTrack(keys));
    let (project, report) = song.project().clone().with_shared_sources_on_groups();
    let group = project.track(report.groups[0]).unwrap();
    assert!(group.is_group() && group.muted());
    assert_eq!(project.group_instrument_players(group.id()).count(), 2);
}

#[test]
fn an_instrument_that_cannot_move_names_its_tracks() {
    let mut song = Song::new();
    let mut inner = song.track("keys");
    let a = song.track("a");
    song.share(inner, &[a]);
    for _ in 0..crate::track_groups::MAX_GROUP_DEPTH {
        inner = song.group(&[inner]);
    }
    let before = song.project().clone();
    let (after, report) = before.clone().with_shared_sources_on_groups();
    assert_eq!(after, before);
    assert_eq!(report.unconverted, [["keys", "a"]]);
}
