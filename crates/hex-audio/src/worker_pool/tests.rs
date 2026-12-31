use super::*;
use hex_devices::SineTable;
use hex_engine::{
    Audio, PlaybackCommand, PreparedRevision, SerialWaveExecutor, SessionPlayback,
    SessionPlaybackCommand, playback::Playback,
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Command, Created, Editor, Project, TrackSelectionIds};
use std::collections::BTreeMap;

#[cfg(target_os = "macos")]
mod pressure;

fn dense_revision(track_count: usize, with_groups_and_returns: bool) -> Arc<PreparedRevision> {
    dense_revision_of(track_count, with_groups_and_returns, 4_096)
}

fn dense_revision_of(
    track_count: usize,
    with_groups_and_returns: bool,
    source_frames: usize,
) -> Arc<PreparedRevision> {
    const RATE: u32 = 48_000;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 128).unwrap();
    let mut media = BTreeMap::new();
    let mut tracks = Vec::with_capacity(track_count);
    for i in 0..track_count {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("track-{i}"),
                    path: format!("memory/track-{i}.wav").into(),
                    source_sample_rate: RATE,
                    source_frames: source_frames as u64,
                    playback_frames: source_frames as u64,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let frames: Vec<Frame> = (0..source_frames)
            .map(|n| {
                let phase = n as f32 * (0.011 + i as f32 * 0.0017);
                [phase.sin() * 0.08, (phase * 1.07).cos() * 0.08]
            })
            .collect();
        media.insert(asset, Audio::new(RATE, frames).unwrap());
        for state in [
            hex_devices::eq::test_support::banded_state(),
            hex_devices::filter::DEFINITION.default_state().unwrap(),
            hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        ] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }))
                .unwrap();
        }
        tracks.push(track);
    }

    if with_groups_and_returns && track_count >= 12 {
        let Created::Track(group_a) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[0..4]).unwrap(),
                name: "group-a".into(),
            }))
            .unwrap()
        else {
            panic!("expected group a");
        };
        let Created::Track(group_b) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[4..8]).unwrap(),
                name: "group-b".into(),
            }))
            .unwrap()
        else {
            panic!("expected group b");
        };
        for group in [group_a, group_b] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track: group,
                    before: None,
                    state: hex_devices::compressor::COMPRESSOR_DEFINITION
                        .default_state()
                        .unwrap(),
                }))
                .unwrap();
        }
        for r in 0..2 {
            let Created::ReturnTrack(ret) = editor
                .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: format!("ret-{r}"),
                }))
                .unwrap()
            else {
                panic!("expected return");
            };
            let state = hex_devices::reverb::REVERB_DEFINITION
                .default_state()
                .unwrap();
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: ret,
                        before: None,
                        state,
                    },
                ))
                .unwrap();
            for group in [group_a, group_b] {
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                        track: group,
                        return_track: ret,
                        gain: 0.25,
                    }))
                    .unwrap();
            }
        }
    }
    Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    )
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn output_pool_primes_play_before_first_callback_without_training_on_silence() {
    let output = AudioWorkerPool::for_output(48_000, 48_000, Some(128), None);
    if thread::available_parallelism().map_or(1, usize::from) == 1 {
        assert!(output.is_none());
        return;
    }
    let mut pool = output.unwrap();
    assert!(
        pool.waves_executed() > 0,
        "first parallel render left to the audio callback"
    );
    assert_eq!(pool.callback_timing(), None);
    assert_eq!(pool.lpt_wave_count, 0);
    assert!(pool.owner_ewma_ns.iter().all(|&cost| cost == 0));

    let revision = dense_revision(8, false);
    let mut serial = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
    let mut live = Playback::try_from_prepared_with_session(revision).unwrap();
    serial.apply(PlaybackCommand::PlayFrom(256));
    live.apply(PlaybackCommand::PlayFrom(256));
    let mut expected = [[0.0; 2]; 128];
    let mut actual = [[0.0; 2]; 128];
    serial.render(&mut expected).unwrap();
    live.render_with_wave_executor(&mut actual, &mut pool)
        .unwrap();
    assert!(expected.iter().flatten().any(|&v| v != 0.0));
    assert_eq!(
        actual.map(|f| f.map(f32::to_bits)),
        expected.map(|f| f.map(f32::to_bits))
    );
    assert_eq!(live.position(), 384);
}

#[test]
fn worker_pool_matches_serial_bit_for_bit_on_flat_and_grouped_graphs() {
    for (tracks, grouped) in [(16, false), (16, true)] {
        let revision = dense_revision(tracks, grouped);
        let mut serial_runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut parallel_runtime = SessionPlayback::new(revision).unwrap();
        serial_runtime.apply(SessionPlaybackCommand::Play).unwrap();
        parallel_runtime
            .apply(SessionPlaybackCommand::Play)
            .unwrap();

        let mut serial_exec = SerialWaveExecutor::default();
        let mut pool = AudioWorkerPool::new(3, 48_000).unwrap();

        assert_eq!(pool.callback_timing(), None);
        pool.begin_callback_timing(Some(CallbackClock::prewarm_monotonic()));
        for _block in 0..8 {
            let mut expected = [[0.0_f32; 2]; 256];
            let mut actual = [[0.0_f32; 2]; 256];
            serial_runtime
                .render_with_wave_executor(&mut expected, &mut serial_exec)
                .unwrap();
            parallel_runtime
                .render_with_wave_executor(&mut actual, &mut pool)
                .unwrap();
            assert!(
                expected.iter().flatten().any(|s| s.abs() > 1e-6),
                "fixture must render audible non-zero signal (grouped={grouped})"
            );
            for (frame_idx, (e, a)) in expected.iter().zip(actual.iter()).enumerate() {
                assert_eq!(
                    [e[0].to_bits(), e[1].to_bits()],
                    [a[0].to_bits(), a[1].to_bits()],
                    "bit-exact mismatch at frame {frame_idx} (grouped={grouped}): expected={e:?}, actual={a:?}"
                );
            }
        }
        let totals = pool.callback_timing().unwrap();
        assert!(totals.parallel_waves > 0);
        assert!(totals.join_ns.is_some());
        assert_eq!(
            totals.worker_paused_ns.is_some(),
            cfg!(all(target_os = "macos", target_arch = "aarch64"))
        );
        pool.begin_callback_timing(Some(CallbackClock::unavailable()));
        let reset = pool.callback_timing().unwrap();
        assert_eq!(
            (reset.parallel_waves, reset.inline_waves, reset.join_ns),
            (0, 0, None)
        );
        pool.begin_callback_timing(None);
        assert_eq!(pool.callback_timing(), None);
    }
}

