//! Simulated common-clock interface, independent callback partitions.
use crate::sample_recording::{
    self, OutputCaptureId::Track, OutputClock, OutputClockIndex, OutputClockOrigin, Reader,
};
use hex_engine::{LaunchQuantization::Quarter, ProjectSignal};
use hex_project::{Command, Created, Editor, Project, TrackCommand};

const RATE: u32 = 48_000;
const LATENCY: u32 = 11;
const EPOCH: u64 = 3;
const ORIGIN: u64 = 1000;
const START: u64 = 123;
const END: u64 = 750;

fn stamp(at: u64) -> cpal::StreamInstant {
    cpal::StreamInstant::new(1, ((at * 1_000_000_000 + 24000) / 48000) as u32)
}
fn clock(at: u64) -> OutputClock {
    OutputClock {
        playback: stamp(at),
        offset_frames: 3,
        graph_latency_frames: Some(LATENCY),
        origin: OutputClockOrigin::CoreAudioHostTime,
    }
}

fn setup() -> (
    sample_recording::Control,
    sample_recording::Callback,
    Reader,
    u64,
    hex_engine::PreparedTempoMap,
) {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 4).unwrap();
    let mut add = || match editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "print".into(),
        }))
        .unwrap()
    {
        Created::Track(track) => track,
        _ => panic!("expected a track"),
    };
    let feed = add();
    let print = add();
    let map =
        hex_engine::PreparedTempoMap::prepare(editor.project().tempo_map().clone(), RATE).unwrap();
    let (mut control, callback) = sample_recording::channel(RATE);
    let source = crate::prepared::AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        },
        audio_revision: 3,
        output_identity: 4,
    };
    let mut output = control
        .start_bound_input(source, Track(print), &[(Track(feed), 0.5)])
        .unwrap();
    control
        .prepare_scene(4, Quarter, EPOCH, None, &mut output, &[10, 11, 12, 13])
        .unwrap();
    (control, callback, output, feed.value(), map)
}

fn render(
    callback: &mut sample_recording::Callback,
    feed: u64,
    map: &hex_engine::PreparedTempoMap,
    at: u64,
    n: usize,
    clock: OutputClock,
) {
    render_spans(callback, feed, map, at, n, clock, n);
}
fn render_spans(
    callback: &mut sample_recording::Callback,
    feed: u64,
    map: &hex_engine::PreparedTempoMap,
    at: u64,
    n: usize,
    clock: OutputClock,
    coverage: usize,
) {
    let mut block = || {
        callback.begin(n);
        callback.begin_console(
            1,
            EPOCH,
            ORIGIN + at,
            true,
            |_| Some((ORIGIN + END, 200)),
            |_| true,
        );
        assert!(callback.punch_console(
            ORIGIN + at,
            0..n,
            None,
            |_| Some((ORIGIN + START, 100)),
            |tracks, _| tracks.len() == 5
        ));
        callback.set_output_clock(Some(clock));
        let (layout, stage) = callback.observation().unwrap();
        let data: [[f32; 2]; 256] = std::array::from_fn(|i| [(at + i as u64) as f32 / 4096.0; 2]);
        stage.observe(layout, ProjectSignal::Track(feed), 0, &data[..n]);
        stage.observe(layout, ProjectSignal::Master, 0, &data[..n]);
        stage.observe_timing(0, at % 191, coverage, map);
        callback.finish(true);
    };
    #[cfg(feature = "allocation-probe")]
    assert_eq!(allocation_counter::measure(&mut block), Default::default());
    #[cfg(not(feature = "allocation-probe"))]
    block();
}

