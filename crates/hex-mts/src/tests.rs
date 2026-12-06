use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Default)]
struct Probe {
    blocked: AtomicBool,
    ipc: AtomicBool,
    bad_clients: AtomicBool,
    acquisitions: AtomicUsize,
    recoveries: AtomicUsize,
    releases: AtomicUsize,
    publications: Mutex<Vec<TuningPublication>>,
}
struct Mock {
    probe: Arc<Probe>,
    owned: bool,
}
impl Transport for Mock {
    fn acquire(&mut self, recover: bool) -> Result<(), NativeError> {
        self.probe.acquisitions.fetch_add(1, Ordering::SeqCst);
        if recover {
            assert!(self.probe.ipc.load(Ordering::SeqCst));
            self.probe.recoveries.fetch_add(1, Ordering::SeqCst);
            self.probe.blocked.store(false, Ordering::SeqCst);
        }
        if self.probe.blocked.load(Ordering::SeqCst) {
            return Err(if self.probe.ipc.load(Ordering::SeqCst) {
                NativeError::ExistingMasterWithIpc
            } else {
                NativeError::ExistingMaster
            });
        }
        assert!(!self.owned);
        self.owned = true;
        Ok(())
    }
    fn release(&mut self) {
        if self.owned {
            self.probe.releases.fetch_add(1, Ordering::SeqCst);
            self.owned = false;
        }
    }
    fn publish(&mut self, publication: &TuningPublication) {
        assert!(self.owned);
        self.probe.publications.lock().unwrap().push(*publication);
    }
    fn clients(&self) -> Result<u32, NativeError> {
        if self.probe.bad_clients.load(Ordering::SeqCst) {
            Err(NativeError::InvalidClientCount(-1))
        } else {
            Ok(3)
        }
    }
}
fn fixture() -> (Worker, Handle, Arc<Probe>, Owner) {
    let probe = Arc::new(Probe::default());
    let factory_probe = Arc::clone(&probe);
    let worker = Worker::start_with(move || Mock {
        probe: factory_probe,
        owned: false,
    })
    .unwrap();
    let handle = worker.handle();
    let owner = Owner {
        client: handle.new_client().unwrap(),
        generation: 1,
    };
    (worker, handle, probe, owner)
}
fn publication(owner: Owner, serial: u64) -> Publication {
    Publication::new(
        Revision {
            owner,
            serial,
            project_revision: serial,
        },
        ProjectTuning::default(),
    )
    .unwrap()
}
fn wait(handle: &Handle, predicate: impl Fn(Snapshot) -> bool) -> Snapshot {
    let start = Instant::now();
    loop {
        let snapshot = handle.snapshot().unwrap();
        if predicate(snapshot) {
            return snapshot;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed out: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn explicit_owner_latest_revision_and_reserved_shutdown() {
    let (mut worker, handle, probe, owner) = fixture();
    assert_eq!(
        handle.publish(publication(owner, 1)),
        Err(ControlError::Stale)
    );
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 0);
    handle.enable(publication(owner, 1)).unwrap();
    for serial in 2..100 {
        handle.publish(publication(owner, serial)).unwrap();
    }
    let snapshot = wait(&handle, |s| {
        s.state == State::Active && s.published == Some(publication(owner, 99).revision)
    });
    assert_eq!(snapshot.clients, 3);
    assert_eq!(snapshot.desired, snapshot.published);
    assert_eq!(
        handle.publish(publication(owner, 98)),
        Err(ControlError::Stale)
    );
    let foreign = Owner {
        client: handle.new_client().unwrap(),
        generation: 1,
    };
    assert_eq!(
        handle.enable(publication(foreign, 1)),
        Err(ControlError::Busy)
    );
    assert_eq!(handle.disable(foreign), Err(ControlError::Stale));
    worker.shutdown();
    assert_eq!(handle.snapshot().unwrap().state, State::Stopped);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 1);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    assert_eq!(
        handle.enable(publication(owner, 100)),
        Err(ControlError::Unavailable)
    );
    worker.shutdown();
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn existing_master_is_never_taken_over_and_updates_do_not_retry() {
    let (mut worker, handle, probe, owner) = fixture();
    probe.blocked.store(true, Ordering::SeqCst);
    handle.enable(publication(owner, 1)).unwrap();
    wait(&handle, |s| {
        s.state
            == State::Blocked {
                recovery_available: false,
            }
    });
    assert_eq!(handle.recover(owner), Err(ControlError::Stale));
    let update = publication(owner, 2);
    handle.publish(update).unwrap();
    // Synchronize deterministically against the worker's idle pass without requesting reacquisition.
    handle.wait_for_idle_revision(update.revision);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 1);
    assert!(probe.publications.lock().unwrap().is_empty());
    assert_eq!(probe.releases.load(Ordering::SeqCst), 0);
    probe.blocked.store(false, Ordering::SeqCst);
    handle.retry(owner).unwrap();
    wait(&handle, |s| {
        s.state == State::Active && s.published == Some(publication(owner, 2).revision)
    });
    worker.shutdown();
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn ipc_recovery_requires_current_blocked_owner_and_publishes_latest_tuning() {
    let (mut worker, handle, probe, owner) = fixture();
    probe.blocked.store(true, Ordering::SeqCst);
    probe.ipc.store(true, Ordering::SeqCst);
    handle.enable(publication(owner, 1)).unwrap();
    let is_blocked = |s: Snapshot| {
        s.state
            == State::Blocked {
                recovery_available: true,
            }
    };
    wait(&handle, is_blocked);

    let foreign = Owner {
        client: handle.new_client().unwrap(),
        ..owner
    };
    assert_eq!(handle.recover(foreign), Err(ControlError::Stale));
    handle.retry(owner).unwrap();
    wait(&handle, is_blocked);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 2);
    assert_eq!(probe.recoveries.load(Ordering::SeqCst), 0);
    assert!(probe.publications.lock().unwrap().is_empty());

    let latest = publication(owner, 2);
    handle.publish(latest).unwrap();
    handle.recover(owner).unwrap();
    assert_eq!(handle.recover(owner), Err(ControlError::Stale));
    wait(&handle, |s| {
        s.state == State::Active && s.published == Some(latest.revision)
    });
    worker.shutdown();
    assert_eq!(probe.recoveries.load(Ordering::SeqCst), 1);
    assert_eq!(
        probe.publications.lock().unwrap().as_slice(),
        &[latest.payload]
    );
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn disable_reenable_same_identity_still_releases_original_registration() {
    let (mut worker, handle, probe, owner) = fixture();
    handle.enable(publication(owner, 1)).unwrap();
    wait(&handle, |s| s.state == State::Active);
    handle.disable(owner).unwrap();
    handle.enable(publication(owner, 2)).unwrap();
    wait(&handle, |s| {
        s.state == State::Active && s.published == Some(publication(owner, 2).revision)
    });
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 2);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    handle.disable(owner).unwrap();
    wait(&handle, |s| s.state == State::Disabled);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 2);
    worker.shutdown();
    assert_eq!(probe.releases.load(Ordering::SeqCst), 2);
}

