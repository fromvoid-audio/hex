//! Monitor-only and monitored-recording unit tests and shared channel fixtures
//! for [`super`].
use super::*;

pub(super) const MONITOR_CONFIG: InputConfig = InputConfig {
    sample_rate: 48_000,
    channels: 1,
};
pub(super) static INPUT_LEASE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn monitor_only_channel(shared: &Arc<Shared>) -> (Writer<cpal::StreamInstant>, InputMonitor) {
    let id = format!("{}:test-monitor", cpal::default_host().id())
        .parse()
        .unwrap();
    let (output, monitor) = InputMonitor::channel(id, MONITOR_CONFIG, shared, true);
    (
        Writer {
            output: WriterOutput::Monitoring(output),
            shared: Arc::clone(shared),
            channels: 1,
            sequence: 0,
            previous: None,
        },
        monitor,
    )
}

#[test]
fn monitor_only_respects_start_stop_and_returns_the_input_lease_after_quiescence() {
    let _exclusive = INPUT_LEASE_TEST.lock().unwrap();
    let lease = Lease::acquire(MONITOR_CONFIG).unwrap();
    let shared = Shared::opening();
    let (writer, mut monitor) = monitor_only_channel(&shared);
    let (mut data, data_terminal) = crate::native_callback_owner::reserve(writer);
    let (mut errors, error_terminal) = crate::native_callback_owner::reserve(Arc::clone(&shared));
    let custody = Custody {
        stream: None,
        data: Some(data_terminal),
        errors: Some(error_terminal),
    };
    let (_, error) = mpsc::sync_channel(1);
    let worker_state = Arc::clone(&shared);
    let handle = thread::spawn(move || {
        while !worker_state.stop.load(Acquire) {
            thread::park();
        }
        finish_worker(custody, Some(lease), &worker_state);
    });
    let capture = MonitorCapture {
        worker: CaptureWorker {
            shared: Arc::clone(&shared),
            handle,
            error,
        },
    };
    let stamp = cpal::StreamInstant::new(10, 512);
    assert!(matches!(
        InputCapture::open_on_control(monitor.id.clone(), MONITOR_CONFIG),
        Err(InputCaptureError::Busy)
    ));
    assert_eq!(capture.phase(), InputPhase::Opening);
    assert!(!capture.start_on_control());
    shared.phase.store(READY, Release);
    data.owner_mut().unwrap().submit(&[0.25], stamp);
    assert!(monitor.try_read().unwrap().is_none());
    assert!(capture.start_on_control());
    assert!(!capture.start_on_control());
    data.owner_mut().unwrap().submit(&[0.75], stamp);
    let packet = monitor.try_read().unwrap().unwrap();
    assert_eq!(
        (packet.captured_at, packet.sequence, packet.offset_frames),
        (stamp, 0, 0)
    );
    assert_eq!(packet.frames(), &[[0.75; 2]]);

    capture.stop_on_control();
    data.owner_mut().unwrap().submit(&[0.5], stamp);
    assert!(monitor.input.is_empty());
    assert!(matches!(
        monitor.try_read(),
        Err(InputMonitorEnd::StopRequested)
    ));
    data.close();
    assert_eq!(capture.phase(), InputPhase::Stopping);
    assert!(matches!(
        Lease::acquire(MONITOR_CONFIG),
        Err(InputCaptureError::Busy)
    ));
    errors.close();
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while capture.phase() != InputPhase::Finished(InputEnd::Stopped) {
        assert!(
            std::time::Instant::now() < deadline,
            "input lease did not return"
        );
        thread::yield_now();
    }
    assert!(Lease::acquire(MONITOR_CONFIG).is_ok());
}

#[test]
fn monitor_only_overrun_and_abandonment_stop_the_writer_without_callback_drops() {
    for abandon in [false, true] {
        let shared = Shared::opening();
        shared.phase.store(CAPTURING, Release);
        let (writer, monitor) = monitor_only_channel(&shared);
        let overrun = Arc::clone(&monitor.overrun);
        let mut monitor = Some(monitor);
        let (mut guard, mut terminal) = crate::native_callback_owner::reserve(writer);
        let block = [0.25; MAX_CALLBACK_FRAMES];
        let final_sample = [0.5];
        let stamp = cpal::StreamInstant::new(10, 0);
        if abandon {
            drop(monitor.take());
            assert!(shared.stop.load(Acquire));
        }
        let mut submit_and_return = || {
            let writer = guard.owner_mut().unwrap();
            writer.submit(&block, stamp);
            writer.submit(&final_sample, stamp);
            guard.close();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut submit_and_return);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        submit_and_return();

        assert!(shared.stop.load(Acquire));
        assert_eq!(shared.fault.load(Acquire), NO_FAULT);
        assert_eq!(overrun.load(Acquire), !abandon);
        if let Some(monitor) = monitor.as_mut() {
            assert!(matches!(monitor.try_read(), Err(InputMonitorEnd::Overrun)));
        }
        assert!(terminal.take().is_some());
    }
}