#[test]
fn routed_print_keeps_the_output_clock_before_a_physical_pair_is_ready() {
    let (_control, mut callback, mut output, feed, map) = setup();
    let mut index = OutputClockIndex::new(&output);
    assert!(output.ready());
    render(&mut callback, feed, &map, 0, 64, clock(0));
    assert_eq!(index.poll(&mut output).unwrap(), None);
    assert_eq!(
        index.len(),
        1,
        "a physical writer needs the first real output timestamp before allowing a cut"
    );
    for lane in &output.scene_inputs {
        assert_eq!(lane.input_origin(), Some(ORIGIN));
        assert_eq!(lane.punch(), None);
    }
    assert_eq!(output.console.as_ref().unwrap().available(), 0);
}
use super::{scene::SceneInput, tests::fixture};
use crate::input_capture::{CoordinatedFailure as Failure, DEVICE_FAILED, Writer};
use crate::{
    sample_recording::takes::scene::{SceneFiles, previews},
    test_temp::TestTempDir,
};

const PAIRS: [u16; 4] = [3, 0, 2, 1];

fn record(writer: &mut Writer<cpal::StreamInstant>, first: u64, n: usize, delayed: u64) {
    let source: Vec<_> = (0..n * 8)
        .map(|i| (first * 8 + i as u64) as f32 / 8192.0)
        .collect();
    writer.submit(&source, stamp(first + delayed));
}

#[test]
fn four_pairs_and_print_cut_on_the_same_performance_frames() {
    let (control, mut callback, output, feed, map) = setup();
    let dir = TestTempDir::uncreated("hex-scene-waveforms");
    let waves = previews(&output);
    let mut files = SceneFiles::open(&output, dir.path(), waves.clone()).unwrap();
    let (mut writer, input, _) = fixture(&PAIRS, false);
    let mut scene =
        SceneInput::with_origin(input, output, OutputClockOrigin::CoreAudioHostTime).unwrap();
    record(&mut writer, 0, 37, 0);
    assert_eq!(files.poll(&mut scene).unwrap(), None);
    render(&mut callback, feed, &map, 0, 64, clock(0));
    assert_eq!(files.poll(&mut scene).unwrap(), None);
    render(&mut callback, feed, &map, 64, 90, clock(64));
    assert_eq!(control.console_punch(), Some((ORIGIN + START, 100)));
    control.queue_console(Quarter).unwrap();
    record(&mut writer, 37, 274, 0);
    let mut at = 154;
    let mut first = 311;
    for n in [37, 128, 64, 128, 64, 37, 128, 64] {
        render(&mut callback, feed, &map, at, n, clock(at));
        at += n as u64;
        if first < 800 {
            record(&mut writer, first, 81, 0);
            first += 81;
        }
        assert_eq!(files.poll(&mut scene).unwrap(), None);
    }
    let frames = END - START;
    assert_eq!(scene.confirmed_frames(), frames);
    let mut pcm = vec![[0.0; 2]; frames as usize];
    for (lane, pair) in scene.output.scene_inputs.iter().zip(PAIRS) {
        assert_eq!(lane.available(), frames);
        assert!(lane.copy_confirmed(0, &mut pcm));
        for (i, &sample) in pcm.iter().enumerate() {
            let at = (START + 3 + u64::from(LATENCY) + i as u64) * 8 + u64::from(pair) * 2;
            assert_eq!(sample, [at as f32 / 8192., (at + 1) as f32 / 8192.]);
        }
    }
    let print = scene.output.console.as_ref().unwrap();
    assert_eq!(print.available(), frames);
    assert!(print.copy_confirmed(0, &mut pcm));
    for (i, &sample) in pcm.iter().enumerate() {
        assert_eq!(sample, [(START + i as u64) as f32 / 8192.; 2]);
    }
    drop(writer);
    scene.finish_input();
    callback.begin(64);
    let done = files.poll(&mut scene);
    assert_eq!(scene.poll_on_worker().unwrap(), Some(frames));
    let batch = files.finish(done).unwrap();
    assert!(batch.write_error.is_none());
    assert_eq!(batch.end, sample_recording::End::Stopped);
    assert_eq!(batch.takes.len(), 5);
    for ((file, lane), (track, wave)) in batch
        .takes
        .iter()
        .zip(
            scene
                .output
                .console
                .iter()
                .chain(scene.output.scene_inputs.iter()),
        )
        .zip(waves)
    {
        assert_eq!(file.source, sample_recording::Source::Track(track));
        assert_eq!(file.path, dir.join(format!("track-{track}.wav")));
        assert_eq!(file.sample_rate, RATE);
        assert_eq!(file.frames, frames);
        assert!(lane.copy_confirmed(0, &mut pcm));
        let decoded =
            hex_media::decode_wav_file(&file.path, hex_media::Limits::new(8192, 1024)).unwrap();
        assert_eq!(decoded.audio().frames(), pcm);
        assert_eq!(wave.snapshot().unwrap().frames(), frames);
    }
}