#[test]
fn worker_pool_gracefully_falls_back_with_zero_workers() {
    let mut pool = AudioWorkerPool::new(0, 48_000).unwrap();
    assert_eq!(pool.worker_count(), 0);
    let revision = dense_revision(8, false);
    let mut playback_a = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
    let mut playback_b = Playback::try_from_prepared_with_session(revision).unwrap();
    playback_a
        .try_apply_action(hex_engine::PlaybackAction::Transport(
            PlaybackCommand::PlayFrom(0),
        ))
        .unwrap();
    playback_b
        .try_apply_action(hex_engine::PlaybackAction::Transport(
            PlaybackCommand::PlayFrom(0),
        ))
        .unwrap();
    let mut out_a = [[0.0_f32; 2]; 256];
    let mut out_b = [[0.0_f32; 2]; 256];
    playback_a.render(&mut out_a).unwrap();
    playback_b
        .render_with_wave_executor(&mut out_b, &mut pool)
        .unwrap();
    assert_eq!(out_a, out_b);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn callback_with_worker_pool_allocates_zero_bytes_during_parallel_wave_render() {
    let revision = dense_revision(16, true);
    let playback = Playback::try_from_prepared_with_session(revision).unwrap();

    let (mut control, mut callback) = crate::prepared::channel_with_worker_pool(48_000, 3).unwrap();
    control.publish(playback).unwrap();
    control.command(PlaybackCommand::Play).unwrap();

    let mut output = [[0.0_f32; 2]; 256];
    // Warm up first three blocks so compensation history fills and enters block wave path.
    for _ in 0..3 {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    }
    assert!(output.iter().flatten().any(|s| s.abs() > 1e-6));

    let clock = CallbackClock::prewarm_monotonic();
    let info = allocation_counter::measure(|| {
        for _ in 0..4 {
            callback.begin_worker_timing(Some(clock));
            callback.begin_block();
            callback.render(&mut output).unwrap();
        }
    });
    assert_eq!(
        (
            info.count_total,
            info.bytes_total,
            info.count_current,
            info.bytes_current,
        ),
        (0, 0, 0, 0),
        "parallel wave callback rendering must perform zero heap allocations/deallocations"
    );
}

fn utility_chain(owner_id: u64, device_id: u64, linear_gain: f32) -> NativeRuntimeChain {
    use hex_lattice::{
        DeviceMeter, NativeDeviceDefinition, PreparedProcessorInstance, ProcessorChainOwner,
    };
    use hex_lattice_contract::{DeviceTypeId, ParameterValue};
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let state = hex_devices::utility::UTILITY_DEFINITION
        .patch_parameter(
            &state,
            hex_devices::utility::parameter::GAIN,
            ParameterValue::Float(linear_gain),
        )
        .unwrap();
    let matrix = hex_devices::utility::UTILITY_DEFINITION
        .prepare_matrix(&state)
        .unwrap();
    let instance = PreparedProcessorInstance {
        meter: Arc::new(DeviceMeter::default()),
        owner: ProcessorChainOwner::Track(owner_id),
        device_id,
        device_type: DeviceTypeId::from_static("hex.utility"),
        matrix,
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(Arc::new(state)),
        definition: None,
    };
    NativeRuntimeChain::new(vec![instance]).unwrap()
}

#[test]
fn saturated_queue_runs_tasks_inline_without_skipping_or_wedging_clock() {
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    // Replace worker 0's channel with a saturated unconsumed ring buffer
    // (capacity 1, full) so worker 0 cannot accept BeginWave,
    // while worker 1 remains live and healthy.
    let (mut saturated_tx, _parked_rx) = RingBuffer::new(1);
    saturated_tx
        .push(WorkerRequest::BeginWave {
            wave_epoch: 0,
            clock: WaveClockSpec::general(Arc::new(WaveClockWindow::default())),
            sample_timing: false,
            watch_pauses: false,
            worker_count: 2,
        })
        .unwrap();
    let (_unused_rep_tx, empty_rep_rx) = RingBuffer::new(4);
    let original_handle = pool.workers[0].handle.take();
    pool.workers[0].tx = saturated_tx;
    pool.workers[0].rx = empty_rep_rx;

    let input = [[0.5_f32, -0.25_f32]; 16];
    let expected_gain = 0.5_f32;
    let clock = pool.prepare_clock().expect("clock available");
    clock.history_len = 0;
    clock.incoming_len = 0;
    let mut slots = Vec::new();
    for owner_index in 0..8 {
        let chain = utility_chain(
            owner_index as u64 + 1,
            owner_index as u64 + 100,
            expected_gain,
        );
        let slot = pool
            .push_task(
                &input,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index,
                    chain,
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 1,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        slots.push((owner_index, slot));
    }

    pool.execute_staged();

    for (expected_owner, slot) in slots {
        let mut out = [[0.0_f32; 2]; 16];
        let (owner, chain, err) = pool.reclaim_task(slot, &mut out);
        assert_eq!(owner, expected_owner);
        assert_eq!(chain.len(), 1);
        assert!(err.is_none());
        for (actual, src) in out.iter().zip(&input) {
            assert!(
                (actual[0] - src[0] * expected_gain).abs() < 1e-5
                    && (actual[1] - src[1] * expected_gain).abs() < 1e-5,
                "task {expected_owner} must not be skipped on queue saturation: actual={actual:?}"
            );
        }
    }
    pool.finish_wave();

    // Clock Arc strong count must return to 1 so the next wave can borrow it.
    assert!(pool.prepare_clock().is_some());
    pool.finish_wave();

    // Clean up the replaced worker thread cleanly.
    pool.workers[0].handle = original_handle;
    drop(pool);
}

#[test]
fn worker_exited_reclaim_preserves_owner_index_without_overwriting_track_zero() {
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    let input = [[0.25_f32, -0.5_f32]; 8];
    let clock = pool.prepare_clock().expect("clock available");
    clock.history_len = 0;
    clock.incoming_len = 0;

    for owner_index in 0..6 {
        let chain = utility_chain(owner_index as u64 + 1, owner_index as u64 + 200, 1.0);
        pool.push_task(
            &input,
            hex_engine::wave_executor::WaveSlotSpec {
                owner_index,
                chain,
                frame_offset: 0,
                stage_start: 0,
                stage_end: 1,
                compensated: false,
                stage_arrivals: &[],
            },
        )
        .ok()
        .unwrap();
    }

    // Simulate worker 0 exiting early while holding slot 4 (owner_index == 4).
    let _lost = pool.slots[4].take();
    pool.workers[0].exited.store(true, Release);
    pool.shared.worker_exited.store(true, Release);

    let mut chains: Vec<NativeRuntimeChain> = (0..6).map(|_| NativeRuntimeChain::empty()).collect();
    let mut saw_slot_4_err = false;
    for slot in 0..6 {
        let mut out = [[0.0_f32; 2]; 8];
        let (owner, chain, err) = pool.reclaim_task(slot, &mut out);
        assert_eq!(owner, slot, "reclaim_task must preserve exact owner index");
        if slot == 4 {
            assert_eq!(err, Some(DeviceContractError::ProcessingStalled));
            assert!(chain.is_empty());
            saw_slot_4_err = true;
        } else {
            assert!(err.is_none());
            assert_eq!(chain.len(), 1);
        }
        chains[owner] = chain;
    }
    assert!(saw_slot_4_err);
    // Track 0's live chain must remain intact (never overwritten by slot 4's error).
    assert_eq!(chains[0].len(), 1);
    assert_eq!(pool.worker_count(), 0);
    pool.finish_wave();
}

#[test]
fn worker_shutdown_breaks_out_of_full_reply_queue_cleanly() {
    let shared = Arc::new(WorkerShared {
        longest_pause_ns: AtomicU64::new(0),
        worker_queues: vec![WorkerQueue::new()].into_boxed_slice(),
        wave_epoch: AtomicU64::new(0),
        abort_wave_epoch: AtomicU64::new(0),
        shutdown: AtomicBool::new(false),
        worker_exited: AtomicBool::new(false),
        worker_tasks_executed: AtomicU64::new(0),
        hold_one_task: AtomicBool::new(false),
        task_held: AtomicBool::new(false),
    });
    let parked = Arc::new(AtomicBool::new(false));
    let wakeup = Arc::new(WorkerWakeup::new().unwrap());
    let exited = Arc::new(AtomicBool::new(false));
    let (mut req_tx, req_rx) = RingBuffer::new(4);
    let (done_tx, _done_rx) = RingBuffer::new(MAX_WAVE_TASKS);
    // Capacity 1 reply queue, pre-filled and never drained so WaveDone spins in push_reply_until_shutdown.
    let (mut rep_tx, _rep_rx) = RingBuffer::new(1);
    rep_tx
        .push(WorkerReply::WaveDone {
            clock: Some(Arc::new(WaveClockWindow::default())),
        })
        .unwrap();

    let worker_shared = Arc::clone(&shared);
    let worker_parked = Arc::clone(&parked);
    let worker_wakeup = Arc::clone(&wakeup);
    let worker_exited = Arc::clone(&exited);
    let handle = thread::Builder::new()
        .name("hex-dsp-wave-shutdown-test".into())
        .spawn(move || {
            worker_loop(WorkerLoopArgs {
                workgroup: None,
                shared: worker_shared,
                worker_index: 0,
                parked: worker_parked,
                wakeup: worker_wakeup,
                worker_exited,
                rx: req_rx,
                tx: rep_tx,
                done_tx,
                period: worker_period(48_000, 48_000, None),
            })
        })
        .unwrap();

    let clock = Arc::new(WaveClockWindow::default());
    shared.worker_queues[0]
        .ready
        .push((0, Box::new(WaveTaskSlot::new_idle())))
        .ok()
        .unwrap();
    req_tx
        .push(WorkerRequest::BeginWave {
            wave_epoch: 1,
            clock: WaveClockSpec::general(clock),
            sample_timing: false,
            watch_pauses: false,
            worker_count: 1,
        })
        .unwrap();
    shared.wave_epoch.store(1, SeqCst);
    wakeup.signal();

    // Give worker a moment to finish the task and enter WaveDone spin-push.
    thread::sleep(Duration::from_millis(5));
    shared.shutdown.store(true, SeqCst);
    shared.wave_epoch.fetch_add(1, SeqCst);
    wakeup.signal();

    handle
        .join()
        .expect("worker thread must exit cleanly on shutdown");
    assert!(!exited.load(Acquire));
    assert!(!shared.worker_exited.load(Acquire));
}

#[test]
fn cold_idle_wakeup_via_semaphore_completes_promptly_and_matches_serial() {
    let revision = dense_revision(16, false);
    let mut serial_runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel_runtime = SessionPlayback::new(revision).unwrap();
    serial_runtime.apply(SessionPlaybackCommand::Play).unwrap();
    parallel_runtime
        .apply(SessionPlaybackCommand::Play)
        .unwrap();

    let mut serial_exec = SerialWaveExecutor::default();
    let mut pool = AudioWorkerPool::new(3, 48_000).unwrap();

    let wait_for_idle = |pool: &AudioWorkerPool| {
        let deadline = Instant::now() + Duration::from_millis(200);
        while !pool.workers.iter().all(|w| w.parked.load(Acquire)) {
            assert!(Instant::now() < deadline, "idle workers must park");
            thread::sleep(Duration::from_micros(200));
        }
    };
    assert!(HOT_SPIN_WINDOW <= Duration::from_micros(150));
    wait_for_idle(&pool);

    let mut expected = [[0.0_f32; 2]; 256];
    let mut actual = [[0.0_f32; 2]; 256];
    serial_runtime
        .render_with_wave_executor(&mut expected, &mut serial_exec)
        .unwrap();
    let wake_start = Instant::now();
    parallel_runtime
        .render_with_wave_executor(&mut actual, &mut pool)
        .unwrap();
    let cold_wave_elapsed = wake_start.elapsed();
    assert!(
        cold_wave_elapsed < Duration::from_millis(100),
        "cold-idle semaphore wakeup wave took {cold_wave_elapsed:?}"
    );
    assert!(
        pool.shared.worker_tasks_executed.load(Acquire) > 0,
        "parked workers must wake and execute stolen tasks"
    );
    // Exercise the post-render idle path too, with real work behind it.
    wait_for_idle(&pool);
    for (i, (e, a)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(
            [e[0].to_bits(), e[1].to_bits()],
            [a[0].to_bits(), a[1].to_bits()],
            "cold-wakeup bit mismatch at frame {i}"
        );
    }
}

#[test]
fn heterogeneous_load_work_stealing_distributes_tasks_and_matches_serial() {
    let mut pool = AudioWorkerPool::new(3, 48_000).unwrap();
    let mut serial = SerialWaveExecutor::default();
    let input = [[0.35_f32, -0.25_f32]; 256];
    let task_count = 16usize;

    let build_chain = |idx: usize| -> NativeRuntimeChain {
        use hex_lattice::{
            DeviceMeter, NativeDeviceDefinition, PreparedProcessorInstance, ProcessorChainOwner,
            StereoMatrix,
        };
        use hex_lattice_contract::DeviceTypeId;
        if idx == 0 {
            // One heavy straggler track with stacked 8x-oversampled Saturators.
            let mut instances = Vec::new();
            let ctx = hex_lattice::DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            };
            for stage in 0..8u64 {
                let state = hex_devices::saturator::SATURATOR_DEFINITION
                    .default_state()
                    .unwrap();
                let prepared = hex_devices::saturator::SATURATOR_DEFINITION
                    .prepare_processor(&state, &ctx)
                    .unwrap()
                    .unwrap();
                instances.push(PreparedProcessorInstance {
                    meter: Arc::new(DeviceMeter::default()),
                    owner: ProcessorChainOwner::Track(1),
                    device_id: 10 + stage,
                    device_type: DeviceTypeId::from_static("hex.saturator"),
                    matrix: StereoMatrix::identity(),
                    bypassed: false,
                    sample_rate: 48_000,
                    configuration: Some(Arc::new(state)),
                    definition: Some(Arc::from(prepared)),
                });
            }
            NativeRuntimeChain::new(instances).unwrap()
        } else {
            utility_chain(idx as u64 + 1, idx as u64 + 100, 0.5)
        }
    };

    let clock_s = serial.prepare_clock().unwrap();
    clock_s.history_len = 0;
    clock_s.incoming_len = 0;
    let clock_p = pool.prepare_clock().unwrap();
    clock_p.history_len = 0;
    clock_p.incoming_len = 0;

    let mut serial_slots = Vec::new();
    let mut pool_slots = Vec::new();
    for idx in 0..task_count {
        let chain_s = build_chain(idx);
        let chain_p = build_chain(idx);
        let stages = chain_s.len();
        serial_slots.push(
            serial
                .push_task(
                    &input,
                    hex_engine::wave_executor::WaveSlotSpec {
                        owner_index: idx,
                        chain: chain_s,
                        frame_offset: 0,
                        stage_start: 0,
                        stage_end: stages,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                )
                .ok()
                .unwrap(),
        );
        pool_slots.push(
            pool.push_task(
                &input,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: idx,
                    chain: chain_p,
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: stages,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap(),
        );
    }

    serial.execute_staged();
    pool.execute_staged();

    assert!(
        pool.shared.worker_tasks_executed.load(Acquire) > 0,
        "work-stealing workers must steal light tasks while heavy straggler runs"
    );
    for (s_slot, p_slot) in serial_slots.into_iter().zip(pool_slots) {
        let mut out_s = [[0.0_f32; 2]; 256];
        let mut out_p = [[0.0_f32; 2]; 256];
        let (owner_s, _, err_s) = serial.reclaim_task(s_slot, &mut out_s);
        let (owner_p, _, err_p) = pool.reclaim_task(p_slot, &mut out_p);
        assert_eq!(owner_s, owner_p);
        assert!(err_s.is_none() && err_p.is_none());
        for (e, a) in out_s.iter().zip(out_p.iter()) {
            assert_eq!(
                [e[0].to_bits(), e[1].to_bits()],
                [a[0].to_bits(), a[1].to_bits()]
            );
        }
    }
    serial.finish_wave();
    pool.finish_wave();
}

#[test]
fn late_acknowledgement_does_not_hold_audio_or_expose_the_next_wave() {
    let mut pool = AudioWorkerPool::new(2, 44_100).unwrap();
    pool.stall_budget = Duration::from_millis(5);
    // Hold both requests so the coordinator steals every slot deterministically.
    let mut endpoints = Vec::new();
    for worker in &mut pool.workers {
        let (tx, requests) = RingBuffer::new(4);
        let (replies, rx) = RingBuffer::new(4);
        worker.tx = tx;
        worker.rx = rx;
        endpoints.push((requests, replies));
    }

    let render = |pool: &mut AudioWorkerPool| {
        let input = [[0.5_f32, -0.25_f32]; 128];
        let clock = pool.prepare_clock().unwrap();
        clock.history_len = 0;
        clock.incoming_len = 0;
        let mut slots = Vec::new();
        for owner_index in 0..6 {
            let chain = utility_chain(owner_index as u64 + 1, owner_index as u64 + 300, 0.5);
            slots.push(
                pool.push_task(
                    &input,
                    hex_engine::wave_executor::WaveSlotSpec {
                        owner_index,
                        chain,
                        frame_offset: 0,
                        stage_start: 0,
                        stage_end: 1,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                )
                .ok()
                .unwrap(),
            );
        }

        pool.execute_staged();
        for (expected_owner, slot) in slots.into_iter().enumerate() {
            let mut out = [[0.0; 2]; 128];
            let (owner, chain, err) = pool.reclaim_task(slot, &mut out);
            assert_eq!(owner, expected_owner);
            assert_eq!(chain.len(), 1);
            assert!(err.is_none());
            for frame in out {
                assert!((frame[0] - 0.25).abs() < 1e-5 && (frame[1] + 0.125).abs() < 1e-5);
            }
        }
        pool.finish_wave();
    };
    render(&mut pool);
    assert_eq!(
        pool.shared.abort_wave_epoch.load(Acquire),
        0,
        "waited for the stall timeout"
    );
    assert!(
        pool.owner_ewma_ns[..6].iter().all(|&cost| cost > 0),
        "reclaimed work must inform the next dispatch: {:?}",
        &pool.owner_ewma_ns[..6]
    );
    // Normalize successful samples to a light load so thread preemption
    // cannot make the next dispatch assertion depend on wall-clock timing.
    for cost in &mut pool.owner_ewma_ns[..6] {
        *cost = (*cost).min(1_000);
    }
    assert_eq!(pool.worker_count(), 2);
    for (index, (mut requests, mut replies)) in endpoints.into_iter().enumerate() {
        let WorkerRequest::BeginWave { clock, .. } = requests.pop().unwrap();
        replies
            .push(WorkerReply::WaveDone {
                clock: clock.into_general(),
            })
            .unwrap();
        render(&mut pool);
        if index == 0 {
            assert_eq!(
                pool.waves_executed(),
                1,
                "late worker could steal new tasks"
            );
        }
    }
    assert_eq!(pool.waves_executed(), 2);
    assert_eq!(
        pool.lpt_cache[0].threads, 2,
        "one coordinator and one helper"
    );
}

#[test]
fn transient_stall_budget_expiration_preserves_live_chain_and_unwedged_clock() {
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    // Force a tiny stall budget so a heavy live worker task reliably exceeds it
    // while holding a live `Box<WaveTaskSlot>` and a shared `Arc<WaveClockWindow>`.
    pool.stall_budget = Duration::from_nanos(1);

    let build_heavy_chain = |owner_id: u64| -> NativeRuntimeChain {
        use hex_lattice::{
            DeviceMeter, NativeDeviceDefinition, PreparedProcessorInstance, ProcessorChainOwner,
            StereoMatrix,
        };
        use hex_lattice_contract::DeviceTypeId;
        let mut instances = Vec::new();
        let ctx = hex_lattice::DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &hex_lattice::TuningTable::default(),
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
        };
        for stage in 0..8u64 {
            let state = hex_devices::saturator::SATURATOR_DEFINITION
                .default_state()
                .unwrap();
            let prepared = hex_devices::saturator::SATURATOR_DEFINITION
                .prepare_processor(&state, &ctx)
                .unwrap()
                .unwrap();
            instances.push(PreparedProcessorInstance {
                meter: Arc::new(DeviceMeter::default()),
                owner: ProcessorChainOwner::Track(owner_id),
                device_id: owner_id * 100 + stage,
                device_type: DeviceTypeId::from_static("hex.saturator"),
                matrix: StereoMatrix::identity(),
                bypassed: false,
                sample_rate: 48_000,
                configuration: Some(Arc::new(state)),
                definition: Some(Arc::from(prepared)),
            });
        }
        NativeRuntimeChain::new(instances).unwrap()
    };

    let input = [[0.25_f32, -0.35_f32]; 256];
    let mut serial = SerialWaveExecutor::default();

    // Run two consecutive waves with a non-uniform clock (triggers `WaveClockSpec::General`)
    // so both live chain retention and `prepare_clock()` availability on subsequent
    // blocks are exercised end-to-end.
    for wave in 0..2usize {
        let clock_s = serial.prepare_clock().expect("serial clock available");
        clock_s.history_len = 0;
        clock_s.incoming_len = 256;
        // Tempo change across frames disables `uniform_clock()`, forcing `Arc<WaveClockWindow>` sharing.
        clock_s.incoming[0].present = true;
        clock_s.incoming[0].tempo_micro_bpm = Some(120_000_000);
        clock_s.incoming[1].present = true;
        clock_s.incoming[1].tempo_micro_bpm = Some(130_000_000);

        let clock_p = pool
            .prepare_clock()
            .expect("prepare_clock must never wedge after transient stall");
        clock_p.history_len = 0;
        clock_p.incoming_len = 256;
        clock_p.incoming[0].present = true;
        clock_p.incoming[0].tempo_micro_bpm = Some(120_000_000);
        clock_p.incoming[1].present = true;
        clock_p.incoming[1].tempo_micro_bpm = Some(130_000_000);
        assert!(
            clock_p.uniform_clock().is_none(),
            "test fixture must force General Arc<WaveClockWindow> sharing"
        );

        let mut serial_slots = Vec::new();
        let mut pool_slots = Vec::new();
        for owner_index in 0..6usize {
            let chain_s = build_heavy_chain(owner_index as u64 + 1);
            let chain_p = build_heavy_chain(owner_index as u64 + 1);
            let stages = chain_s.len();
            serial_slots.push(
                serial
                    .push_task(
                        &input,
                        hex_engine::wave_executor::WaveSlotSpec {
                            owner_index,
                            chain: chain_s,
                            frame_offset: 0,
                            stage_start: 0,
                            stage_end: stages,
                            compensated: false,
                            stage_arrivals: &[],
                        },
                    )
                    .ok()
                    .unwrap(),
            );
            pool_slots.push(
                pool.push_task(
                    &input,
                    hex_engine::wave_executor::WaveSlotSpec {
                        owner_index,
                        chain: chain_p,
                        frame_offset: 0,
                        stage_start: 0,
                        stage_end: stages,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                )
                .ok()
                .unwrap(),
            );
        }

        serial.execute_staged();
        pool.execute_staged();

        for (expected_owner, (s_slot, p_slot)) in
            serial_slots.into_iter().zip(pool_slots).enumerate()
        {
            let mut out_s = [[0.0_f32; 2]; 256];
            let mut out_p = [[0.0_f32; 2]; 256];
            let (owner_s, chain_s, err_s) = serial.reclaim_task(s_slot, &mut out_s);
            let (owner_p, chain_p, err_p) = pool.reclaim_task(p_slot, &mut out_p);
            assert_eq!(owner_s, expected_owner);
            assert_eq!(owner_p, expected_owner);
            assert!(err_s.is_none());
            assert!(
                err_p.is_none(),
                "wave {wave} track {expected_owner} must not fail on transient stall"
            );
            assert_eq!(
                chain_p.len(),
                chain_s.len(),
                "wave {wave} track {expected_owner} must retain live NativeRuntimeChain"
            );
            for (e, a) in out_s.iter().zip(out_p.iter()) {
                assert_eq!(
                    [e[0].to_bits(), e[1].to_bits()],
                    [a[0].to_bits(), a[1].to_bits()],
                    "wave {wave} track {expected_owner} output must match serial bit-for-bit"
                );
            }
        }
        serial.finish_wave();
        pool.finish_wave();
    }
}

#[test]
fn hung_live_worker_mid_dsp_aborts_within_recovery_budget_and_degrades_inline() {
    use hex_lattice::{
        DeviceMeter, DeviceResources, NativeProcessorRuntime, PreparedNativeProcessor,
        PreparedProcessorInstance, ProcessorChainOwner, StereoFrame, StereoMatrix,
    };
    use hex_lattice_contract::DeviceTypeId;
    use std::any::Any;
    use std::sync::{Condvar, Mutex};

    struct HangGateState {
        blocked_owner: Option<usize>,
        released: bool,
    }

    struct HangGate {
        coordinator_tid: thread::ThreadId,
        state: Mutex<HangGateState>,
        cvar: Condvar,
    }

    impl HangGate {
        fn release(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.released = true;
            self.cvar.notify_all();
        }
    }

    struct ReleaseOnDrop(Arc<HangGate>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    struct BlockingPrepared {
        owner_index: usize,
        gate: Arc<HangGate>,
    }

    struct BlockingRuntime {
        owner_index: usize,
        gate: Arc<HangGate>,
    }

    impl PreparedNativeProcessor for BlockingPrepared {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<BlockingRuntime>()
        }
        fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
            Box::new(BlockingRuntime {
                owner_index: self.owner_index,
                gate: Arc::clone(&self.gate),
            })
        }
    }

    impl NativeProcessorRuntime for BlockingRuntime {
        fn process_block(&mut self, frames: &mut [StereoFrame], _resources: &dyn DeviceResources) {
            for frame in frames.iter_mut() {
                frame[0] *= 0.5;
                frame[1] *= 0.5;
            }
            if thread::current().id() == self.gate.coordinator_tid {
                // On the coordinator's first slot, wait briefly until a worker
                // enters `process_block` and holds its `WaveTaskSlot` so the
                // hung-worker scenario is deterministic under any scheduler order.
                if self.owner_index == 0 {
                    let guard = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = self
                        .gate
                        .cvar
                        .wait_timeout_while(guard, Duration::from_secs(1), |s| {
                            s.blocked_owner.is_none() && !s.released
                        });
                }
                return;
            }
            let mut guard = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.blocked_owner.is_none() && !guard.released {
                guard.blocked_owner = Some(self.owner_index);
                self.gate.cvar.notify_all();
                drop(self.gate.cvar.wait_while(guard, |s| !s.released));
            }
        }
        fn reset(&mut self) {}
        fn can_copy_history_from(&self, _previous: &dyn NativeProcessorRuntime) -> bool {
            false
        }
        fn copy_history_from(&mut self, _previous: &dyn NativeProcessorRuntime) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    let gate = Arc::new(HangGate {
        coordinator_tid: thread::current().id(),
        state: Mutex::new(HangGateState {
            blocked_owner: None,
            released: false,
        }),
        cvar: Condvar::new(),
    });
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    // Drop `_release_guard` before `pool` so the simulated hung worker always
    // unblocks prior to `AudioWorkerPool::drop` joining worker threads.
    let _release_guard = ReleaseOnDrop(Arc::clone(&gate));
    pool.stall_budget = Duration::from_millis(5);
    pool.set_live_worker_recovery_budget(Duration::from_millis(20));

    let input = [[0.5_f32, -0.25_f32]; 16];
    let clock = pool.prepare_clock().expect("clock available for wave 1");
    clock.history_len = 0;
    clock.incoming_len = 16;
    clock.incoming[0].present = true;
    clock.incoming[0].tempo_micro_bpm = Some(120_000_000);
    clock.incoming[1].present = true;
    clock.incoming[1].tempo_micro_bpm = Some(130_000_000);

    let mut wave1_slots = Vec::new();
    for owner_index in 0..6usize {
        let prepared: Arc<dyn PreparedNativeProcessor> = Arc::new(BlockingPrepared {
            owner_index,
            gate: Arc::clone(&gate),
        });
        let instance = PreparedProcessorInstance {
            meter: Arc::new(DeviceMeter::default()),
            owner: ProcessorChainOwner::Track(owner_index as u64 + 1),
            device_id: owner_index as u64 + 400,
            device_type: DeviceTypeId::from_static("hex.test.blocking"),
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: None,
            definition: Some(prepared),
        };
        let chain = NativeRuntimeChain::new(vec![instance]).unwrap();
        let slot = pool
            .push_task(
                &input,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index,
                    chain,
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 1,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        wave1_slots.push((owner_index, slot));
    }

    let start = Instant::now();
    pool.execute_staged();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "live-worker stall recovery must exit within bounded budget, took {elapsed:?}"
    );

    let blocked_owner = gate
        .state
        .lock()
        .unwrap()
        .blocked_owner
        .expect("a live worker must have entered mid-DSP holding a WaveTaskSlot");
    assert!(
        pool.shared.worker_exited.load(Acquire),
        "timed-out live-worker recovery must degrade pool to inline fallback"
    );
    assert_eq!(pool.worker_count(), 0);
    assert!(
        pool.workers.iter().any(|w| w.exited.load(Acquire)),
        "hung dispatched worker must be marked exited"
    );

    for (expected_owner, slot) in wave1_slots {
        let mut out = [[0.0_f32; 2]; 16];
        let (owner, chain, err) = pool.reclaim_task(slot, &mut out);
        assert_eq!(owner, expected_owner);
        if expected_owner == blocked_owner {
            assert!(chain.is_empty());
            assert_eq!(err, Some(DeviceContractError::ProcessingStalled));
        } else {
            assert_eq!(chain.len(), 1);
            assert!(err.is_none());
            for (actual, src) in out.iter().zip(&input) {
                assert!(
                    (actual[0] - src[0] * 0.5).abs() < 1e-5
                        && (actual[1] - src[1] * 0.5).abs() < 1e-5,
                    "unaffected task {expected_owner} must still process audio: actual={actual:?}"
                );
            }
        }
    }
    pool.finish_wave();

    // While the hung worker is still blocked holding its old slot and clock Arc,
    // subsequent waves must execute cleanly inline without wedging.
    let clock2 = pool
        .prepare_clock()
        .expect("clock must remain available for inline fallback waves");
    clock2.history_len = 0;
    clock2.incoming_len = 0;
    let mut wave2_slots = Vec::new();
    for owner_index in 0..6usize {
        let chain = utility_chain(owner_index as u64 + 1, owner_index as u64 + 500, 0.5);
        let slot = pool
            .push_task(
                &input,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index,
                    chain,
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 1,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        wave2_slots.push((owner_index, slot));
    }
    let wave2_start = Instant::now();
    pool.execute_staged();
    assert!(
        wave2_start.elapsed() < Duration::from_millis(100),
        "subsequent inline fallback wave must complete promptly"
    );
    for (expected_owner, slot) in wave2_slots {
        let mut out = [[0.0_f32; 2]; 16];
        let (owner, chain, err) = pool.reclaim_task(slot, &mut out);
        assert_eq!(owner, expected_owner);
        assert_eq!(chain.len(), 1);
        assert!(err.is_none());
        for (actual, src) in out.iter().zip(&input) {
            assert!(
                (actual[0] - src[0] * 0.5).abs() < 1e-5 && (actual[1] - src[1] * 0.5).abs() < 1e-5,
                "wave 2 task {expected_owner} must run inline cleanly: actual={actual:?}"
            );
        }
    }
    pool.finish_wave();

    // Unblock the simulated hung worker and join all worker threads cleanly.
    drop(_release_guard);
    drop(pool);
}

/// macOS can pause a worker for a few hundred milliseconds, for example while it
/// checks a freshly built program. That is a dropout, not a lost track.
#[test]
fn worker_paused_for_300_ms_returns_its_track_and_keeps_the_pool() {
    use hex_lattice::{
        DeviceMeter, DeviceResources, NativeProcessorRuntime, PreparedNativeProcessor,
        PreparedProcessorInstance, ProcessorChainOwner, StereoFrame, StereoMatrix,
    };
    use hex_lattice_contract::DeviceTypeId;
    use std::{any::Any, sync::atomic::AtomicBool, thread};

    const PAUSE: Duration = Duration::from_millis(300);

    #[derive(Clone)]
    struct Pausing {
        coordinator: thread::ThreadId,
        paused: Arc<AtomicBool>,
    }

    impl PreparedNativeProcessor for Pausing {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<Self>()
        }
        fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
            Box::new(self.clone())
        }
    }

    impl NativeProcessorRuntime for Pausing {
        fn process_block(&mut self, frames: &mut [StereoFrame], _resources: &dyn DeviceResources) {
            for frame in frames.iter_mut() {
                *frame = frame.map(|sample| sample * 0.5);
            }
            if thread::current().id() != self.coordinator {
                if !self.paused.swap(true, SeqCst) {
                    thread::sleep(PAUSE);
                }
                return;
            }
            // Leave the coordinator's work pending until a worker holds a track.
            let start = Instant::now();
            while !self.paused.load(Acquire) && start.elapsed() < Duration::from_secs(1) {
                thread::yield_now();
            }
        }
        fn reset(&mut self) {}
        fn can_copy_history_from(&self, _previous: &dyn NativeProcessorRuntime) -> bool {
            false
        }
        fn copy_history_from(&mut self, _previous: &dyn NativeProcessorRuntime) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    let processor = Pausing {
        coordinator: thread::current().id(),
        paused: Arc::default(),
    };
    let mut chains: Vec<_> = (0..6u64)
        .map(|owner| {
            NativeRuntimeChain::new(vec![PreparedProcessorInstance {
                meter: Arc::new(DeviceMeter::default()),
                owner: ProcessorChainOwner::Track(owner + 1),
                device_id: owner + 1,
                device_type: DeviceTypeId::from_static("hex.test.pausing"),
                matrix: StereoMatrix::identity(),
                bypassed: false,
                sample_rate: 48_000,
                configuration: None,
                definition: Some(Arc::new(processor.clone())),
            }])
            .unwrap()
        })
        .collect();
    let input = [[0.5_f32, -0.25_f32]; 16];
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    let workers = pool.worker_count();

    for block in 0..2 {
        let clock = pool.prepare_clock().expect("clock available");
        clock.history_len = 0;
        clock.incoming_len = 0;
        let slots: Vec<_> = std::mem::take(&mut chains)
            .into_iter()
            .enumerate()
            .map(|(owner_index, chain)| {
                pool.push_task(
                    &input,
                    hex_engine::wave_executor::WaveSlotSpec {
                        owner_index,
                        chain,
                        frame_offset: 0,
                        stage_start: 0,
                        stage_end: 1,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                )
                .ok()
                .unwrap()
            })
            .collect();
        pool.execute_staged();
        assert!(processor.paused.load(Acquire), "no worker was paused");
        for (track, slot) in slots.into_iter().enumerate() {
            let mut out = [[0.0_f32; 2]; 16];
            let (owner, chain, error) = pool.reclaim_task(slot, &mut out);
            assert_eq!((owner, error), (track, None), "block {block}");
            assert_eq!(chain.len(), 1, "block {block} lost the devices of {track}");
            assert_eq!(out, [[0.25, -0.125]; 16], "block {block} track {track}");
            chains.push(chain);
        }
        pool.finish_wave();
        assert_eq!(pool.worker_count(), workers, "block {block}");
    }
}

#[test]
fn portable_lock_free_wakeup_signals_and_times_out_without_mutex() {
    let wakeup = Arc::new(sync::PortableWakeup::new());
    wakeup.register_current_thread();

    // Timeout with zero tokens returns false promptly.
    let t0 = Instant::now();
    assert!(!wakeup.wait_timeout(Duration::from_millis(2)));
    assert!(t0.elapsed() < Duration::from_millis(100));

    // Pre-signaled token is consumed immediately without blocking.
    wakeup.signal();
    assert!(wakeup.wait_timeout(Duration::from_millis(2)));

    // Cross-thread signal unparks a waiting worker cleanly.
    let worker_wakeup = Arc::new(sync::PortableWakeup::new());
    let ready = Arc::new(AtomicBool::new(false));
    let w_copy = Arc::clone(&worker_wakeup);
    let r_copy = Arc::clone(&ready);
    let handle = thread::spawn(move || {
        w_copy.register_current_thread();
        r_copy.store(true, Release);
        w_copy.wait();
        42_u32
    });
    while !ready.load(Acquire) {
        thread::yield_now();
    }
    thread::sleep(Duration::from_millis(2));
    worker_wakeup.signal();
    assert_eq!(handle.join().unwrap(), 42);
}

#[test]
fn lpt_affinity_caches_steady_state_plan_and_matches_serial() {
    let revision = dense_revision(16, true);
    let mut serial_runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel_runtime = SessionPlayback::new(revision).unwrap();
    serial_runtime.apply(SessionPlaybackCommand::Play).unwrap();
    parallel_runtime
        .apply(SessionPlaybackCommand::Play)
        .unwrap();

    let mut serial_exec = SerialWaveExecutor::default();
    let mut pool = AudioWorkerPool::new(3, 48_000).unwrap();

    // Run past the 40-wave fast EWMA warmup so the steady-state LPT plan stabilizes and caches.
    for block in 0..46 {
        let mut expected = [[0.0_f32; 2]; 256];
        let mut actual = [[0.0_f32; 2]; 256];
        serial_runtime
            .render_with_wave_executor(&mut expected, &mut serial_exec)
            .unwrap();
        parallel_runtime
            .render_with_wave_executor(&mut actual, &mut pool)
            .unwrap();
        for (frame_idx, (e, a)) in expected.iter().zip(actual.iter()).enumerate() {
            assert_eq!(
                [e[0].to_bits(), e[1].to_bits()],
                [a[0].to_bits(), a[1].to_bits()],
                "LPT mismatch at block {block} frame {frame_idx}"
            );
        }
    }
    assert!(
        pool.owner_ewma_ns.iter().any(|&ns| ns > 0),
        "EWMA sampling must populate per-track durations"
    );
    assert!(
        !pool.lpt_plan_dirty && pool.lpt_cache[0].total >= 16,
        "steady-state LPT partition must be cached after warmup"
    );
}

#[test]
fn lpt_cache_retains_three_distinct_wave_topologies_without_thrashing() {
    let mut pool = AudioWorkerPool::new(3, 48_000).unwrap();
    pool.lpt_plan_dirty = false;
    for (i, ewma) in pool.owner_ewma_ns.iter_mut().enumerate().take(32) {
        *ewma = 5_000 + (i as u32) * 200;
    }

    let pass0: Vec<usize> = (0..22).collect();
    let pass1: Vec<usize> = (22..36).collect();
    let pass2: Vec<usize> = (36..44).collect();
    let waves = [&pass0[..], &pass1[..], &pass2[..]];

    // Populate all 3 passes on the first callback cycle.
    for owners in waves {
        pool.slot_owners[..owners.len()].copy_from_slice(owners);
        pool.apply_plan_for_wave(owners.len(), 4);
    }
    assert_eq!(pool.lpt_cache[0].total, 22);
    assert_eq!(pool.lpt_cache[1].total, 14);
    assert_eq!(pool.lpt_cache[2].total, 8);

    // Subsequent cycles must hit their existing cache slots without overwriting any entry.
    let expected_slots = [0usize, 1, 2];
    for _ in 0..5 {
        for (owners, &expected_slot) in waves.iter().zip(expected_slots.iter()) {
            pool.slot_owners[..owners.len()].copy_from_slice(owners);
            pool.apply_plan_for_wave(owners.len(), 4);
            assert_eq!(pool.lpt_last_hit, Some(expected_slot));
        }
    }
}

struct TempStreamWav {
    path: std::path::PathBuf,
    frames: u64,
    rate: u32,
}

impl TempStreamWav {
    fn new(frames: u32, rate: u32) -> Self {
        use std::io::Write;
        let data_bytes = frames.checked_mul(4).unwrap();
        let path = crate::test_temp::unique_file_path("hex-worker-pool-stream", "wav");
        let mut file = std::fs::File::create(&path).unwrap();
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&rate.checked_mul(4).unwrap().to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for frame in 0..frames {
            let phase = frame as f32 * 0.017;
            let left = (phase.sin() * 6_000.0) as i16;
            let right = ((phase * 1.13).cos() * 6_000.0) as i16;
            bytes.extend_from_slice(&left.to_le_bytes());
            bytes.extend_from_slice(&right.to_le_bytes());
        }
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        Self {
            path,
            frames: u64::from(frames),
            rate,
        }
    }

    fn definition(
        &self,
        asset: hex_project::AssetId,
        generation: u64,
    ) -> hex_stream::SourceDefinition {
        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1024 * 1024, self.frames, 32, 32768),
            1024 * 1024,
        );
        let verified = hex_media::VerifiedWavReader::open(&self.path, limits).unwrap();
        let metadata = hex_engine::StreamedSourceMetadata::new(
            hex_engine::StreamSourceKey::new(generation, asset),
            self.rate,
            self.rate,
            self.frames,
            self.frames,
            hex_project::IDENTITY_CONVERSION,
            *verified.fingerprint(),
        )
        .unwrap();
        hex_stream::SourceDefinition::new(self.path.clone(), metadata, limits)
    }
}

impl Drop for TempStreamWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn reserve_test_graph(control: &mut crate::prepared::Control) {
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
        .unwrap();
}

fn setup_streamed_callback(
    worker_count: usize,
    wav: &TempStreamWav,
    track_count: usize,
) -> (
    Box<crate::prepared::Control>,
    Box<crate::prepared::Callback>,
    crate::AudioCandidateDomainToken,
) {
    const RATE: u32 = 48_000;
    const GENERATION: u64 = 11;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 128).unwrap();
    let mut definitions = Vec::with_capacity(track_count);
    let mut sources = BTreeMap::new();
    for i in 0..track_count {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("stream-{i}"),
                    path: wav.path.clone(),
                    source_sample_rate: RATE,
                    source_frames: wav.frames,
                    playback_frames: wav.frames,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let def = wav.definition(asset, GENERATION);
        sources.insert(
            asset,
            hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(def.metadata.clone())),
        );
        definitions.push(def);
        for state in [
            hex_devices::eq::test_support::banded_state(),
            hex_devices::filter::DEFINITION.default_state().unwrap(),
            hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        ] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }))
                .unwrap();
        }
    }
    let store = hex_engine::native_device_resources::ResidentDeviceAssets::default();
    let cancel = AtomicBool::new(false);
    let resources =
        hex_engine::native_device_resources::PreparedDeviceResources::prepare_on_control(
            &store,
            editor.project(),
            1_000_000,
            &cancel,
        )
        .unwrap();
    let revision =
        hex_engine::PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            editor.project(),
            &sources,
            GENERATION,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 100_000,
                cancel: &cancel,
            },
        )
        .unwrap();
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources).unwrap();

    let (control, callback) = if worker_count == 0 {
        crate::prepared::channel(RATE).unwrap()
    } else {
        crate::prepared::channel_with_worker_pool(RATE, worker_count).unwrap()
    };
    let mut control = Box::new(control);
    let mut callback = Box::new(callback);
    control.enable_native_custody().unwrap();
    reserve_test_graph(&mut control);
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 32 * 1024 * 1024,
                max_construction_peak_data_bytes: 32 * 1024 * 1024,
            },
            track_count * 2,
            65_536,
        )
        .unwrap();
    let mut runtime = hex_stream::StreamRuntime::new(
        hex_stream::StreamConfig::with_pool_pages(track_count * 4 + 4),
        definitions,
    )
    .unwrap();
    runtime
        .wait_until_ready(Duration::from_secs(2))
        .expect("stream runtime ready");
    let domain_pair = runtime.split().ok().expect("split stream runtime");
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            domain_pair,
            hex_stream::StreamReadinessReservation {
                extents_per_role: track_count * 2,
            },
        )
        .unwrap_or_else(|_| panic!("register streamed domain"));
    callback.begin_block();
    control
        .publish_with_admission_and_source_on_control(
            playback,
            crate::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: GENERATION,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    (control, callback, domain)
}

