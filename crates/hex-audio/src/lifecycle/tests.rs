use super::open::{
    LifecycleMessage, OpenState, enqueue_open, enqueue_worker_open, finish_request,
    mismatched_cleanup, run_lifecycle, run_lifecycle_observed,
};
use super::retirement::{RetirementProgress, retirement_tick};
use super::*;
use crate::device::{PreparedOutputKind, WorkerOutputProfile};
use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

#[test]
fn worker_open_selects_reliable_profile_on_the_existing_bounded_lane() {
    for profile in [
        WorkerOutputProfile::DeviceDefault,
        WorkerOutputProfile::PluginBridge,
    ] {
        for reliable in [false, true] {
            let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(1);
            let state = Arc::new(OpenState::new());
            let waiter =
                enqueue_worker_open(&sender, &state, Some(48_000), profile, reliable).unwrap();
            let LifecycleMessage::Open(request) = receiver.try_recv().unwrap() else {
                panic!("expected an open request");
            };
            assert_eq!(request.expected_sample_rate, Some(48_000));
            assert_eq!(
                request.kind,
                if reliable {
                    PreparedOutputKind::WorkerReliable(profile)
                } else {
                    PreparedOutputKind::Worker(profile)
                }
            );
            finish_request(&request);
            drop(waiter);
        }
    }
    assert!(matches!(
        request_worker_open_with_reliable_action_outcomes(
            Some(7_999),
            WorkerOutputProfile::DeviceDefault
        ),
        Err(RecoveryOpenError::InvalidRate)
    ));
    assert!(matches!(
        request_worker_open_with_reliable_action_outcomes(
            Some(192_001),
            WorkerOutputProfile::PluginBridge
        ),
        Err(RecoveryOpenError::InvalidRate)
    ));
    let (sender, _receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(0);
    let state = Arc::new(OpenState::new());
    assert!(matches!(
        enqueue_worker_open(
            &sender,
            &state,
            None,
            WorkerOutputProfile::DeviceDefault,
            true
        ),
        Err(RecoveryOpenError::QueueFull)
    ));
    assert_eq!(state.reserved.load(Acquire), 0);
    assert!(!state.in_service.load(Acquire));
}

#[test]
fn failed_stop_retains_owner_and_disposal_runs_on_worker() {
    struct Resource(Arc<AtomicBool>, Arc<Mutex<Option<thread::ThreadId>>>);
    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.store(true, Release);
            *self.1.lock().unwrap() = Some(thread::current().id());
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let owner = Arc::new(Mutex::new(None));
    let resource = Resource(dropped.clone(), owner.clone());
    let result = thread::spawn(move || {
        let mut attempts = 0;
        retire_when_stopped(
            resource,
            |value| {
                assert!(!value.0.load(Acquire));
                attempts += 1;
                attempts == 4
            },
            || {},
        );
        assert_eq!(attempts, 4);
        thread::current().id()
    })
    .join()
    .unwrap();
    assert!(dropped.load(Acquire));
    assert_eq!(*owner.lock().unwrap(), Some(result));
    assert_ne!(result, thread::current().id());
}

#[test]
fn spectrum_retirement_drops_callback_before_join_and_lease() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let stream_order = Arc::clone(&order);
    let worker_order = Arc::clone(&order);
    let lease_order = Arc::clone(&order);
    let stream = 1_u8;
    let reaper = 2_u8;
    let lease = 3_u8;
    let result = retire_after_callback_stops(
        stream,
        Some(reaper),
        lease,
        move |_| stream_order.lock().unwrap().push("stream"),
        move |_| {
            assert_eq!(*worker_order.lock().unwrap(), ["stream"]);
            worker_order.lock().unwrap().push("worker");
            Ok::<(), ()>(())
        },
        move |_| lease_order.lock().unwrap().push("lease"),
    );
    assert!(result.is_ok());
    assert_eq!(*order.lock().unwrap(), ["stream", "worker", "lease"]);

    let error_order = Arc::new(Mutex::new(Vec::new()));
    let stream_order = Arc::clone(&error_order);
    let worker_order = Arc::clone(&error_order);
    let lease_order = Arc::clone(&error_order);
    let result = retire_after_callback_stops(
        1_u8,
        Some(2_u8),
        3_u8,
        move |_| stream_order.lock().unwrap().push("stream"),
        move |_| {
            worker_order.lock().unwrap().push("worker-error");
            Err("worker panic")
        },
        move |_| lease_order.lock().unwrap().push("lease"),
    );
    assert_eq!(result, Err("worker panic"));
    assert_eq!(
        *error_order.lock().unwrap(),
        ["stream", "worker-error", "lease"]
    );
}

