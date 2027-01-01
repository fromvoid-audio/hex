//! Test-only synthetic input; no CPAL device is opened.
use super::pairs::valid_layout;
use super::*;

/// Observes whether the synthetic input worker accepted a start request.
pub struct InputObserver {
    started: Arc<AtomicBool>,
    capture_frame: Arc<std::sync::atomic::AtomicU32>,
}
impl InputObserver {
    pub fn started(&self) -> bool {
        self.started.load(Acquire)
    }
    /// Set the synthetic shared-clock capture instant before granting start.
    pub fn set_capture_frame(&self, frame: u32) -> bool {
        if self.started() {
            return false;
        }
        self.capture_frame.store(frame, Release);
        true
    }
}

/// Create one finite mono input and its independent monitor. The fixed input
/// timestamp is selected against `HeadlessBackend::render_recording_fixture`.
pub fn monitored_input() -> Result<(InputCapture, InputMonitor, InputObserver), InputCaptureError> {
    let id: InputDeviceId = format!("{}:fixture-input", cpal::default_host().id())
        .parse()
        .map_err(|_| InputCaptureError::InvalidConfiguration)?;
    let config = InputConfig {
        sample_rate: 48_000,
        channels: 1,
    };
    let (output, input) = recording_queue(config.sample_rate);
    let shared = Shared::opening();
    let (monitor_writer, monitor) = InputMonitor::channel(id.clone(), config, &shared, false);
    let (worker, observer) = fixture_worker(
        shared,
        WriterOutput::Recording {
            output,
            monitor: Some(monitor_writer),
        },
        1,
    )?;
    Ok((
        InputCapture {
            worker,
            id,
            config,
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        },
        monitor,
        observer,
    ))
}

/// A synthetic monitor-only device with the same feed and control lifecycle.
pub fn monitor_only_input()
-> Result<(MonitorCapture, InputMonitor, InputObserver), InputCaptureError> {
    let id: InputDeviceId = format!("{}:fixture-monitor", cpal::default_host().id())
        .parse()
        .map_err(|_| InputCaptureError::InvalidConfiguration)?;
    let config = InputConfig {
        sample_rate: 48_000,
        channels: 1,
    };
    let shared = Shared::opening();
    let (writer, monitor) = InputMonitor::channel(id, config, &shared, true);
    let (worker, observer) = fixture_worker(shared, WriterOutput::Monitoring(writer), 1)?;
    Ok((MonitorCapture { worker }, monitor, observer))
}

fn fixture_worker(
    shared: Arc<Shared>,
    output: WriterOutput<cpal::StreamInstant>,
    channels: usize,
) -> Result<(CaptureWorker, InputObserver), InputCaptureError> {
    shared.phase.store(READY, Release);
    shared.notify_control();
    let started = Arc::new(AtomicBool::new(false));
    let worker_started = Arc::clone(&started);
    let capture_frame = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let worker_capture_frame = Arc::clone(&capture_frame);
    let worker_state = Arc::clone(&shared);
    let handle = thread::Builder::new()
        .name("hex-fixture-input".into())
        .spawn(move || {
            let mut writer = Writer {
                output,
                shared: Arc::clone(&worker_state),
                channels,
                sequence: 0,
                previous: None,
            };
            while worker_state.phase.load(Acquire) != STARTING && !worker_state.stop.load(Acquire) {
                thread::park();
            }
            if !worker_state.stop.load(Acquire) {
                worker_state.phase.store(CAPTURING, Release);
                worker_state.notify_control();
                worker_started.store(true, Release);
                let nanos = u64::from(worker_capture_frame.load(Acquire)) * 1_000_000_000 / 48_000;
                let stamp = cpal::StreamInstant::new(
                    50 + (nanos / 1_000_000_000),
                    (nanos % 1_000_000_000) as u32,
                );
                if channels == 1 {
                    writer.submit(&[0.25; 1024], stamp)
                } else {
                    let data: Vec<_> = (0..MAX_CALLBACK_FRAMES * channels)
                        .map(|i| (1 + i % channels) as f32 / 16.)
                        .collect();
                    writer.submit(&data, stamp)
                }
                while !worker_state.stop.load(Acquire) {
                    thread::park_timeout(Duration::from_millis(5));
                }
            }
            drop(writer);
            worker_state
                .terminal
                .store(worker_state.fault.load(Acquire) + 1, Release);
            worker_state.phase.store(FINISHED, Release);
            worker_state.notify_control();
        })
        .map_err(InputCaptureError::Spawn)?;
    let (_, error) = mpsc::sync_channel(1);
    Ok((
        CaptureWorker {
            shared,
            handle,
            error,
        },
        InputObserver {
            started,
            capture_frame,
        },
    ))
}

