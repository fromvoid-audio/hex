use super::open::{
    LifecycleMessage, OpenState, enqueue_open, enqueue_worker_open, mismatched_cleanup,
    run_lifecycle, run_lifecycle_observed,
};
use super::retirement::{
    RetirementProgress, dispose_stream_and_native_on_control, dispose_stream_on_control,
};
use super::*;
use crate::device::{PreparedOutputKind, WorkerOutputProfile};
use crate::native_callback_owner::{ErrorCallbackOwner, Guard, NativeCallbackOwner};
use std::sync::mpsc;
struct Backend {
    data: Option<Guard<NativeCallbackOwner>>,
    errors: Option<Guard<ErrorCallbackOwner>>,
}
impl Drop for Backend {
    fn drop(&mut self) {
        drop(self.data.take());
        drop(self.errors.take());
    }
}
#[test]
fn confirmed_retirement_failure_preserves_payload_and_never_retries_destructor() {
    struct Backend(Arc<AtomicU64>);
    impl Drop for Backend {
        fn drop(&mut self) {
            self.0.fetch_add(1, AcqRel);
            std::panic::panic_any("injected backend destructor");
        }
    }
    let status = LifecycleStatus::new();
    let mut progress = RetirementProgress::default();
    let calls = Arc::new(AtomicU64::new(0));
    let mut stream = Some(Backend(calls.clone()));
    let (mut pending, mut disposed) = (false, false);
    // A real stop refusal remains pending, with the backend retained.
    assert!(!progress.advance(&status, || {
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Err(()))
    }));
    assert_eq!(status.failure(), None);
    assert!(stream.is_some());
    assert!(!progress.advance(&status, || {
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Ok(()))
    }));
    assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
    assert!(pending && !disposed && stream.is_none());
    let first = progress.first_panic.as_ref().unwrap().as_ref() as *const dyn std::any::Any;
    for _ in 0..3 {
        assert!(!progress.advance(&status, || panic!("must never retry")));
    }
    assert!(std::ptr::addr_eq(
        first,
        progress.first_panic.as_ref().unwrap().as_ref()
    ));
    assert_eq!(calls.load(Acquire), 1);
    // Later observations cannot overwrite the original failure.
    status.fail(AudioLifecycleFailure::MismatchedOwner);
    assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
}

#[test]
fn successful_retirement_and_confirmed_error_have_distinct_status() {
    for fail in [false, true] {
        let status = LifecycleStatus::new();
        let mut progress = RetirementProgress::default();
        let mut stream = if fail { None } else { Some(()) };
        let (mut pending, mut disposed) = (false, false);
        assert_eq!(
            progress.advance(&status, || {
                dispose_stream_on_control(
                    &mut stream,
                    true,
                    &mut pending,
                    &mut disposed,
                    |_| Ok(()),
                )
            }),
            !fail
        );
        assert_eq!(
            status.failure(),
            fail.then_some(AudioLifecycleFailure::Retirement)
        );
        assert_eq!(disposed, !fail);
    }
}

#[test]
fn only_a_different_retained_root_confirms_owner_mismatch() {
    let status = LifecycleStatus::new();
    let first = crate::candidate_custody::CandidateRoot::new(2).unwrap();
    let same = first.clone();
    let other = crate::candidate_custody::CandidateRoot::new(2).unwrap();
    assert!(!mismatched_cleanup(None, &first, &status));
    assert!(!mismatched_cleanup(Some(&first), &same, &status));
    assert_eq!(status.failure(), None);
    assert!(mismatched_cleanup(Some(&first), &other, &status));
    assert_eq!(
        status.failure(),
        Some(AudioLifecycleFailure::MismatchedOwner)
    );
    assert!(first.same_root(&same));
    assert!(!first.same_root(&other));
}

