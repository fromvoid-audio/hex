mod console_clock;

use super::{
    runner::{POLL, spawn_with_timeouts, spawn_with_writer, spawn_with_writer_start},
    types::PrerollOrder,
    *,
};
use crate::{
    input_capture::{
        self, InputCapture, InputTake, InputTakeEnd, Shared, Writer,
        take::write_input_take_with_preview,
    },
    sample_recording::{self, End, OutputClock, OutputClockIndex, OutputClockIndexError, Reader},
};
use cpal::StreamInstant;
use hex_engine::ProjectSignal;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{Acquire, Release},
        },
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(crate::test_temp::unique_path("hex-coordinated"))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn mock_input(fail: bool) -> (InputCapture, Receiver<()>) {
    mock_input_at(fail, 0)
}
fn mock_input_at(fail: bool, nanos: u32) -> (InputCapture, Receiver<()>) {
    let (producer, input) = rtrb::RingBuffer::new(input_capture::PACKETS);
    let shared = Arc::new(Shared {
        phase: AtomicU8::new(input_capture::READY),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(input_capture::NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    let state = Arc::clone(&shared);
    let (started, signal) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let mut writer = Writer {
            output: input_capture::WriterOutput::Recording {
                output: producer,
                monitor: None,
            },
            shared: Arc::clone(&state),
            channels: 1,
            sequence: 0,
            previous: None,
        };
        while state.phase.load(Acquire) != input_capture::STARTING && !state.stop.load(Acquire) {
            thread::park();
        }
        if !state.stop.load(Acquire) {
            state.phase.store(input_capture::CAPTURING, Release);
            writer.submit(&[0.25; 64], StreamInstant::new(50, nanos));
            let _ = started.try_send(());
            if fail {
                state.fail(input_capture::DEVICE_FAILED);
            }
            while !state.stop.load(Acquire) {
                thread::park();
            }
        }
        drop(writer);
        state.terminal.store(state.fault.load(Acquire) + 1, Release);
        state.phase.store(input_capture::FINISHED, Release);
    });
    let (_, error) = mpsc::sync_channel(1);
    (
        InputCapture {
            worker: input_capture::CaptureWorker {
                shared,
                handle: worker,
                error,
            },
            id: format!("{}:test-input", cpal::default_host().id())
                .parse()
                .unwrap(),
            config: input_capture::InputConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        },
        signal,
    )
}
#[cfg(any(target_os = "macos", windows))]
fn input_with_preroll() -> (InputCapture, Receiver<()>) {
    let (producer, input) = rtrb::RingBuffer::new(input_capture::PACKETS);
    let shared = Arc::new(Shared {
        phase: AtomicU8::new(input_capture::READY),
        stop: AtomicBool::new(false),
        fault: AtomicU8::new(input_capture::NO_FAULT),
        terminal: AtomicU8::new(0),
        control_wake: crate::WakeSignal::new(),
    });
    let state = Arc::clone(&shared);
    let (started, signal) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let mut writer = Writer {
            output: input_capture::WriterOutput::Recording {
                output: producer,
                monitor: None,
            },
            shared: Arc::clone(&state),
            channels: 1,
            sequence: 0,
            previous: None,
        };
        while state.phase.load(Acquire) != input_capture::STARTING && !state.stop.load(Acquire) {
            thread::park();
        }
        if !state.stop.load(Acquire) {
            state.phase.store(input_capture::CAPTURING, Release);
            writer.submit(&[0.25; 64], StreamInstant::new(50, 0));
            writer.submit(&[0.5; 64], StreamInstant::new(50, 1_333_333));
            let _ = started.try_send(());
            while !state.stop.load(Acquire) {
                thread::park();
            }
        }
        drop(writer);
        state.terminal.store(state.fault.load(Acquire) + 1, Release);
        state.phase.store(input_capture::FINISHED, Release);
    });
    let (_, error) = mpsc::sync_channel(1);
    (
        InputCapture {
            worker: input_capture::CaptureWorker {
                shared,
                handle: worker,
                error,
            },
            id: format!("{}:test-input", cpal::default_host().id())
                .parse()
                .unwrap(),
            config: input_capture::InputConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        },
        signal,
    )
}
fn output() -> (
    sample_recording::Control,
    sample_recording::Callback,
    Reader,
    hex_engine::PreparedTempoMap,
) {
    let (mut control, callback) = sample_recording::channel(48_000);
    let reader = control.start_bound(source()).unwrap();
    let project = hex_project::Project::new(48_000).unwrap();
    let map = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
    (control, callback, reader, map)
}
fn source() -> crate::prepared::AppliedAudioSource {
    crate::prepared::AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        },
        audio_revision: 3,
        output_identity: 4,
    }
}

