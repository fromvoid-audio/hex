//! Mixed-track split through the real prepare-before-commit worker.
use super::service_tests::{TestDir, next_event, wav_mono};
use super::*;
use hex_project::BeatTime;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn mixed_track_split_with_subframe_carry_prepares_and_undoes_atomically() {
    let directory = TestDir::new();
    let path = directory.0.join("source.wav");
    std::fs::write(&path, wav_mono(&vec![8192; 48_000])).unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next_event(&service);
    let imported = run(&service, Request::Import(path));
    let audio = imported.state.project.tracks()[0].id();
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        })),
    );
    let midi = added.state.project.tracks()[1].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(2).unwrap(),
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let before = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_raw(BeatTime::ONE.raw() + 1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        })),
    );
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_raw(BeatTime::ONE.raw() / 2),
                duration: BeatTime::from_raw(1),
                pitch: 67,
                channel: 0,
                velocity: 100,
            },
        )))
        .unwrap();
    let refused = next_event(&service);
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|error| error.contains("quantizes to zero frames"))
    );
    assert_eq!(refused.state.revision, before.state.revision);
    assert_eq!(refused.state.project, before.state.project);
    assert!(refused.playback.is_none());
    let frame = before
        .state
        .project
        .tempo_map()
        .beat_to_frame(BeatTime::ONE)
        .unwrap();
    let split = run(
        &service,
        Request::Edit(Command::from(
            hex_project::ClipCommand::SplitTracksAtFrame {
                tracks: vec![audio, midi],
                frame,
            },
        )),
    );
    assert!(
        split.playback.is_some(),
        "split publishes prepared playback"
    );
    assert_eq!(split.state.project.track(audio).unwrap().clips().len(), 2);
    assert_eq!(
        split.state.project.track(midi).unwrap().midi_clips().len(),
        2
    );
    let after = split.state.project.snapshot();
    let undo = run(&service, Request::Undo);
    let mut expected = before.state.project.snapshot();
    expected.next_id = undo.state.project.snapshot().next_id;
    assert_eq!(undo.state.project.snapshot(), expected);
    let redo = run(&service, Request::Redo);
    assert_eq!(redo.state.project.snapshot(), after);
}

#[test]
fn a_split_is_taken_back_without_a_trace_only_while_it_is_the_newest_edit() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        })),
    );
    let split = |frame| {
        Request::Edit(Command::from(
            hex_project::ClipCommand::SplitTracksAtFrame {
                tracks: vec![track],
                frame,
            },
        ))
    };
    let take_back = |event: &Event| Request::TakeBackSplit {
        project_generation: 0,
        revision: event.state.revision,
    };
    let clips = |event: &Event| event.state.project.track(track).unwrap().midi_clips().len();
    let steps = |event: &Event| {
        let history = event.history_summary.as_ref().unwrap();
        (history.undo.len(), history.redo.len())
    };

    // The newest edit is not a split.
    let kept = run(&service, take_back(&placed));
    assert_eq!((clips(&kept), steps(&kept)), (1, steps(&placed)));

    let first = run(&service, split(24_000));
    assert_eq!(clips(&first), 2);
    let restored = run(&service, take_back(&first));
    assert_eq!(
        restored.state.project.tracks(),
        placed.state.project.tracks()
    );
    assert_eq!(steps(&restored), steps(&placed));

    // A later edit, or a second request, must not lose anything.
    let second = run(&service, split(24_000));
    let third = run(&service, split(48_000));
    let kept = run(&service, take_back(&second));
    assert_eq!((clips(&kept), steps(&kept)), (3, steps(&third)));
}