#[test]
fn worker_open_uses_same_lane_and_preserves_negotiated_completion_and_abandonment() {
    for (profile, reliable) in [
        (WorkerOutputProfile::DeviceDefault, false),
        (WorkerOutputProfile::PluginBridge, false),
        (WorkerOutputProfile::DeviceDefault, true),
        (WorkerOutputProfile::PluginBridge, true),
    ] {
        let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<u32, ()>>(3);
        let state = Arc::new(OpenState::new());
        let mut waiter = enqueue_worker_open(&sender, &state, None, profile, reliable).unwrap();
        let kind = if reliable {
            PreparedOutputKind::WorkerReliable(profile)
        } else {
            PreparedOutputKind::Worker(profile)
        };
        assert!(matches!(
            enqueue_open(&sender, &state, None),
            Err(RecoveryOpenError::Busy)
        ));
        let status = Arc::new(LifecycleStatus::new());
        let worker_status = status.clone();
        assert_eq!(status.failure(), None); // Busy did not confirm a failure.
        let worker = std::thread::spawn(move || {
            run_lifecycle_observed(
                receiver,
                || false,
                |rate, worker| {
                    assert_eq!(worker, kind);
                    assert_eq!(rate, None);
                    Some(Ok(44100))
                },
                |_| {},
                &worker_status,
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = waiter.try_take().unwrap() {
                assert_eq!(result.unwrap(), 44100);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        drop(waiter);
        // The real service sender is static. Wait for its acknowledgement tick
        // before terminating this isolated test lane.
        while state.reserved.load(Acquire) != 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        drop(sender);
        worker.join().unwrap();
        assert_eq!(state.reserved.load(Acquire), 0);
        assert_eq!(status.failure(), None);
    }
}

#[test]
fn bounded_open_cleanup_retire_order_adopts_old_job_before_next_open() {
    let _serial = crate::prepared::candidate_tests::serial();
    let root = crate::candidate_custody::CandidateRoot::new(2).unwrap();
    let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<(), ()>>(3);
    let state = Arc::new(OpenState::new());
    let mut open = enqueue_open(&sender, &state, None).unwrap();
    assert!(
        sender
            .try_send(LifecycleMessage::Cleanup(root.clone()))
            .is_ok()
    );
    root.announce_retirement();
    assert!(
        sender
            .try_send(LifecycleMessage::Retire((), Some(root.clone())))
            .is_ok()
    );
    let occupied = Arc::new(AtomicBool::new(true));
    let occupied_read = occupied.clone();
    let occupied_open = occupied.clone();
    let worker = std::thread::spawn(move || {
        run_lifecycle(
            receiver,
            || occupied_read.load(Acquire),
            |_| (!occupied_open.load(Acquire)).then_some(Ok(())),
            |_| {
                occupied.store(false, Release);
            },
        )
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = open.try_take().unwrap() {
            result.unwrap();
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // No later cleanup send is possible after retirement announcement.
    let mut late_send = false;
    root.schedule(|_| {
        late_send = true;
        true
    });
    assert!(!late_send);
    drop(open);
    drop(sender);
    worker.join().unwrap();
}
#[test]
fn pre_exposure_build_failure_and_exposed_missing_handle_have_distinct_custody() {
    let _serial = crate::prepared::candidate_tests::serial();
    for exposed in [false, true] {
        let (control, data, errors, mut native) = crate::prepared::candidate_tests::anchored();
        drop(control);
        drop(data);
        drop(errors);
        let mut stream: Option<Backend> = None;
        let (mut pending, mut disposed) = (false, false);
        let result = dispose_stream_on_control(
            &mut stream,
            exposed,
            &mut pending,
            &mut disposed,
            |_| Ok(()),
        );
        assert_eq!(result, if exposed { Err(()) } else { Ok(true) });
        assert_eq!(disposed, !exposed);
        // Receipt availability cannot turn exposed BuildErr into stop proof.
        crate::prepared::candidate_tests::finish(&mut native);
        assert!(!pending);
    }
}
#[test]
fn returned_stream_play_failure_pause_pressure_and_release_orders_keep_real_queued_owner() {
    let _serial = crate::prepared::candidate_tests::serial();
    let Some(owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let (mut control, data, errors, mut native) = crate::prepared::candidate_tests::anchored();
    let root = control.native_candidate_root();
    let _ticket = crate::prepared::candidate_tests::stage_eligible_for_test(&mut control, owner);
    drop(control);
    let mut stream = Some(Backend {
        data: Some(data),
        errors: Some(errors),
    });
    let (mut pending, mut disposed) = (false, false);
    // Returned handle exists even when play fails. Only actual successful
    // pause and destruction of that handle advance this frontier.
    assert_eq!(
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Err(())),
        Ok(false)
    );
    assert_eq!(root.report().occupied_slots, 1);
    assert!(!native.advance().unwrap());
    assert!(stream.is_some());
    assert_eq!(
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Ok(())),
        Ok(true)
    );
    assert_eq!(root.report().occupied_slots, 1); // guards moved, not destroyed contents
    crate::prepared::candidate_tests::finish(&mut native);
    assert_eq!(root.report().occupied_slots, 0);
}
#[test]
fn stream_destructor_unwind_marks_pending_before_take_and_never_retries() {
    let _serial = crate::prepared::candidate_tests::serial();
    struct Panics(Arc<std::sync::atomic::AtomicU64>);
    impl Drop for Panics {
        fn drop(&mut self) {
            self.0.fetch_add(1, Release);
            panic!("actual stream destructor");
        }
    }
    let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut stream = Some(Panics(calls.clone()));
    let (mut pending, mut disposed) = (false, false);
    let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Ok(()))
    }))
    .err()
    .unwrap();
    assert!(pending && !disposed && stream.is_none());
    assert_eq!(
        dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Ok(())),
        Err(())
    );
    assert_eq!(calls.load(Acquire), 1);
    drop(first);
}

#[test]
fn failed_stream_build_releases_lease_without_latching_retirement_and_allows_fallback_open() {
    let _serial = crate::prepared::candidate_tests::serial();
    struct FailedBuildRetirement {
        stream: Option<Backend>,
        backend_exposed: bool,
        pending: bool,
        disposed: bool,
        native: crate::native_callback_owner::NativeRetirement,
        occupied: Arc<AtomicBool>,
    }
    impl Drop for FailedBuildRetirement {
        fn drop(&mut self) {
            self.occupied.store(false, Release);
        }
    }

    let (sender, receiver) =
        mpsc::sync_channel::<LifecycleMessage<WorkerOutputProfile, FailedBuildRetirement>>(3);
    let state = Arc::new(OpenState::new());
    let status = Arc::new(LifecycleStatus::new());
    let occupied = Arc::new(AtomicBool::new(false));
    let mut worker_sender = Some(sender.clone());
    let worker_status = status.clone();
    let worker_occupied = occupied.clone();

    let worker = std::thread::spawn(move || {
        let occupied_read = worker_occupied.clone();
        let occupied_open = worker_occupied.clone();
        let retire_status = worker_status.clone();
        run_lifecycle_observed(
            receiver,
            || occupied_read.load(Acquire),
            move |_rate, kind| {
                if occupied_open
                    .compare_exchange(false, true, AcqRel, Acquire)
                    .is_err()
                {
                    return None;
                }
                match kind {
                    PreparedOutputKind::WorkerReliable(WorkerOutputProfile::PluginBridge) => {
                        let (control, callback) =
                            crate::prepared::channel_with_interface(48_000, None, Some(48_000))
                                .unwrap();
                        let root = control.native_candidate_root();
                        let (data, errors, terminals, client, mut publication) =
                            crate::native_callback_owner::reserve_native_worker(
                                control, callback, None,
                            );
                        let native = crate::native_callback_owner::NativeRetirement::new(
                            terminals,
                            root.clone(),
                        );
                        publication
                            .control()
                            .unwrap()
                            .enable_native_custody()
                            .unwrap();
                        // Simulate CPAL build() failing before set_stream(): both callback
                        // guards and local worker endpoints drop cleanly while backend_exposed
                        // stays false.
                        drop(data);
                        drop(errors);
                        drop(client);
                        drop(publication);
                        root.announce_retirement();
                        worker_sender
                            .take()
                            .unwrap()
                            .try_send(LifecycleMessage::Retire(
                                FailedBuildRetirement {
                                    stream: None,
                                    backend_exposed: false,
                                    pending: false,
                                    disposed: false,
                                    native,
                                    occupied: occupied_open.clone(),
                                },
                                Some(root),
                            ))
                            .unwrap();
                        Some(Err("coreaudio fixed buffer rejected".into()))
                    }
                    PreparedOutputKind::WorkerReliable(WorkerOutputProfile::DeviceDefault) => {
                        Some(Ok(WorkerOutputProfile::DeviceDefault))
                    }
                    other => panic!("unexpected open kind: {other:?}"),
                }
            },
            move |mut retirement| {
                let mut progress = RetirementProgress::default();
                let complete = progress.advance(&retire_status, || {
                    dispose_stream_and_native_on_control(
                        &mut retirement.stream,
                        retirement.backend_exposed,
                        &mut retirement.pending,
                        &mut retirement.disposed,
                        Some(&mut retirement.native),
                        |_| Ok(()),
                    )
                });
                assert!(complete, "unexposed failed build must retire cleanly");
            },
            &worker_status,
        );
    });

    let mut bridge_waiter = enqueue_worker_open(
        &sender,
        &state,
        Some(48_000),
        WorkerOutputProfile::PluginBridge,
        true,
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = bridge_waiter.try_take().unwrap() {
            assert!(result.is_err());
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(bridge_waiter);
    while state.reserved.load(Acquire) != 0 || occupied.load(Acquire) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(status.failure(), None);

    // Immediate fallback to DeviceDefault must acquire the released lease and open cleanly.
    let mut fallback_waiter = enqueue_worker_open(
        &sender,
        &state,
        Some(48_000),
        WorkerOutputProfile::DeviceDefault,
        true,
    )
    .unwrap();
    loop {
        if let Some(result) = fallback_waiter.try_take().unwrap() {
            assert_eq!(result.unwrap(), WorkerOutputProfile::DeviceDefault);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(fallback_waiter);
    while state.reserved.load(Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(status.failure(), None);
    drop(sender);
    worker.join().unwrap();
}

#[test]
fn failed_build_still_holds_custody_if_callback_guard_not_dropped_and_exposed_loss_latches() {
    let _serial = crate::prepared::candidate_tests::serial();
    // Unexposed build failure still waits for callback guards before retiring.
    let (control, data, errors, mut native) = crate::prepared::candidate_tests::anchored();
    drop(control);
    let status = LifecycleStatus::new();
    let mut progress = RetirementProgress::default();
    let mut stream: Option<Backend> = None;
    let (mut pending, mut disposed) = (false, false);
    assert!(!progress.advance(&status, || {
        dispose_stream_and_native_on_control(
            &mut stream,
            false,
            &mut pending,
            &mut disposed,
            Some(&mut native),
            |_| Ok(()),
        )
    }));
    assert_eq!(status.failure(), None);
    drop(data);
    drop(errors);
    assert!(progress.advance(&status, || {
        dispose_stream_and_native_on_control(
            &mut stream,
            false,
            &mut pending,
            &mut disposed,
            Some(&mut native),
            |_| Ok(()),
        )
    }));
    assert_eq!(status.failure(), None);

    // Genuine post-exposure lost stream handle still permanently latches Retirement.
    let (control, data, errors, mut native) = crate::prepared::candidate_tests::anchored();
    drop(control);
    drop(data);
    drop(errors);
    let status = LifecycleStatus::new();
    let mut progress = RetirementProgress::default();
    let mut stream: Option<Backend> = None;
    let (mut pending, mut disposed) = (false, false);
    assert!(!progress.advance(&status, || {
        dispose_stream_and_native_on_control(
            &mut stream,
            true,
            &mut pending,
            &mut disposed,
            Some(&mut native),
            |_| Ok(()),
        )
    }));
    assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
}

#[test]
fn persistent_stream_pause_failures_escalate_to_retirement_failure_instead_of_looping_forever() {
    use super::retirement::MAX_STREAM_PAUSE_RETRIES;

    let status = LifecycleStatus::new();
    let mut progress = RetirementProgress::default();
    let mut stream = Some(());
    let (mut pending, mut disposed) = (false, false);

    for attempt in 1..=MAX_STREAM_PAUSE_RETRIES {
        let complete = progress.advance(&status, || {
            dispose_stream_on_control(&mut stream, true, &mut pending, &mut disposed, |_| Err(()))
        });
        assert!(!complete);
        assert!(!disposed);
        progress.record_stream_pause_failure(&status, MAX_STREAM_PAUSE_RETRIES);
        if attempt < MAX_STREAM_PAUSE_RETRIES {
            assert!(
                !progress.failed,
                "transient pause failure {attempt} must remain retryable"
            );
            assert_eq!(status.failure(), None);
        } else {
            assert!(
                progress.failed,
                "persistent pause failure at limit must escalate to quarantine"
            );
            assert_eq!(status.failure(), Some(AudioLifecycleFailure::Retirement));
        }
    }
}
