//! Capture framing, backpressure, stop-handle, custody teardown, and
//! callback allocation-probe unit tests for [`super`].
use super::tests::{INPUT_LEASE_TEST, channel};
use super::*;

#[test]
fn signed_input_preserves_stereo_level_and_polarity() {
    let (mut writer, mut reader, state) = channel(2);
    writer.submit(&[16384_i16, -8192], 1);
    writer.submit(
        &[
            cpal::I24::new(4194304).unwrap(),
            cpal::I24::new(-2097152).unwrap(),
        ],
        2,
    );
    writer.submit(&[1073741824_i32, -536870912], 3);
    for stamp in 1..=3 {
        let block = read(&mut reader, &state).unwrap().unwrap();
        assert_eq!(block.stamp, stamp);
        assert_eq!(block.pcm[0], [0.5, -0.25]);
    }
}

#[test]
fn copies_mono_and_stereo_with_original_timestamp_and_offsets() {
    let (mut writer, mut reader, state) = channel(1);
    let input: Vec<f32> = (0..FRAMES + 2).map(|value| value as f32 / 512.0).collect();
    writer.submit(&input, 100);
    let first = read(&mut reader, &state).unwrap().unwrap();
    let second = read(&mut reader, &state).unwrap().unwrap();
    assert_eq!(
        (
            first.stamp,
            first.offset_frames,
            first.sequence,
            first.frames
        ),
        (100, 0, 0, FRAMES)
    );
    assert_eq!(
        (
            second.stamp,
            second.offset_frames,
            second.sequence,
            second.frames
        ),
        (100, FRAMES as u32, 1, 2)
    );
    for (frame, sample) in first.pcm.iter().zip(&input) {
        assert_eq!(*frame, [*sample, *sample]);
    }
    assert_eq!(second.pcm[0], [input[FRAMES], input[FRAMES]]);
    assert!(matches!(read(&mut reader, &state), Ok(None)));
    let (mut writer, mut reader, state) = channel(2);
    writer.submit(&[0.25, -0.5, 0.75, -1.0], 17);
    let block = read(&mut reader, &state).unwrap().unwrap();
    assert_eq!(&block.pcm[..block.frames], &[[0.25, -0.5], [0.75, -1.0]]);
}

#[test]
fn overflow_keeps_the_exact_prefix_and_terminal_follows_drain() {
    let (mut writer, mut reader, state) = channel(2);
    let samples = vec![0.25; MAX_CALLBACK_FRAMES * 2];
    writer.submit(&samples, 1);
    writer.submit(&[0.5, 0.5], 2);
    assert_eq!(state.fault.load(Acquire), BACKPRESSURE);
    // Only the stream owner may mark terminal, after the callback returns.
    assert!(state.stop.load(Acquire));
    state.terminal.store(BACKPRESSURE + 1, Release);
    state.phase.store(FINISHED, Release);
    assert_eq!(capture_phase(&reader, &state), InputPhase::Stopping);
    for index in 0..PACKETS {
        let block = read(&mut reader, &state).unwrap().unwrap();
        assert_eq!(
            (block.sequence, block.stamp, block.frames),
            (index as u64, 1, FRAMES)
        );
        assert_eq!(block.offset_frames, (index * FRAMES) as u32);
    }
    assert!(matches!(
        read(&mut reader, &state),
        Err(InputEnd::Backpressure)
    ));
    assert_eq!(
        capture_phase(&reader, &state),
        InputPhase::Finished(InputEnd::Backpressure)
    );
}

#[test]
fn invalid_buffers_and_clock_reversal_end_without_publishing_them() {
    for invalid in [
        vec![0.2],
        vec![0.2, f32::NAN],
        vec![0.0; (MAX_CALLBACK_FRAMES + 1) * 2],
    ] {
        let (mut writer, mut reader, state) = channel(2);
        writer.submit(&[0.1, 0.2], 10);
        writer.submit(&invalid, 11);
        writer.submit(&[0.3, 0.4], 12);
        assert_eq!(state.fault.load(Acquire), INVALID_BUFFER);
        assert_eq!(read(&mut reader, &state).unwrap().unwrap().sequence, 0);
        assert!(matches!(read(&mut reader, &state), Ok(None)));
    }
    let (mut writer, mut reader, state) = channel(1);
    writer.submit(&[0.1], 10);
    writer.submit(&[0.2], 9);
    assert_eq!(state.fault.load(Acquire), CLOCK_CHANGED);
    assert_eq!(read(&mut reader, &state).unwrap().unwrap().stamp, 10);
    assert!(matches!(read(&mut reader, &state), Ok(None)));
}

#[test]
fn no_pcm_is_admitted_before_a_start_request() {
    let (mut writer, mut reader, state) = channel(1);
    state.phase.store(OPENING, Release);
    writer.submit(&[0.25], 1);
    state.phase.store(READY, Release);
    writer.submit(&[0.5], 2);
    assert!(matches!(read(&mut reader, &state), Ok(None)));
    state.phase.store(STARTING, Release);
    writer.submit(&[0.75], 3);
    let block = read(&mut reader, &state).unwrap().unwrap();
    assert_eq!(
        (block.sequence, block.stamp, block.pcm[0]),
        (0, 3, [0.75, 0.75])
    );
}

