use super::*;

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn slow_exchange_sample_is_bounded_and_preserves_its_original_source() {
    let signal = Signal::new(false);
    let first = SlowPluginExchange {
        binding: Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        sequence: 7,
        queue_to_pickup_ns: Some(250),
        empty_poll_to_pickup_ns: Some(300),
        park_return_to_pickup_ns: Some(25),
        exchange_ns: 900,
        sdk_process_ns: Some(400),
        sdk_thread_cpu_ns: Some(150),
        quantum_ns: 800,
        dropped: 0,
    };
    for sequence in 7..=15 {
        signal.publish_slow_exchange(SlowPluginExchange { sequence, ..first });
    }
    let held = signal.slow_exchange.lock().unwrap();
    assert!(signal.take_slow_exchange().is_none());
    drop(held);
    assert_eq!(
        signal.take_slow_exchange(),
        Some(SlowPluginExchange {
            dropped: 1,
            ..first
        })
    );
    let held = signal.slow_exchange.lock().unwrap();
    signal.publish_slow_exchange(SlowPluginExchange {
        sequence: 16,
        ..first
    });
    drop(held);
    signal.publish_slow_exchange(SlowPluginExchange {
        sequence: 17,
        ..first
    });
    for sequence in (8..=14).chain([17]) {
        assert_eq!(
            signal.take_slow_exchange(),
            Some(SlowPluginExchange {
                sequence,
                dropped: u64::from(sequence == 8),
                ..first
            })
        );
    }
    assert!(signal.take_slow_exchange().is_none());
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn gated_source_bound_instrument_correlates_queue_delay_exchange_and_adjacent_replies() {
    let binding = Binding {
        root: 11,
        instance: 22,
        graph: 33,
        epoch: 44,
    };
    let clock = crate::callback_clock::CallbackClock::prewarm_monotonic();
    let (control, mut callback, worker) = channel(binding, 8).unwrap();
    let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let processor = Processor::Function(Box::new(move |block| {
        // Simulate bounded helper exchange delay without SDK timing.
        thread::sleep(Duration::from_millis(6));
        Ok(block)
    }));
    let signal = Arc::new(Signal::new_with_clock(false, clock, Some(2_000_000)));
    let mut reaper = spawn_processor_with_signal(
        control,
        worker,
        processor,
        Arc::clone(&signal),
        move |guard, published| {
            let run = transport_runner(guard, published);
            let job = move || {
                // Gate worker pickup so block 0 experiences measurable queue delay.
                let _ = gate_rx.recv_timeout(Duration::from_secs(2));
                run()
            };
            let capture_data_bytes = std::mem::size_of_val(&job);
            thread::Builder::new()
                .spawn(job)
                .map(|join| SpawnedTransport {
                    join,
                    capture_data_bytes,
                })
        },
    )
    .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

    let mut output = [[0.0; 2]; 8];
    callback.stage(&[[0.25; 2]; 8], &[], &mut output).unwrap();
    callback
        .finish_with_publish_timestamp(true, clock.try_now_ns())
        .unwrap();
    // Hold worker for 6 ms while request 0 sits in the bounded queue.
    thread::sleep(Duration::from_millis(6));
    // Queue both blocks before releasing the worker so neither follows a park.
    callback.stage(&[[0.5; 2]; 8], &[], &mut output).unwrap();
    callback
        .finish_with_publish_timestamp(true, clock.try_now_ns())
        .unwrap();

    gate_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while signal.blocks.load(Acquire) < 2 {
        assert!(Instant::now() < deadline, "worker did not finish 2 blocks");
        thread::sleep(Duration::from_millis(1));
    }

    let sample = signal
        .take_slow_exchange()
        .expect("slow sample must publish even when SDK timing is absent");
    assert_eq!(sample.binding, binding);
    assert_eq!(sample.sequence, 0);
    assert!(
        sample.queue_to_pickup_ns.unwrap_or(0) >= 4_000_000,
        "expected measurable queue pickup delay: {sample:?}"
    );
    assert!(
        sample.exchange_ns >= 4_000_000,
        "expected measurable exchange duration: {sample:?}"
    );
    assert_eq!(sample.sdk_process_ns, None);
    assert_eq!(sample.quantum_ns, 2_000_000);
    assert_eq!(sample.dropped, 0);
    let second = signal.take_slow_exchange().expect("adjacent slow block");
    assert_eq!(
        (second.binding, second.sequence, second.dropped),
        (binding, 1, 0)
    );
    assert!(second.exchange_ns >= 4_000_000);
    assert_eq!(sample.park_return_to_pickup_ns, None);
    assert_eq!(second.park_return_to_pickup_ns, None);
    assert!(signal.take_slow_exchange().is_none());

    // Clean retirement leaves callback refused and no leaked thread.
    reaper.join_on_control().expect("reaper join");
    assert!(callback.stage(&[[0.0; 2]; 8], &[], &mut output).is_err());

    // Unavailable clock policy never fabricates queue_to_pickup_ns.
    let unavailable = crate::callback_clock::CallbackClock::unavailable();
    let (control2, mut callback2, worker2) = channel(binding, 8).unwrap();
    let processor2 = Processor::Function(Box::new(move |block| {
        thread::sleep(Duration::from_millis(4));
        Ok(block)
    }));
    let signal2 = Arc::new(Signal::new_with_clock(false, unavailable, Some(1_000_000)));
    let mut reaper2 = spawn_processor_with_signal(
        control2,
        worker2,
        processor2,
        Arc::clone(&signal2),
        spawn_transport,
    )
    .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));
    // Observe a completed idle wait before submitting the request. Worker
    // intervals remain measurable even without the shared callback clock.
    let deadline = Instant::now() + Duration::from_secs(2);
    while signal2.wakeups.load(Acquire) == 0 {
        assert!(
            Instant::now() < deadline,
            "worker never returned from idle wait"
        );
        thread::sleep(Duration::from_millis(1));
    }
    callback2.stage(&[[0.1; 2]; 8], &[], &mut output).unwrap();
    callback2
        .finish_with_publish_timestamp(true, unavailable.try_now_ns())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while signal2.blocks.load(Acquire) < 1 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    let sample2 = signal2.take_slow_exchange().expect("exchange sample");
    assert_eq!(sample2.queue_to_pickup_ns, None);
    let after_return = sample2
        .park_return_to_pickup_ns
        .expect("observed wait return");
    assert!(after_return <= sample2.empty_poll_to_pickup_ns.unwrap());
    assert!(sample2.exchange_ns >= 2_000_000);
    assert_eq!(sample2.sdk_process_ns, None);
    reaper2.join_on_control().expect("reaper2 join");
}