#[test]
fn preroll_checks_sequence_offsets_timestamps_and_samples() {
    let packet = |sequence, stamp, offset, sample| super::super::Block {
        stamp: StreamInstant::new(50, stamp),
        offset_frames: offset,
        sequence,
        frames: 2,
        pcm: [[sample; 2]; input_capture::FRAMES],
    };
    let mut order = PrerollOrder::default();
    assert!(order.accept(&packet(0, 100, 0, 0.25)));
    assert!(!order.accept(&packet(2, 100, 2, 0.25)));
    assert!(!order.accept(&packet(1, 100, 3, 0.25)));
    assert!(!order.accept(&packet(1, 100, 2, f32::NAN)));
    assert!(order.accept(&packet(1, 100, 2, 0.5)));
    assert!(!order.accept(&packet(2, 99, 0, 0.5)));
    assert!(order.accept(&packet(2, 101, 0, 0.5)));
}
fn emit(
    callback: &mut sample_recording::Callback,
    map: &hex_engine::PreparedTempoMap,
    offset: u32,
    valid: bool,
) -> bool {
    emit_with_latency(callback, map, offset, valid, Some(0))
}
fn emit_with_latency(
    callback: &mut sample_recording::Callback,
    map: &hex_engine::PreparedTempoMap,
    offset: u32,
    valid: bool,
    latency: Option<u32>,
) -> bool {
    callback.begin(64);
    if let Some((layout, stage)) = callback.observation() {
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.1, 0.1]; 64]);
        stage.observe_timing(0, u64::from(offset), 64, map);
        callback.set_output_clock(Some(OutputClock {
            playback: StreamInstant::new(50, 0),
            offset_frames: offset,
            graph_latency_frames: latency,
            origin: crate::sample_recording::OutputClockOrigin::for_backend(
                cpal::default_host().id().name(),
            ),
        }));
        callback.finish(valid);
        true
    } else {
        false
    }
}