#[cfg(feature = "allocation-probe")]
fn wait_for_stream_playback(
    control: &crate::prepared::Control,
    callback: &mut crate::prepared::Callback,
) {
    let mut output = [[0.0_f32; 2]; 256];
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while control.status.position.load(Acquire) == 0 {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for streamed playback readiness"
        );
        thread::yield_now();
    }
}

#[test]
fn streamed_multi_track_worker_pool_matches_serial_bit_for_bit() {
    let wav = TempStreamWav::new(4096, 48_000);
    let (mut serial_control, mut serial_cb, serial_domain) = setup_streamed_callback(0, &wav, 8);
    let (mut parallel_control, mut parallel_cb, parallel_domain) =
        setup_streamed_callback(3, &wav, 8);

    // Wait for both independent stream workers to deliver initial pages and
    // start playback before comparing synchronized blocks.
    let mut serial_blocks = Vec::new();
    let mut parallel_blocks = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while serial_blocks.len() < 4 {
        let mut out = [[0.0_f32; 2]; 256];
        let before = serial_control.status.position.load(Acquire);
        serial_cb.begin_block();
        serial_cb.render(&mut out).unwrap();
        if serial_control.status.position.load(Acquire) > before {
            serial_blocks.push(out);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "serial stream ready (applied={:?}, rejected={:?}, pos={})",
            serial_control.status.applied_revision.load(Acquire),
            serial_control.status.rejected_revision(),
            serial_control.status.position.load(Acquire),
        );
        thread::yield_now();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while parallel_blocks.len() < 4 {
        let mut out = [[0.0_f32; 2]; 256];
        let before = parallel_control.status.position.load(Acquire);
        parallel_cb.begin_block();
        parallel_cb.render(&mut out).unwrap();
        if parallel_control.status.position.load(Acquire) > before {
            parallel_blocks.push(out);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "parallel stream ready"
        );
        thread::yield_now();
    }

    assert!(
        parallel_cb.wave_pool_waves_executed() > 0,
        "streamed multi-track playback must dispatch parallel waves to AudioWorkerPool"
    );
    for (block_idx, (expected, actual)) in
        serial_blocks.iter().zip(parallel_blocks.iter()).enumerate()
    {
        assert!(
            expected.iter().flatten().any(|s| s.abs() > 1e-6),
            "streamed block {block_idx} must contain audible signal"
        );
        for (frame_idx, (e, a)) in expected.iter().zip(actual.iter()).enumerate() {
            assert_eq!(
                [e[0].to_bits(), e[1].to_bits()],
                [a[0].to_bits(), a[1].to_bits()],
                "streamed bit-exact mismatch at block {block_idx} frame {frame_idx}: expected={e:?}, actual={a:?}"
            );
        }
    }
    let _ = (serial_domain, parallel_domain);
    serial_control.reclaim();
    parallel_control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn streamed_multi_track_worker_pool_allocates_zero_bytes() {
    let wav = TempStreamWav::new(4096, 48_000);
    let (mut control, mut callback, _domain) = setup_streamed_callback(3, &wav, 8);
    wait_for_stream_playback(&control, &mut callback);

    let mut output = [[0.0_f32; 2]; 256];
    let waves_before = callback.wave_pool_waves_executed();
    let info = allocation_counter::measure(|| {
        for _ in 0..4 {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        }
    });
    assert!(
        callback.wave_pool_waves_executed() > waves_before,
        "measured streamed blocks must dispatch parallel waves"
    );
    assert!(output.iter().flatten().any(|s| s.abs() > 1e-6));
    assert_eq!(
        (
            info.count_total,
            info.bytes_total,
            info.count_current,
            info.bytes_current,
        ),
        (0, 0, 0, 0),
        "streamed parallel wave callback rendering must perform zero heap allocations/deallocations"
    );
    control.reclaim();
}

#[test]
#[ignore = "manual --release benchmark for 48-track worker pool before/after comparison"]
fn benchmark_48_track_wave_pool_release() {
    const RATE: u32 = 48_000;
    const BLOCK_FRAMES: usize = 256;
    const WARMUP_BLOCKS: usize = 60;
    const MEASURED_BLOCKS: usize = 300;
    const TOTAL_FRAMES: usize = (WARMUP_BLOCKS + MEASURED_BLOCKS + 16) * BLOCK_FRAMES;

    let build_bench_revision = |heterogeneous: bool| -> Arc<PreparedRevision> {
        let mut editor = Editor::new(Project::new(RATE).unwrap(), 128).unwrap();
        let mut media = BTreeMap::new();
        let mut tracks = Vec::with_capacity(48);
        for i in 0..48usize {
            let Created::Imported { track, asset, .. } = editor
                .execute(Command::from(
                    hex_project::ClipCommand::ImportPreparedAudioTrack {
                        name: format!("bench-track-{i}"),
                        path: format!("memory/bench-track-{i}.wav").into(),
                        source_sample_rate: RATE,
                        source_frames: TOTAL_FRAMES as u64,
                        playback_frames: TOTAL_FRAMES as u64,
                        conversion_version: hex_project::IDENTITY_CONVERSION,
                    },
                ))
                .unwrap()
            else {
                panic!("expected imported track");
            };
            let frames: Vec<Frame> = (0..TOTAL_FRAMES)
                .map(|n| {
                    let phase = n as f32 * (0.011 + i as f32 * 0.0017);
                    [phase.sin() * 0.06, (phase * 1.07).cos() * 0.06]
                })
                .collect();
            media.insert(asset, Audio::new(RATE, frames).unwrap());
            let mut states = vec![
                hex_devices::eq::test_support::banded_state(),
                hex_devices::filter::DEFINITION.default_state().unwrap(),
                hex_devices::compressor::COMPRESSOR_DEFINITION
                    .default_state()
                    .unwrap(),
            ];
            if heterogeneous && i < 6 {
                for _ in 0..3 {
                    states.push(
                        hex_devices::saturator::SATURATOR_DEFINITION
                            .default_state()
                            .unwrap(),
                    );
                }
            }
            for state in states {
                editor
                    .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                        track,
                        before: None,
                        state,
                    }))
                    .unwrap();
            }
            tracks.push(track);
        }
        let Created::Track(group_a) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[0..8]).unwrap(),
                name: "group-a".into(),
            }))
            .unwrap()
        else {
            panic!("expected group a");
        };
        let Created::Track(group_b) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[8..16]).unwrap(),
                name: "group-b".into(),
            }))
            .unwrap()
        else {
            panic!("expected group b");
        };
        for group in [group_a, group_b] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track: group,
                    before: None,
                    state: hex_devices::compressor::COMPRESSOR_DEFINITION
                        .default_state()
                        .unwrap(),
                }))
                .unwrap();
        }
        for r in 0..2 {
            let Created::ReturnTrack(ret) = editor
                .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: format!("ret-{r}"),
                }))
                .unwrap()
            else {
                panic!("expected return");
            };
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: ret,
                        before: None,
                        state: hex_devices::reverb::REVERB_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ))
                .unwrap();
            for group in [group_a, group_b] {
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                        track: group,
                        return_track: ret,
                        gain: 0.25,
                    }))
                    .unwrap();
            }
        }
        Arc::new(
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap(),
        )
    };

    for (label, heterogeneous) in [
        ("homogeneous_48_tracks_2_groups_2_returns", false),
        ("heterogeneous_48_tracks_6_heavy_2_groups_2_returns", true),
    ] {
        let revision = build_bench_revision(heterogeneous);

        let mut serial_rt = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        serial_rt.apply(SessionPlaybackCommand::Play).unwrap();
        let mut serial_exec = SerialWaveExecutor::default();
        let mut out = [[0.0_f32; 2]; BLOCK_FRAMES];
        for _ in 0..WARMUP_BLOCKS {
            serial_rt
                .render_with_wave_executor(&mut out, &mut serial_exec)
                .unwrap();
        }
        let mut serial_ns = Vec::with_capacity(MEASURED_BLOCKS);
        for _ in 0..MEASURED_BLOCKS {
            let t0 = Instant::now();
            serial_rt
                .render_with_wave_executor(&mut out, &mut serial_exec)
                .unwrap();
            serial_ns.push(t0.elapsed().as_nanos() as u64);
        }
        assert!(out.iter().flatten().any(|s| s.abs() > 1e-6));

        serial_ns.sort_unstable();
        let serial_med = serial_ns[MEASURED_BLOCKS / 2] as f64 / 1000.0;
        let serial_mean = serial_ns.iter().sum::<u64>() as f64 / (MEASURED_BLOCKS as f64 * 1000.0);
        let serial_p99 = serial_ns[(MEASURED_BLOCKS * 99) / 100] as f64 / 1000.0;
        println!(
            "[{label}] rate={RATE}Hz frames={BLOCK_FRAMES} warmup={WARMUP_BLOCKS} measured={MEASURED_BLOCKS}\n  \
             serial      : median={serial_med:.1}us mean={serial_mean:.1}us p99={serial_p99:.1}us"
        );

        for worker_count in [3usize, 4, 7] {
            let mut parallel_rt = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            parallel_rt.apply(SessionPlaybackCommand::Play).unwrap();
            let mut pool = AudioWorkerPool::new(worker_count, RATE).unwrap();
            for _ in 0..WARMUP_BLOCKS {
                parallel_rt
                    .render_with_wave_executor(&mut out, &mut pool)
                    .unwrap();
            }
            let mut parallel_ns = Vec::with_capacity(MEASURED_BLOCKS);
            for _ in 0..MEASURED_BLOCKS {
                let t0 = Instant::now();
                parallel_rt
                    .render_with_wave_executor(&mut out, &mut pool)
                    .unwrap();
                parallel_ns.push(t0.elapsed().as_nanos() as u64);
            }
            assert!(out.iter().flatten().any(|s| s.abs() > 1e-6));

            parallel_ns.sort_unstable();
            let par_med = parallel_ns[MEASURED_BLOCKS / 2] as f64 / 1000.0;
            let par_mean =
                parallel_ns.iter().sum::<u64>() as f64 / (MEASURED_BLOCKS as f64 * 1000.0);
            let par_p99 = parallel_ns[(MEASURED_BLOCKS * 99) / 100] as f64 / 1000.0;
            println!(
                "  parallel({worker_count}w): median={par_med:.1}us mean={par_mean:.1}us p99={par_p99:.1}us speedup={:.2}x",
                serial_med / par_med
            );
        }
    }
}