#[test]
fn duplicate_time_keeps_the_rhythm_when_the_selection_starts_inside_a_subframe_loop_tail() {
    use hex_project::{ElementColor, MidiCommand, MidiNoteInsert, SectionCommand, TrackCommand};
    let service = Service::new(44_100, 16, 0).unwrap();
    next_event(&service);
    let edit = |command| run(&service, Request::Edit(command)).state;
    edit(Command::from(TrackCommand::SetProjectTempo {
        tempo: hex_project::Tempo::new(143_000_000).unwrap(),
    }));
    let state = edit(Command::from(TrackCommand::AddTrack {
        name: "loop".into(),
    }));
    let track = state.project.tracks()[0].id();
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    // These frame-aligned edges straddle 32 beats. The last 0.112 of a
    // frame from the preceding cycle rounds to silence at the copy start.
    let start = BeatTime::from_raw(5_360_119_269_814);
    let end = BeatTime::from_raw(5_497_558_249_257);
    let length = end.raw() - start.raw();
    // The loop was trimmed on the left. Its right edge is the exact beat
    // under the selection's end frame, just before the frame-aligned cut.
    let origin = end.raw() - beat(240).raw();
    let clip_end = beat(1280);
    let placed = edit(Command::from(MidiCommand::PlaceMidiClipWithNotes {
        track,
        start: BeatTime::from_raw(origin),
        length: beat(1),
        notes: vec![MidiNoteInsert {
            start: BeatTime::from_ratio(3, 4).unwrap(),
            duration: BeatTime::from_ratio(1, 4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
            active: true,
        }],
    }));
    let clip = placed.project.track(track).unwrap().midi_clips()[0].id();
    edit(Command::from(MidiCommand::SetMidiClipSource {
        clip,
        source_length: beat(1),
        source_start: beat(0),
        loop_start: beat(0),
        loop_end: beat(1),
        looping: true,
        length: BeatTime::from_raw(clip_end.raw() - origin),
    }));
    edit(Command::from(MidiCommand::TrimMidiClipEdge {
        clip,
        edge: hex_project::TrimEdge::Left,
        beat: beat(1120),
    }));
    let before = edit(Command::from(MidiCommand::PlaceMidiClip {
        track,
        start: beat(1344),
        length: beat(1),
    }));
    let later = before.project.track(track).unwrap().midi_clips()[1].id();
    let tempo = before.project.tempo_map();
    let a = tempo.beat_to_frame(start).unwrap();
    let b = tempo.beat_to_frame(end).unwrap();
    assert_eq!((a, b), (23_092_364, 23_684_476));
    let expected = hex_engine::midi_compile::midi_events(&before.project)
        .unwrap()
        .into_iter()
        .filter(|event| event.frame > a && event.frame <= b)
        .map(|event| (event.frame - a, event.kind))
        .collect::<Vec<_>>();
    assert_eq!(expected.len(), 64);
    let duplicate = |revision, start, end| {
        run(
            &service,
            Request::EditArrangementSection {
                project_generation: 0,
                revision,
                command: Command::from(SectionCommand::DuplicateArrangementTime {
                    start,
                    end,
                    name: "copy".into(),
                    color: ElementColor::Amber,
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Rose,
                }),
            },
        )
        .state
    };
    let copied = duplicate(before.revision, start, end);
    let check_copy = |project: &hex_project::Project, at: BeatTime| {
        let frame = project.tempo_map().beat_to_frame(at).unwrap();
        let copy = project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.start() == at)
            .unwrap();
        assert_eq!(copy.length().raw(), clip_end.raw() - start.raw());
        assert_eq!(
            project.midi_clip(later).unwrap().start().raw(),
            beat(1344).raw() + at.raw() - start.raw(),
        );
        let edges = hex_engine::midi_compile::midi_events(project)
            .unwrap()
            .into_iter()
            .filter(|event| event.clip == copy.id())
            .map(|event| (event.frame - frame, event.kind))
            .collect::<Vec<_>>();
        assert_eq!(edges, expected);
    };
    check_copy(&copied.project, end);
    let mut restored = run(&service, Request::Undo).state.project.snapshot();
    restored.next_id = before.project.snapshot().next_id;
    assert_eq!(restored, before.project.snapshot());
    let redone = run(&service, Request::Redo).state;
    assert_eq!(redone.project, copied.project);
    let again = BeatTime::from_raw(end.raw() + length);
    let second = duplicate(redone.revision, end, again);
    check_copy(&second.project, again);
}