#[test]
fn exclusive_lease_prevents_accumulating_live_or_retained_streams() {
    let _serial = crate::prepared::candidate_tests::serial();
    let first = Lease::acquire().unwrap();
    assert!(Lease::acquire().is_err());
    drop(first);
    let second = Lease::acquire().unwrap();
    drop(second);
}

#[test]
fn abandoned_late_output_retires_on_worker_before_reservation_releases() {
    struct LateOutput {
        occupied: Arc<AtomicBool>,
        dropped_on: Arc<Mutex<Option<thread::ThreadId>>>,
    }
    impl Drop for LateOutput {
        fn drop(&mut self) {
            *self.dropped_on.lock().unwrap() = Some(thread::current().id());
            self.occupied.store(false, Release);
        }
    }

    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<LateOutput, ()>>(2);
    let state = Arc::new(OpenState::new());
    let occupied = Arc::new(AtomicBool::new(false));
    let worker_occupied = Arc::clone(&occupied);
    let open_occupied = Arc::clone(&worker_occupied);
    let dropped_on = Arc::new(Mutex::new(None));
    let worker_dropped_on = Arc::clone(&dropped_on);
    let (open_started, open_started_rx) = mpsc::channel();
    let (finish_open, finish_open_rx) = mpsc::channel();
    let (worker_id_tx, worker_id_rx) = mpsc::channel();
    thread::spawn(move || {
        let worker_id = thread::current().id();
        let _ = worker_id_tx.send(worker_id);
        run_lifecycle(
            receiver,
            || worker_occupied.load(Acquire),
            move |_| {
                let _ = open_started.send(());
                let _ = finish_open_rx.recv();
                open_occupied.store(true, Release);
                Some(Ok(LateOutput {
                    occupied: Arc::clone(&open_occupied),
                    dropped_on: Arc::clone(&worker_dropped_on),
                }))
            },
            |_| {},
        );
    });
    let worker_id = worker_id_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let waiter = enqueue_worker_open::<LateOutput, ()>(
        &sender,
        &state,
        Some(48_000),
        WorkerOutputProfile::DeviceDefault,
        true,
    )
    .unwrap();
    assert!(open_started_rx.recv_timeout(Duration::from_secs(1)).is_ok());
    drop(waiter);
    assert!(matches!(
        enqueue_open::<LateOutput, ()>(&sender, &state, Some(48_000)),
        Err(RecoveryOpenError::Busy)
    ));
    assert!(finish_open.send(()).is_ok());

    let deadline = Instant::now() + Duration::from_secs(1);
    while state.reserved.load(Acquire) != 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(state.reserved.load(Acquire), 0);
    assert_eq!(*dropped_on.lock().unwrap(), Some(worker_id));
    assert!(!occupied.load(Acquire));
    let _retry = enqueue_open::<LateOutput, ()>(&sender, &state, Some(48_000)).unwrap();
}