#[test]
fn reject_unknown_origin_and_changed_delay() {
    check_failure("origin");
    check_failure("latency");
}

#[test]
fn reject_timing_holes_and_output_discontinuity() {
    check_failure("coverage");
    check_failure("output");
}

#[test]
fn reject_input_drift_or_lost_packets() {
    check_failure("drift");
    check_failure("lost");
}

#[test]
fn reject_a_short_or_disconnected_source() {
    check_failure("short");
    check_failure("unplug");
}

#[test]
fn cancellation_before_finish_keeps_the_prefix() {
    check_failure("cancel");
}

fn check_failure(case: &str) {
    let (control, mut callback, output, feed, map) = setup();
    let (mut writer, input, _) = fixture(&PAIRS, false);
    let mut scene =
        SceneInput::with_origin(input, output, OutputClockOrigin::CoreAudioHostTime).unwrap();
    record(&mut writer, 0, 37, 0);
    render(&mut callback, feed, &map, 0, 64, clock(0));
    scene.poll_on_worker().unwrap();
    render(&mut callback, feed, &map, 64, 128, clock(64));
    control.queue_console(Quarter).unwrap();
    record(&mut writer, 37, 146, 0);
    scene.poll_on_worker().unwrap();
    assert_eq!(scene.confirmed_frames(), 46);
    let mut next = clock(192);
    match case {
        "origin" => next.origin = OutputClockOrigin::Unknown,
        "latency" => next.graph_latency_frames = Some(LATENCY + 1),
        "lost" => writer.sequence += 1,
        "unplug" => writer.shared.fail(DEVICE_FAILED),
        "cancel" => control.cancel_console_capture(),
        "output" => next.playback = stamp(193),
        _ => {}
    }
    if case == "short" {
        drop(writer);
        scene.finish_input();
    } else {
        record(&mut writer, 183, 58, if case == "drift" { 3 } else { 0 });
    }
    if case == "coverage" {
        render_spans(&mut callback, feed, &map, 192, 64, next, 42);
    } else {
        render(&mut callback, feed, &map, 192, 64, next);
    }
    let failure = scene.poll_on_worker().unwrap_err();
    match case {
        "origin" => assert!(matches!(failure, Failure::ConsoleClockUnavailable)),
        "latency" => assert!(matches!(failure, Failure::OutputLatencyChanged)),
        "cancel" => assert!(matches!(failure, Failure::InputInterrupted)),
        "drift" => assert!(matches!(failure, Failure::ConsoleDrift)),
        "lost" | "unplug" | "short" => assert!(
            matches!(failure, Failure::InputInterrupted),
            "{case} {failure:?}"
        ),
        _ => assert!(
            matches!(failure, Failure::ConsoleWindow),
            "{case} {failure:?}"
        ),
    }
    assert!(
        scene
            .output
            .scene_inputs
            .iter()
            .all(|lane| lane.available() == 46)
    );
    assert!(control.queue_console(Quarter).is_err());
}

#[test]
fn a_scene_must_not_be_reduced_to_its_untrimmed_print() {
    let (control, mut callback, output, feed, map) = setup();
    let dir = TestTempDir::uncreated("hex-scene-wrong-writer");
    assert!(output.ready());
    render(&mut callback, feed, &map, 0, 64, clock(0));
    output.stop();
    callback.begin(64);
    let result = sample_recording::write_takes(output, dir.path());
    assert!(!dir.path().exists());
    assert!(
        result.is_err(),
        "a single-output sink accepted a five-track scene: {result:?}"
    );
    assert!(control.queue_console(Quarter).is_err());
}