#[test]
fn invalid_client_count_retires_only_owned_master_and_requires_retry() {
    let (mut worker, handle, probe, owner) = fixture();
    probe.bad_clients.store(true, Ordering::SeqCst);
    handle.enable(publication(owner, 1)).unwrap();
    wait(&handle, |s| {
        s.state == State::Unavailable(NativeError::InvalidClientCount(-1))
    });
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    probe.bad_clients.store(false, Ordering::SeqCst);
    handle.retry(owner).unwrap();
    wait(&handle, |s| s.state == State::Active);
    worker.shutdown();
    assert_eq!(probe.releases.load(Ordering::SeqCst), 2);
}

#[test]
fn project_switch_during_native_acquisition_cannot_publish_old_receipt() {
    use std::sync::mpsc;
    struct Gated {
        mock: Mock,
        entered: mpsc::SyncSender<()>,
        resume: Option<mpsc::Receiver<()>>,
    }
    impl Transport for Gated {
        fn acquire(&mut self, recover: bool) -> Result<(), NativeError> {
            if let Some(resume) = self.resume.take() {
                self.entered.send(()).unwrap();
                resume.recv().unwrap();
            }
            self.mock.acquire(recover)
        }
        fn release(&mut self) {
            self.mock.release();
        }
        fn publish(&mut self, publication: &TuningPublication) {
            self.mock.publish(publication);
        }
        fn clients(&self) -> Result<u32, NativeError> {
            self.mock.clients()
        }
    }
    let probe = Arc::new(Probe::default());
    let factory_probe = Arc::clone(&probe);
    let (entered, receiving) = mpsc::sync_channel(1);
    let (resume, gate) = mpsc::sync_channel(1);
    let mut worker = Worker::start_with(move || Gated {
        mock: Mock {
            probe: factory_probe,
            owned: false,
        },
        entered,
        resume: Some(gate),
    })
    .unwrap();
    let handle = worker.handle();
    let old = Owner {
        client: handle.new_client().unwrap(),
        generation: 1,
    };
    handle.enable(publication(old, 1)).unwrap();
    receiving.recv_timeout(Duration::from_secs(3)).unwrap();
    handle.disable(old).unwrap();
    let new = Owner {
        generation: 2,
        ..old
    };
    handle.enable(publication(new, 1)).unwrap();
    assert_eq!(
        handle.publish(publication(old, 2)),
        Err(ControlError::Stale)
    );
    resume.send(()).unwrap();
    let snapshot = wait(&handle, |snapshot| snapshot.state == State::Active);
    assert_eq!(snapshot.published.unwrap().owner, new);
    assert_eq!(
        probe.publications.lock().unwrap().len(),
        1,
        "old acquisition must never publish"
    );
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 2);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    worker.shutdown();
    assert_eq!(probe.releases.load(Ordering::SeqCst), 2);
}