#[test]
fn stop_is_independent_of_a_full_queue_and_first_fault_is_retained() {
    let (mut writer, mut reader, state) = channel(1);
    writer.submit(&vec![0.5; MAX_CALLBACK_FRAMES], 1);
    state.stop.store(true, Release);
    writer.submit(&[0.1], 2);
    assert_eq!(state.fault.load(Acquire), NO_FAULT);
    state.fail(DEVICE_FAILED);
    state.fail(BACKPRESSURE);
    state.terminal.store(DEVICE_FAILED + 1, Release);
    for _ in 0..PACKETS {
        assert!(matches!(read(&mut reader, &state), Ok(Some(_))));
    }
    assert!(matches!(
        read(&mut reader, &state),
        Err(InputEnd::DeviceFailed)
    ));
}

#[test]
fn independent_stop_wakes_worker_with_a_full_queue_and_preserves_prefix() {
    let (mut writer, mut reader, state) = channel(1);
    writer.submit(&vec![0.5; MAX_CALLBACK_FRAMES], 1);
    let worker_state = Arc::clone(&state);
    let worker = thread::spawn(move || {
        while !worker_state.stop.load(Acquire) {
            thread::park();
        }
        worker_state.terminal.store(NO_FAULT + 1, Release);
    });
    let stop = InputStop {
        shared: Arc::clone(&state),
        worker: worker.thread().clone(),
    };
    drop(stop.clone());
    assert!(!state.stop.load(Acquire));
    let (ready, moved) = mpsc::sync_channel(1);
    let (done, completed) = mpsc::sync_channel(1);
    let reader_state = Arc::clone(&state);
    let reader_worker = thread::spawn(move || {
        ready.send(()).unwrap();
        worker.join().unwrap();
        let mut count = 0;
        loop {
            match read(&mut reader, &reader_state) {
                Ok(Some(block)) => {
                    assert_eq!(block.sequence, count);
                    count += 1;
                }
                Err(InputEnd::Stopped) => break,
                _ => panic!("unexpected input terminal"),
            }
        }
        done.send(count).unwrap();
    });
    moved.recv_timeout(Duration::from_millis(500)).unwrap();
    stop.stop_on_control();
    stop.stop_on_control();
    assert_eq!(
        completed.recv_timeout(Duration::from_millis(500)).unwrap(),
        PACKETS as u64
    );
    reader_worker.join().unwrap();

    // An old handle only holds its own shared state and worker identity.
    let (_, _, later) = channel(1);
    stop.stop_on_control();
    assert!(!later.stop.load(Acquire));
}