#[test]
fn input_waits_for_output_graph_delay_history() {
    let temp = Temp::new();
    let (input, started) = mock_input_at(false, 6_000_000);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut offset = 0;
    while offset < 256 {
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    assert!(started.recv_timeout(Duration::from_millis(15)).is_err());
    while started.try_recv().is_err() {
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    while !job.input_capturing_on_control() {
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    job.stop_on_control();
    let outcome = loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            break outcome;
        }
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    assert!(matches!(outcome, CoordinatedOutcome::Completed { .. }));
}

#[test]
fn gated_input_waits_for_permit_while_output_history_continues() {
    let temp = Temp::new();
    let (input, started) = mock_input_at(false, 6_000_000);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn_with_writer_start(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(500),
        write_input_take_with_preview,
        false,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut offset = 0;
    while offset < 512 {
        if emit(&mut callback, &map, offset, true) {
            offset += 64;
        }
        assert!(started.try_recv().is_err());
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    assert!(!temp.0.exists());
    assert!(!job.input_capturing_on_control());
    job.permit_input_start_on_control();
    wait_started(&mut callback, &map, &started, &mut offset);
    while !job.input_capturing_on_control() {
        if emit(&mut callback, &map, offset, true) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    job.stop_on_control();
    assert!(matches!(
        wait_result(&mut job, &mut callback, &map, &mut offset),
        CoordinatedOutcome::Completed { .. }
    ));
}

#[test]
fn early_permit_still_waits_for_output_latency_history() {
    let temp = Temp::new();
    let (input, started) = mock_input_at(false, 6_000_000);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn_with_writer_start(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(500),
        write_input_take_with_preview,
        false,
    )
    .unwrap();
    job.permit_input_start_on_control();
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut offset = 0;
    while offset < 256 {
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    assert!(started.recv_timeout(Duration::from_millis(15)).is_err());
    while started.try_recv().is_err() {
        if emit_with_latency(&mut callback, &map, offset, true, Some(256)) {
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    job.stop_on_control();
    let _ = wait_result(&mut job, &mut callback, &map, &mut offset);
}

#[test]
fn gated_input_stop_output_failure_and_timeout_do_not_start_capture() {
    for case in 0..3 {
        let temp = Temp::new();
        let (input, started) = mock_input(false);
        let (_control, mut callback, reader, map) = output();
        let mut job = spawn_with_writer_start(
            input,
            reader,
            temp.0.clone(),
            Duration::from_millis(60),
            Duration::from_millis(100),
            write_input_take_with_preview,
            false,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut offset = 0;
        while !emit(&mut callback, &map, offset, true) {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        offset += 64;
        match case {
            0 => job.stop_on_control(),
            1 => callback.end(End::OutputFailed),
            _ => {}
        }
        let reason = failed(wait_result(&mut job, &mut callback, &map, &mut offset)).0;
        match case {
            0 => assert!(matches!(reason, CoordinatedFailure::CancelledBeforeInput)),
            1 => assert!(matches!(
                reason,
                CoordinatedFailure::OutputStopped(End::OutputFailed)
            )),
            _ => assert!(matches!(reason, CoordinatedFailure::MonitorPrepareTimeout)),
        }
        assert!(started.try_recv().is_err());
        assert!(!temp.0.exists());
    }
}

#[test]
fn input_does_not_start_when_graph_latency_is_unknown() {
    let temp = Temp::new();
    let (input, started) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let deadline = Instant::now() + Duration::from_millis(500);
    while !emit_with_latency(&mut callback, &map, 0, true, None) {
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    let result = loop {
        if let Some(result) = job.try_result_on_control().unwrap() {
            break result;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    assert!(matches!(
        failed(result).0,
        CoordinatedFailure::OutputLatencyUnavailable
    ));
    assert!(started.try_recv().is_err());
    assert!(!temp.0.exists());
}
fn wait_started(
    callback: &mut sample_recording::Callback,
    map: &hex_engine::PreparedTempoMap,
    started: &Receiver<()>,
    offset: &mut u32,
) {
    let deadline = Instant::now() + Duration::from_millis(700);
    loop {
        if started.try_recv().is_ok() {
            return;
        }
        if emit(callback, map, *offset, true) {
            *offset += 64;
        }
        assert!(Instant::now() < deadline, "input did not start");
        thread::sleep(POLL);
    }
}
fn wait_result(
    job: &mut CoordinatedJob,
    callback: &mut sample_recording::Callback,
    map: &hex_engine::PreparedTempoMap,
    offset: &mut u32,
) -> CoordinatedOutcome {
    let deadline = Instant::now() + Duration::from_millis(700);
    loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            return outcome;
        }
        if emit(callback, map, *offset, true) {
            *offset += 64;
        }
        assert!(Instant::now() < deadline, "coordinator did not finish");
        thread::sleep(POLL);
    }
}
fn spawn(input: InputCapture, reader: Reader, path: &Path) -> CoordinatedJob {
    spawn_with_timeouts(
        input,
        reader,
        path.to_owned(),
        Duration::from_millis(500),
        Duration::from_millis(500),
    )
    .unwrap()
}

fn failed(outcome: CoordinatedOutcome) -> (CoordinatedFailure, Option<InputTake>) {
    match outcome {
        CoordinatedOutcome::Failed { reason, input, .. } => (reason, input),
        CoordinatedOutcome::Completed { .. } => panic!("unexpected successful recording"),
    }
}

#[test]
fn arrangement_candidate_refuses_mixed_clock_and_interruption_without_touching_take() {
    let temp = Temp::new();
    std::fs::write(&temp.0, b"original take").unwrap();
    let project = hex_project::Project::new(48_000).unwrap();
    let map = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
    let (mut control, _callback) = sample_recording::channel(48_000);
    let reader = control.start_bound(source()).unwrap();
    let mut index = OutputClockIndex::new(&reader);
    let tempo = map.capture_tempo(0).unwrap().0;
    for (offset, origin) in [
        (0, sample_recording::OutputClockOrigin::CoreAudioHostTime),
        (64, sample_recording::OutputClockOrigin::Unknown),
    ] {
        index
            .test_push(
                64,
                &[sample_recording::TimingSpan {
                    take_start: 0,
                    take_end: 64,
                    timeline_start: u64::from(offset),
                    tempo,
                }],
                OutputClock {
                    playback: StreamInstant::new(50, 0),
                    offset_frames: offset,
                    graph_latency_frames: Some(0),
                    origin,
                },
            )
            .unwrap();
    }
    index.test_finish(End::Stopped);
    let take = InputTake {
        path: temp.0.clone(),
        input_device: format!("{}:test-input", cpal::default_host().id())
            .parse()
            .unwrap(),
        input_config: input_capture::InputConfig {
            sample_rate: 48_000,
            channels: 1,
        },
        sample_rate: 48_000,
        frames: 64,
        preroll_frames: 0,
        timing: vec![input_capture::InputTiming {
            take_start: 0,
            frames: 64,
            captured_at: StreamInstant::new(50, 0),
            offset_frames: 0,
        }]
        .into(),
        end: InputTakeEnd::Stopped,
        open_error: None,
    };
    let mut outcome = CoordinatedOutcome::Completed {
        path: temp.0.clone(),
        input: take,
        output: index,
    };
    assert!(matches!(
        outcome.arrangement_take(source()),
        Err(ArrangementTakeError::UnsupportedClock)
    ));
    // A console take stands on its own frames, without a common clock.
    assert_eq!(outcome.console_take(source()).unwrap(), temp.0.as_path());
    if let CoordinatedOutcome::Completed { input, .. } = &mut outcome {
        input.timing.last_mut().unwrap().frames = 63;
    }
    assert!(matches!(
        outcome.console_take(source()),
        Err(ArrangementTakeError::Alignment(
            input_capture::TakeAlignmentError::InvalidInput
        ))
    ));
    if let CoordinatedOutcome::Completed { input, .. } = &mut outcome {
        input.input_config.sample_rate = 44_100;
    }
    assert!(matches!(
        outcome.arrangement_take(source()),
        Err(ArrangementTakeError::InconsistentInput)
    ));
    let failed = CoordinatedOutcome::Failed {
        path: temp.0.clone(),
        input: None,
        reason: CoordinatedFailure::CancelledBeforeInput,
    };
    assert!(matches!(
        failed.arrangement_take(source()),
        Err(ArrangementTakeError::Interrupted)
    ));
    assert_eq!(std::fs::read(&temp.0).unwrap(), b"original take");
}

#[test]
fn captures_both_owners_and_returns_a_complete_clock_candidate() {
    let temp = Temp::new();
    let (input, started) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let mut offset = 0;
    wait_started(&mut callback, &map, &started, &mut offset);
    let ready_deadline = Instant::now() + Duration::from_millis(500);
    while !job.input_capturing_on_control() {
        if emit(&mut callback, &map, offset, true) {
            offset += 64;
        }
        assert!(Instant::now() < ready_deadline);
        thread::sleep(POLL);
    }
    job.stop_on_control();
    let result = wait_result(&mut job, &mut callback, &map, &mut offset);
    #[cfg(any(target_os = "macos", windows))]
    {
        let placement = result.arrangement_take(source()).unwrap();
        assert_eq!(
            (placement.path, placement.timeline_start, placement.frames),
            (temp.0.as_path(), 0, 64)
        );
        let other = crate::prepared::AppliedAudioSource {
            audio_revision: source().audio_revision + 1,
            ..source()
        };
        assert!(matches!(
            result.arrangement_take(other),
            Err(ArrangementTakeError::SourceChanged)
        ));
    }
    let (take, output) = match result {
        CoordinatedOutcome::Completed { input, output, .. } => (input, output),
        CoordinatedOutcome::Failed { reason, .. } => panic!("unexpected failure: {reason}"),
    };
    assert_eq!(take.frames, 64);
    assert_eq!(
        take.input_device.to_string(),
        format!("{}:test-input", cpal::default_host().id())
    );
    assert_eq!(
        take.input_config,
        input_capture::InputConfig {
            sample_rate: 48_000,
            channels: 1
        }
    );
    assert_eq!(output.source_binding(), Some(source()));
    assert!(matches!(take.end, InputTakeEnd::Stopped));
    assert_eq!(output.completion().unwrap(), Some(End::Stopped));
    let placement =
        input_capture::align_audible_take(input_capture::SharedClock, &take, &output).unwrap();
    assert_eq!((placement.timeline_start, placement.frames), (0, 64));
    assert!(std::fs::metadata(&temp.0).unwrap().len() > 44);
    let mut wav = hex_media::WavFrameReader::open(
        &temp.0,
        hex_media::WavReaderLimits::new(4_096, 64, 32, 64),
    )
    .unwrap();
    assert_eq!(wav.read_frames(0, 64).unwrap(), vec![[0.25, 0.25]; 64]);
}

#[test]
#[cfg(any(target_os = "macos", windows))]
fn output_lead_input_preroll_yields_alignable_recorded_samples() {
    // The physical callback straddles the first audible frame. The 16
    // valid samples at its end must precede the next full callback.
    assert_retained_input(1_000_000, 48, 16, false);
    assert_retained_input(1_333_333, 64, 0, false);
}

#[test]
#[cfg(any(target_os = "macos", windows))]
fn a_prepared_input_carries_the_first_strike_across_output_start() {
    assert_retained_input(1_000_000, 48, 16, true);
    assert_retained_input(1_333_333, 64, 0, true);
}

#[cfg(any(target_os = "macos", windows))]
fn assert_retained_input(playback_ns: u32, skipped: u64, retained: u64, prepared: bool) {
    let temp = Temp::new();
    let (mut input, started) = input_with_preroll();
    if prepared {
        assert!(input.start_on_control());
        started.recv_timeout(Duration::from_millis(500)).unwrap();
        input.prefetched = Some(input.read_block().unwrap().unwrap());
        assert!(!temp.0.exists());
    }
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let deadline = Instant::now() + Duration::from_millis(700);
    let mut offset = 0;
    let mut input_started = prepared;
    let low = if retained == 0 { 0.5 } else { 0.25 };
    let mut first_confirmed = false;
    let display = loop {
        // Only publish the second output window after observing the first.
        // A 64-frame preview can be complete for the available output clock
        // while 16 more written input frames still await their timeline.
        if offset == 0 || (first_confirmed && offset == 64) {
            callback.begin(64);
            if let Some((layout, stage)) = callback.observation() {
                stage.observe(layout, ProjectSignal::Master, 0, &[[0.1, 0.1]; 64]);
                stage.observe_timing(0, u64::from(offset), 64, &map);
                callback.set_output_clock(Some(OutputClock {
                    playback: StreamInstant::new(50, playback_ns),
                    offset_frames: offset,
                    graph_latency_frames: Some(0),
                    origin: sample_recording::OutputClockOrigin::for_backend(
                        cpal::default_host().id().name(),
                    ),
                }));
                callback.finish(true);
                offset += 64;
            }
        }
        if started.try_recv().is_ok() {
            input_started = true;
        }
        if input_started
            && job.input_capturing_on_control()
            && let Some(display) = job.waveform().filter(|wave| wave.frames() >= 64)
        {
            if !first_confirmed {
                assert_eq!(display.frames(), 64);
                assert_eq!(display.timeline_start(), Some(0));
                assert_eq!(display.extrema(0..64), Some([low, 0.5]));
                first_confirmed = true;
            }
            if display.frames() >= 64 + retained {
                break display;
            }
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    assert_eq!(display.frames(), 64 + retained);
    assert_eq!(display.extrema(0..retained + 64), Some([low, 0.5]));
    // Keep the same timestamp origin while the coordinator finishes.
    assert!(
        std::fs::metadata(&temp.0).unwrap().len() >= 44,
        "ready only after the WAV header exists"
    );
    job.stop_on_control();
    let result = loop {
        if let Some(result) = job.try_result_on_control().unwrap() {
            break result;
        }
        callback.begin(64);
        if let Some((layout, stage)) = callback.observation() {
            stage.observe(layout, ProjectSignal::Master, 0, &[[0.1, 0.1]; 64]);
            stage.observe_timing(0, u64::from(offset), 64, &map);
            callback.set_output_clock(Some(OutputClock {
                playback: StreamInstant::new(50, playback_ns),
                offset_frames: offset,
                graph_latency_frames: Some(0),
                origin: sample_recording::OutputClockOrigin::for_backend(
                    cpal::default_host().id().name(),
                ),
            }));
            callback.finish(true);
            offset += 64;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    let take = result.arrangement_take(source()).unwrap();
    assert_eq!((take.timeline_start, take.frames), (0, 64 + retained));
    assert_eq!(take.preroll_frames, skipped);
    assert_eq!(
        (display.timeline_start(), display.frames()),
        (Some(take.timeline_start), take.frames)
    );
    let mut wav = hex_media::WavFrameReader::open(
        take.path,
        hex_media::WavReaderLimits::new(4_096, 128, 32, 128),
    )
    .unwrap();
    if retained != 0 {
        assert_eq!(wav.read_frames(0, 16).unwrap(), vec![[0.25, 0.25]; 16]);
    }
    assert_eq!(wav.read_frames(retained, 64).unwrap(), vec![[0.5, 0.5]; 64]);
}

#[test]
fn unbound_output_is_refused_before_starting_input_or_creating_file() {
    let temp = Temp::new();
    let (input, started) = mock_input(false);
    let (mut control, _callback) = sample_recording::channel(48_000);
    let reader = control.start(1, &[], true).unwrap();
    let error = match spawn_coordinated_take(input, reader, temp.0.clone()) {
        Ok(_) => panic!("unbound output was accepted"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(started.try_recv().is_err());
    assert!(!temp.0.exists());
}

#[test]
fn early_stop_cancels_before_creating_a_take() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    job.stop_on_control();
    let mut offset = 0;
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::CancelledBeforeInput)
    ));
    assert!(!temp.0.exists());
}

#[test]
fn stop_while_writer_is_preparing_is_not_a_completed_take() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let (entered, writer_entered) = mpsc::sync_channel(1);
    let writer_done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&writer_done);
    let mut job = spawn_with_writer(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(200),
        move |input, _, _| {
            entered.send(()).unwrap();
            while !input.worker.shared.stop.load(Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            drop(input);
            done_flag.store(true, Release);
            Err(io::Error::other("preparation cancelled"))
        },
    )
    .unwrap();
    let mut offset = 0;
    wait_started(&mut callback, &map, &writer_entered, &mut offset);
    assert!(!job.input_capturing_on_control());
    job.stop_on_control();
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(writer_done.load(Acquire));
    assert!(matches!(
        failed(outcome).0,
        CoordinatedFailure::CancelledBeforeInput
    ));
}

#[test]
fn input_failure_and_existing_file_are_explicit() {
    let temp = Temp::new();
    let (input, started) = mock_input(true);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let mut offset = 0;
    wait_started(&mut callback, &map, &started, &mut offset);
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    let (reason, input) = failed(outcome);
    assert!(matches!(reason, CoordinatedFailure::InputInterrupted));
    assert!(matches!(
        input.unwrap().end,
        InputTakeEnd::Capture(input_capture::InputEnd::DeviceFailed)
    ));
    drop(job);
    let existing = Temp::new();
    std::fs::write(&existing.0, b"existing").unwrap();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &existing.0);
    let mut offset = 0;
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::InputWrite(_))
    ));
    assert_eq!(std::fs::read(&existing.0).unwrap(), b"existing");
}

#[test]
fn output_failure_stops_input_and_is_not_success() {
    let temp = Temp::new();
    let (input, started) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let mut offset = 0;
    wait_started(&mut callback, &map, &started, &mut offset);
    assert!(emit(&mut callback, &map, offset, false));
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::OutputStopped(End::OutputFailed))
    ));
}

#[test]
fn output_preparation_and_shutdown_timeouts_are_explicit() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, _callback, reader, _map) = output();
    let mut job = spawn_with_timeouts(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(20),
        Duration::from_millis(100),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_millis(500);
    let outcome = loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            break outcome;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::OutputPrepareTimeout)
    ));
    assert!(!temp.0.exists());

    let temp = Temp::new();
    let (input, started) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn_with_timeouts(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(25),
    )
    .unwrap();
    let mut offset = 0;
    wait_started(&mut callback, &map, &started, &mut offset);
    let deadline = Instant::now() + Duration::from_millis(500);
    while !job.input_capturing_on_control() {
        emit(&mut callback, &map, offset, true);
        offset += 64;
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    job.stop_on_control();
    // Deliberately stop invoking the output callback; it cannot acknowledge
    // Stop, but control must get an explicit timeout and retained input.
    let deadline = Instant::now() + Duration::from_millis(500);
    let outcome = loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            break outcome;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    let (reason, input) = failed(outcome);
    assert!(matches!(reason, CoordinatedFailure::OutputStopTimeout));
    assert_eq!(input.unwrap().frames, 64);
}

#[test]
fn missing_output_clock_and_mismatched_rates_are_refused() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn(input, reader, &temp.0);
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        callback.begin(64);
        if let Some((layout, stage)) = callback.observation() {
            stage.observe(layout, ProjectSignal::Master, 0, &[[0.1, 0.1]; 64]);
            stage.observe_timing(0, 0, 64, &map);
            callback.finish(true); // no native clock
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    let outcome = loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            break outcome;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::OutputIndex(
            OutputClockIndexError::MissingClock
        ))
    ));
    assert!(!temp.0.exists());

    let (input, _) = mock_input(false);
    let (mut control, _callback) = sample_recording::channel(44_100);
    let reader = control.start(1, &[], true).unwrap();
    let error = match spawn_coordinated_take(input, reader, temp.0.clone()) {
        Ok(_) => panic!("mismatched rates were accepted"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn an_already_started_output_reader_is_refused() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    assert!(reader.ready());
    let mut job = spawn(input, reader, &temp.0);
    let mut offset = 0;
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::OutputNotReady)
    ));
    assert!(!temp.0.exists());
}