#[test]
fn worker_threads_enter_realtime_callback_guard_during_dsp() {
    use hex_lattice::{
        DeviceMeter, DeviceResources, NativeProcessorRuntime, PreparedNativeProcessor,
        PreparedProcessorInstance, ProcessorChainOwner, StereoFrame, StereoMatrix,
    };
    use hex_lattice_contract::DeviceTypeId;
    use std::any::Any;
    use std::sync::atomic::AtomicUsize;

    struct RtGuardProbePrepared {
        coordinator_tid: thread::ThreadId,
        worker_in_rt: Arc<AtomicUsize>,
        worker_outside_rt: Arc<AtomicUsize>,
    }

    struct RtGuardProbeRuntime {
        coordinator_tid: thread::ThreadId,
        worker_in_rt: Arc<AtomicUsize>,
        worker_outside_rt: Arc<AtomicUsize>,
    }

    impl PreparedNativeProcessor for RtGuardProbePrepared {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<RtGuardProbeRuntime>()
        }
        fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
            Box::new(RtGuardProbeRuntime {
                coordinator_tid: self.coordinator_tid,
                worker_in_rt: Arc::clone(&self.worker_in_rt),
                worker_outside_rt: Arc::clone(&self.worker_outside_rt),
            })
        }
    }

    impl NativeProcessorRuntime for RtGuardProbeRuntime {
        fn process_block(&mut self, _frames: &mut [StereoFrame], _resources: &dyn DeviceResources) {
            if thread::current().id() != self.coordinator_tid {
                if hex_lattice_contract::is_in_realtime_callback() {
                    self.worker_in_rt.fetch_add(1, Relaxed);
                } else {
                    self.worker_outside_rt.fetch_add(1, Relaxed);
                }
            }
        }
        fn reset(&mut self) {}
        fn can_copy_history_from(&self, _previous: &dyn NativeProcessorRuntime) -> bool {
            false
        }
        fn copy_history_from(&mut self, _previous: &dyn NativeProcessorRuntime) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    let worker_in_rt = Arc::new(AtomicUsize::new(0));
    let worker_outside_rt = Arc::new(AtomicUsize::new(0));
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    let input = [[0.25_f32, -0.25_f32]; 32];
    // The coordinator may legally claim every task before a worker wakes.
    // Retry whole waves outside DSP, keeping observations from every attempt.
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    loop {
        let mut slots = Vec::new();
        for owner_index in 0..6usize {
            let prepared: Arc<dyn PreparedNativeProcessor> = Arc::new(RtGuardProbePrepared {
                coordinator_tid: thread::current().id(),
                worker_in_rt: Arc::clone(&worker_in_rt),
                worker_outside_rt: Arc::clone(&worker_outside_rt),
            });
            let instance = PreparedProcessorInstance {
                meter: Arc::new(DeviceMeter::default()),
                owner: ProcessorChainOwner::Track(owner_index as u64 + 1),
                device_id: owner_index as u64 + 900,
                device_type: DeviceTypeId::from_static("hex.test.rt_guard_probe"),
                matrix: StereoMatrix::identity(),
                bypassed: false,
                sample_rate: 48_000,
                configuration: None,
                definition: Some(prepared),
            };
            let chain = NativeRuntimeChain::new(vec![instance]).unwrap();
            let slot = pool
                .push_task(
                    &input,
                    hex_engine::wave_executor::WaveSlotSpec {
                        owner_index,
                        chain,
                        frame_offset: 0,
                        stage_start: 0,
                        stage_end: 1,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                )
                .ok()
                .unwrap();
            slots.push(slot);
        }
        pool.execute_staged();
        let mut out = [[0.0_f32; 2]; 32];
        for slot in slots {
            let (_, _, err) = pool.reclaim_task(slot, &mut out);
            assert!(err.is_none());
        }
        pool.finish_wave();
        if worker_in_rt.load(Acquire) > 0
            || worker_outside_rt.load(Acquire) > 0
            || std::time::Instant::now() >= deadline
        {
            break;
        }
        thread::yield_now();
    }
    assert_eq!(
        worker_outside_rt.load(Acquire),
        0,
        "every worker-thread DSP execution must observe is_in_realtime_callback() == true"
    );
    assert!(
        worker_in_rt.load(Acquire) > 0,
        "at least one task must execute on a background worker thread"
    );
}

#[test]
fn light_waves_use_one_helper_but_unknown_and_heavy_waves_keep_the_pool() {
    let input = [[0.5, -0.25]; 128];
    for (cost, threads) in [(1_000, 2), (0, 4), (100_000, 4)] {
        let mut pool = AudioWorkerPool::new(3, 44_100).unwrap();
        pool.owner_ewma_ns.fill(cost);
        pool.prepare_clock().unwrap();
        for owner_index in 0..8 {
            let id = owner_index as u64 + 1;
            pool.push_task(
                &input,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index,
                    chain: utility_chain(id, id, 0.5),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 1,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        }
        pool.execute_staged();
        for slot in 0..8 {
            let mut out = [[0.; 2]; 128];
            let (owner, _, error) = pool.reclaim_task(slot, &mut out);
            assert_eq!(owner, slot);
            assert!(error.is_none());
            assert_eq!(out, [[0.25, -0.125]; 128]);
        }
        pool.finish_wave();
        assert_eq!(pool.lpt_cache[0].threads, threads);
    }
}

#[cfg(feature = "allocation-probe")]
#[test]
fn live_recording_never_waits_for_a_paused_track_worker() {
    let wav = TempStreamWav::new(16_384, 48_000);
    let (mut control, mut callback, _domain) = setup_streamed_callback(0, &wav, 8);
    wait_for_stream_playback(&control, &mut callback);
    let (reference, mut serial, _serial_domain) = setup_streamed_callback(0, &wav, 8);
    wait_for_stream_playback(&reference, &mut serial);
    compare_live_clock(&mut control, &mut callback, &reference, &mut serial);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn live_resident_mix_keeps_the_same_time_through_a_worker_stall() {
    let graph = dense_revision_of(16, true, 16_384);
    let bind = || {
        let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
        reserve_test_graph(&mut control);
        control
            .publish_with_admission_and_source_on_control(
                Playback::try_from_prepared_with_session(Arc::clone(&graph)).unwrap(),
                crate::prepared::PublicationPolicy::InheritRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: 11,
                    editor_revision: 1,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        callback.render(&mut [[0.; 2]; 256]).unwrap();
        (control, callback)
    };
    let (mut control, mut callback) = bind();
    let (reference, mut serial) = bind();
    compare_live_clock(&mut control, &mut callback, &reference, &mut serial);
}

#[cfg(feature = "allocation-probe")]
fn compare_live_clock(
    control: &mut crate::prepared::Control,
    callback: &mut crate::prepared::Callback,
    reference: &crate::prepared::Control,
    serial: &mut crate::prepared::Callback,
) {
    let pool =
        AudioWorkerPool::with_period(3, 48_000, worker_period(48_000, 48_000, Some(128)), None)
            .unwrap();
    let shared = Arc::clone(&pool.shared);
    callback.attach_worker_pool_on_control(pool);
    let source = control.status.recording_source().unwrap();
    let mut clock = control.sample_recording.start_bound(source).unwrap();
    assert!(clock.ready());
    let start = control.status.performance_frame.load(Acquire);
    assert_eq!(start, reference.status.performance_frame.load(Acquire));
    for n in 0..16 {
        let mut expected = [[0.; 2]; 128];
        serial.begin_block();
        serial.render(&mut expected).unwrap();
        let mut samples = [[0.; 2]; 128];
        let mut host = [0.0_f32; 256];
        let at = start + n * 128;
        shared.hold_one_task.store(true, Release);
        let counts = allocation_counter::measure(|| {
            let time = Instant::now();
            callback.with_host_callback_entry(time, |cb| {
                cb.begin_block();
                let result = cb.render(&mut samples);
                assert!(crate::device::finish_host_chunk(
                    cb,
                    &mut host,
                    &mut samples,
                    2,
                    &result,
                    at,
                    time
                ));
            });
        });
        shared.hold_one_task.store(false, Release);
        assert_eq!(
            (
                counts.count_total,
                counts.count_current,
                counts.bytes_total,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(
            control.status.performance_frame.load(Acquire),
            at + 128,
            "capture stalled at {at}"
        );
        assert_eq!(samples, expected, "different mix at {at}");
        let mut confirmed = 0;
        assert_eq!(
            clock.drain_with_output_clock(|frames, _, _, timing, _| {
                for span in timing {
                    assert_eq!(span.timeline_start, at + confirmed);
                    confirmed += span.take_end - span.take_start;
                }
                assert_eq!(frames, 128);
            }),
            None
        );
        assert_eq!(confirmed, 128);
    }
    assert_eq!(control.status.stream_starved_callbacks.load(Acquire), 0);
    assert!(!shared.task_held.load(Acquire));
    assert_eq!(callback.wave_pool_waves_executed(), 0);
    control.stop();
    callback.begin_block();
    assert!(!control.status.playing.load(Acquire));
}

#[test]
fn callback_stops_while_a_worker_owns_a_chain_then_replays_the_same_mix() {
    check_late_chain(true);
}

#[test]
fn callback_recovers_a_late_chain_without_restarting_transport() {
    check_late_chain(false);
}

#[cfg(all(
    feature = "allocation-probe",
    target_os = "macos",
    target_arch = "aarch64"
))]
#[test]
fn streamed_worker_hold_preserves_hosted_effect_through_host_delivery() {
    use hex_lattice::{
        ProcessorChainOwner, ProcessorInstanceIdentity,
        foreign::{ForeignProcessorNode, ForeignProcessors, PreparedForeignProcessor},
    };
    use hex_lattice_contract::ForeignProcessorBinding;

    let wav = TempStreamWav::new(16_384, 48_000);
    let (control, mut callback, _domain) = setup_streamed_callback(0, &wav, 8);
    wait_for_stream_playback(&control, &mut callback);
    let pool =
        AudioWorkerPool::with_period(3, 48_000, worker_period(48_000, 48_000, Some(128)), None)
            .unwrap();
    let wave = pool.callback_wave.clone();
    let shared = Arc::clone(&pool.shared);
    callback.attach_worker_pool_on_control(pool);
    // The main effect has not been visited when an earlier track wave stalls.
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 2,
        graph: 1,
        epoch: 1,
    };
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 2).unwrap();
    let state =
        hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID).unwrap();
    let node = ForeignProcessorNode {
        owner: identity.owner(),
        device_id: identity.device_id(),
        device_type: state.type_id(),
        sample_rate: 48_000,
        configuration: &state,
        prepared: PreparedForeignProcessor::new(128, 0, 256)
            .unwrap()
            .with_binding(binding)
            .unwrap(),
        automation: None,
        bypassed: false,
        input_gain: 1.0,
        output_gain: 1.0,
    };
    let (effect, transport, mut worker) =
        hex_plugin_host::transport::channel(binding, 128).unwrap();
    callback.native_sources_for_test().install_for_test(
        crate::plugin_effects::NativeEffectCallback::for_test(
            identity,
            binding,
            state.clone(),
            transport,
        ),
    );
    let mut block = |stage_effect: bool| {
        let start = Instant::now();
        let position = control.status.position.load(Acquire);
        let waves = callback.wave_pool_waves_executed();
        let mut output = [0.0_f32; 256];
        let mut accepted = false;
        let info = allocation_counter::measure(|| {
            callback.with_host_callback_entry(start, |cb| {
                cb.begin_block();
                cb.begin_native_effect_callback(128).unwrap();
                let mut pcm = [[0.0; 2]; 128];
                if stage_effect {
                    let mut input = [[0.25; 2]; 128];
                    cb.native_sources_for_test()
                        .process_segment(node, 0, &mut input, None)
                        .unwrap();
                }
                let result = cb.render(&mut pcm);
                accepted = crate::device::finish_host_chunk(
                    cb,
                    &mut output,
                    &mut pcm,
                    2,
                    &result,
                    position,
                    start,
                );
            });
        });
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert!(
            accepted,
            "host refused the silent hold: {:?}",
            control.status.render_fault_snapshot()
        );
        assert!(!control.status.render_fault.load(Acquire));
        assert!(!effect.is_revoked());
        assert!(control.status.playing.load(Acquire));
        if stage_effect {
            assert_eq!(callback.wave_pool_waves_executed(), waves);
        }
        output
    };
    shared.hold_one_task.store(true, Release);
    let mut before = 0;
    for _ in 0..32 {
        before = control.status.position.load(Acquire);
        let output = block(false);
        if shared.task_held.load(Acquire) {
            assert_eq!(output, [0.0; 256]);
            break;
        }
    }
    assert!(shared.task_held.load(Acquire));
    assert_eq!(block(false), [0.0; 256]);
    assert_eq!(control.status.position.load(Acquire), before);
    assert!(worker.receive().unwrap().is_none());
    shared.hold_one_task.store(false, Release);
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let output = block(false);
        if control.status.position.load(Acquire) > before {
            assert!(output.iter().any(|sample| sample.abs() > 1e-6));
            assert!(!control.status.stream_buffering.load(Acquire));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    // A prior effect may already have consumed its reply and staged real input.
    // A later track wave must not strand that irreversible work on a worker.
    shared.task_held.store(false, Release);
    shared.hold_one_task.store(true, Release);
    let output = block(true);
    shared.hold_one_task.store(false, Release);
    assert!(!shared.task_held.load(Acquire));
    assert!(output.iter().any(|sample| sample.abs() > 1e-6));
    let request = worker.receive().unwrap().unwrap();
    assert_eq!(request.pcm[..128], [[0.25; 2]; 128]);
    worker.complete(request).unwrap();
    assert!(worker.receive().unwrap().is_none());

    // An inline effect ahead of a missing slot must not consume input, and
    // even a held callback must refuse a real failure in final conversion.
    callback.begin_native_effect_callback(128).unwrap();
    wave.hold();
    let mut pcm = [[0.5; 2]; 128];
    let bank = callback.native_sources_for_test();
    bank.process_segment(node, 0, &mut pcm, None).unwrap();
    bank.reject_callback();
    assert_eq!(pcm, [[0.0; 2]; 128]);
    assert!(!effect.is_revoked());
    pcm[0][0] = f32::NAN;
    assert!(!crate::device::finish_host_chunk(
        &mut callback,
        &mut [0.0_f32; 256],
        &mut pcm,
        2,
        &Ok(()),
        before,
        Instant::now(),
    ));
    assert!(control.status.render_fault.load(Acquire));
    assert!(effect.is_revoked());
}

fn check_late_chain(stop: bool) {
    let revision = dense_revision_of(16, false, 16_384);
    let mut reference = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
    reference.apply(PlaybackCommand::Play);
    let pool =
        AudioWorkerPool::with_period(3, 48_000, worker_period(48_000, 48_000, Some(128)), None)
            .unwrap();
    let shared = Arc::clone(&pool.shared);
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    callback.attach_worker_pool_on_control(pool);
    control
        .publish(Playback::try_from_prepared_with_session(revision).unwrap())
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 128];
    let mut block = |out: &mut [Frame]| {
        let mut render = || {
            callback.with_host_callback_entry(Instant::now(), |cb| {
                cb.begin_block();
                cb.render(out).unwrap();
            })
        };
        #[cfg(not(feature = "allocation-probe"))]
        render();
        #[cfg(feature = "allocation-probe")]
        {
            let info = allocation_counter::measure(&mut render);
            assert_eq!(
                (
                    info.count_total,
                    info.bytes_total,
                    info.count_current,
                    info.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
    };
    block(&mut output);
    let first = output;
    assert!(first.iter().flatten().any(|sample| sample.abs() > 1e-6));
    for _ in 0..3 {
        block(&mut output);
    }
    shared.hold_one_task.store(true, Release);
    let mut start = Instant::now();
    let mut before = 0;
    for _ in 0..32 {
        before = control.status.position.load(Acquire);
        start = Instant::now();
        block(&mut output);
        if shared.task_held.load(Acquire) {
            break;
        }
    }
    assert!(shared.task_held.load(Acquire), "no worker acquired a task");
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "callback waited for a paused worker"
    );
    assert_eq!(output, [[0.0; 2]; 128]);
    let waited = start.elapsed();
    assert_eq!(control.status.position.load(Acquire), before);
    if stop {
        control.stop();
        block(&mut output);
        before = 0;
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), 0);
        assert_eq!(output, [[0.0; 2]; 128]);
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "Stop waited for DSP"
        );
        control.command(PlaybackCommand::Play).unwrap();
        block(&mut output);
        assert_eq!(output, [[0.0; 2]; 128]);
    }
    shared.hold_one_task.store(false, Release);
    let resumed = Instant::now();
    while control.status.position.load(Acquire) == before {
        assert!(resumed.elapsed() < Duration::from_millis(200));
        block(&mut output);
        thread::yield_now();
    }
    eprintln!("callback with a paused worker: {waited:?}, stop={stop}");
    let mut expected = [[0.0; 2]; 128];
    for _ in 0..=before / 128 {
        reference.render(&mut expected).unwrap();
    }
    assert_eq!(
        output, expected,
        "a late block leaked or a device chain was lost"
    );
}