#[test]
fn disconnected_scene_preserves_every_confirmed_prefix_without_a_complete_result() {
    let (control, mut callback, output, feed, map) = setup();
    let dir = TestTempDir::uncreated("hex-scene-disconnect");
    let mut files = SceneFiles::open(&output, dir.path(), previews(&output)).unwrap();
    let (mut writer, input, _) = fixture(&PAIRS, false);
    let mut scene =
        SceneInput::with_origin(input, output, OutputClockOrigin::CoreAudioHostTime).unwrap();
    record(&mut writer, 0, 37, 0);
    render(&mut callback, feed, &map, 0, 64, clock(0));
    assert_eq!(files.poll(&mut scene).unwrap(), None);
    render(&mut callback, feed, &map, 64, 128, clock(64));
    record(&mut writer, 37, 146, 0);
    writer.shared.fail(DEVICE_FAILED);
    let end = files.poll(&mut scene);
    assert!(end.is_err());
    assert_eq!(scene.confirmed_frames(), 46);
    assert!(files.finish(end).is_err());
    assert!(control.queue_console(Quarter).is_err());
    let incomplete = sample_recording::recovery::discover(dir.path());
    assert_eq!(incomplete.len(), 5);
    for (track, _) in previews(&scene.output) {
        let path = dir.join(format!("track-{track}.wav"));
        let receipt = incomplete.iter().find(|r| r.path == path).unwrap();
        assert_eq!(
            (receipt.track, receipt.scene, receipt.anchor, receipt.frames),
            (Some(track), Some(4), Some(ORIGIN + START), 46)
        );
        assert_eq!(receipt.external, track >= 10);
        let decoded =
            hex_media::decode_wav_file(&path, hex_media::Limits::new(8192, 1024)).unwrap();
        assert_eq!(decoded.audio().frames().len(), 46);
        assert_ne!(decoded.audio().frames()[0], [0.; 2]);
    }
}