fn run_fixed_pipeline(
    offline: bool,
    blocks: u64,
    fail_at: Option<u64>,
    idle_before_start: Duration,
) -> Duration {
    const QUANTUM: u16 = 256;
    let (control, mut callback, worker) = channel(
        Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        QUANTUM,
    )
    .unwrap();
    let mut next = 0;
    let processor = Processor::Function(Box::new(move |block| {
        assert_eq!(block.sequence, next);
        next += 1;
        if fail_at == Some(next) {
            Err(Fault::InvalidSamples)
        } else {
            Ok(block)
        }
    }));
    let mut reaper = spawn_processor_with(control, worker, processor, offline, spawn_transport)
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));
    thread::sleep(idle_before_start);
    let start = Instant::now();
    for index in 0..blocks {
        let input = [(index % 4 + 1) as f32 / 8.0; 2];
        let mut output = [[0.0; 2]; QUANTUM as usize];
        callback
            .stage(&[input; QUANTUM as usize], &[], &mut output)
            .unwrap();
        callback.finish(true).unwrap();
        let expected = index
            .checked_sub(2)
            .map_or([0.0; 2], |index| [(index % 4 + 1) as f32 / 8.0; 2]);
        assert_eq!(output, [expected; QUANTUM as usize]);
        let target = index + 1;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        reaper.wake_offline();
        while reaper.completed_blocks() < target && !reaper.is_finished() {
            let timeout = deadline
                .checked_duration_since(std::time::Instant::now())
                .expect("offline reply deadline");
            reaper.wait_for_blocks(target, timeout).unwrap();
        }
        if fail_at == Some(target) {
            assert_eq!(reaper.completed_blocks(), target - 1);
            assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
            return start.elapsed();
        }
        assert_eq!(reaper.completed_blocks(), target);
    }
    let elapsed = start.elapsed();
    reaper.join_on_control().unwrap();
    elapsed
}

