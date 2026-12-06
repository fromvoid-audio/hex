use super::prepare::prepare;
use super::worker::lock;
use super::*;
use crate::Session;
use hex_engine::{
    ArrangementPrerollError, PreparedRevision, SessionPlayback,
    native_device_resources::PreparedDeviceResources, playback::Playback,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

fn prepared() -> Arc<PreparedRevision> {
    Session::new(48_000, 4, 0)
        .expect("session")
        .compile_prepared_revision(None)
        .expect("empty project compiles")
}

fn spec(prepared_revision: Arc<PreparedRevision>, generation: u64) -> ArrangementSeekSpec {
    ArrangementSeekSpec {
        note_chase: hex_engine::NoteChase::On,
        mode: ArrangementSeekMode::LinearArrangement,
        generation,
        revision: generation + 10,
        prepared_revision,
        destination_frame: 0,
        work_budget_frames: 0,
        start_playing: false,
    }
}

fn wait_for_ready(worker: &ArrangementSeekWorker) {
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    loop {
        if lock(&worker.shared.mailbox).ready.is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "worker did not publish a result");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn section_specs_refuse_coercion_and_preserve_exact_result_metadata() {
    let graph = prepared();
    let worker = ArrangementSeekWorker::new().unwrap();
    let enabled = hex_project::LoopRegion::new(0, 256, true).unwrap();
    for (region, destination_frame, start_playing) in [
        (enabled, 1, true),
        (enabled, 0, false),
        (
            hex_project::LoopRegion::new(0, 256, false).unwrap(),
            0,
            true,
        ),
    ] {
        let request = worker
            .submit(ArrangementSeekSpec {
                mode: ArrangementSeekMode::SectionLoop(region),
                destination_frame,
                work_budget_frames: destination_frame,
                start_playing,
                ..spec(Arc::clone(&graph), 1)
            })
            .unwrap();
        wait_for_ready(&worker);
        let result = worker.try_result().unwrap();
        assert_eq!(result.request_id, request);
        assert_eq!(result.mode, ArrangementSeekMode::SectionLoop(region));
        assert_eq!(
            (result.destination_frame, result.start_playing),
            (destination_frame, start_playing)
        );
        assert_eq!(
            result.result.err(),
            Some(ArrangementPrerollError::CandidatePositionMismatch)
        );
    }
    worker
        .submit(ArrangementSeekSpec {
            mode: ArrangementSeekMode::SectionLoop(enabled),
            start_playing: true,
            ..spec(Arc::clone(&graph), 2)
        })
        .unwrap();
    wait_for_ready(&worker);
    let playback = worker.try_result().unwrap().result.unwrap();
    assert_eq!(playback.section_loop(), Some(enabled));
    assert_eq!(playback.position(), 0);
    assert!(playback.playing());

    let plain = SectionLaunch {
        region: hex_project::LoopRegion::new(0, 256, false).unwrap(),
        quantization: hex_engine::LaunchQuantization::Immediate,
    };
    worker
        .submit(ArrangementSeekSpec {
            mode: plain.mode(),
            start_playing: true,
            ..spec(graph, 3)
        })
        .unwrap();
    wait_for_ready(&worker);
    let mut playback = worker.try_result().unwrap().result.unwrap();
    playback.render(&mut [[0.0; 2]; 272]).unwrap();
    assert_eq!(playback.position(), 272);
    assert!(playback.playing());
    worker.shutdown_and_join_on_control();
}

fn wait_for_idle(worker: &ArrangementSeekWorker) {
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    loop {
        let mailbox = lock(&worker.shared.mailbox);
        if mailbox.running.is_none()
            && mailbox.pending.is_none()
            && mailbox.retired.is_none()
            && mailbox.ready.is_none()
        {
            return;
        }
        drop(mailbox);
        assert!(Instant::now() < deadline, "worker did not become idle");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn resident_result_stays_private_and_completion_follows_actual_retirement() {
    let project = hex_project::Project::new(48_000).unwrap();
    let cancel = AtomicBool::new(false);
    let resources = PreparedDeviceResources::prepare_on_control(
        &hex_engine::native_device_resources::ResidentDeviceAssets::default(),
        &project,
        10_000,
        &cancel,
    )
    .unwrap();
    let graph = Arc::new(
        PreparedRevision::prepare_with_device_resources(
            &project,
            &std::collections::BTreeMap::new(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let worker = ArrangementSeekWorker::new().unwrap();
    worker
        .submit_resident(
            spec(Arc::clone(&graph), 1),
            71,
            resources.capture_on_control(10_000).unwrap(),
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .unwrap();
    wait_for_ready(&worker);
    assert!(
        worker.try_result().is_none(),
        "public headless getter cannot take a native graph"
    );
    assert!(
        worker.try_resident_completion().is_none(),
        "ready/idle is not source retirement"
    );
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        mailbox.test_pause_drain = true;
    }
    worker.invalidate();
    assert!(
        worker.try_resident_completion().is_none(),
        "cancellation alone releases nothing"
    );
    assert!(
        Arc::strong_count(&graph) > 1,
        "retired runtime still owns its exact revision"
    );
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        mailbox.test_pause_drain = false;
    }
    worker.shared.wake.notify_one();
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    loop {
        if let Some(id) = worker.try_resident_completion() {
            assert_eq!(id, 71);
            break;
        }
        assert!(Instant::now() < deadline, "post-drop completion missing");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        Arc::strong_count(&graph),
        1,
        "completion follows actual runtime/result/revision destruction"
    );
    worker.shutdown_and_join_on_control();
}

#[test]
fn newer_request_cancels_running_and_replaces_pending_work() {
    let graph = prepared();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let worker_calls = Arc::clone(&calls);
    let worker = ArrangementSeekWorker::with_preparer(move |spec, cancelled| {
        let call = worker_calls.fetch_add(1, Ordering::AcqRel);
        started_tx.send(spec.generation).expect("started receiver");
        if call == 0 {
            release_rx.recv().expect("release first preroll");
        }
        prepare(spec, cancelled)
    })
    .expect("seek worker");

    let first = worker.submit(spec(Arc::clone(&graph), 1)).expect("first");
    assert_eq!(started_rx.recv_timeout(Duration::from_secs(2)), Ok(1));
    let superseded = worker.submit(spec(Arc::clone(&graph), 2)).expect("second");
    let latest = worker.submit(spec(Arc::clone(&graph), 3)).expect("third");
    assert!(first < superseded && superseded < latest);
    release_tx.send(()).expect("release");
    assert_eq!(started_rx.recv_timeout(Duration::from_secs(2)), Ok(3));
    wait_for_ready(&worker);
    let result = worker.try_result().expect("latest result");
    assert_eq!(result.request_id, latest);
    assert_eq!(result.generation, 3);
    assert_eq!(result.revision, 13);
    assert_eq!(result.destination_frame, 0);
    assert_eq!(result.work_budget_frames, 0);
    assert!(!result.start_playing);
    assert!(Arc::ptr_eq(&result.prepared_revision, &graph));
    assert!(result.result.is_ok());
    assert_eq!(calls.load(Ordering::Acquire), 2, "superseded work ran");
    assert!(worker.try_result().is_none());
}

#[test]
fn invalidation_cancels_running_and_discards_pending_and_ready_results() {
    let graph = prepared();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = ArrangementSeekWorker::with_preparer(move |spec, cancelled| {
        started_tx.send(()).expect("started receiver");
        release_rx.recv().expect("release preroll");
        prepare(spec, cancelled)
    })
    .expect("seek worker");
    worker.submit(spec(Arc::clone(&graph), 1)).expect("first");
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("started");
    worker.submit(spec(Arc::clone(&graph), 2)).expect("pending");
    worker.invalidate();
    release_tx.send(()).expect("release");
    wait_for_idle(&worker);
    assert!(worker.try_result().is_none());

    let ready_worker = ArrangementSeekWorker::new().expect("ready worker");
    ready_worker
        .submit(spec(Arc::clone(&graph), 3))
        .expect("ready request");
    wait_for_ready(&ready_worker);
    ready_worker.invalidate();
    assert!(ready_worker.try_result().is_none());
}

#[test]
fn ready_slot_never_blocks_new_admission_and_is_replaced() {
    let graph = prepared();
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    worker.submit(spec(Arc::clone(&graph), 1)).expect("first");
    wait_for_ready(&worker);
    let second = worker.submit(spec(Arc::clone(&graph), 2)).expect("second");
    assert!(
        lock(&worker.shared.mailbox)
            .ready
            .as_ref()
            .is_none_or(|result| result.request_id == second)
    );
    wait_for_ready(&worker);
    let result = worker.try_result().expect("second result");
    assert_eq!(result.request_id, second);
    assert_eq!(result.generation, 2);
}

#[test]
fn retired_result_owns_backpressure_until_worker_destruction() {
    let graph = prepared();
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    worker
        .submit(ArrangementSeekSpec {
            note_chase: hex_engine::NoteChase::Off,
            mode: ArrangementSeekMode::Interactive,
            ..spec(Arc::clone(&graph), 1)
        })
        .expect("first");
    wait_for_ready(&worker);
    let result = worker.try_result().expect("completed result");
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        mailbox.test_pause_drain = true;
    }
    assert_eq!(result.note_chase, hex_engine::NoteChase::Off);
    assert!(worker.retire_boxed_result(result).is_ok());
    assert_eq!(
        lock(&worker.shared.mailbox)
            .retired
            .as_ref()
            .unwrap()
            .note_chase,
        hex_engine::NoteChase::Off,
        "retirement preserves the captured policy while backpressure holds custody",
    );
    assert!(matches!(
        worker.submit(spec(Arc::clone(&graph), 2)),
        Err(ArrangementSeekSubmitError::RetirementPending)
    ));
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        mailbox.test_pause_drain = false;
    }
    worker.shared.wake.notify_one();
    wait_for_idle(&worker);
    assert!(worker.submit(spec(Arc::clone(&graph), 3)).is_ok());
}

#[test]
fn shutdown_handoff_uses_empty_ready_slot_when_retirement_is_occupied() {
    let retired_graph = prepared();
    let held_graph = prepared();
    let overflow_graph = prepared();
    let retired_weak = Arc::downgrade(&retired_graph);
    let held_weak = Arc::downgrade(&held_graph);
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    let shared = Arc::clone(&worker.shared);
    let completed = |graph, generation| {
        let candidate = ArrangementSeekWorker::new().expect("candidate worker");
        candidate
            .submit(spec(graph, generation))
            .expect("candidate request");
        wait_for_ready(&candidate);
        let result = candidate.try_result().expect("candidate result");
        drop(candidate);
        result
    };
    let retired = completed(Arc::clone(&retired_graph), 1);
    let held = completed(Arc::clone(&held_graph), 2);
    let overflow = completed(Arc::clone(&overflow_graph), 3);
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        // Hold both bounded slots until owner teardown; shutdown must drain
        // them even while normal worker drainage is paused.
        mailbox.test_pause_drain = true;
        mailbox.retired = Some(retired);
    }
    drop(retired_graph);
    drop(held_graph);

    assert!(worker.retire_boxed_result_for_shutdown(held).is_ok());
    let overflow = worker
        .retire_boxed_result_for_shutdown(overflow)
        .expect_err("both bounded worker slots are already occupied");
    assert!(Arc::ptr_eq(&overflow.prepared_revision, &overflow_graph));
    assert!(retired_weak.upgrade().is_some());
    assert!(held_weak.upgrade().is_some());
    drop(overflow);
    drop(overflow_graph);
    drop(worker);
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    while retired_weak.upgrade().is_some() || held_weak.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "worker did not drain teardown results"
        );
        crate::test_wait::pause();
    }
    let observed_drop_thread = lock(&shared.mailbox)
        .last_result_drop_thread
        .expect("shutdown worker recorded result destruction");
    assert_ne!(observed_drop_thread, thread::current().id());
}

#[test]
fn worker_retires_unread_candidate_before_preparing_replacement() {
    let first_graph = prepared();
    let first_weak = Arc::downgrade(&first_graph);
    let (retired_tx, retired_rx) = mpsc::channel();
    let weak_for_worker = first_weak.clone();
    let worker = ArrangementSeekWorker::with_preparer(move |spec, cancelled| {
        if spec.generation == 2 {
            retired_tx
                .send(weak_for_worker.upgrade().is_none())
                .expect("retirement receiver");
        }
        prepare(spec, cancelled)
    })
    .expect("seek worker");
    worker
        .submit(spec(Arc::clone(&first_graph), 1))
        .expect("first");
    wait_for_ready(&worker);
    drop(first_graph);

    let second_graph = prepared();
    worker.submit(spec(second_graph, 2)).expect("replacement");
    assert_eq!(
        retired_rx.recv_timeout(Duration::from_secs(2)),
        Ok(true),
        "pending preparation began before stale result was reclaimed"
    );
    wait_for_ready(&worker);
    assert!(first_weak.upgrade().is_none());
}

#[test]
fn defensive_retirement_and_stale_ready_slots_are_only_dropped_by_worker() {
    let retired_graph = prepared();
    let ready_graph = prepared();
    let retired_weak = Arc::downgrade(&retired_graph);
    let ready_weak = Arc::downgrade(&ready_graph);
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    let make_result = |graph: Arc<PreparedRevision>, request_id: u64| {
        let preparer_worker = ArrangementSeekWorker::new().expect("candidate worker");
        let request_id = preparer_worker
            .submit(spec(graph, request_id))
            .expect("candidate request");
        wait_for_ready(&preparer_worker);
        let result = preparer_worker
            .try_result()
            .expect("prepared candidate result");
        assert_eq!(result.request_id, request_id);
        drop(preparer_worker);
        result
    };
    {
        let mut mailbox = lock(&worker.shared.mailbox);
        mailbox.test_pause_drain = true;
        mailbox.latest_request_id = Some(4);
        mailbox.retired = Some(make_result(Arc::clone(&retired_graph), 2));
        mailbox.ready = Some(make_result(Arc::clone(&ready_graph), 3));
    }
    drop(retired_graph);
    drop(ready_graph);
    worker.invalidate();
    assert!(retired_weak.upgrade().is_some());
    assert!(ready_weak.upgrade().is_some());

    let mut mailbox = lock(&worker.shared.mailbox);
    mailbox.test_pause_drain = false;
    drop(mailbox);
    worker.shared.wake.notify_one();
    wait_for_idle(&worker);
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    while retired_weak.upgrade().is_some() || ready_weak.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "worker slots cleared before their runtime owners were dropped"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn nonordinary_note_chase_off_refuses_before_preparer_and_retains_identity() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let worker = ArrangementSeekWorker::with_preparer(move |spec, cancelled| {
        observed.fetch_add(1, Ordering::Relaxed);
        prepare(spec, cancelled)
    })
    .unwrap();
    let graph = prepared();
    for mode in [
        ArrangementSeekMode::LinearArrangement,
        ArrangementSeekMode::HistoryPreservingInteractive,
    ] {
        let request = worker
            .submit(ArrangementSeekSpec {
                note_chase: hex_engine::NoteChase::Off,
                mode,
                ..spec(Arc::clone(&graph), 7)
            })
            .unwrap();
        wait_for_ready(&worker);
        let result = worker.try_result().unwrap();
        assert_eq!(result.request_id, request);
        assert_eq!(result.mode, mode);
        assert_eq!(result.note_chase, hex_engine::NoteChase::Off);
        assert!(Arc::ptr_eq(&result.prepared_revision, &graph));
        assert!(matches!(
            result.result,
            Err(ArrangementPrerollError::Playback(_))
        ));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn bounded_work_refusal_is_returned_with_request_identity() {
    let graph = prepared();
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    let mut invalid = spec(graph.clone(), 7);
    invalid.destination_frame = 1;
    invalid.work_budget_frames = 0;
    let request_id = worker.submit(invalid).expect("bounded request");
    wait_for_ready(&worker);
    let result = worker.try_result().expect("refusal result");
    assert_eq!(result.request_id, request_id);
    assert_eq!(result.generation, 7);
    assert_eq!(result.revision, 17);
    assert!(matches!(
        result.result,
        Err(ArrangementPrerollError::WorkBudgetExceeded)
    ));
    assert!(Arc::ptr_eq(&result.prepared_revision, &graph));
}

#[test]
fn interactive_and_section_seeks_exceed_the_linear_replay_budget() {
    let graph = prepared();
    let worker = ArrangementSeekWorker::new().expect("seek worker");
    let destination = MAX_SEEK_WORK_FRAMES * 4 + 37;
    let region = hex_project::LoopRegion::new(destination, destination + 4096, true).unwrap();
    for (mode, expected) in [
        (ArrangementSeekMode::Interactive, Ok(destination)),
        (ArrangementSeekMode::SectionLoop(region), Ok(destination)),
        (
            ArrangementSeekMode::HistoryPreservingInteractive,
            Err(ArrangementPrerollError::WorkBudgetExceeded),
        ),
        (
            ArrangementSeekMode::LinearArrangement,
            Err(ArrangementPrerollError::WorkBudgetExceeded),
        ),
    ] {
        // Resident seeks submit the full replay budget, never the destination.
        worker
            .submit(ArrangementSeekSpec {
                mode,
                destination_frame: destination,
                work_budget_frames: MAX_SEEK_WORK_FRAMES,
                start_playing: true,
                ..spec(Arc::clone(&graph), 3)
            })
            .expect("bounded request");
        wait_for_ready(&worker);
        let result = worker.try_result().expect("seek result");
        assert_eq!(result.mode, mode);
        assert_eq!(
            result.result.map(|playback| playback.position()),
            expected,
            "{mode:?}"
        );
    }
}

#[test]
fn dropping_worker_cancels_and_wakes_without_joining() {
    struct ExitSignal(mpsc::Sender<thread::ThreadId>);
    impl Drop for ExitSignal {
        fn drop(&mut self) {
            let _ = self.0.send(thread::current().id());
        }
    }

    let graph = prepared();
    let (exit_tx, exit_rx) = mpsc::channel();
    let signal = ExitSignal(exit_tx);
    let worker = ArrangementSeekWorker::with_preparer(move |_spec, cancelled| {
        let _keep_signal = &signal;
        while !cancelled.load(Ordering::Acquire) {
            crate::test_wait::pause();
        }
        Err(ArrangementPrerollError::Cancelled)
    })
    .expect("seek worker");
    worker.submit(spec(graph, 1)).expect("request");
    let worker_thread = worker.worker.as_ref().unwrap().thread().id();
    let caller_thread = thread::current().id();
    drop(worker);
    let drop_thread = exit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("detached worker exited");
    assert_eq!(drop_thread, worker_thread);
    assert_ne!(drop_thread, caller_thread);
}

#[test]
fn result_identity_is_invalidated_if_newer_admission_wins_publish_race() {
    let graph = prepared();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let worker_calls = Arc::clone(&calls);
    let worker = ArrangementSeekWorker::with_preparer(move |spec, cancelled| {
        if worker_calls.fetch_add(1, Ordering::AcqRel) == 0 {
            started_tx.send(()).expect("started receiver");
            release_rx.recv().expect("release preroll");
        }
        prepare(spec, cancelled)
    })
    .expect("seek worker");
    worker.submit(spec(Arc::clone(&graph), 1)).expect("first");
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first started");
    worker.submit(spec(graph, 2)).expect("second");
    release_tx.send(()).expect("release first");
    wait_for_ready(&worker);
    let result = worker.try_result().expect("new result");
    assert_eq!(result.generation, 2);
}

#[test]
fn history_mode_worker_reconstructs_mutable_pcm_and_preserves_request_identity() {
    thread::Builder::new()
        .stack_size(SEEK_WORKER_STACK_BYTES)
        .spawn(|| {
            use hex_engine::session_playback::SessionPlaybackCommand;
            use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
            use hex_project::{BeatTime, Command, Created};
            let profile = std::env::var_os("HEX_TEST_HISTORY_WORKER_PROFILE").is_some();
            assert!(
                !profile || !cfg!(debug_assertions),
                "worker profile requires an optimized build"
            );
            let setup_started = Instant::now();
            let mut session = Session::new(48_000, 8, 0).unwrap();
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                DeviceTypeId::new("hex.instrument.operator").unwrap(),
            )
            .unwrap();
            let state = hex_engine::patch_native_device_parameter_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                &state,
                ParameterId::new(78).unwrap(),
                ParameterValue::Float(0.3),
            )
            .unwrap();
            let Created::Track(track) = session
                .command(Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "history fixture".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state,
                }))
                .unwrap()
            else {
                panic!("track")
            };
            let Created::Clip(clip) = session
                .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                }))
                .unwrap()
            else {
                panic!("clip")
            };
            session
                .command(Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }))
                .unwrap();
            let graph = session.compile_prepared_revision(None).unwrap();
            assert!(graph.arrangement_seek_requires_preroll());
            let worker = ArrangementSeekWorker::new().unwrap();
            if profile {
                println!(
                    "HISTORY_WORKER_SETUP,rate=48000,tracks=1,voices=1,feedback=0.3,poll_ms=1,setup_us={}",
                    setup_started.elapsed().as_micros()
                );
            }
            for (destination, playing) in [(512, true), (24_004, false)] {
                let mut oracle = SessionPlayback::new(Arc::clone(&graph)).unwrap();
                oracle.apply(SessionPlaybackCommand::Play).unwrap();
                let mut prefix = vec![[0.0; 2]; destination as usize];
                for chunk in prefix.chunks_mut(127) {
                    oracle.render(chunk).unwrap();
                }
                let mut expected = [[0.0; 2]; 193];
                oracle.render(&mut expected).unwrap();
                assert!(
                    expected
                        .iter()
                        .flatten()
                        .any(|sample| sample.abs() > 1.0e-6)
                );
                let requested = ArrangementSeekSpec {
                    mode: ArrangementSeekMode::HistoryPreservingInteractive,
                    destination_frame: destination,
                    work_budget_frames: destination,
                    start_playing: playing,
                    ..spec(Arc::clone(&graph), 7)
                };
                let submitted_at = Instant::now();
                let request = worker.submit(requested.clone()).unwrap();
                wait_for_ready(&worker);
                if profile {
                    println!(
                        "HISTORY_WORKER_SAMPLE,destination={destination},start_playing={playing},submit_to_observed_ready_us={}",
                        submitted_at.elapsed().as_micros()
                    );
                }
                let result = worker.try_result().unwrap();
                assert_eq!(
                    (
                        result.request_id,
                        result.mode,
                        result.generation,
                        result.revision
                    ),
                    (request, requested.mode, 7, 17)
                );
                assert!(Arc::ptr_eq(&result.prepared_revision, &graph));
                assert_eq!(
                    (
                        result.destination_frame,
                        result.work_budget_frames,
                        result.start_playing
                    ),
                    (destination, destination, playing)
                );
                let mut candidate = result.result.unwrap();
                assert_eq!(candidate.playing(), playing);
                assert_eq!(candidate.position(), destination);
                if !playing {
                    candidate.apply(hex_engine::playback::PlaybackCommand::Play);
                }
                let mut actual = [[0.0; 2]; 193];
                for chunk in actual.chunks_mut(31) {
                    candidate.render(chunk).unwrap();
                }
                assert_eq!(actual, expected, "destination={destination}");
            }
            worker.shutdown_and_join_on_control();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn resident_history_mode_honors_budget_and_forwards_file_policy_without_coercion() {
    use crate::service::{ResidentFileInput, ResidentFileMetadata, ResidentFileSet};
    static FILE_PREPARER_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn unexpected_file_preparer(
        request: crate::service::ResidentFileSeekRequest<'_>,
    ) -> Result<Playback, ArrangementPrerollError> {
        assert_eq!(
            request.spec().mode,
            ArrangementSeekMode::HistoryPreservingInteractive
        );
        FILE_PREPARER_CALLS.fetch_add(1, Ordering::Relaxed);
        Err(ArrangementPrerollError::MediaPreparation(
            "unexpected file preparer",
        ))
    }
    let project = hex_project::Project::new(48_000).unwrap();
    let cancel = AtomicBool::new(false);
    let resources = PreparedDeviceResources::prepare_on_control(
        &hex_engine::native_device_resources::ResidentDeviceAssets::default(),
        &project,
        10_000,
        &cancel,
    )
    .unwrap();
    let graph = Arc::new(
        PreparedRevision::prepare_with_device_resources(
            &project,
            &std::collections::BTreeMap::new(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let files = ResidentFileSet::capture(
        ResidentFileInput {
            context: hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 11,
            },
            semantic_source_epoch: 1,
            files: &[],
            pitches: &[],
            repitches: &[],
            granulars: &[],
        },
        ResidentFileMetadata::new(1, std::collections::BTreeMap::new()).unwrap(),
    )
    .unwrap();
    let worker = ArrangementSeekWorker::new().unwrap();
    let history = ArrangementSeekMode::HistoryPreservingInteractive;
    for (mode, budget, with_files, expected) in [
        (history, 17, false, Ok(17)),
        (
            history,
            0,
            false,
            Err(ArrangementPrerollError::WorkBudgetExceeded),
        ),
        (
            history,
            17,
            true,
            Err(ArrangementPrerollError::MediaPreparation(
                "unexpected file preparer",
            )),
        ),
        (
            ArrangementSeekMode::LinearArrangement,
            17,
            false,
            Err(ArrangementPrerollError::MediaPreparation(
                "resident seek requires an interactive runtime policy",
            )),
        ),
    ] {
        let request = worker
            .submit_resident(
                ArrangementSeekSpec {
                    mode,
                    destination_frame: 17,
                    work_budget_frames: budget,
                    start_playing: true,
                    ..spec(Arc::clone(&graph), 1)
                },
                71,
                resources.capture_on_control(10_000).unwrap(),
                Arc::new(AtomicBool::new(false)),
                with_files.then(|| {
                    (
                        files.clone(),
                        unexpected_file_preparer as crate::service::ResidentFileSeekPreparer,
                    )
                }),
            )
            .unwrap();
        wait_for_ready(&worker);
        assert!(worker.try_result().is_none(), "native result stays private");
        let (job, result) = worker.try_resident_result().unwrap();
        assert_eq!((job, result.request_id, result.mode), (71, request, mode));
        assert!(Arc::ptr_eq(&result.prepared_revision, &graph));
        assert_eq!(result.result.map(|playback| playback.position()), expected);
    }
    assert_eq!(FILE_PREPARER_CALLS.load(Ordering::Relaxed), 1);
    worker.shutdown_and_join_on_control();
}
