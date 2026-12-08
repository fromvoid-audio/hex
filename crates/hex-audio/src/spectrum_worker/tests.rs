use super::*;

#[test]
fn native_worker_keeps_interleaved_eq_windows_and_reader_membership_independent() {
    use crate::spectrum_target::{SpectrumTargetRequest, channel};
    let (mut control, _callback) = channel();
    let requests = [10, 20].map(|id| SpectrumTargetRequest {
        identity: hex_engine::PostNodeIdentity::new(
            hex_engine::ProcessorChainOwner::Track(1),
            id,
            hex_engine::DeviceTypeId::from_static("hex.eq"),
        ),
        project_generation: 7,
        activation_floor: 3,
        sample_rate_hz: 48_000,
    });
    control.set_targets(&requests).unwrap();
    let targets = *control.desired_targets();
    let (mut capture, mut reader, reaper) =
        spawn_native_spectrum_worker(stamp(0, 0, 48_000, 0)).unwrap();
    let now = Instant::now();
    for sequence in 0..16 {
        for (slot, target) in targets.iter() {
            let level = if target.identity.device_id == 10 {
                0.125
            } else {
                0.5
            };
            assert_eq!(
                capture.submit_pair_for_slot_at(
                    slot,
                    SpectrumStamp {
                        target: target.token,
                        generation: 7,
                        sample_rate_hz: 48_000,
                        applied_revision: 3,
                    },
                    &[[level * 2.0; 2]; 256],
                    &[[level; 2]; 256],
                    now
                ),
                CaptureOutcome::Queued { sequence }
            );
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let pairs = loop {
        let pairs = reader.try_latest_pairs_at(now, &targets);
        if pairs.len() == 2 {
            break pairs;
        }
        assert!(
            Instant::now() < deadline,
            "both actual rolling FFTs must publish"
        );
        std::thread::yield_now();
    };
    let peak = |frame: &SpectrumFrame| {
        crate::spectrum::without_default_slope(frame)
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    };
    assert!((peak(&pairs[1].output.frame) - peak(&pairs[0].output.frame) - 12.0412).abs() < 0.05);
    for pair in &pairs {
        assert!(
            (peak(pair.input.as_ref().unwrap()) - peak(&pair.output.frame) - 6.0206).abs() < 0.05
        );
    }
    // A caller-retained buffer reproduces the same pairs without allocating
    // once it holds every target; the Vec-returning call allocates each time.
    let mut retained_buffer = Vec::with_capacity(MAX_SPECTRUM_TARGETS);
    #[cfg(feature = "allocation-probe")]
    {
        let fresh = allocation_counter::measure(|| {
            assert_eq!(reader.try_latest_pairs_at(now, &targets).len(), 2);
        });
        // Each Vec-returning call grows a fresh buffer (two allocations for
        // these two large pairs with the current std growth policy).
        assert!(fresh.count_total >= 1 && fresh.count_current == 0);
        let reused = allocation_counter::measure(|| {
            reader.try_latest_pairs_into(now, &targets, &mut retained_buffer);
        });
        assert_eq!(
            (
                reused.count_total,
                reused.bytes_total,
                reused.count_current,
                reused.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    reader.try_latest_pairs_into(now, &targets, &mut retained_buffer);
    assert_eq!(retained_buffer, pairs);
    control.set_targets(&requests[1..]).unwrap();
    let retained = reader.try_latest_pairs_at(now, control.desired_targets());
    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0].output.stamp.target,
        targets.get(1).unwrap().token
    );
    assert!(
        reader
            .try_latest_pairs_at(
                now + DISPLAY_STALE_AFTER + Duration::from_nanos(1),
                control.desired_targets()
            )
            .is_empty()
    );
    drop(capture);
    reaper.shutdown_and_join().unwrap();
}

#[test]
fn paired_release_uses_shared_elapsed_time_and_gap_clears_both_envelopes() {
    let context = stamp(3, 7, 48_000, 11);
    let mut analysis = SpectrumCore::for_rate(48_000).unwrap();
    let now = Instant::now();
    for sequence in 0..16 {
        let mut capture = batch(sequence, context, 0.5, 256);
        capture.paired = true;
        capture.captured_start = now;
        analysis.ingest_with_input(capture, Some([[0.25; 2]; MAX_CAPTURE_FRAMES]));
    }
    let first = analysis.analyze_pair_if_due(now).unwrap();
    let later = now + Duration::from_millis(100);
    for sequence in 16..32 {
        let mut capture = batch(sequence, context, 0.0, 256);
        capture.paired = true;
        capture.captured_start = later;
        analysis.ingest_with_input(capture, Some([[0.0; 2]; MAX_CAPTURE_FRAMES]));
    }
    let falling = analysis.analyze_pair_if_due(later).unwrap();
    for (old, new) in [
        (&first.output.frame, &falling.output.frame),
        (
            first.input.as_ref().unwrap(),
            falling.input.as_ref().unwrap(),
        ),
    ] {
        // 100 ms of release toward the silent floor, then a held peak.
        let release = 1.0 - (-0.1f32 / 0.25).exp();
        for (index, (before, after)) in old.bins_dbfs.iter().zip(new.bins_dbfs.iter()).enumerate() {
            let floor = crate::spectrum::FLOOR_DBFS;
            assert!((after - (before + (floor - before) * release)).abs() < 0.01);
            assert_eq!(new.peak_dbfs[index], old.peak_dbfs[index]);
        }
    }
    assert!(
        analysis
            .analyze_pair_if_due(later + ANALYSIS_INTERVAL)
            .is_none(),
        "decay cannot refresh data without captures"
    );
    for sequence in 33..49 {
        let mut capture = batch(sequence, context, 0.0, 256);
        capture.paired = true;
        analysis.ingest_with_input(capture, Some([[0.0; 2]; MAX_CAPTURE_FRAMES]));
    }
    let reset = analysis
        .analyze_pair_if_due(later + ANALYSIS_INTERVAL)
        .unwrap();
    assert!(
        reset
            .output
            .frame
            .bins_dbfs
            .iter()
            .all(|db| *db == crate::spectrum::FLOOR_DBFS)
    );
    assert!(
        reset
            .input
            .unwrap()
            .bins_dbfs
            .iter()
            .all(|db| *db == crate::spectrum::FLOOR_DBFS)
    );
}

#[test]
fn paired_windows_keep_real_levels_stereo_energy_and_reset_together() {
    let context = stamp(3, 7, 48_000, 11);
    let mut analysis = SpectrumCore::for_rate(48_000).unwrap();
    let now = Instant::now();
    for sequence in 0..16 {
        let mut capture = batch(sequence, context, 0.0, 256);
        capture.paired = true;
        capture.captured_start = now;
        let mut input_samples = [[0.0; 2]; MAX_CAPTURE_FRAMES];
        for (i, (input_frame, output_frame)) in input_samples
            .iter_mut()
            .zip(capture.samples.iter_mut())
            .take(256)
            .enumerate()
        {
            let position = sequence as usize * 256 + i;
            let signal = (std::f32::consts::TAU * 32.0 * position as f32
                / crate::spectrum::FFT_SIZE as f32)
                .sin()
                * 0.5;
            *input_frame = [signal, -signal];
            *output_frame = [signal * 0.25, -signal * 0.25];
        }
        analysis.ingest_with_input(capture, Some(input_samples));
    }
    let pair = analysis.analyze_pair_if_due(now).unwrap();
    let peak = |frame: &SpectrumFrame| {
        crate::spectrum::without_default_slope(frame)
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let input_peak = peak(pair.input.as_ref().unwrap());
    let output_peak = peak(&pair.output.frame);
    assert!(
        (input_peak + 6.0206).abs() < 0.01,
        "anti-phase input retains stereo energy"
    );
    assert!((input_peak - output_peak - 12.0412).abs() < 0.01);
    assert_eq!(pair.output.stamp, context);
    assert_eq!(pair.output.captured_at, now);

    // A missing capture resets both phases, never joining samples across a gap.
    let mut after_gap = batch(17, context, 0.0, 256);
    after_gap.paired = true;
    assert_eq!(
        analysis.ingest_with_input(after_gap, Some([[0.0; 2]; MAX_CAPTURE_FRAMES])),
        IngestOutcome::Reset
    );
    assert_eq!(analysis.output_window.filled(), 256);
    assert!(
        analysis
            .analyze_pair_if_due(now + ANALYSIS_INTERVAL)
            .is_none()
    );
    for sequence in 18..33 {
        let mut silence = batch(sequence, context, 0.0, 256);
        silence.paired = true;
        analysis.ingest_with_input(silence, Some([[0.0; 2]; MAX_CAPTURE_FRAMES]));
    }
    let silent = analysis
        .analyze_pair_if_due(now + ANALYSIS_INTERVAL)
        .unwrap();
    assert_eq!(
        peak(silent.input.as_ref().unwrap()),
        crate::spectrum::FLOOR_DBFS
    );
    assert_eq!(peak(&silent.output.frame), crate::spectrum::FLOOR_DBFS);

    // Legacy output-only input cannot inherit the previous paired input.
    assert_eq!(
        analysis.ingest(batch(33, context, 0.2, 256)),
        IngestOutcome::Reset
    );
    assert_eq!(analysis.output_window.filled(), 256);
    for sequence in 34..49 {
        analysis.ingest(batch(sequence, context, 0.2, 256));
    }
    assert!(
        analysis
            .analyze_pair_if_due(now + ANALYSIS_INTERVAL * 2)
            .unwrap()
            .input
            .is_none()
    );
}

#[test]
fn paired_capture_refuses_mismatched_or_nonfinite_input_and_preserves_sequence_gaps() {
    let (producer, mut consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (input_producer, mut input_consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let mut capture = SpectrumCapture {
        producer,
        input_producer,
        next_sequences: [0; MAX_SPECTRUM_TARGETS],
        exhausted: false,
        native: None,
        project: None,
    };
    let context = stamp(1, 2, 48_000, 3);
    assert_eq!(
        capture.submit_pair(context, &[[0.5; 2]], &[[0.1; 2]; 2]),
        CaptureOutcome::InvalidBatch { sequence: 0 }
    );
    assert_eq!(
        capture.submit_pair(context, &[[f32::NAN; 2]], &[[0.1; 2]]),
        CaptureOutcome::InvalidBatch { sequence: 1 }
    );
    assert!(consumer.pop().is_err());
    assert!(input_consumer.pop().is_err());
    let mut submit = || {
        assert_eq!(
            capture.submit_pair(context, &[[0.5, -0.5]; 256], &[[0.1, -0.1]; 256]),
            CaptureOutcome::Queued { sequence: 2 }
        )
    };
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(&mut submit);
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    {
        submit();
    }
    let queued = consumer.pop().unwrap();
    assert_eq!(queued.sequence, 2);
    assert!(queued.paired);
    assert_eq!(input_consumer.pop().unwrap(), [[0.5, -0.5]; 256]);
    assert_eq!(queued.samples, [[0.1, -0.1]; 256]);
}

fn stamp(target: u64, generation: u64, rate: u32, revision: u64) -> SpectrumStamp {
    SpectrumStamp {
        target: SpectrumTargetId(target),
        generation,
        sample_rate_hz: rate,
        applied_revision: revision,
    }
}

fn batch(sequence: u64, stamp: SpectrumStamp, value: f32, count: usize) -> CaptureBatch {
    let mut samples = [[0.0; 2]; MAX_CAPTURE_FRAMES];
    samples[..count].fill([value, value]);
    CaptureBatch {
        slot: 0,
        stamp,
        sequence,
        captured_start: Instant::now(),
        frame_count: count as u16,
        samples,
        paired: false,
    }
}

fn core() -> SpectrumCore {
    SpectrumCore::for_rate(8_000).unwrap()
}

#[test]
fn full_queue_drops_only_capture_and_next_sequence_exposes_gap() {
    let (producer, mut consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (input_producer, _input_consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let mut capture = SpectrumCapture {
        producer,
        input_producer,
        next_sequences: [0; MAX_SPECTRUM_TARGETS],
        exhausted: false,
        native: None,
        project: None,
    };
    let frames = [[0.25; 2]; MAX_CAPTURE_FRAMES];
    let context = stamp(1, 2, 8_000, 10);
    for sequence in 0..CAPTURE_QUEUE_CAPACITY as u64 {
        assert_eq!(
            capture.submit(context, &frames),
            CaptureOutcome::Queued { sequence }
        );
    }
    assert_eq!(
        capture.submit(context, &frames),
        CaptureOutcome::QueueFull {
            sequence: CAPTURE_QUEUE_CAPACITY as u64
        }
    );
    let first = consumer.pop().expect("queued batch");
    let mut analysis = core();
    assert_eq!(analysis.ingest(first), IngestOutcome::Accepted);
    while consumer.pop().is_ok() {}
    assert_eq!(
        capture.submit(context, &frames),
        CaptureOutcome::Queued {
            sequence: CAPTURE_QUEUE_CAPACITY as u64 + 1
        }
    );
    let next = consumer.pop().expect("batch after dropped sequence");
    assert_eq!(analysis.ingest(next), IngestOutcome::Reset);
    assert_eq!(analysis.output_window.filled(), MAX_CAPTURE_FRAMES);
}

#[test]
fn ordinary_revisions_continue_but_target_generation_and_rate_reset_window() {
    let mut analysis = core();
    assert_eq!(
        analysis.ingest(batch(0, stamp(1, 1, 8_000, 1), 0.1, 256)),
        IngestOutcome::Accepted
    );
    assert_eq!(
        analysis.ingest(batch(1, stamp(1, 1, 8_000, 2), 0.2, 256)),
        IngestOutcome::Accepted
    );
    assert_eq!(analysis.output_window.filled(), 512);
    assert_eq!(
        analysis.ingest(batch(2, stamp(1, 2, 8_000, 2), 0.2, 256)),
        IngestOutcome::Reset
    );
    assert_eq!(analysis.output_window.filled(), 256);
    assert_eq!(
        analysis.ingest(batch(3, stamp(2, 2, 8_000, 3), 0.2, 256)),
        IngestOutcome::Reset
    );
    assert_eq!(analysis.output_window.filled(), 256);
    assert_eq!(
        analysis.ingest(batch(4, stamp(2, 2, 48_000, 4), 0.2, 256)),
        IngestOutcome::Reset
    );
    assert_eq!(analysis.output_window.filled(), 256);
    assert_eq!(analysis.kernel_rate, Some(48_000));
}

#[test]
fn cadence_freshness_and_window_publication_are_deterministic() {
    let mut analysis = core();
    let start = Instant::now();
    for sequence in 0..32 {
        // 128 frames at 8 khz model approximately 60 hz parameter changes
        // throughout one rolling window, with caller capture timestamps.
        let mut capture = batch(sequence, stamp(3, 1, 8_000, sequence + 1), 0.5, 128);
        capture.captured_start = start - Duration::from_millis((31 - sequence) * 16);
        analysis.ingest(capture);
    }
    let first = analysis.analyze_if_due(start).expect("full initial window");
    assert_eq!(first.frame.bins_dbfs.len(), crate::spectrum::SPECTRUM_BANDS);
    assert_eq!(first.stamp.applied_revision, 32);
    assert!(first.is_fresh_at(first.captured_at + DISPLAY_STALE_AFTER));
    assert!(!first.is_fresh_at(first.captured_at + DISPLAY_STALE_AFTER + Duration::from_nanos(1)));
    analysis.ingest(batch(32, stamp(3, 1, 8_000, 33), 0.25, 128));
    assert!(
        analysis
            .analyze_if_due(start + ANALYSIS_INTERVAL - Duration::from_nanos(1))
            .is_none()
    );
    let next = analysis
        .analyze_if_due(start + ANALYSIS_INTERVAL)
        .expect("cadence elapsed");
    assert_eq!(next.stamp.applied_revision, 33);
}

#[test]
fn reader_drops_worker_result_by_capture_age_not_processing_or_receipt_time() {
    let mut analysis = core();
    let now = Instant::now();
    let stale_capture = now - DISPLAY_STALE_AFTER - Duration::from_millis(1);
    let context = stamp(5, 2, 8_000, 40);
    for sequence in 0..16 {
        let mut captured = batch(sequence, context, 0.4, 256);
        captured.captured_start = stale_capture;
        analysis.ingest(captured);
    }
    let result = analysis.analyze_if_due(now).expect("complete fft window");
    assert!(result.processed_at >= now);
    assert!(!result.is_fresh_at(now));

    let (sender, receiver) = sync_channel(RESULT_QUEUE_CAPACITY);
    sender
        .try_send(PublishedSpectra {
            output: result,
            input: None,
        })
        .expect("publish worker result");
    let mut reader = SpectrumReader {
        results: receiver,
        latest: None,
        latest_targets: vec![None; MAX_SPECTRUM_TARGETS].into_boxed_slice(),
        native: None,
        project: None,
        stop: None,
    };
    // Receipt happens now, but the channel carries the original capture
    // timestamp so expensive/queued processing cannot refresh stale audio.
    assert!(reader.try_latest_at(now).is_none());
}

#[test]
fn context_reset_keeps_global_cadence_and_idle_windows_are_not_republished() {
    let mut analysis = SpectrumCore::for_rate(192_000).unwrap();
    let start = Instant::now();
    let first_context = stamp(4, 1, 192_000, 1);
    for sequence in 0..16 {
        let mut captured = batch(sequence, first_context, 0.3, 256);
        captured.captured_start = start;
        analysis.ingest(captured);
    }
    assert!(analysis.analyze_if_due(start).is_some());

    let next_context = stamp(4, 2, 192_000, 2);
    let next_capture_at = start + ANALYSIS_INTERVAL / 2;
    for sequence in 16..32 {
        let mut captured = batch(sequence, next_context, 0.4, 256);
        captured.captured_start = next_capture_at;
        analysis.ingest(captured);
    }
    assert!(analysis.analyze_if_due(next_capture_at).is_none());
    let second = analysis
        .analyze_if_due(start + ANALYSIS_INTERVAL)
        .expect("global cadence elapsed");
    assert_eq!(second.stamp, next_context);
    assert_eq!(second.captured_at, next_capture_at);
    assert!(second.is_fresh_at(next_capture_at + DISPLAY_STALE_AFTER));
    assert!(!second.is_fresh_at(next_capture_at + DISPLAY_STALE_AFTER + Duration::from_nanos(1)));
    assert!(!second.is_fresh_at(next_capture_at + DISPLAY_STALE_AFTER + Duration::from_millis(1)));
    assert!(
        analysis
            .analyze_if_due(start + Duration::from_millis(200))
            .is_none()
    );
}

#[test]
fn delayed_capture_is_fresh_by_capture_age_not_fixture_start() {
    let mut analysis = core();
    let start = Instant::now();
    let captured_at = start + Duration::from_millis(40);
    let context = stamp(4, 2, 8_000, 2);
    for sequence in 0..16 {
        let mut captured = batch(sequence, context, 0.4, 256);
        captured.captured_start = captured_at;
        analysis.ingest(captured);
    }
    let result = analysis
        .analyze_if_due(start + Duration::from_millis(54))
        .expect("complete delayed capture window");
    assert_eq!(result.captured_at, captured_at);
    // The old absolute +122 ms query is only 82 ms after this capture.
    let query_at = start + Duration::from_millis(122);
    assert!(query_at.duration_since(start) > DISPLAY_STALE_AFTER);
    assert_eq!(
        query_at.duration_since(result.captured_at),
        Duration::from_millis(82)
    );
    assert!(result.is_fresh_at(query_at));
    assert!(result.is_fresh_at(captured_at + DISPLAY_STALE_AFTER));
    assert!(!result.is_fresh_at(captured_at + DISPLAY_STALE_AFTER + Duration::from_nanos(1)));
}

#[test]
fn malformed_batches_clear_window_without_partial_ingest() {
    let mut analysis = core();
    assert_eq!(
        analysis.ingest(batch(0, stamp(1, 1, 8_000, 1), 0.5, 256)),
        IngestOutcome::Accepted
    );
    let mut invalid = batch(1, stamp(1, 1, 8_000, 1), 0.5, 256);
    invalid.frame_count = (MAX_CAPTURE_FRAMES + 1) as u16;
    assert_eq!(analysis.ingest(invalid), IngestOutcome::Rejected);
    assert_eq!(analysis.output_window.filled(), 0);
    let bad_rate = batch(2, stamp(1, 1, 7_999, 1), 0.5, 256);
    assert_eq!(analysis.ingest(bad_rate), IngestOutcome::Rejected);
    assert_eq!(analysis.output_window.filled(), 0);
    assert_eq!(analysis.context, None);
}

#[test]
fn worker_lifecycle_returns_capture_to_control_before_join() {
    let context = stamp(7, 1, 8_000, 0);
    let (mut capture, _reader, reaper) = spawn_spectrum_worker(context).expect("valid worker");
    assert_eq!(
        capture.submit(context, &[[0.0, 0.0]; 128]),
        CaptureOutcome::Queued { sequence: 0 }
    );
    drop(capture);
    reaper
        .shutdown_and_join()
        .expect("worker joined after producer drop");
}

#[test]
fn unsupported_initial_rate_is_rejected_before_worker_creation() {
    assert!(matches!(
        spawn_spectrum_worker(stamp(1, 1, 7_999, 0)),
        Err(SpectrumWorkerError::InvalidSampleRate(7_999))
    ));
}

#[test]
fn sequence_exhaustion_requires_a_new_capture_generation() {
    let (producer, _consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (input_producer, _input_consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let mut capture = SpectrumCapture {
        producer,
        input_producer,
        next_sequences: [u64::MAX; MAX_SPECTRUM_TARGETS],
        exhausted: false,
        native: None,
        project: None,
    };
    assert_eq!(
        capture.submit(stamp(1, 2, 8_000, 1), &[[0.0, 0.0]]),
        CaptureOutcome::SequenceExhausted
    );
    assert_eq!(
        capture.submit(stamp(1, 3, 8_000, 2), &[[0.0, 0.0]]),
        CaptureOutcome::SequenceExhausted
    );
}

#[test]
fn invalid_capture_is_refused_and_consumes_a_sequence() {
    let (producer, mut consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (input_producer, _input_consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let mut capture = SpectrumCapture {
        producer,
        input_producer,
        next_sequences: [0; MAX_SPECTRUM_TARGETS],
        exhausted: false,
        native: None,
        project: None,
    };
    let context = stamp(1, 1, 8_000, 1);
    assert_eq!(
        capture.submit(context, &[[f32::NAN, 0.0]]),
        CaptureOutcome::InvalidBatch { sequence: 0 }
    );
    assert_eq!(
        capture.submit(stamp(1, 1, 7_999, 1), &[[0.0, 0.0]]),
        CaptureOutcome::InvalidBatch { sequence: 1 }
    );
    assert!(consumer.pop().is_err());
    assert_eq!(
        capture.submit(context, &[[0.1, 0.2]]),
        CaptureOutcome::Queued { sequence: 2 }
    );
    let queued = consumer.pop().expect("valid capture after malformed input");
    assert_eq!(queued.sequence, 2);
}

#[test]
fn stop_signal_wakes_idle_worker_immediately() {
    let signal = Arc::new(StopSignal::new(false));
    let waiter_signal = Arc::clone(&signal);
    let entered = Arc::new(std::sync::Barrier::new(2));
    let waiter_entered = Arc::clone(&entered);
    let waiter = thread::spawn(move || {
        waiter_entered.wait();
        let started = Instant::now();
        waiter_signal.wait_timeout(Duration::from_millis(500));
        started.elapsed()
    });
    entered.wait();
    thread::sleep(Duration::from_millis(2));
    let stop_at = Instant::now();
    signal.request_stop();
    let total_wait = waiter.join().unwrap();
    let wakeup_latency = stop_at.elapsed();
    assert!(
        total_wait < Duration::from_millis(100) && wakeup_latency < Duration::from_millis(50),
        "expected immediate stop condvar wakeup, total={total_wait:?} latency={wakeup_latency:?}"
    );

    let (capture, reader, reaper) = spawn_spectrum_worker(stamp(1, 1, 48_000, 1)).unwrap();
    // Let worker enter its idle wait, then verify shutdown wakes promptly.
    thread::sleep(Duration::from_millis(2));
    drop(capture);
    drop(reader);
    let shutdown_at = Instant::now();
    reaper.shutdown_and_join().unwrap();
    let shutdown_elapsed = shutdown_at.elapsed();
    assert!(
        shutdown_elapsed < Duration::from_millis(50),
        "spectrum worker shutdown lingered: {shutdown_elapsed:?}"
    );

    // Verify 0 Hz inactive parking wakes immediately on reactivation and shutdown.
    let signal = Arc::new(StopSignal::new(false));
    signal.set_active(false);
    let waiter_signal = Arc::clone(&signal);
    let entered = Arc::new(std::sync::Barrier::new(2));
    let waiter_entered = Arc::clone(&entered);
    let waiter = thread::spawn(move || {
        waiter_entered.wait();
        waiter_signal.wait_while_inactive();
    });
    entered.wait();
    thread::sleep(Duration::from_millis(2));
    let wake_at = Instant::now();
    signal.set_active(true);
    waiter.join().unwrap();
    assert!(
        wake_at.elapsed() < Duration::from_millis(50),
        "expected immediate wake on set_active(true)"
    );
}