#[test]
fn stop_handle_remains_usable_after_capture_moves_to_a_reader_worker() {
    let (_, input) = RingBuffer::new(PACKETS);
    let state = Arc::new(Shared {
        phase: AtomicU8::new(CAPTURING),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    let worker_state = Arc::clone(&state);
    let worker = thread::spawn(move || {
        while !worker_state.stop.load(Acquire) {
            thread::park();
        }
        worker_state.terminal.store(NO_FAULT + 1, Release);
        worker_state.phase.store(FINISHED, Release);
    });
    let (_, error) = mpsc::sync_channel(1);
    let capture = InputCapture {
        worker: CaptureWorker {
            shared: state,
            handle: worker,
            error,
        },
        id: format!("{}:test-input", cpal::default_host().id())
            .parse()
            .unwrap(),
        config: InputConfig {
            sample_rate: 48_000,
            channels: 1,
        },
        input,
        prefetched: None,
        preroll_frames: 0,
        recording_ready: None,
    };
    let stop = capture.stop_handle_on_control();
    let (done, completed) = mpsc::sync_channel(1);
    let reader_worker = thread::spawn(move || {
        let mut capture = capture;
        loop {
            match capture.try_read_on_control() {
                Ok(None) => thread::yield_now(),
                Err(InputEnd::Stopped) => break,
                _ => panic!("unexpected input terminal"),
            }
        }
        done.send(()).unwrap();
    });
    stop.stop_on_control();
    completed.recv_timeout(Duration::from_millis(500)).unwrap();
    reader_worker.join().unwrap();
}

#[test]
fn custody_waits_for_both_original_callback_owners() {
    let (output, _reader) = RingBuffer::new(PACKETS);
    let shared = Arc::new(Shared {
        phase: AtomicU8::new(OPENING),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    let writer: Writer<cpal::StreamInstant> = Writer {
        output: WriterOutput::Recording {
            output,
            monitor: None,
        },
        shared: Arc::clone(&shared),
        channels: 1,
        sequence: 0,
        previous: None,
    };
    let (mut data, data_terminal) = crate::native_callback_owner::reserve(writer);
    let (mut errors, error_terminal) = crate::native_callback_owner::reserve(shared);
    let mut custody = Custody {
        stream: None,
        data: Some(data_terminal),
        errors: Some(error_terminal),
    };
    assert!(!custody.ready());
    data.close();
    assert!(!custody.ready());
    errors.close();
    assert!(custody.ready());
}

#[test]
fn worker_reports_failure_only_after_both_callback_owners_return() {
    for cancel_reader in [false, true] {
        let (output, reader) = RingBuffer::new(PACKETS);
        let state = Arc::new(Shared {
            phase: AtomicU8::new(CAPTURING),
            stop: AtomicBool::new(false),
            fault: AtomicU8::new(NO_FAULT),
            terminal: AtomicU8::new(0),
            control_wake: crate::WakeSignal::new(),
        });
        let writer = Writer::<cpal::StreamInstant> {
            output: WriterOutput::Recording {
                output,
                monitor: None,
            },
            shared: Arc::clone(&state),
            channels: 1,
            sequence: 0,
            previous: None,
        };
        let (data, data_terminal) = crate::native_callback_owner::reserve(writer);
        let (errors, error_terminal) = crate::native_callback_owner::reserve(Arc::clone(&state));
        let custody = Custody {
            stream: None,
            data: Some(data_terminal),
            errors: Some(error_terminal),
        };
        errors.owner_ref().unwrap().fail(DEVICE_FAILED);
        let worker_state = Arc::clone(&state);
        let worker = thread::spawn(move || finish_worker(custody, None, &worker_state));
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while state.phase.load(Acquire) != STOPPING {
            assert!(std::time::Instant::now() < deadline, "worker did not stop");
            thread::yield_now();
        }
        assert_eq!(state.terminal.load(Acquire), 0);
        if cancel_reader {
            drop(reader);
        }
        drop(data);
        assert_eq!(state.terminal.load(Acquire), 0);
        drop(errors);
        worker.join().unwrap();
        assert_eq!(state.terminal.load(Acquire), DEVICE_FAILED + 1);
        assert_eq!(state.phase.load(Acquire), FINISHED);
    }
}

#[test]
fn finish_worker_releases_input_lease_before_publishing_finished_and_terminal() {
    let _exclusive = INPUT_LEASE_TEST.lock().unwrap();
    let config = InputConfig {
        sample_rate: 48_000,
        channels: 1,
    };
    let lease = Lease::acquire(config).unwrap();
    assert!(matches!(
        Lease::acquire(config),
        Err(InputCaptureError::Busy)
    ));
    let state = Shared::opening();
    let release_worker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_state = Arc::clone(&state);
    let worker_flag = Arc::clone(&release_worker);
    let worker = thread::spawn(move || {
        finish_worker(Custody::default(), Some(lease), &worker_state);
        // Keep the worker thread alive after finish_worker returns to verify
        // the lease was dropped BEFORE FINISHED/terminal publication.
        while !worker_flag.load(Acquire) {
            thread::yield_now();
        }
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while state.phase.load(Acquire) != FINISHED || state.terminal.load(Acquire) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "worker did not finish"
        );
        thread::yield_now();
    }
    // Re-acquiring the lease must succeed immediately while the worker thread is still alive!
    let reacquired = Lease::acquire(config)
        .expect("lease must already be free once Finished/terminal is published");
    drop(reacquired);
    release_worker.store(true, Release);
    worker.join().unwrap();
}

#[test]
#[ignore = "queries the actual host device list; no stream is opened"]
fn missing_device_fails_without_falling_back() {
    let _exclusive = INPUT_LEASE_TEST.lock().unwrap();
    let host = cpal::default_host().id();
    let id: InputDeviceId = format!("{host}:hex-nonexistent-input-8227")
        .parse()
        .unwrap();
    let mut capture = InputCapture::open_on_control(
        id,
        InputConfig {
            sample_rate: 48_000,
            channels: 2,
        },
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let InputPhase::Finished(end) = capture.phase() {
            assert_eq!(end, InputEnd::OpenFailed);
            assert!(capture.take_open_error_on_control().is_some());
            assert!(matches!(
                capture.try_read_on_control(),
                Err(InputEnd::OpenFailed)
            ));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "input open did not finish"
        );
        thread::yield_now();
    }
}

#[cfg(feature = "allocation-probe")]
#[test]
fn callback_submit_and_guard_handoff_do_not_allocate_or_free() {
    let (writer, _reader, _state) = channel(2);
    let (mut guard, mut terminal) = crate::native_callback_owner::reserve(writer);
    let samples = [0.25_f32; FRAMES * 2];
    let measured = allocation_counter::measure(|| {
        if let Some(writer) = guard.owner_mut() {
            writer.submit(&samples, 1);
        }
        guard.close();
    });
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(terminal.ready());
    drop(terminal.take());

    // A reader can be cancelled before the native callback is released.
    // The paired terminal still prevents a final queue free on callback.
    let (writer, reader, _state) = channel(1);
    let (mut guard, mut terminal) = crate::native_callback_owner::reserve(writer);
    drop(reader);
    let measured = allocation_counter::measure(|| guard.close());
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(terminal.ready());
    drop(terminal.take());
}