#[test]
fn input_open_failure_is_reported_even_before_output_timing_arrives() {
    let temp = Temp::new();
    let (mut input, _) = mock_input(false);
    let state = Arc::clone(&input.worker.shared);
    let worker = input.worker.handle.thread().clone();
    let (error_sender, error_receiver) = mpsc::sync_channel(1);
    input.worker.error = error_receiver;
    let (_control, _callback, reader, _map) = output();
    let mut job = spawn(input, reader, &temp.0);
    error_sender
        .try_send("microphone unavailable".into())
        .unwrap();
    state.fail(input_capture::OPEN_FAILED);
    worker.unpark();
    let deadline = Instant::now() + Duration::from_millis(500);
    let outcome = loop {
        if let Some(outcome) = job.try_result_on_control().unwrap() {
            break outcome;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    };
    match failed(outcome).0 {
        CoordinatedFailure::InputBeforeStart { reason, detail } => {
            assert_eq!(reason, input_capture::InputEnd::OpenFailed);
            assert_eq!(detail.as_deref(), Some("microphone unavailable"));
        }
        _ => panic!("input open failure was not preserved"),
    }
    assert!(!temp.0.exists());
}

#[test]
fn writer_exit_and_stalled_stop_are_explicit() {
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let mut job = spawn_with_writer(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(100),
        |_, _, _| panic!("simulated writer failure"),
    )
    .unwrap();
    let mut offset = 0;
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::InputWorkerExited)
    ));

    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let (entered, writer_entered) = mpsc::sync_channel(1);
    let (release, wait_release) = mpsc::sync_channel(1);
    let (exited, writer_exited) = mpsc::sync_channel(1);
    let mut job = spawn_with_writer(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(25),
        move |input, _, _| {
            input.recording_ready.as_ref().unwrap().store(1, Release);
            entered.send(()).unwrap();
            wait_release.recv().unwrap();
            drop(input);
            exited.send(()).unwrap();
            Err(io::Error::other("simulated stalled writer"))
        },
    )
    .unwrap();
    let mut offset = 0;
    wait_started(&mut callback, &map, &writer_entered, &mut offset);
    job.stop_on_control();
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        Some(failed(outcome).0),
        Some(CoordinatedFailure::InputStopTimeout)
    ));
    release.send(()).unwrap();
    writer_exited
        .recv_timeout(Duration::from_millis(500))
        .unwrap();
}