#[test]
fn full_open_queue_rolls_back_reservation() {
    let (sender, _receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(0);
    let state = Arc::new(OpenState::new());
    assert!(matches!(
        enqueue_open(&sender, &state, Some(48_000)),
        Err(RecoveryOpenError::QueueFull)
    ));
    assert_eq!(state.reserved.load(Acquire), 0);
    assert!(!state.in_service.load(Acquire));
}

#[test]
fn initial_open_passes_no_assumed_project_rate() {
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<u32, ()>>(2);
    let state = Arc::new(OpenState::new());
    let (rate_sender, rate_receiver) = mpsc::channel();
    thread::spawn(move || {
        run_lifecycle(
            receiver,
            || false,
            move |expected_rate| {
                let _ = rate_sender.send(expected_rate);
                Some(Ok(44_100))
            },
            |_| {},
        );
    });

    let mut waiter = enqueue_open(&sender, &state, None).unwrap();
    assert_eq!(
        rate_receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
        None
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut output_rate = None;
    while Instant::now() < deadline {
        if let Some(Ok(rate)) = waiter.try_take().unwrap() {
            output_rate = Some(rate);
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(output_rate, Some(44_100));
}

#[test]
fn recovery_open_waits_until_failed_retirement_releases_exclusive_lease() {
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(2);
    let state = Arc::new(OpenState::new());
    let occupied = Arc::new(AtomicBool::new(true));
    let worker_occupied = Arc::clone(&occupied);
    let open_occupied = Arc::clone(&worker_occupied);
    let attempts = Arc::new(AtomicU64::new(0));
    let worker_attempts = Arc::clone(&attempts);
    let (opened, opened_rx) = mpsc::channel();
    thread::spawn(move || {
        run_lifecycle(
            receiver,
            || worker_occupied.load(Acquire),
            move |_| {
                if open_occupied.load(Acquire) {
                    return None;
                }
                let _ = opened.send(());
                Some(Ok(()))
            },
            |()| {
                let mut local_attempts = 0;
                retire_when_stopped(
                    (),
                    |_| {
                        local_attempts += 1;
                        worker_attempts.store(local_attempts, Release);
                        local_attempts == 3
                    },
                    || {},
                );
                worker_occupied.store(false, Release);
            },
        );
    });

    assert!(sender.try_send(LifecycleMessage::Retire((), None)).is_ok());
    let mut waiter = enqueue_open(&sender, &state, Some(48_000)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut result = None;
    while Instant::now() < deadline {
        if let Some(value) = waiter.try_take().unwrap() {
            result = Some(value);
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(result, Some(Ok(()))));
    assert_eq!(attempts.load(Acquire), 3);
    assert!(opened_rx.try_recv().is_ok());
}

/// #4132: no later successful pass clears any confirmed failure kind.
#[test]
fn every_confirmed_failure_stays_latched_after_later_successful_passes() {
    for failure in [
        AudioLifecycleFailure::Retirement,
        AudioLifecycleFailure::Cleanup,
        AudioLifecycleFailure::MismatchedOwner,
        AudioLifecycleFailure::RetiringEditor,
    ] {
        let status = LifecycleStatus::new();
        status.fail(failure);
        // A later retirement that completes normally.
        assert!(RetirementProgress::default().advance(&status, || Ok(true)));
        // A later cleanup pass over a root with no remaining work.
        let root = crate::candidate_custody::CandidateRoot::new(2).unwrap();
        assert!(finish_cleanup_observed(&root, &status));
        // A later dispatch of the matching retained root.
        assert!(!mismatched_cleanup(Some(&root), &root.clone(), &status));
        assert_eq!(status.failure(), Some(failure));
    }
}

/// #4132: a failed retirement keeps the exclusive lease with its custody,
/// so a recovery open on the lane is never delivered while it is held,
/// and the latched status survives the open attempts.
#[test]
fn failed_retirement_keeps_the_lease_so_no_recovery_open_is_delivered() {
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(2);
    let state = Arc::new(OpenState::new());
    let status = Arc::new(LifecycleStatus::new());
    let worker_status = Arc::clone(&status);
    let lane_status = Arc::clone(&status);
    let occupied = Arc::new(AtomicBool::new(true));
    let worker_occupied = Arc::clone(&occupied);
    let open_occupied = Arc::clone(&occupied);
    let attempts = Arc::new(AtomicU64::new(0));
    let worker_attempts = Arc::clone(&attempts);
    let (release, held) = mpsc::channel::<()>();
    let lane = thread::spawn(move || {
        run_lifecycle_observed(
            receiver,
            || worker_occupied.load(Acquire),
            move |_, _| {
                worker_attempts.fetch_add(1, AcqRel);
                // The lease is held by the failed custody below.
                (!open_occupied.load(Acquire)).then_some(Ok(()))
            },
            |()| {
                let mut progress = RetirementProgress::default();
                assert!(!progress.advance(&worker_status, || Err(())));
                // Production retains this custody until process exit;
                // the fixture holds it until the test has observed.
                let _ = held.recv();
            },
            &lane_status,
        );
    });
    assert!(sender.try_send(LifecycleMessage::Retire((), None)).is_ok());
    let mut waiter = enqueue_open(&sender, &state, Some(48_000)).unwrap();
    let deadline = Instant::now() + Duration::from_millis(200);
    while Instant::now() < deadline {
        assert!(waiter.try_take().unwrap().is_none(), "no output delivered");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
    // A second open is refused while the first is still pending.
    assert_eq!(
        enqueue_open(&sender, &state, Some(48_000)).err(),
        Some(RecoveryOpenError::Busy)
    );
    // Even once the lane runs again, the still-held lease admits no output.
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_millis(100);
    while Instant::now() < deadline {
        assert!(waiter.try_take().unwrap().is_none(), "no output delivered");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(attempts.load(Acquire) > 0, "the open was attempted");
    assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
    assert!(occupied.load(Acquire));
    drop(waiter);
    drop(sender);
    lane.join().unwrap();
}

#[test]
fn transient_queue_full_retirement_recovers_without_latching_lifecycle_failure() {
    use std::sync::Arc;
    let signal = Arc::new(crate::WakeSignal::new());
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), u32>>(1);
    let root = crate::candidate_custody::CandidateRoot::new(2).unwrap();
    // Saturate the 1-slot queue temporarily with a Cleanup message.
    sender.try_send(LifecycleMessage::Cleanup(root)).unwrap();
    let drain_signal = Arc::clone(&signal);
    let drain_handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        let first = receiver.recv().unwrap();
        drain_signal.notify();
        assert!(matches!(first, LifecycleMessage::Cleanup(_)));
        let second = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        match second {
            LifecycleMessage::Retire(id, None) => id,
            _ => panic!("expected retired payload"),
        }
    });
    let result =
        try_send_retirement_bounded(&sender, &signal, 42_u32, None, Duration::from_millis(250));
    assert!(
        result.is_ok(),
        "transient queue pressure must recover without quarantining"
    );
    assert_eq!(drain_handle.join().unwrap(), 42);

    // A genuinely disconnected worker still returns Err(retirement) immediately.
    let (dead_tx, dead_rx) = mpsc::sync_channel::<LifecycleMessage<(), u32>>(1);
    drop(dead_rx);
    assert_eq!(
        try_send_retirement_bounded(&dead_tx, &signal, 99_u32, None, Duration::from_millis(250)),
        Err(99)
    );
}

#[test]
fn retirement_enqueue_wakes_immediately_when_queue_slot_frees() {
    let signal = Arc::new(crate::WakeSignal::new());
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), u32>>(1);
    let root = crate::candidate_custody::CandidateRoot::new(7).unwrap();
    sender.try_send(LifecycleMessage::Cleanup(root)).unwrap();

    let started = Arc::new(std::sync::Barrier::new(2));
    let worker_started = Arc::clone(&started);
    let worker_signal = Arc::clone(&signal);
    let drain_time = Arc::new(Mutex::new(None));
    let worker_drain_time = Arc::clone(&drain_time);
    let consumer = thread::spawn(move || {
        worker_started.wait();
        // Wait long enough that try_send_retirement_bounded has entered the
        // condvar wait (backoff escalates up to 20ms), then free the slot and notify.
        thread::sleep(Duration::from_millis(4));
        *worker_drain_time.lock().unwrap() = Some(Instant::now());
        let first = receiver.recv().unwrap();
        worker_signal.notify();
        assert!(matches!(first, LifecycleMessage::Cleanup(_)));
        receiver.recv_timeout(Duration::from_secs(1)).unwrap()
    });

    started.wait();
    let result =
        try_send_retirement_bounded(&sender, &signal, 77_u32, None, Duration::from_millis(500));
    let completed_at = Instant::now();
    assert!(result.is_ok());
    let received = consumer.join().unwrap();
    assert!(matches!(received, LifecycleMessage::Retire(77, None)));
    let drained_at = drain_time.lock().unwrap().unwrap();
    let wakeup_latency = completed_at.saturating_duration_since(drained_at);
    assert!(
        wakeup_latency < Duration::from_millis(15),
        "expected immediate condvar wakeup after slot freed, got {wakeup_latency:?}"
    );
}

#[test]
fn mismatched_owner_fence_rejects_opens_and_exits_on_disconnect_without_250ms_spin() {
    let _serial = crate::prepared::candidate_tests::serial();
    let Some(owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let (mut control, data, errors, mut native) = crate::prepared::candidate_tests::anchored();
    let first = control.native_candidate_root();
    let _ticket = crate::prepared::candidate_tests::stage_eligible_for_test(&mut control, owner);
    // Dropping control marks `first` abandoned while the callback guards
    // remain live, keeping `first.job_idle() == false` so `Cleanup(other)`
    // reliably hits the mismatched-owner fence.
    drop(control);
    let other = crate::candidate_custody::CandidateRoot::new(2).unwrap();

    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(3);
    let state = Arc::new(OpenState::new());
    let status = Arc::new(LifecycleStatus::new());
    let worker_status = Arc::clone(&status);
    let lane = thread::spawn(move || {
        run_lifecycle_observed(
            receiver,
            || false,
            |_, _| Some(Ok(())),
            |()| {},
            &worker_status,
        );
    });
    sender.try_send(LifecycleMessage::Cleanup(first)).unwrap();
    sender.try_send(LifecycleMessage::Cleanup(other)).unwrap();

    let deadline = Instant::now() + Duration::from_secs(1);
    while status.failure() != Some(AudioLifecycleFailure::MismatchedOwner) {
        assert!(Instant::now() < deadline, "mismatch fence never latched");
        thread::sleep(Duration::from_millis(1));
    }

    // Subsequent opens receive an immediate explicit error rather than hanging.
    let mut waiter = enqueue_open(&sender, &state, Some(48_000)).unwrap();
    let reply = loop {
        if let Some(result) = waiter.try_take().unwrap() {
            break result;
        }
        assert!(Instant::now() < deadline, "fenced open hung indefinitely");
        thread::sleep(Duration::from_millis(1));
    };
    assert!(reply.is_err());
    drop(waiter);

    // Dropping the sender exits the fenced worker promptly (no 250 ms sleep loop).
    let disconnect_at = Instant::now();
    drop(sender);
    lane.join().unwrap();
    assert!(
        disconnect_at.elapsed() < Duration::from_millis(150),
        "fenced lifecycle thread lingered after channel disconnect"
    );
    drop(data);
    drop(errors);
    crate::prepared::candidate_tests::finish(&mut native);
}

#[test]
fn auxiliary_spectrum_failure_after_stream_disposal_does_not_brick_audio_lease() {
    let _serial = crate::prepared::candidate_tests::serial();
    let before_failures = SPECTRUM_SHUTDOWN_FAILURES.load(Acquire);
    let before_status = audio_lifecycle_failure();

    let lease = Lease::acquire().expect("exclusive lease must be free");
    let reaper = SpectrumReaper::failed_for_test();
    let mut retirement = Retirement {
        stream: None,
        #[cfg(feature = "worker-test-support")]
        headless_backend: None,
        #[cfg(feature = "worker-test-support")]
        headless: false,
        spectrum_reaper: Some(reaper),
        _lease: lease,
        native: None,
        backend_exposed: false,
        stream_drop_pending: false,
        stream_disposed: true,
    };
    assert_eq!(retirement_tick(&mut retirement), Ok(true));
    assert!(retirement.spectrum_reaper.is_none());
    assert_eq!(audio_lifecycle_failure(), before_status);
    assert!(SPECTRUM_SHUTDOWN_FAILURES.load(Acquire) > before_failures);
    drop(retirement);
    // Exclusive lease was released cleanly and can be re-acquired immediately.
    let reacquired = Lease::acquire().expect("lease must be re-acquirable");
    drop(reacquired);
}

fn retire_after_callback_stops<S, R, L, E>(
    stream: S,
    reaper: Option<R>,
    lease: L,
    drop_stream: impl FnOnce(S),
    join_reaper: impl FnOnce(R) -> Result<(), E>,
    drop_lease: impl FnOnce(L),
) -> Result<(), E> {
    drop_stream(stream);
    let joined = reaper.map_or(Ok(()), join_reaper);
    // Keep the exclusive device lease until callback and worker ownership are
    // fully retired, even if the worker reports a panic.
    drop_lease(lease);
    joined
}

/// Successful pause precedes disposal. Never retry by dropping the stream: the
/// pinned backend ignores stop errors in Drop. Retry executes only off realtime.
fn retire_when_stopped<T>(value: T, mut pause: impl FnMut(&T) -> bool, mut retry: impl FnMut()) {
    while !pause(&value) {
        retry();
    }
    drop(value);
}