#[test]
fn publishes_sanitized_authored_scale_name_through_mock_transport() {
    let (mut worker, handle, probe, owner) = fixture();
    let tuning = ProjectTuning::new(
        true,
        hex_tuning::Scale::equal(19),
        hex_tuning::Audition::default(),
    )
    .unwrap();
    let metadata = ScaleMetadata::from_root(2.0, 19, 60, 0).unwrap();

    // 1. Dynamic authored preset name is published cleanly.
    let named = Publication::new_named(
        Revision {
            owner,
            serial: 1,
            project_revision: 1,
        },
        tuning,
        Some("19-edo bright"),
    )
    .unwrap();
    assert_eq!(named.scale_name(), "19-edo bright");
    handle.enable(named).unwrap();
    wait(&handle, |s| {
        s.state == State::Active && s.published == Some(named.revision)
    });

    // 2. Oversized + control/NUL-bearing name is sanitized and truncated on UTF-8 boundary.
    let long = Publication::new_named(
        Revision {
            owner,
            serial: 2,
            project_revision: 2,
        },
        tuning,
        Some("  bohlen\0-pierce\nextended microtuning  "),
    )
    .unwrap();
    assert_eq!(long.scale_name(), "bohlen-pierceext");
    assert!(long.scale_name().len() <= MAX_SCALE_NAME_BYTES);
    handle.publish(long).unwrap();
    wait(&handle, |s| {
        s.state == State::Active && s.published == Some(long.revision)
    });

    // 3. Empty/control-only name falls back to DEFAULT_SCALE_NAME safely.
    assert_eq!(sanitize_scale_name("   \0\n\t  "), DEFAULT_SCALE_NAME);
    assert_eq!(sanitize_scale_name("ééééééééé").len(), 16);

    let published = probe.publications.lock().unwrap();
    assert_eq!(
        published.as_slice(),
        &[
            TuningPublication::new(tuning.frequencies(), "19-edo bright", metadata).unwrap(),
            TuningPublication::new(tuning.frequencies(), "bohlen-pierceext", metadata).unwrap(),
        ]
    );
    drop(published);
    worker.shutdown();
}