#[test]
fn early_output_stop_waits_for_writer_teardown_and_respects_stop_timeout() {
    // 1. Writer takes a moment to flush and release InputCapture after output stops;
    //    coordinate() must not return OutputStopped until the writer has exited.
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let (entered, writer_entered) = mpsc::sync_channel(1);
    let writer_closed = Arc::new(AtomicBool::new(false));
    let closed_in_writer = Arc::clone(&writer_closed);
    let mut job = spawn_with_writer(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(500),
        move |input, _, _| {
            input.recording_ready.as_ref().unwrap().store(1, Release);
            entered.send(()).unwrap();
            // Wait until coordinator asks input to stop, then simulate brief flush.
            while !input.worker.shared.stop.load(Acquire) {
                thread::sleep(POLL);
            }
            thread::sleep(Duration::from_millis(15));
            drop(input);
            closed_in_writer.store(true, Release);
            Err(io::Error::other("aborted"))
        },
    )
    .unwrap();
    let mut offset = 0;
    wait_started(&mut callback, &map, &writer_entered, &mut offset);
    // Stop the output callback directly without stopping the input job first.
    callback.end(End::Stopped);
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(
        writer_closed.load(Acquire),
        "coordinate() returned before writer finished closing and releasing InputCapture"
    );
    assert!(matches!(
        failed(outcome).0,
        CoordinatedFailure::OutputStopped(End::Stopped)
    ));

    // 2. If the writer hangs past timeouts.stop on early abort, report InputStopTimeout.
    let temp = Temp::new();
    let (input, _) = mock_input(false);
    let (_control, mut callback, reader, map) = output();
    let (entered, writer_entered) = mpsc::sync_channel(1);
    let (release, wait_release) = mpsc::sync_channel(1);
    let (exited, writer_exited) = mpsc::sync_channel(1);
    let mut job = spawn_with_writer(
        input,
        reader,
        temp.0.clone(),
        Duration::from_millis(500),
        Duration::from_millis(25),
        move |input, _, _| {
            input.recording_ready.as_ref().unwrap().store(1, Release);
            entered.send(()).unwrap();
            let _ = wait_release.recv();
            drop(input);
            let _ = exited.send(());
            Err(io::Error::other("stalled"))
        },
    )
    .unwrap();
    let mut offset = 0;
    wait_started(&mut callback, &map, &writer_entered, &mut offset);
    callback.end(End::Stopped);
    let outcome = wait_result(&mut job, &mut callback, &map, &mut offset);
    assert!(matches!(
        failed(outcome).0,
        CoordinatedFailure::InputStopTimeout
    ));
    let _ = release.send(());
    writer_exited
        .recv_timeout(Duration::from_millis(500))
        .unwrap();
}