/// Prepare the same ready gate, demultiplexer and monitor feeds as an
/// interface, with one identified value per channel and a shared test clock.
pub fn monitored_scene_input(
    pairs: &[(u16, bool)],
) -> Result<(SceneInputSetup, InputObserver), InputCaptureError> {
    let config = InputConfig {
        channels: 8,
        sample_rate: 48_000,
    };
    let indices: Vec<_> = pairs.iter().map(|p| p.0).collect();
    if !valid_layout(config, &indices) {
        return Err(InputCaptureError::InvalidConfiguration);
    }
    let id = format!("{}:fixture-scene", cpal::default_host().id())
        .parse()
        .map_err(|_| InputCaptureError::InvalidConfiguration)?;
    let mut observer = None;
    let (input, feeds) = PairCapture::prepare(
        id,
        config,
        &indices,
        pairs.iter().any(|p| p.1),
        |shared, output| {
            let (worker, watch) = fixture_worker(shared, output, 8)?;
            observer = Some(watch);
            Ok(worker)
        },
    )?;
    let input = PreparedSceneInput::prepare(input, feeds, pairs)
        .map_err(|_| InputCaptureError::InvalidConfiguration)?;
    Ok((
        SceneInputSetup::prepared(input),
        observer.ok_or(InputCaptureError::InvalidConfiguration)?,
    ))
}

#[cfg(test)]
#[test]
fn ready_scene_offers_only_selected_pair_monitors_and_starts_once() {
    let (mut setup, observer) =
        monitored_scene_input(&[(3, true), (0, false), (2, true), (1, false)]).unwrap();
    let PreparedSceneInput {
        mut input,
        mut monitors,
    } = setup.try_recv().unwrap().unwrap();
    assert!(!observer.started());
    assert_eq!(input.phase(), InputPhase::Ready);
    assert_eq!(
        monitors.iter().map(Option::is_some).collect::<Vec<_>>(),
        [true, false, true, false]
    );
    assert!(input.start_on_control());
    assert!(!input.start_on_control());
    let deadline = std::time::Instant::now() + Duration::from_millis(750);
    let mut blocks = 0;
    while blocks < 32 {
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic interface did not produce all packets"
        );
        let Some(packets) = input.try_read_on_control().unwrap() else {
            thread::yield_now();
            continue;
        };
        assert_eq!(packets.len(), 4);
        for (packet, first) in packets.iter().zip([7, 1, 5, 3]) {
            assert_eq!(
                packet.frames()[0],
                [first as f32 / 16., (first + 1) as f32 / 16.]
            );
            assert_eq!(packet.sequence, blocks);
            assert_eq!(packet.captured_at, packets[0].captured_at);
        }
        blocks += 1;
    }
    for (index, left) in [(0, 7.), (2, 5.)] {
        let mut out = [[0.; 2]; 64];
        assert_eq!(
            monitors[index].as_mut().unwrap().read_block(&mut out),
            Ok(MonitorBlock::Ready)
        );
        assert_eq!(out, [[left / 16., (left + 1.) / 16.]; 64]);
    }
    assert!(observer.started());
    input.stop_on_control();
    while !matches!(input.phase(), InputPhase::Finished(InputEnd::Stopped)) {
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic input failed to stop"
        );
        thread::yield_now();
    }
}
