use super::*;

#[test]
fn vacant_bank_with_contended_thread_observation_still_requires_a_witness() {
    let root = CandidateRoot::new(1).unwrap();
    let worker = root.clone();
    let worker_thread = std::thread::spawn(move || {
        worker.advance_on_control();
        std::thread::current().id()
    })
    .join()
    .unwrap();
    let execution = lock(&root.0.execution);
    assert_eq!(execution.last_thread, Some(worker_thread));
    assert_eq!(root.report().occupied_slots, 0);
    assert!(root.cleanup_thread().is_none()); // contention, not an absent worker
    let expired = std::panic::catch_unwind(AssertUnwindSafe(|| {
        crate::prepared::candidate_tests::wait_for_abandoned_cleanup(
            &root,
            std::time::Instant::now(),
        )
    }))
    .expect_err("vacancy alone must not satisfy the thread witness");
    assert_eq!(
        expired.downcast_ref::<&str>().copied(),
        Some("abandoned cleanup required UI polling")
    );
    drop(execution);
    assert_eq!(
        crate::prepared::candidate_tests::wait_for_abandoned_cleanup(
            &root,
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        ),
        worker_thread
    );
}

#[test]
fn actual_failed_metadata_disposal_closes_new_staging_and_preserves_refused_inputs() {
    let Some(owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let root = CandidateRoot::new(2).unwrap();
    let (queued, ticket) = root
        .stage(owner, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    root.ingest(queued.reject_before_install()).ok().unwrap();
    let drops = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = drops.clone();
    {
        // Secure the actual returned constructor owners in the same
        // persistent execution slot, with a nested destructor fault.
        let mut work = lock(&root.0.execution);
        let mut bank = lock(&root.0.bank);
        let slot = &mut bank.slots[ticket.stamp.slot];
        let returned = slot.returned.take().unwrap();
        let catalog = slot.catalog.take().unwrap();
        work.current = Some(Execution {
            stamp: returned.stamp,
            owner: returned.owner,
            return_kind: returned.return_kind,
            catalog,
            disposed: None,
            inputs: None,
            failed: false,
            first_panic: None,
            _probe: Some(ExecutionDropProbe(Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                std::panic::panic_any("actual execution metadata destructor");
            }))),
        });
        slot.phase = Phase::Cleaning;
    }
    assert!(!root.cleanup_failed());
    let status = crate::lifecycle::LifecycleStatus::new();
    assert!(!crate::lifecycle::finish_cleanup_observed(&root, &status));
    assert!(root.cleanup_failed());
    assert_eq!(
        status.failure(),
        Some(crate::AudioLifecycleFailure::Cleanup)
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(root.recover(&ticket).is_none());
    assert!(lock(&root.0.bank).slots[ticket.stamp.slot].ready.is_some());
    let first = lock(&root.0.execution)
        .first_panic
        .as_ref()
        .unwrap()
        .as_ref() as *const dyn Any as *const ();
    root.advance_on_control();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    // #4132: a later pass cannot complete a failed owner; the failure and
    // its retained root stay latched, so retirement never releases them.
    assert!(!crate::lifecycle::finish_cleanup_observed(&root, &status));
    assert!(root.cleanup_failed());
    assert_eq!(
        status.failure(),
        Some(crate::AudioLifecycleFailure::Cleanup)
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        lock(&root.0.execution)
            .first_panic
            .as_ref()
            .unwrap()
            .as_ref() as *const dyn Any as *const (),
        first
    );
    let next = crate::prepared::candidate_tests::candidate().unwrap();
    let identity = next.identity();
    let domains = Vec::with_capacity(3);
    let pointer = domains.as_ptr();
    let refused = root
        .stage(next, domains, Ok::<_, QueuedCandidate>)
        .err()
        .unwrap();
    assert_eq!(refused.owner.identity(), identity);
    assert_eq!(refused.domains.capacity(), 3);
    assert_eq!(refused.domains.as_ptr(), pointer);
    assert_eq!(root.report().occupied_slots, 1);
    // Explicit control-side test teardown; production retains failed custody.
    drop(refused);
    drop(root);
}

#[test]
fn pressured_job_idle_ingest_and_retirement_order_keep_owners_and_ui_poll_moves_only_ready() {
    let Some(owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let root = CandidateRoot::new(2).unwrap();
    let (queued, ticket) = root
        .stage(owner, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    let mut sends = 0;
    root.schedule(|_| {
        sends += 1;
        true
    });
    assert_eq!(sends, 0); // no return/destruction authority at request time
    root.ingest(queued.reject_before_install()).ok().unwrap();
    root.schedule(|_| false); // pressure is reversible; owner remains charged
    assert!(!lock(&root.0.bank).scheduled);
    assert_eq!(root.report().occupied_slots, 1);
    root.schedule(|_| {
        sends += 1;
        true
    });
    root.schedule(|_| {
        sends += 1;
        true
    });
    assert_eq!(sends, 1);
    assert!(!root.job_idle()); // ingest happened before the idle decision
    assert!(root.recover(&ticket).is_none()); // UI does not run cleanup
    let worker = root.clone();
    let worker_thread = std::thread::spawn(move || {
        worker.advance_on_control();
        std::thread::current().id()
    })
    .join()
    .unwrap();
    assert_ne!(worker_thread, std::thread::current().id());
    assert_eq!(lock(&root.0.execution).last_thread, Some(worker_thread));
    #[cfg(feature = "allocation-probe")]
    {
        let mut recovered = None;
        let measured = allocation_counter::measure(|| recovered = root.recover(&ticket));
        assert!(recovered.is_some());
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        drop(recovered);
    }
    #[cfg(not(feature = "allocation-probe"))]
    assert!(root.recover(&ticket).is_some());
    assert!(root.job_idle());
    assert!(!lock(&root.0.bank).scheduled);
    let next = crate::prepared::candidate_tests::candidate().unwrap();
    let (queued, ticket) = root
        .stage(next, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    assert!(root.job_idle()); // idle decision preceded this later ingest
    root.ingest(queued.reject_before_install()).ok().unwrap();
    root.schedule(|_| {
        sends += 1;
        true
    });
    assert_eq!(sends, 2); // neither ordering loses the wake
    root.announce_retirement();
    root.schedule(|_| {
        sends += 1;
        true
    });
    assert_eq!(sends, 2); // no cleanup can trail the announced Retire
    root.adopt_retirement_job();
    assert!(!lock(&root.0.bank).scheduled);
    root.advance_on_control();
    assert!(root.recover(&ticket).is_some());
}

#[test]
fn exact_root_runtime_slot_incarnation_and_duplicate_return_refusals_preserve_real_owner() {
    let Some(owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let root = CandidateRoot::new(2).unwrap();
    let other = CandidateRoot::new(2).unwrap();
    // Exercise the same sealed reservation/acceptance API used by the real
    // queue. Real callback queue rejection is covered in candidate_tests.
    let (queued, ticket) = root
        .stage(owner, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    let Some(other_owner) = crate::prepared::candidate_tests::candidate() else {
        return;
    };
    let (other_queued, other_ticket) = other
        .stage(other_owner, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    let mut returned = queued.reject_before_install();
    let actual = returned.stamp;
    returned = other.ingest(returned).err().unwrap();
    assert_eq!(returned.stamp, actual);
    let variants = [
        Stamp {
            root: u64::MAX,
            ..actual
        },
        Stamp {
            slot: usize::MAX,
            ..actual
        },
        Stamp {
            incarnation: actual.incarnation + 1,
            ..actual
        },
        Stamp {
            owner: other_queued.owner.identity(),
            ..actual
        },
    ];
    for wrong in variants {
        returned.stamp = wrong;
        returned = root.ingest(returned).err().unwrap();
        assert_eq!(returned.owner.identity(), actual.owner);
        assert_eq!(root.report().occupied_slots, 1);
        assert!(root.recover(&ticket).is_none());
    }
    returned.stamp = actual;
    root.ingest(returned).ok().unwrap();
    // A second real owner cannot overwrite an occupied return destination,
    // even if a corrupt carrier repeats its exact association scalars.
    let mut duplicate = other_queued.reject_before_install();
    let other_stamp = duplicate.stamp;
    duplicate.stamp = actual;
    duplicate = root.ingest(duplicate).err().unwrap();
    assert_eq!(duplicate.owner.identity(), other_stamp.owner);
    duplicate.stamp = other_stamp;
    other.ingest(duplicate).ok().unwrap();
    root.advance_on_control();
    other.advance_on_control();
    assert!(root.recover(&other_ticket).is_none());
    assert!(root.recover(&ticket).is_some());
    assert!(root.recover(&ticket).is_none());
    assert!(other.recover(&other_ticket).is_some());
    // Reusing the actual slot increments its incarnation. Old tickets remain
    // stale even after a later constructor has normally completed cleanup.
    let next = crate::prepared::candidate_tests::candidate().unwrap();
    let (queued, next_ticket) = root
        .stage(next, vec![], Ok::<_, QueuedCandidate>)
        .ok()
        .unwrap();
    assert_eq!(next_ticket.stamp.slot, ticket.stamp.slot);
    assert_ne!(next_ticket.stamp.incarnation, ticket.stamp.incarnation);
    root.ingest(queued.reject_before_install()).ok().unwrap();
    root.advance_on_control();
    assert!(root.recover(&ticket).is_none());
    assert!(root.recover(&next_ticket).is_some());
}
