//! Opt-in optimized baseline using the actual resident callback and original
//! VST3 fixture. Setup, output validation and pacing stay outside render timing.
mod stages;
mod track_switch;

use super::super::resident_lifecycle::finish_replacement;
use super::*;
use hex_engine::{DeviceTypeId, default_native_device_state};
use hex_project::{Editor, Project};

const DEFAULT_RATE: u32 = 48_000;
const TRACKS: usize = 48;
const SOURCE_FRAMES: u32 = 8192;
const WARMUP: u32 = 128;
const SAMPLES: u32 = 512;
const MIXED_PLUGINS: usize = 4;
// The shared headless output reserves the native host's 256-frame maximum.
const PLUGIN_QUANTUM: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaybackProfile {
    Serial,
    Paced,
    Stages,
    Resume,
    Contended { stages: bool },
    TrackSwitch { paired: bool },
}

#[test]
#[ignore = "opt-in optimized playback measurement with a fixed callback cadence"]
fn dense_native_serial_baseline() {
    profile(0, DEFAULT_RATE, PlaybackProfile::Serial);
}

#[test]
#[ignore = "opt-in optimized playback measurement with controlled native VST3 receipts"]
fn dense_mixed_serial_baseline() {
    profile(MIXED_PLUGINS, DEFAULT_RATE, PlaybackProfile::Serial);
}

#[test]
#[ignore = "opt-in optimized timing reproduction with twelve original SDK instances"]
fn dense_twelve_vst3_deadline_profile() {
    profile(12, 44_100, PlaybackProfile::Paced);
}

#[test]
#[ignore = "opt-in optimized timing after a paused VST3 transport resumes"]
fn dense_twelve_vst3_resume_deadline_profile() {
    profile(12, 44_100, PlaybackProfile::Resume);
}

#[test]
#[ignore = "opt-in optimized timing reproduction with sixteen original SDK instances"]
fn dense_sixteen_vst3_deadline_profile() {
    profile(16, 44_100, PlaybackProfile::Paced);
}

#[test]
#[ignore = "opt-in original SDK callback wall and thread CPU measurement"]
fn dense_sixteen_vst3_stage_profile() {
    profile(16, 44_100, PlaybackProfile::Stages);
}

#[test]
#[ignore = "opt-in optimized timing reproduction with sixteen original SDK instances under CPU contention"]
fn dense_sixteen_vst3_contended_deadline_profile() {
    profile(16, 44_100, PlaybackProfile::Contended { stages: false });
}

#[test]
#[ignore = "opt-in callback CPU and wall time under CPU contention"]
fn dense_sixteen_vst3_contended_stage_profile() {
    profile(16, 44_100, PlaybackProfile::Contended { stages: true });
}

fn fixture(files: &Files, rate: u32, profile: PlaybackProfile) -> PathBuf {
    let wav = files.wav(rate, SOURCE_FRAMES);
    let mut editor = Editor::new(Project::new(rate).unwrap(), 1).unwrap();
    let Created::Imported { asset, track, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "profile audio".into(),
                path: wav.file_name().unwrap().into(),
                source_sample_rate: rate,
                source_frames: u64::from(SOURCE_FRAMES),
                playback_frames: u64::from(SOURCE_FRAMES),
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("profile import");
    };
    let switch_profile = matches!(profile, PlaybackProfile::TrackSwitch { .. });
    let clips_per_track = if switch_profile { 32 } else { 1 };
    let segment_frames = u64::from(SOURCE_FRAMES) * 64 / clips_per_track;
    for index in 0..TRACKS {
        let track = if index == 0 {
            track
        } else {
            let Created::Track(id) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: format!("profile {index}"),
                }))
                .unwrap()
            else {
                panic!("profile track");
            };
            id
        };
        if index == 0 {
            let clip = editor.project().track(track).unwrap().clips()[0].id();
            editor
                .execute(Command::from(hex_project::ClipCommand::RemoveClip(clip)))
                .unwrap();
        }
        for segment in 0..clips_per_track {
            editor
                .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                    track,
                    asset,
                    start: segment * segment_frames,
                    duration: segment_frames,
                    source_offset: 0,
                    source_length: u64::from(SOURCE_FRAMES),
                    looping: true,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.025,
            }))
            .unwrap();
        for kind in [
            "hex.utility",
            if index == 1 && switch_profile {
                "hex.eq"
            } else if index % 4 == 0 {
                "hex.reverb"
            } else {
                "hex.saturator"
            },
        ] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: default_native_device_state(DeviceTypeId::from_static(kind)).unwrap(),
                }))
                .unwrap();
        }
    }
    let path = files.0.join("dense-playback-profile.hex");
    hex_storage::save_new(&path, editor.project()).unwrap();
    path
}