#[test]
fn event_driven_idle_worker_cuts_wakeups_by_over_10x_and_wakes_immediately_on_pcm() {
    const QUANTUM: u16 = 256;
    let (control, mut callback, worker) = channel(
        Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        QUANTUM,
    )
    .unwrap();
    let processor = Processor::Function(Box::new(Ok));
    let mut reaper = spawn_processor_with(control, worker, processor, false, spawn_transport)
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

    // Let the live worker sit idle for 150 ms. Under the old 1 ms idle / 50 us
    // polling loop this caused 150-3000 wakeups; event-driven park stays <= 6.
    thread::sleep(Duration::from_millis(150));
    let idle_wakeups = reaper
        .completed
        .wakeups
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        idle_wakeups <= 8,
        "expected >10x reduction in idle wakeups (<= 8 in 150 ms), got {idle_wakeups}"
    );

    // Callback submission unparks the worker immediately (far below the 50 ms park timeout).
    let mut output = [[0.0; 2]; QUANTUM as usize];
    let submitted = Instant::now();
    callback
        .stage(&[[0.25; 2]; QUANTUM as usize], &[], &mut output)
        .unwrap();
    callback.finish(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while reaper.completed_blocks() < 1 {
        assert!(Instant::now() < deadline, "worker did not wake on PCM");
        thread::sleep(Duration::from_micros(200));
    }
    let pickup = submitted.elapsed();
    assert!(
        pickup < LIVE_EVENT_IDLE_PARK / 2,
        "callback wakeup should not wait for idle park timeout, took {pickup:?}"
    );
    reaper.join_on_control().unwrap();
}

#[test]
fn event_driven_active_worker_wakes_once_per_submitted_quantum() {
    const QUANTUM: u16 = 256;
    let (control, mut callback, worker) = channel(
        Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        QUANTUM,
    )
    .unwrap();
    let processor = Processor::Function(Box::new(Ok));
    let mut reaper = spawn_processor_with(control, worker, processor, false, spawn_transport)
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

    // 10 quanta spaced 5 ms apart (~48 kHz live cadence = 50 ms total).
    // Under the old 50-83 us polling loop this caused ~600-1000 wakeups.
    let mut output = [[0.0; 2]; QUANTUM as usize];
    for seq in 0..10_u64 {
        callback
            .stage(&[[0.5; 2]; QUANTUM as usize], &[], &mut output)
            .unwrap();
        callback.finish(true).unwrap();
        let target = seq + 1;
        let deadline = Instant::now() + Duration::from_secs(1);
        while reaper.completed_blocks() < target {
            assert!(Instant::now() < deadline, "missed block {target}");
            thread::sleep(Duration::from_micros(200));
        }
        thread::sleep(Duration::from_millis(5));
    }
    let active_wakeups = reaper
        .completed
        .wakeups
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        active_wakeups <= 25,
        "expected >10x reduction in active wakeups (<= 25 for 10 blocks), got {active_wakeups}"
    );
    reaper.join_on_control().unwrap();
}

#[test]
fn live_transport_keeps_its_reply_prefix_after_idle() {
    run_fixed_pipeline(false, 16, None, QUIET_TRANSPORT * 2);
}

#[test]
fn offline_worker_publishes_exact_replies_and_joins_on_failure() {
    run_fixed_pipeline(true, 16, None, Duration::ZERO);
    run_fixed_pipeline(true, 16, Some(5), Duration::ZERO);
}

