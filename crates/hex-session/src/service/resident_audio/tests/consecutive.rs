use super::*;
use crate::{
    midi_recording::{
        MidiTakeBinding, RecordedExpressionSample, RecordedMidiNote, RecordedNoteExpression,
    },
    service::service_tests::next_event,
};
use hex_project::{BeatTime, ClipCommand, TrackCommand, TrackDeviceSlot};

#[test]
fn consecutive_cells_reach_the_worker_once_and_undo_one_cell_at_a_time() {
    exercise(Service::new(48_000, 16, 8_000_000).unwrap(), None);
}

#[test]
fn resident_cell_sequence_retries_without_publishing_a_partial_graph() {
    let (service, observed) = offline_service();
    exercise(service, Some(observed));
}

fn exercise(service: Service, observed: Option<Arc<Observed>>) {
    next_event(&service);
    let send = |request| {
        service.submit(request).unwrap();
        next_event(&service)
    };
    let edit = |command| {
        let event = send(Request::Edit(command));
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let added = edit(
        TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        }
        .into(),
    );
    let track = added.state.project.tracks()[0].id();

    let mut scenes = Vec::new();
    let mut add = || {
        let added = edit(
            ClipCommand::AddScene {
                name: format!("take {}", scenes.len()),
            }
            .into(),
        );
        scenes.push(added.state.project.scenes().last().unwrap().id());
        added
    };
    for _ in 0..3 {
        add();
    }
    let before = add();
    let project = &before.state.project;
    let mut binding = MidiTakeBinding::capture_session_cell(
        project,
        track,
        scenes[0],
        None,
        0,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    let bars = |n: u64| BeatTime::from_quarters(4 * n).unwrap();
    let pass = project.tempo_map().beat_to_frame(bars(1)).unwrap();
    binding.set_session_end(bars(4)).unwrap();

    for (i, &scene) in scenes.iter().enumerate().skip(1) {
        let n = i as u64;
        assert!(
            binding
                .advance_session_cell(scene, pass * n - 1, bars(n))
                .is_err()
        );
        assert!(
            binding
                .advance_session_cell(scenes[0], pass * n, bars(n))
                .is_err()
        );
        binding
            .advance_session_cell(scene, pass * n, bars(n))
            .unwrap();
        assert_eq!(binding.new_session_cell(), Some((track, scene)));
        assert!(binding.set_session_end(bars(n)).is_err());
    }
    let binding = Arc::new(binding);
    let notes: Arc<[RecordedMidiNote]> = [0, 1, 3]
        .map(|i| RecordedMidiNote {
            start_frame: i * pass,
            end_frame: if i == 0 {
                pass + 80
            } else {
                i * pass + pass / 2
            },
            pitch: 60 + i as u8,
            channel: 0,
            velocity: 85,
        })
        .into();
    let mut curves = vec![RecordedNoteExpression::default(); 3];
    curves[0].points = [pass - 20, pass + 10]
        .map(|frame| RecordedExpressionSample {
            frame,
            pitch_offset_cents: 0,
            timbre: 20,
            pressure: 40,
        })
        .into();
    let expressions: Arc<[_]> = curves.into();
    let request = |request_id, revision, notes| Request::CommitMidiTake {
        author_order: None,
        request_id,
        project_generation: 0,
        revision,
        binding: Arc::clone(&binding),
        notes,
        expressions: Arc::clone(&expressions),
        stop_frame: 4 * pass,
    };
    let revision = before.state.revision;
    let count = || observed.as_ref().map(|o| o.accepted.lock().unwrap().len());
    let initial = count();
    let mut invalid = notes.to_vec();
    invalid[2].velocity = 0;
    for (id, stale, captured) in [
        (31, revision + 1, Arc::clone(&notes)),
        (32, revision, invalid.into()),
        (33, revision, Arc::clone(&notes)),
    ] {
        if id == 33 {
            let Some(o) = observed.as_ref() else { continue };
            o.refuse.store(true, Ordering::Release);
        }
        let event = send(request(id, stale, captured));
        assert_eq!(
            event.midi_take_complete,
            Some(MidiTakeCompletion {
                request_id: id,
                accepted: false
            })
        );
        assert_eq!(event.state.revision, revision);
        assert_eq!(
            event.state.project.snapshot(),
            before.state.project.snapshot()
        );
        assert_eq!(count(), initial);
        if id == 33 {
            assert!(event.error.unwrap().contains("fixture publication refused"));
            observed
                .as_ref()
                .unwrap()
                .refuse
                .store(false, Ordering::Release);
        }
    }
    let accepted = send(request(34, revision, Arc::clone(&notes)));
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    assert_eq!(
        accepted.midi_take_complete,
        Some(MidiTakeCompletion {
            request_id: 34,
            accepted: true
        })
    );
    assert_eq!(accepted.state.revision, revision + 1);
    assert_eq!(count(), initial.map(|n| n + 1));

    let saved_project = &accepted.state.project;
    assert_eq!(saved_project.session_cells().len(), 3);
    for i in [0, 1, 3] {
        let clip = saved_project
            .session_cell(track, scenes[i])
            .unwrap()
            .clip_id()
            .unwrap();
        let source = saved_project.midi_source(clip).unwrap();
        assert_eq!(source.loop_end(), bars(1));
        assert_eq!(source.notes().len(), 1);
        let note = &source.notes()[0];
        assert_eq!((note.start(), note.pitch()), (BeatTime::ZERO, 60 + i as u8));
        if i == 0 {
            assert_eq!(note.duration(), bars(1));
            assert_eq!(note.expression_points().len(), 1);
        }
    }
    let after = saved_project.snapshot();
    let saved = hex_storage::encode(saved_project).unwrap();
    assert_eq!(hex_storage::decode(&saved).unwrap().snapshot(), after);
    for (left, scene) in [(2, 3), (1, 1), (0, 0)] {
        let step = send(Request::Undo);
        assert!(step.error.is_none(), "{:?}", step.error);
        assert!(step.midi_take_complete.is_none());
        assert_eq!(step.state.project.session_cells().len(), left);
        assert!(
            step.state
                .project
                .session_cell(track, scenes[scene])
                .is_none()
        );
    }
    for _ in 0..2 {
        assert!(send(Request::Redo).error.is_none());
    }
    assert_eq!(send(Request::Redo).state.project.snapshot(), after);

    // A retry might follow an unrelated edit to the last destination.
    for _ in 0..3 {
        assert!(send(Request::Undo).error.is_none());
    }
    let occupied = edit(
        ClipCommand::CreateSessionMidiClip {
            track,
            scene: scenes[3],
            name: "other".into(),
            source_length: BeatTime::ONE,
        }
        .into(),
    );
    let prior = count();
    let refused = send(request(35, occupied.state.revision, notes));
    assert!(refused.error.unwrap().contains("empty console cell"));
    assert_eq!(
        refused.state.project.snapshot(),
        occupied.state.project.snapshot()
    );
    assert_eq!(refused.state.revision, occupied.state.revision);
    assert_eq!(count(), prior);
}