#[test]
fn existing_destination_refuses_the_whole_worker_before_input() {
    use std::time::Duration;
    let (control, _callback, output, _, _) = setup();
    let root = TestTempDir::new("hex-scene-preserve");
    let file = root.join("existing");
    std::fs::write(&file, b"original").unwrap();
    let (writer, input, _) = fixture(&PAIRS, false);
    let folder = root.path().to_owned();
    let mut job = sample_recording::spawn_scene_writer(
        output,
        Some(input),
        move || Ok(folder),
        "existing".into(),
    )
    .unwrap();
    assert!(job.shutdown(Duration::from_millis(800)));
    assert!(
        matches!(job.try_recv(),Ok(Err(sample_recording::TakeWriteError::Io{directory,..})) if directory==file)
    );
    assert!(
        writer
            .shared
            .stop
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(control.queue_console(Quarter).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"original");
}

#[test]
fn refuse_an_incomplete_destination_list_before_opening_a_file() {
    let (_control, _callback, output, _, _) = setup();
    let dir = TestTempDir::uncreated("hex-scene-incomplete");
    let mut tracks = previews(&output);
    tracks.pop();
    assert!(SceneFiles::open(&output, dir.path(), tracks).is_err());
    assert!(!dir.path().exists());
}

#[test]
fn stop_releases_the_interface_even_while_storage_is_stalled() {
    use std::{
        sync::{atomic::Ordering::Acquire, mpsc},
        time::Duration,
    };
    let (control, _callback, output, _, _) = setup();
    let root = TestTempDir::new("hex-scene-pending");
    let (writer, input, _) = fixture(&PAIRS, false);
    let (send, recv) = mpsc::sync_channel(1);
    let mut job = sample_recording::spawn_scene_writer(
        output,
        Some(input),
        move || recv.recv().map_err(|e| e.to_string()),
        "new".into(),
    )
    .unwrap();
    job.request_stop();
    let stopped = writer.shared.stop.load(Acquire);
    send.send(root.path().to_owned()).unwrap();
    assert!(job.shutdown(Duration::from_millis(800)));
    assert!(job.try_recv().unwrap().is_err());
    assert!(stopped, "the stopped worker still owns a live interface");
    assert!(!root.join("new").exists());
    assert!(control.queue_console(Quarter).is_err());
}

#[test]
fn no_clock_progress_releases_the_scene_and_closes_every_file() {
    let (control, _callback, output, _, _) = setup();
    let dir = TestTempDir::uncreated("hex-scene-stalled");
    let waves = previews(&output);
    let files = SceneFiles::open(&output, dir.path(), waves.clone()).unwrap();
    let (writer, input, _) = fixture(&PAIRS, false);
    let scene =
        SceneInput::with_origin(input, output, OutputClockOrigin::CoreAudioHostTime).unwrap();
    let error = files.run(scene, std::time::Duration::ZERO).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        writer
            .shared
            .stop
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(control.queue_console(Quarter).is_err());
    assert!(sample_recording::recovery::discover(dir.path()).is_empty());
    for (track, _) in waves {
        assert!(!dir.join(format!("track-{track}.hextake")).exists());
        let wav = std::fs::read(dir.join(format!("track-{track}.wav"))).unwrap();
        assert_eq!(wav.len(), 44);
        assert_eq!(wav[40..], [0; 4]);
    }
}

#[test]
fn the_coordinator_waits_for_both_callbacks_and_finalizes_the_exact_window() {
    use crate::input_capture::{Custody, finish_worker};
    use std::{
        sync::atomic::Ordering::Acquire,
        thread,
        time::{Duration, Instant},
    };
    let (control, mut callback, output, feed, map) = setup();
    let dir = TestTempDir::uncreated("hex-scene-coordinator");
    let waves = previews(&output);
    let mut files = SceneFiles::open(&output, dir.path(), waves.clone()).unwrap();
    let (mut writer, input, _) = fixture(&PAIRS, false);
    let shared = writer.shared.clone();
    let mut scene =
        SceneInput::with_origin(input, output, OutputClockOrigin::CoreAudioHostTime).unwrap();
    record(&mut writer, 0, 37, 0);
    render(&mut callback, feed, &map, 0, 64, clock(0));
    assert_eq!(files.poll(&mut scene).unwrap(), None);
    let timeout = Duration::from_millis(800);
    let worker = thread::spawn(move || files.run(scene, timeout));
    render(&mut callback, feed, &map, 64, 128, clock(64));
    control.queue_console(Quarter).unwrap();
    record(&mut writer, 37, 800, 0);
    for at in [192, 320, 448, 576, 704] {
        render(&mut callback, feed, &map, at, 128, clock(at));
    }
    let deadline = Instant::now() + timeout;
    while !shared.stop.load(Acquire) || control.phase() != Some(sample_recording::Phase::Finishing)
    {
        assert!(
            Instant::now() < deadline,
            "worker did not request the two terminals"
        );
        thread::yield_now();
    }
    callback.begin(64);
    assert!(!worker.is_finished(), "input terminal has not arrived");
    drop(writer);
    finish_worker(Custody::default(), None, &shared);
    let batch = worker.join().unwrap().unwrap();
    assert_eq!(batch.takes.len(), 5);
    assert!(sample_recording::recovery::discover(dir.path()).is_empty());
    assert!(
        batch
            .takes
            .iter()
            .all(|t| !t.path.with_extension("hextake").exists())
    );
    for (take, (track, wave)) in batch.takes.iter().zip(waves) {
        assert_eq!(take.frames, END - START);
        assert_eq!(take.source, sample_recording::Source::Track(track));
        assert_eq!(wave.snapshot().unwrap().frames(), END - START);
    }
}