pub(super) fn channel(channels: usize) -> (Writer<u64>, Consumer<Block<u64>>, Arc<Shared>) {
    let (output, input) = RingBuffer::new(PACKETS);
    let shared = Arc::new(Shared {
        phase: AtomicU8::new(CAPTURING),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    (
        Writer {
            output: WriterOutput::Recording {
                output,
                monitor: None,
            },
            shared: Arc::clone(&shared),
            channels,
            sequence: 0,
            previous: None,
        },
        input,
        shared,
    )
}

pub(super) fn monitored_channel(
    channels: usize,
) -> (
    Writer<cpal::StreamInstant>,
    Consumer<Block<cpal::StreamInstant>>,
    InputMonitor,
    Arc<Shared>,
) {
    let (output, recording) = RingBuffer::new(PACKETS);
    let shared = Arc::new(Shared {
        phase: AtomicU8::new(CAPTURING),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    let id = format!("{}:test-input", cpal::default_host().id())
        .parse()
        .unwrap();
    let config = InputConfig {
        sample_rate: 48_000,
        channels: channels as u16,
    };
    let (monitor_writer, monitor) = InputMonitor::channel(id, config, &shared, false);
    let writer = Writer {
        output: WriterOutput::Recording {
            output,
            monitor: Some(monitor_writer),
        },
        shared: Arc::clone(&shared),
        channels,
        sequence: 0,
        previous: None,
    };
    (writer, recording, monitor, shared)
}

#[test]
fn monitor_and_recording_receive_identical_mono_and_stereo_packets() {
    for channels in [1, 2] {
        let (mut writer, mut recording, mut monitor, shared) = monitored_channel(channels);
        assert_eq!(
            monitor.source().0.to_string(),
            format!("{}:test-input", cpal::default_host().id())
        );
        assert_eq!(
            monitor.source().1,
            InputConfig {
                sample_rate: 48_000,
                channels: channels as u16
            }
        );
        let samples: Vec<f32> = (0..(FRAMES + 7) * channels)
            .map(|n| n as f32 / 1024.0)
            .collect();
        let stamp = cpal::StreamInstant::new(2, 123);
        writer.submit(&samples, stamp);
        for sequence in 0..2 {
            let recorded = read(&mut recording, &shared).unwrap().unwrap();
            let live = monitor.try_read().unwrap().unwrap();
            assert_eq!(live.captured_at, recorded.stamp);
            assert_eq!(live.offset_frames, recorded.offset_frames);
            assert_eq!(live.sequence, sequence);
            assert_eq!(live.sequence, recorded.sequence);
            assert_eq!(live.frames(), &recorded.pcm[..recorded.frames]);
        }
        assert!(monitor.try_read().unwrap().is_none());
        assert_eq!(shared.fault.load(Acquire), NO_FAULT);
    }
}

#[test]
fn monitor_overrun_or_abandonment_never_interrupts_recording() {
    let (mut writer, mut recording, mut monitor, shared) = monitored_channel(1);
    let samples = [0.25; FRAMES];
    let stamp = cpal::StreamInstant::new(3, 0);
    for sequence in 0..=PACKETS {
        writer.submit(&samples, stamp);
        let packet = read(&mut recording, &shared).unwrap().unwrap();
        assert_eq!(packet.sequence, sequence as u64);
        assert!(
            packet.pcm[..packet.frames]
                .iter()
                .all(|frame| *frame == [0.25, 0.25])
        );
    }
    assert!(matches!(monitor.try_read(), Err(InputMonitorEnd::Overrun)));
    assert!(matches!(monitor.try_read(), Err(InputMonitorEnd::Overrun)));
    drop(monitor); // control-side release while capture continues
    writer.submit(&samples, stamp);
    assert_eq!(
        read(&mut recording, &shared).unwrap().unwrap().sequence,
        (PACKETS + 1) as u64
    );
    assert_eq!(shared.fault.load(Acquire), NO_FAULT);
    shared.stop.store(true, Release);
    writer.submit(&samples, stamp);
    assert!(read(&mut recording, &shared).unwrap().is_none());
}

#[test]
fn abandoned_monitor_before_overrun_does_not_stop_or_change_recording() {
    let (mut writer, mut recording, monitor, shared) = monitored_channel(1);
    drop(monitor);
    let stamp = cpal::StreamInstant::new(4, 0);
    for sequence in 0..(PACKETS + 2) {
        writer.submit(&[0.5; FRAMES], stamp);
        assert_eq!(
            read(&mut recording, &shared).unwrap().unwrap().sequence,
            sequence as u64
        );
    }
    assert_eq!(shared.fault.load(Acquire), NO_FAULT);
}

#[test]
fn monitor_refuses_buffered_pcm_after_stop_or_input_failure() {
    for failure in [None, Some(DEVICE_FAILED)] {
        let (mut writer, mut recording, mut monitor, shared) = monitored_channel(1);
        writer.submit(&[0.5; FRAMES], cpal::StreamInstant::new(4, 0));
        if let Some(fault) = failure {
            shared.fail(fault);
            assert!(matches!(
                monitor.try_read(),
                Err(InputMonitorEnd::InputFailure(InputEnd::DeviceFailed))
            ));
        } else {
            shared.stop.store(true, Release);
            assert!(matches!(
                monitor.try_read(),
                Err(InputMonitorEnd::StopRequested)
            ));
        }
        assert_eq!(
            read(&mut recording, &shared).unwrap().unwrap().pcm[0],
            [0.5, 0.5]
        );
    }
}

#[test]
fn monitor_overrun_remains_visible_after_stop() {
    let (mut writer, mut recording, mut monitor, shared) = monitored_channel(1);
    let stamp = cpal::StreamInstant::new(4, 0);
    for _ in 0..=PACKETS {
        writer.submit(&[0.5; FRAMES], stamp);
        assert!(read(&mut recording, &shared).unwrap().is_some());
    }
    shared.stop.store(true, Release);
    assert!(matches!(monitor.try_read(), Err(InputMonitorEnd::Overrun)));
}

#[cfg(feature = "allocation-probe")]
#[test]
fn callback_guard_returns_monitor_custody_without_freeing_it() {
    let (mut writer, _recording, monitor, _shared) = monitored_channel(1);
    writer.submit(&[0.25; FRAMES], cpal::StreamInstant::new(4, 0));
    let (mut guard, mut terminal) = crate::native_callback_owner::reserve(monitor);
    let measured = allocation_counter::measure(|| {
        assert!(guard.owner_mut().unwrap().try_read().unwrap().is_some());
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
    let endpoint = terminal.take().unwrap();
    drop(endpoint); // control after callback guard returned
}

#[cfg(feature = "allocation-probe")]
#[test]
fn monitored_capture_and_overrun_allocate_and_free_nothing_on_callback() {
    let (mut writer, mut recording, mut monitor, shared) = monitored_channel(1);
    let stamp = cpal::StreamInstant::new(5, 0);
    let input = [0.125; FRAMES];
    let measured = allocation_counter::measure(|| {
        writer.submit(&input, stamp);
        assert!(read(&mut recording, &shared).unwrap().is_some());
        assert!(monitor.try_read().unwrap().is_some());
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
    for _ in 0..PACKETS {
        writer.submit(&input, stamp);
        assert!(read(&mut recording, &shared).unwrap().is_some());
    }
    let measured = allocation_counter::measure(|| {
        writer.submit(&input, stamp);
        assert!(read(&mut recording, &shared).unwrap().is_some());
        assert!(matches!(monitor.try_read(), Err(InputMonitorEnd::Overrun)));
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
    assert_eq!(shared.fault.load(Acquire), NO_FAULT);
}

#[test]
fn writer_reserve_keeps_mono_and_stereo_separate_from_monitor_pressure() {
    for (rate, channels) in [(44_100, 1), (48_000, 2), (96_000, 2)] {
        for quantum in [32, 64, 128, 256] {
            let (mut writer, _, shared) = channel(channels);
            let (output, mut input) = recording_queue(rate);
            writer.output = WriterOutput::Recording {
                output,
                monitor: None,
            };
            let limit = input.buffer().capacity();
            assert!(limit * quantum >= (rate as usize).div_ceil(4));
            for i in 0..=limit {
                writer.submit(
                    &[i as f32 / 2048.; FRAMES * 2][..quantum * channels],
                    i as u64,
                );
            }
            assert_eq!(shared.fault.load(Acquire), BACKPRESSURE);
            for i in 0..limit {
                let packet = input.pop().unwrap();
                assert_eq!((packet.sequence, packet.frames), (i as u64, quantum));
                assert!(
                    packet.pcm[..quantum]
                        .iter()
                        .all(|v| *v == [i as f32 / 2048.; 2])
                );
            }
            assert!(input.is_empty());
            assert_eq!(writer.sequence, limit as u64);
        }
    }
}

#[test]
fn the_requested_stereo_pair_from_a_wide_stream_keeps_both_channels() {
    let (mut writer, _, shared) = channel(8);
    let (output, mut input) = recording_queue(48_000);
    writer.output = WriterOutput::Pairs(Box::new([writer::PairWriter {
        pair: 3,
        output,
        monitor: None,
    }]));
    let mut samples = Vec::new();
    for frame in 0..FRAMES + 7 {
        for channel in 0..8 {
            samples.push((frame * 8 + channel) as f32 / 4096.);
        }
    }
    let submit = || writer.submit(&samples, 73);
    #[cfg(feature = "allocation-probe")]
    assert_eq!(allocation_counter::measure(submit), Default::default());
    #[cfg(not(feature = "allocation-probe"))]
    {
        let mut submit = submit;
        submit();
    }
    assert_eq!(shared.fault.load(Acquire), NO_FAULT);
    for part in 0..2 {
        let block = input.pop().unwrap();
        assert_eq!(
            (block.stamp, block.sequence, block.offset_frames),
            (73, part, part as u32 * FRAMES as u32)
        );
        assert_eq!(block.frames, if part == 0 { FRAMES } else { 7 });
        for i in 0..block.frames {
            let at = (part as usize * FRAMES + i) * 8;
            assert_eq!(
                block.pcm[i],
                [samples[at + 6], samples[at + 7]],
                "requested pair 4"
            );
        }
    }
}