#[test]
fn preview_waits_for_confirmed_coverage_and_restarts_at_each_audible_wrap() {
    use sample_recording::{LiveWaveform, OutputClockOrigin, TimingSpan};
    let (_control, _callback, reader, map) = output();
    let mut index = OutputClockIndex::new(&reader);
    let wave = LiveWaveform::default();
    let origin = OutputClockOrigin::CoreAudioHostTime;
    let (mut writer, mut preview) = preview::Preview::channel(origin);
    let mut clock = OutputClock {
        playback: StreamInstant::new(10, 0),
        offset_frames: 0,
        graph_latency_frames: Some(288),
        origin,
    };
    let span = |take_start, take_end, timeline_start| TimingSpan {
        take_start,
        take_end,
        timeline_start,
        tempo: map.capture_tempo(0).unwrap().0,
    };
    let mut block = input_capture::Block {
        stamp: clock.playback,
        offset_frames: 304,
        sequence: 0,
        frames: 100,
        pcm: [[0.; 2]; input_capture::FRAMES],
    };
    block.pcm[0] = [-1., 1.];
    block.pcm[17] = [-0.5, 0.3];
    block.pcm[99] = [-0.25, 0.6];
    assert!(writer.push(block).is_ok());
    preview.drain(&index, &wave);
    assert!(wave.snapshot().is_none());
    // The first 16 input frames are from the preceding pass. A second
    // wrap follows exactly on the edge of the next output packet.
    index
        .test_push(96, &[span(0, 32, 1_032), span(32, 96, 1_000)], clock)
        .unwrap();
    preview.drain(&index, &wave);
    let first = wave.snapshot().unwrap();
    assert_eq!((first.timeline_start(), first.frames()), (Some(1_000), 64));
    assert_eq!(first.extrema(0..1), Some([0., 0.]));
    assert_eq!(first.extrema(1..2), Some([-0.5, 0.3]));
    assert_eq!(first.extrema(2..64), Some([0., 0.]));
    clock.offset_frames = 96;
    index.test_push(64, &[span(0, 64, 1_000)], clock).unwrap();
    preview.drain(&index, &wave);
    let last = wave.snapshot().unwrap();
    assert_eq!((last.timeline_start(), last.frames()), (Some(1_000), 20));
    assert_eq!(last.extrema(0..19), Some([0., 0.]));
    assert_eq!(last.extrema(19..20), Some([-0.25, 0.6]));
    // Another block can occupy the rest of the same output packet.
    block.offset_frames += block.frames as u32;
    block.frames = 44;
    block.sequence += 1;
    assert!(writer.push(block).is_ok());
    preview.drain(&index, &wave);
    let extended = wave.snapshot().unwrap();
    assert_eq!(extended.frames(), 64);
    assert_eq!(extended.extrema(20..21), Some([-1., 1.]));
    assert_eq!(last.frames(), 20);
}