#[test]
#[ignore = "release transport timing, run explicitly"]
fn measure_offline_worker_wakeup() {
    for _ in 0..3 {
        let polling = run_fixed_pipeline(false, 6000, None, Duration::ZERO);
        let wakeups = run_fixed_pipeline(true, 6000, None, Duration::ZERO);
        eprintln!("6000 x 256 frames: polling={polling:?}, wakeups={wakeups:?}");
    }
}

#[test]
fn reaper_constructor_lists_boxes_terminal_counter_and_actual_thread_capture() {
    let captured = [42_u8; 173];
    let process = move |block| {
        std::hint::black_box(&captured);
        Ok(block)
    };
    let processor_bytes = std::mem::size_of_val(&process);
    let (control, callback, worker) = channel(
        Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        8,
    )
    .unwrap();
    let capture_bytes = std::cell::Cell::new(0);
    let result = spawn_processor_with(
        control,
        worker,
        Processor::Function(Box::new(process)),
        false,
        |guard, published| {
            let spawned = spawn_transport(guard, published)?;
            capture_bytes.set(spawned.capture_data_bytes);
            Ok(spawned)
        },
    );
    let mut reaper = match result {
        Ok(reaper) => reaper,
        Err(failure) => panic!("original worker spawn: {}", failure.error),
    };
    let storage = reaper.storage.unwrap();
    assert!(
        capture_bytes.get()
            >= std::mem::size_of::<crate::native_callback_owner::Guard<State>>()
                + std::mem::size_of::<Arc<Signal>>()
    );
    assert_eq!(
        storage.data_bytes,
        std::mem::size_of::<State>()
            + processor_bytes
            + std::mem::size_of::<std::sync::OnceLock<std::sync::Mutex<Box<State>>>>()
            + std::mem::size_of::<Signal>()
            + capture_bytes.get()
            + std::mem::size_of::<Completion>()
    );
    assert_eq!((storage.shared_groups, storage.shared_handles), (2, 4));
    assert_eq!(reaper.join_on_control(), Ok(()));
    assert_eq!(
        reaper.storage.unwrap().data_bytes,
        storage.data_bytes,
        "constructor charge persists through actual worker return until control disposal"
    );
    drop((callback, reaper));
}
#[test]
fn spawn_refusal_retains_the_actual_processor_until_control_disposes_the_return() {
    struct Capture(Arc<AtomicU64>);
    impl Drop for Capture {
        fn drop(&mut self) {
            self.0.fetch_add(1, Release);
        }
    }
    let dropped = Arc::new(AtomicU64::new(0));
    let capture = Capture(Arc::clone(&dropped));
    let (control, callback, worker) = channel(
        Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        8,
    )
    .unwrap();
    let returned = spawn_processor_with(
        control,
        worker,
        Processor::Function(Box::new(move |block| {
            let _capture = &capture;
            Ok(block)
        })),
        false,
        |guard, _| {
            drop(guard); // Same closure-ownership return as std thread spawn refusal.
            Err(std::io::Error::other("original thread creation refusal"))
        },
    );
    assert!(returned.is_err());
    assert_eq!(
        dropped.load(Acquire),
        0,
        "failed spawn must return original processor custody"
    );
    drop((returned, callback));
    assert_eq!(dropped.load(Acquire), 1);
}
#[test]
fn processor_capture_returns_to_control_after_exit_or_unwind() {
    struct Capture(Arc<std::sync::Mutex<Option<thread::ThreadId>>>);
    impl Drop for Capture {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = Some(thread::current().id());
        }
    }
    for unwind in [false, true] {
        let destroyed = Arc::new(std::sync::Mutex::new(None));
        let capture = Capture(Arc::clone(&destroyed));
        let (control, mut callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            8,
        )
        .unwrap();
        let mut reaper = spawn(control, worker, move |_| {
            let _retained = &capture;
            assert!(!unwind, "original processor unwind fixture");
            Err(Fault::InvalidSamples)
        })
        .unwrap();
        callback
            .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
            .unwrap();
        callback.finish(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !reaper.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(
            reaper.join_on_control(),
            Err(if unwind {
                Fault::Protocol
            } else {
                Fault::InvalidSamples
            })
        );
        assert_eq!(
            *destroyed.lock().unwrap(),
            None,
            "join retains processor custody"
        );
        drop(callback);
        drop(reaper);
        assert_eq!(*destroyed.lock().unwrap(), Some(thread::current().id()));
    }
}
#[test]
fn transport_review_backend_cancel_revokes_before_next_audio_request() {
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let (control, mut callback, worker) = channel(binding, 8).unwrap();
    let mut reaper = spawn(control, worker, |_| Err(Fault::Revoked)).unwrap();
    callback
        .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
        .unwrap();
    callback.finish(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !reaper.is_finished() {
        assert!(std::time::Instant::now() < deadline);
        thread::yield_now();
    }
    assert!(
        matches!(
            callback.stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8]),
            Err(Fault::Revoked)
        ),
        "a backend cancellation must publish revocation before worker exit"
    );
    assert_eq!(reaper.join_on_control(), Ok(()));
}
#[test]
fn joining_control_retains_endpoints_after_real_worker_exit_and_refusal() {
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let (control, mut callback, worker) = channel(binding, 8).unwrap();
    let mut reaper = spawn(control, worker, |_| Err(Fault::InvalidSamples)).unwrap();
    callback
        .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
        .unwrap();
    callback.finish(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !reaper.is_finished() {
        assert!(std::time::Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
    assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
    assert!(matches!(
        reaper.worker.as_mut().unwrap().worker.receive(),
        Err(Fault::Revoked)
    ));
    drop((callback, reaper));
}

#[test]
fn worker_unwind_returns_the_original_guarded_endpoint_after_callback_retirement() {
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let (control, mut callback, worker) = channel(binding, 8).unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(1);
    let mut reaper = spawn(control, worker, move |_| {
        entered_tx.send(()).unwrap();
        resume_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("control did not release the worker fixture");
        panic!("original worker unwind fixture");
    })
    .unwrap();
    callback
        .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
        .unwrap();
    callback.finish(true).unwrap();
    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker fixture did not begin processing");
    drop(callback); // worker endpoint is now the only owner of both rings
    resume_tx.send(()).unwrap();
    assert_eq!(reaper.join_on_control(), Err(Fault::Protocol));
    assert!(reaper.result.as_ref().unwrap().is_err());
    assert!(
        reaper.worker.is_some(),
        "the exact guard returned the endpoint Box despite unwind"
    );
    assert_eq!(reaper.join_on_control(), Err(Fault::Protocol));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn ready_worker_control_stays_awake_with_unpublished_parameter_change_result() {
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let (_control, _callback, worker) = channel(binding, 8).unwrap();
    let signal = Signal::new(false);
    let mut state = State {
        worker,
        processor: None,
        native_error: None,
        capture: capture::Work::default(),
        parameters: parameters::Work::default(),
        edits: edits::Work::default(),
        controller: controller::Work::default(),
        control_turn: 0,
        pcm_since_routine_control: 0,
        parameter_change: parameter_change::Work::default(),
        editor_started: None,
        editor_lost: None,
    };
    assert!(!state.has_ready_worker_control(&signal));
    state.parameter_change.set_flushed_for_test();
    assert!(
        state.has_ready_worker_control(&signal),
        "unpublished idle parameter flush result must prevent 50ms worker idle park"
    );
}

#[test]
fn live_wait_for_blocks_wakes_immediately_on_completion_and_revoke() {
    const QUANTUM: u16 = 64;
    let (control, mut callback, worker) = channel(
        Binding {
            root: 11,
            instance: 22,
            graph: 33,
            epoch: 44,
        },
        QUANTUM,
    )
    .unwrap();
    let processor = Processor::Function(Box::new(Ok));
    let mut reaper = spawn_processor_with(control, worker, processor, false, spawn_transport)
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

    let entered = Arc::new(std::sync::Barrier::new(2));
    let trigger_entered = Arc::clone(&entered);
    let trigger = thread::spawn(move || {
        trigger_entered.wait();
        thread::sleep(Duration::from_millis(2));
        let mut output = [[0.0; 2]; QUANTUM as usize];
        callback
            .stage(&[[0.25; 2]; QUANTUM as usize], &[], &mut output)
            .unwrap();
        callback.finish(true).unwrap();
        callback
    });

    entered.wait();
    let wait_started = Instant::now();
    reaper
        .wait_for_blocks(1, Duration::from_millis(500))
        .unwrap();
    let elapsed = wait_started.elapsed();
    let _callback = trigger.join().unwrap();
    assert!(
        reaper.completed_blocks() >= 1 && elapsed < Duration::from_millis(100),
        "expected immediate live block wakeup, blocks={} elapsed={elapsed:?}",
        reaper.completed_blocks()
    );

    // Waiting for a future block must also wake immediately on revoke.
    let signal = Arc::clone(&reaper.completed);
    let revoke_entered = Arc::new(std::sync::Barrier::new(2));
    let revoker_entered = Arc::clone(&revoke_entered);
    let revoker = thread::spawn(move || {
        revoker_entered.wait();
        thread::sleep(Duration::from_millis(2));
        signal.notify_waiters();
    });
    revoke_entered.wait();
    let revoke_wait_started = Instant::now();
    reaper
        .wait_for_blocks(99, Duration::from_millis(500))
        .unwrap();
    let revoke_elapsed = revoke_wait_started.elapsed();
    revoker.join().unwrap();
    assert!(
        revoke_elapsed < Duration::from_millis(100),
        "expected immediate live waiter wakeup on notify_waiters, elapsed={revoke_elapsed:?}"
    );
    reaper.join_on_control().unwrap();
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[ignore = "requires an explicitly supplied installed macOS CLAP effect"]
fn installed_clap_worker() {
    use hex_plugin_host::clap::{InstalledClapSource, inspect_clap_bundle};
    use std::path::PathBuf;
    let path = PathBuf::from(std::env::var_os("HEX_TEST_CLAP_BUNDLE").unwrap());
    let helper =
        PathBuf::from(std::env::var_os("HEX_TEST_CLAP_TOOLS").unwrap()).join("hex-clap-live");
    let id = std::env::var("HEX_TEST_CLAP_ID").unwrap();
    let bundle = inspect_clap_bundle(&path).unwrap();
    let source = InstalledClapSource {
        helper: &helper,
        bundle: &bundle,
        plugin_id: &id,
    };
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let effect = source.prepare(binding, 48000, 128, None).unwrap();
    let (worker, mut callback) = ClapWorker::start(effect).unwrap();
    assert!(worker.owns_callback(&callback));
    let (_, other, _) = channel(binding, 128).unwrap();
    assert!(!worker.owns_callback(&other));
    assert_eq!(worker.editor_status(), ClapEditorStatus::Closed);
    worker.request_editor(false).unwrap();
    let mut output = [[0.0; 2]; 128];
    for sequence in 0..4 {
        callback
            .stage(&[[0.25, -0.1]; 128], &[], &mut output)
            .unwrap();
        callback.finish(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while worker.reaper.completed_blocks() <= sequence {
            assert!(
                !worker.is_revoked() && Instant::now() < deadline,
                "missing clap reply"
            );
            worker
                .reaper
                .wait_for_blocks(
                    sequence + 1,
                    deadline.saturating_duration_since(Instant::now()),
                )
                .unwrap();
        }
        assert_eq!(worker.reaper.completed_blocks(), sequence + 1);
        assert!(output.iter().flatten().all(|v| v.is_finite()));
        assert_eq!(output.iter().flatten().any(|v| *v != 0.0), sequence >= 2);
    }
    drop(callback);
    let captured = worker.finish().unwrap();
    assert_eq!(
        hex_plugin_state::clap::decode(&captured)
            .unwrap()
            .identity
            .plugin_id,
        id
    );
}