#[test]
fn disabled_worker_parks_without_polling_and_same_owner_enable_preserves_master() {
    let (mut worker, handle, probe, owner) = fixture();

    // 1. Fresh disabled worker parks via unbounded wait() (active_epoch is None).
    let (passes, unbounded) = handle.wait_for_idle_pass(1);
    assert!(unbounded, "disabled worker must block on ready.wait()");
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 0);

    // 2. Enabling acquires once and switches to timed polling for client counts.
    let first = publication(owner, 1);
    handle.enable(first).unwrap();
    let active = wait(&handle, |s| {
        s.state == State::Active && s.published == Some(first.revision)
    });
    assert_eq!(active.clients, 3);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 1);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 0);
    let (_, unbounded_when_active) = handle.wait_for_idle_pass(passes + 1);
    assert!(!unbounded_when_active);

    // 3. Same-owner enable() with a newer revision publishes without tearing down or re-acquiring.
    let second = publication(owner, 2);
    handle.enable(second).unwrap();
    let updated = wait(&handle, |s| {
        s.state == State::Active && s.published == Some(second.revision)
    });
    assert_eq!(updated.clients, 3);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 1);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 0);
    assert_eq!(
        handle.enable(publication(owner, 2)),
        Err(ControlError::Stale)
    );

    // 4. clients() error after active publication clears stale clients to 0 and parks unbounded.
    let before_err_passes = handle.wait_for_idle_pass(1).0;
    probe.bad_clients.store(true, Ordering::SeqCst);
    let third = publication(owner, 3);
    handle.publish(third).unwrap();
    let unavailable = wait(&handle, |s| {
        s.state == State::Unavailable(NativeError::InvalidClientCount(-1))
    });
    assert_eq!(unavailable.clients, 0);
    assert_eq!(unavailable.published, None);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    let (_, unbounded_after_err) = handle.wait_for_idle_pass(before_err_passes + 1);
    assert!(unbounded_after_err);

    // 5. Same-owner enable() while Unavailable re-attempts cleanly without bumping unrelated state.
    probe.bad_clients.store(false, Ordering::SeqCst);
    let fourth = publication(owner, 4);
    handle.enable(fourth).unwrap();
    let recovered = wait(&handle, |s| {
        s.state == State::Active && s.published == Some(fourth.revision)
    });
    assert_eq!(recovered.clients, 3);
    assert_eq!(probe.acquisitions.load(Ordering::SeqCst), 2);

    // 6. Disabling returns to unbounded wait().
    let before_disable_passes = handle.wait_for_idle_pass(1).0;
    handle.disable(owner).unwrap();
    wait(&handle, |s| s.state == State::Disabled);
    let (_, unbounded_after_disable) = handle.wait_for_idle_pass(before_disable_passes + 1);
    assert!(unbounded_after_disable);

    worker.shutdown();
}

