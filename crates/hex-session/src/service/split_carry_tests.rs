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
