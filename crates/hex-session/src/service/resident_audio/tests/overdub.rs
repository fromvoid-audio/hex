use super::*;
use crate::{
    midi_recording::{MidiTakeBinding, RecordedMidiNote},
    service::service_tests::next_event,
};
use hex_project::{BeatTime, ClipCommand, TrackCommand, TrackDeviceSlot};

#[test]
fn continuous_overdub_reaches_the_worker_once_and_undo_removes_just_the_last_layer() {
    exercise(Service::new(48_000, 16, 8_000_000).unwrap(), None);
}

#[test]
fn resident_overdub_publishes_only_the_final_layer_and_can_retry_refusal() {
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
    let scene = edit(
        ClipCommand::AddScene {
            name: "loop".into(),
        }
        .into(),
    )
    .state
    .project
    .scenes()
    .last()
    .unwrap()
    .id();
    let created = edit(
        ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "pattern".into(),
            source_length: BeatTime::ONE,
        }
        .into(),
    );
    let clip = created
        .state
        .project
        .session_cell(track, scene)
        .unwrap()
        .clip_id()
        .unwrap();
    let before = edit(
        ClipCommand::SetSessionMidiClipSource {
            clip,
            source_length: BeatTime::ONE,
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::ONE,
            looping: true,
        }
        .into(),
    );
    let binding = Arc::new(
        MidiTakeBinding::capture_session_clip(
            &before.state.project,
            track,
            clip,
            hex_engine::SessionMidiOrigin::launch(BeatTime::ZERO),
            None,
            0,
        )
        .unwrap(),
    );
    let pass = binding.end_frame();
    let notes: Arc<[RecordedMidiNote]> = (0..4)
        .map(|i| RecordedMidiNote {
            start_frame: i * pass,
            end_frame: i * pass + pass / 2,
            pitch: 60 + i as u8,
            channel: 0,
            velocity: 85,
        })
        .collect();
    let request = |request_id, revision, notes| Request::CommitMidiTake {
        author_order: None,
        request_id,
        project_generation: 0,
        revision,
        binding: Arc::clone(&binding),
        notes,
        expressions: Arc::from([]),
        stop_frame: 4 * pass,
    };
    let revision = before.state.revision;
    let count = || observed.as_ref().map(|o| o.accepted.lock().unwrap().len());
    let initial = count();
    let mut invalid = notes.to_vec();
    invalid[3].velocity = 0;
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
    let accepted = send(request(34, revision, notes));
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
    let after = accepted.state.project.snapshot();
    assert_eq!(
        accepted
            .state
            .project
            .midi_source(clip)
            .unwrap()
            .notes()
            .len(),
        4
    );
    let saved = hex_storage::encode(&accepted.state.project).unwrap();
    assert_eq!(hex_storage::decode(&saved).unwrap().snapshot(), after);
    for left in (0..4).rev() {
        let step = send(Request::Undo);
        assert!(step.error.is_none(), "{:?}", step.error);
        assert!(step.midi_take_complete.is_none());
        assert_eq!(
            step.state.project.midi_source(clip).unwrap().notes().len(),
            left
        );
    }
    for _ in 0..3 {
        assert!(send(Request::Redo).error.is_none());
    }
    assert_eq!(send(Request::Redo).state.project.snapshot(), after);
}