#[test]
fn disable_after_shutdown_returns_unavailable_and_preserves_stopped_state() {
    let (mut worker, handle, _probe, owner) = fixture();
    handle.enable(publication(owner, 1)).unwrap();
    wait(&handle, |s| s.state == State::Active);

    // Shutdown cleanly and verify post-shutdown disable never overwrites State::Stopped.
    worker.shutdown();
    assert_eq!(handle.snapshot().unwrap().state, State::Stopped);
    assert_eq!(handle.disable(owner), Err(ControlError::Unavailable));
    assert_eq!(handle.snapshot().unwrap().state, State::Stopped);

    // Also test the race window where shutdown is flagged while owner is still populated.
    let detached = Handle(Arc::default());
    let raced_owner = Owner {
        client: detached.new_client().unwrap(),
        generation: 1,
    };
    {
        let mut state = detached.0.mailbox.lock().unwrap();
        state.shutdown = true;
        state.snapshot.owner = Some(raced_owner);
        state.snapshot.state = State::Stopped;
    }
    assert_eq!(
        detached.disable(raced_owner),
        Err(ControlError::Unavailable)
    );
    let after = detached.snapshot().unwrap();
    assert_eq!(after.state, State::Stopped);
    assert_eq!(after.owner, Some(raced_owner));
}

#[test]
fn enable_checked_add_overflow_leaves_mailbox_state_unmutated() {
    let handle = Handle(Arc::default());
    let owner = Owner {
        client: handle.new_client().unwrap(),
        generation: 1,
    };
    let initial = publication(owner, 1);
    let next = publication(owner, 2);

    // Case 1: Blocked state with exhausted attempt counter.
    {
        let mut state = handle.0.mailbox.lock().unwrap();
        state.epoch = 5;
        state.attempt = u64::MAX;
        state.recover = true;
        state.latest = Some(initial);
        state.snapshot = Snapshot {
            owner: Some(owner),
            desired: Some(initial.revision),
            published: None,
            clients: 0,
            state: State::Blocked {
                recovery_available: true,
            },
        };
    }
    assert_eq!(handle.enable(next), Err(ControlError::Exhausted));
    {
        let state = handle.0.mailbox.lock().unwrap();
        assert_eq!(state.epoch, 5);
        assert_eq!(state.attempt, u64::MAX);
        assert!(state.recover);
        assert_eq!(state.latest.map(|p| p.revision), Some(initial.revision));
        assert_eq!(state.snapshot.desired, Some(initial.revision));
        assert_eq!(
            state.snapshot.state,
            State::Blocked {
                recovery_available: true
            }
        );
    }

    // Case 2: Disabling state with valid epoch but exhausted attempt counter.
    {
        let mut state = handle.0.mailbox.lock().unwrap();
        state.epoch = 5;
        state.attempt = u64::MAX;
        state.latest = Some(initial);
        state.snapshot = Snapshot {
            owner: Some(owner),
            desired: Some(initial.revision),
            published: None,
            clients: 0,
            state: State::Disabling,
        };
    }
    assert_eq!(handle.enable(next), Err(ControlError::Exhausted));
    {
        let state = handle.0.mailbox.lock().unwrap();
        assert_eq!(
            state.epoch, 5,
            "epoch must not increment if attempt overflows"
        );
        assert_eq!(state.attempt, u64::MAX);
        assert_eq!(state.latest.map(|p| p.revision), Some(initial.revision));
        assert_eq!(state.snapshot.desired, Some(initial.revision));
        assert_eq!(state.snapshot.state, State::Disabling);
    }
}

#[test]
fn shutdown_returns_unavailable_consistently_across_all_handle_mutations() {
    let (mut worker, handle, _probe, owner) = fixture();
    handle.enable(publication(owner, 1)).unwrap();
    wait(&handle, |s| s.state == State::Active);

    worker.shutdown();

    assert_eq!(handle.new_client(), Err(ControlError::Unavailable));
    assert_eq!(
        handle.enable(publication(owner, 2)),
        Err(ControlError::Unavailable)
    );
    assert_eq!(
        handle.publish(publication(owner, 2)),
        Err(ControlError::Unavailable)
    );
    assert_eq!(handle.disable(owner), Err(ControlError::Unavailable));
    assert_eq!(handle.retry(owner), Err(ControlError::Unavailable));
    assert_eq!(handle.recover(owner), Err(ControlError::Unavailable));
    assert_eq!(handle.snapshot().unwrap().state, State::Stopped);
}