fn profile(plugins: usize, rate: u32, profile: PlaybackProfile) {
    let minimum_callback_spacing = matches!(
        profile,
        PlaybackProfile::Paced
            | PlaybackProfile::Stages
            | PlaybackProfile::Resume
            | PlaybackProfile::Contended { .. }
    );
    let _native = native_fixture();
    require_release();
    let block: usize = std::env::var("HEX_PLAYBACK_PROFILE_BLOCK")
        .unwrap_or_else(|_| "256".into())
        .parse()
        .unwrap();
    assert!(
        [64, 128, 256].contains(&block),
        "supported profile block sizes: 64, 128, 256"
    );
    let files = Files::new();
    let mut plugin_log = minimum_callback_spacing
        .then(|| hex_diagnostics::SessionLog::start(files.0.join("plugin-diagnostics")).unwrap());
    let path = fixture(&files, rate, profile);
    let mut harness = if plugins == 0 {
        ResidentHarness::new()
    } else {
        ResidentHarness::with_plugins_at_rate_and_diagnostics(
            host(),
            Some(EffectPresentation {
                input_frames: 0,
                output_frames: (PLUGIN_QUANTUM * 2) as u32,
            }),
            rate,
            plugin_log.as_ref().map(hex_diagnostics::SessionLog::handle),
        )
    };
    assert!(harness.next().error.is_none());
    harness.applied(0);
    let output = harness
        .audio
        .as_ref()
        .unwrap()
        .control
        .output_identity()
        .unwrap();
    let opened = harness.run(Request::Open(path));
    let mut revision = finish_replacement(&mut harness, &opened, output);
    let mut state = opened.state;
    assert_eq!(state.project.tracks().len(), TRACKS);

    for index in 0..plugins {
        let track = state.project.tracks()[index * (TRACKS / plugins)].id();
        let insertion = request(&state, PluginEffectDestination::Track(track));
        harness
            .service
            .submit(Request::InsertPluginEffect(insertion))
            .unwrap();
        let pending = harness.next();
        assert!(pending.error.is_none());
        let accepted = terminal(&mut harness);
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        assert_eq!(accepted.plugin_effect_complete.len(), 1);
        assert!(accepted.plugin_effect_complete[0].accepted);
        state = accepted.state;
        (revision, _) = harness.applied(revision);
    }
    assert_eq!(
        state
            .project
            .tracks()
            .iter()
            .map(|track| track.devices().len())
            .sum::<usize>(),
        TRACKS * 2 + plugins,
    );
    assert_eq!(harness.plugin_records.load(Acquire), plugins);
    let control = &mut harness.audio.as_mut().unwrap().control;
    control.command(PlaybackCommand::Play).unwrap();

    let budget = Duration::from_nanos(block as u64 * 1_000_000_000 / u64::from(rate));
    if let PlaybackProfile::TrackSwitch { paired } = profile {
        assert_eq!(block, PLUGIN_QUANTUM);
        track_switch::measure(&mut harness, &state, paired, budget);
        return;
    }
    let (start_frame, worker_blocks_before_resume) = if profile == PlaybackProfile::Resume {
        // Keep the pre-roll and pause durations constant in project frames.
        let callbacks_per_quantum = PLUGIN_QUANTUM / block;
        render_paced_fixture_blocks(&mut harness, budget, 8 * callbacks_per_quantum, block);
        assert!(
            harness
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        );
        harness
            .audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Pause)
            .unwrap();
        // Keep the physical callback cadence through a pause long enough
        // for the workers to leave active PCM scheduling.
        render_paced_fixture_blocks(&mut harness, budget, 12 * callbacks_per_quantum, block);
        assert!(
            !harness
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        );
        let before_resume = harness.plugin_completed.load(Acquire);
        assert!(before_resume > 0);
        let frame = 2_048;
        plugin_log
            .as_ref()
            .unwrap()
            .handle()
            .record("dense_playback stage=resume_requested")
            .unwrap();
        harness
            .audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::PlayFrom(frame))
            .unwrap();
        (frame, before_resume)
    } else {
        (0, 0)
    };
    let mut times = Vec::with_capacity(SAMPLES as usize);
    let mut late_starts = 0;
    let mut late_deliveries = 0;
    let mut max_start_lateness = Duration::ZERO;
    let mut late_callbacks = Vec::with_capacity((WARMUP + SAMPLES) as usize);
    let mut frames = vec![[0.0; 2]; block];
    let mut host = vec![0.0; block * 2];
    let mut fingerprint = 0xcbf29ce484222325_u64;
    let mut first_signal = None;
    let output_carrier = Arc::clone(&harness.callback);
    let mut slot = output_carrier.lock().unwrap();
    let callback = slot.as_mut().unwrap();
    // A failed render or allocation assertion must also stop the load generators.
    struct StopLoad(Arc<AtomicBool>);
    impl Drop for StopLoad {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    let stop_load = StopLoad(Arc::new(AtomicBool::new(false)));
    let load_threads: Vec<_> = if matches!(profile, PlaybackProfile::Contended { .. }) {
        let workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(8);
        (0..workers)
            .map(|seed| {
                let stop = Arc::clone(&stop_load.0);
                std::thread::spawn(move || {
                    let mut state = (seed as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        for _ in 0..4096 {
                            state = state
                                .wrapping_mul(6_364_136_223_846_793_005)
                                .wrapping_add(1);
                        }
                        std::hint::black_box(state);
                    }
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut stage_samples = matches!(
        profile,
        PlaybackProfile::Stages | PlaybackProfile::Contended { stages: true }
    )
    .then(|| Vec::with_capacity((WARMUP + SAMPLES) as usize));
    // A normal test thread competes with every load generator but the
    // device callback has its own deadline. Keep both profiles observable.
    let constrained = match std::env::var("HEX_PLAYBACK_PROFILE_DEADLINE").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        Err(std::env::VarError::NotPresent) => {
            minimum_callback_spacing && cfg!(target_os = "macos")
        }
        _ => panic!("HEX_PLAYBACK_PROFILE_DEADLINE must be 0 or 1"),
    };
    #[cfg(not(target_os = "macos"))]
    assert!(!constrained, "no deadline policy on this host");
    println!("dense_driver constrained={constrained}");
    // Model a device thread for the entire stream. Dropping its priority to
    // service editor events between every two periods can stall the next
    // callback under load. Preserve the checked host and engine output in
    // pre-touched storage and validate every sample after the last callback.
    let samples = (WARMUP + SAMPLES) as usize * block;
    let mut rendered = vec![[f32::NAN; 2]; samples];
    let mut delivered = vec![f32::NAN; samples * 2];
    std::thread::scope(|scope| {
        let driver = std::thread::Builder::new()
            .name("hex-paced-output".into())
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, || {
                #[cfg(target_os = "macos")]
                let mut policy = constrained.then(|| {
                    hex_audio::worker_fixture::paced_callback_policy(budget)
                        .expect("callback pacing policy")
                });
                #[cfg(target_os = "macos")]
                if let Some(policy) = &mut policy {
                    policy.enter().expect("apply callback deadline");
                }
                let mut target = Instant::now();
                for index in 0..WARMUP + SAMPLES {
                    if let Some(until) = target.checked_duration_since(Instant::now()) {
                        std::thread::sleep(until);
                    }
                    let (begin, elapsed) = if let Some(samples) = &mut stage_samples {
                        let sample = stages::measure(callback, &mut frames, &mut host);
                        let timing = (sample.begin(), sample.elapsed());
                        samples.push(sample);
                        timing
                    } else {
                        let begin = Instant::now();
                        let result = callback.render_native_direct(&mut frames, &mut host);
                        let elapsed = begin.elapsed();
                        assert!(
                            result.is_ok(),
                            "callback {index} failed after {elapsed:?}: {result:?}"
                        );
                        (begin, elapsed)
                    };
                    let start_lateness = begin.saturating_duration_since(target);
                    if index >= WARMUP {
                        times.push(elapsed);
                        late_starts += usize::from(start_lateness >= budget);
                        late_deliveries += usize::from(start_lateness + elapsed > budget);
                        max_start_lateness = max_start_lateness.max(start_lateness);
                    }
                    if minimum_callback_spacing
                        && (start_lateness >= budget || start_lateness + elapsed > budget)
                    {
                        late_callbacks.push((index, start_lateness, elapsed));
                    }
                    let offset = index as usize * block;
                    rendered[offset..offset + block].copy_from_slice(&frames);
                    delivered[2 * offset..2 * (offset + block)].copy_from_slice(&host);
                    target += budget;
                    if minimum_callback_spacing {
                        // A late headless wake must not consume the next worker deadline
                        // early by feeding several nominal blocks back to back.
                        target = target.max(begin + budget);
                    }
                }
                #[cfg(target_os = "macos")]
                if let Some(policy) = &mut policy {
                    policy.leave().expect("restore driver policy");
                }
            })
            .expect("start headless driver");
        while !driver.is_finished() {
            harness.pump();
            std::thread::sleep(budget);
        }
        driver.join().unwrap();
        harness.pump();
    });
    for (offset, (host, frame)) in delivered.chunks_exact(2).zip(&rendered).enumerate() {
        assert_eq!(host, frame);
        if *frame != [0.0; 2] {
            first_signal.get_or_insert(offset);
        }
        for sample in frame {
            assert!(sample.is_finite());
            fingerprint = (fingerprint ^ u64::from(sample.to_bits())).wrapping_mul(0x100000001b3);
        }
    }
    drop(stop_load);
    for thread in load_threads {
        thread.join().unwrap();
    }
    let status = callback.status().unwrap();
    assert!(status.playing.load(Acquire));
    assert_eq!(status.applied_revision.load(Acquire), revision);
    let position = status.position.load(Acquire);
    let rendered_frames = u64::from(WARMUP + SAMPLES) * block as u64;
    assert_eq!(position, start_frame + rendered_frames);
    assert!(!status.device_fault.load(Acquire) && !status.render_fault.load(Acquire));
    let audible_lag = position
        .checked_sub(status.audible_position.load(Acquire))
        .unwrap();
    let first_signal = first_signal.expect("profile must deliver nonzero audio");
    if plugins != 0 && harness.degraded_devices.is_empty() {
        assert!(
            first_signal >= 2 * PLUGIN_QUANTUM,
            "mixed output appeared before the native transport delay"
        );
        if profile == PlaybackProfile::Resume {
            wait(|| harness.plugin_completed.load(Acquire) > worker_blocks_before_resume);
        } else {
            let expected_worker_blocks = rendered_frames / PLUGIN_QUANTUM as u64;
            wait(|| harness.plugin_completed.load(Acquire) >= expected_worker_blocks);
        }
    }
    let worker_blocks = harness.plugin_completed.load(Acquire);
    if let Some(samples) = stage_samples {
        stages::report(&samples, budget);
    }
    times.sort_unstable();
    let percentile = |percent: usize| times[(times.len() - 1) * percent / 100].as_nanos();
    let mean = times.iter().map(Duration::as_nanos).sum::<u128>() / u128::from(SAMPLES);
    let misses = times.iter().filter(|&&time| time > budget).count();
    let plugin_quantum = if plugins == 0 { 0 } else { PLUGIN_QUANTUM };
    println!(
        "dense_playback rate={rate} block={block} tracks={TRACKS} utility=48 reverb=12 saturator=36 vst3={plugins} vst3_quantum={plugin_quantum} warmup={WARMUP} samples={SAMPLES} start_frame={start_frame} worker_blocks_before_resume={worker_blocks_before_resume} budget_ns={} mean_ns={mean} p50_ns={} p95_ns={} p99_ns={} max_ns={} misses={misses} late_starts={late_starts} late_deliveries={late_deliveries} max_start_lateness_ns={} first_signal={first_signal} audible_lag={audible_lag} worker_blocks={worker_blocks} degraded_devices={:?} pcm={fingerprint:016x}",
        budget.as_nanos(),
        percentile(50),
        percentile(95),
        percentile(99),
        percentile(100),
        max_start_lateness.as_nanos(),
        harness.degraded_devices,
    );
    if let Some(failure) = harness.plugin_failure.lock().unwrap().as_ref() {
        println!("dense_playback worker_failure={failure}");
    }
    // The callback and native workers retire through the harness after the
    // profiling borrow ends. No worker is waited on during timed rendering.
    drop(slot);
    drop(harness);
    if let Some(log) = plugin_log.as_mut() {
        log.shutdown().unwrap();
        let diagnostics = fs::read_to_string(log.path()).unwrap();
        for line in diagnostics.lines().filter(|line| {
            line.contains("stage=slow_exchange")
                || line.contains("stage=concealed_output")
                || line.contains("stage=worker_failure")
                || line.contains("stage=resume_requested")
                || line.starts_with("diagnostics_loss")
                || line.starts_with("session_finished")
        }) {
            println!("{line}");
        }
        for (index, start_lateness, elapsed) in late_callbacks {
            println!(
                "dense_playback callback={index} start_lateness_ns={} wall_ns={}",
                start_lateness.as_nanos(),
                elapsed.as_nanos(),
            );
        }
    }
}

fn render_paced_fixture_blocks(
    harness: &mut ResidentHarness,
    period: Duration,
    count: usize,
    block: usize,
) {
    for _ in 0..count {
        let started = Instant::now();
        harness.render_plugin_frames(block);
        harness.pump();
        if let Some(remaining) = period.checked_sub(started.elapsed()) {
            std::thread::sleep(remaining);
        }
    }
}

fn require_release() {
    #[cfg(debug_assertions)]
    panic!("run this profile with --release");
}