#[cfg(all(feature = "worker-test-support", any(target_os = "macos", windows)))]
#[test]
fn an_armed_device_keeps_the_punch_while_storage_opens() {
    use crate::input_capture::ArmedInput;
    for monitored in [true, false] {
        let (input, monitor, observer) = crate::input_capture::fixture::monitored_input().unwrap();
        let mut prepared =
            ArmedInput::from_test_input(input, monitored.then_some(monitor)).unwrap();
        let deadline = Instant::now() + Duration::from_millis(900);
        while !prepared.poll().unwrap() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(observer.started());
        let (_control, mut callback, reader, map) = output();
        let root = crate::test_temp::unique_path("hex-armed-input");
        let target = root.clone();
        let (release, wait) = mpsc::sync_channel(1);
        let mut setup = prepared
            .start(reader, move || {
                wait.recv_timeout(Duration::from_secs(1))
                    .map_err(|e| e.to_string())?;
                Ok(target)
            })
            .unwrap();
        // Keep the worker behind a barrier while the first callback arrives.
        let first = emit(&mut callback, &map, 0, true);
        release.send(()).unwrap();
        assert!(first, "the first output packet was lost to file setup");
        let mut take = loop {
            if let Ok(result) = setup.try_recv() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert_eq!(take.monitor.is_some(), monitored);
        if monitored {
            take.job.permit_input_start_on_control();
        }
        let mut offset = 64;
        while offset < 1152 || take.job.waveform().is_none_or(|w| w.frames() != 1024) {
            assert!(emit(&mut callback, &map, offset, true));
            offset += 64;
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        take.job.stop_on_control();
        let finished = wait_result(&mut take.job, &mut callback, &map, &mut offset);
        let audio = finished.arrangement_take(source()).unwrap();
        assert_eq!((audio.timeline_start, audio.frames), (0, 1024));
        assert!(audio.path.starts_with(&root));
        std::fs::remove_file(audio.path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn paired_reader_and_keys_wait_for_one_callback_and_trim_the_count_inside_it() {
    let (mut control, mut callback) = sample_recording::channel(48_000);
    let mut reader = control
        .start_interface(source(), Some(91), Some(74))
        .unwrap();
    // The device may render after MIDI arm or audio admission independently.
    assert!(!callback.release_interface(91));
    assert!(reader.ready());
    callback.begin(64);
    assert!(callback.selection().is_none());
    assert!(!callback.release_interface(90));
    assert!(callback.release_interface(91));
    let project = hex_project::Project::new(48_000).unwrap();
    let map = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
    let mut index = OutputClockIndex::new(&reader);
    for start in [0_u32, 64, 128] {
        callback.begin(64);
        callback.trim_interface_count(u64::from(start));
        let (_, stage) = callback.observation().unwrap();
        stage.observe_timing(0, 1000 + u64::from(start), 64, &map);
        callback.set_output_clock(Some(OutputClock {
            playback: StreamInstant::new(50, 0),
            offset_frames: start,
            graph_latency_frames: Some(0),
            origin: sample_recording::OutputClockOrigin::CoreAudioHostTime,
        }));
        callback.finish(true);
        assert!(index.poll(&mut reader).unwrap().is_none());
    }
    assert_eq!(index.len(), 2);
    let head = index.packet(0).unwrap();
    assert_eq!((head.clock.offset_frames, head.frames), (74, 54));
    assert_eq!(head.timing.first().unwrap().timeline_start, 1074);
    assert_eq!(index.packet(1).unwrap().frames, 64);
}
