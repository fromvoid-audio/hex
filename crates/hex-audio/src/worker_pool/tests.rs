use super::*;
use hex_engine::{
    Audio, PlaybackCommand, PreparedRevision, SerialWaveExecutor, SessionPlayback,
    SessionPlaybackCommand, SineTable, playback::Playback,
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Command, Created, Editor, Project, TrackSelectionIds};
use std::collections::BTreeMap;

fn dense_revision(track_count: usize, with_groups_and_returns: bool) -> Arc<PreparedRevision> {
    const RATE: u32 = 48_000;
    const FRAMES: usize = 4_096;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 128).unwrap();
    let mut media = BTreeMap::new();
    let mut tracks = Vec::with_capacity(track_count);
    for i in 0..track_count {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::ImportPreparedAudioTrack {
                name: format!("track-{i}"),
                path: format!("memory/track-{i}.wav").into(),
                source_sample_rate: RATE,
                source_frames: FRAMES as u64,
                playback_frames: FRAMES as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let frames: Vec<Frame> = (0..FRAMES)
            .map(|n| {
                let phase = n as f32 * (0.011 + i as f32 * 0.0017);
                [phase.sin() * 0.08, (phase * 1.07).cos() * 0.08]
            })
            .collect();
        media.insert(asset, Audio::new(RATE, frames).unwrap());
        for state in [
            hex_devices::eq8::EQ8_DEFINITION.default_state().unwrap(),
            hex_devices::filter::DEFINITION.default_state().unwrap(),
            hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        ] {
            editor
                .execute(Command::InsertDevice {
                    track,
                    before: None,
                    state,
                })
                .unwrap();
        }
        tracks.push(track);
    }

    if with_groups_and_returns && track_count >= 12 {
        let Created::Track(group_a) = editor
            .execute(Command::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[0..4]).unwrap(),
                name: "group-a".into(),
            })
            .unwrap()
        else {
            panic!("expected group a");
        };
        let Created::Track(group_b) = editor
            .execute(Command::GroupTracks {
                tracks: TrackSelectionIds::new(&tracks[4..8]).unwrap(),
                name: "group-b".into(),
            })
            .unwrap()
        else {
            panic!("expected group b");
        };
        for group in [group_a, group_b] {
            editor
                .execute(Command::InsertDevice {
                    track: group,
                    before: None,
                    state: hex_devices::compressor::COMPRESSOR_DEFINITION
                        .default_state()
                        .unwrap(),
                })
                .unwrap();
        }
        for r in 0..2 {
            let Created::ReturnTrack(ret) = editor
                .execute(Command::AddReturnTrack {
                    name: format!("ret-{r}"),
                })
                .unwrap()
            else {
                panic!("expected return");
            };
            let state = hex_devices::reverb::REVERB_DEFINITION
                .default_state()
                .unwrap();
            editor
                .execute(Command::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state,
                })
                .unwrap();
            for group in [group_a, group_b] {
                editor
                    .execute(Command::SetReturnSend {
                        track: group,
                        return_track: ret,
                        gain: 0.25,
                    })
                    .unwrap();
            }
        }
    }
    Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    )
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

    let info = allocation_counter::measure(|| {
        for _ in 0..4 {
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
        .push(WorkerRequest::BeginWave(Arc::new(
            WaveClockWindow::default(),
        )))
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
            .push_task(owner_index, chain, &input, 0, 0, 1, false, &[])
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
        pool.push_task(owner_index, chain, &input, 0, 0, 1, false, &[])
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
            assert_eq!(err, Some(DeviceContractError::InvalidDescriptor));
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
        ready_queue: ArrayQueue::new(MAX_WAVE_TASKS),
        done_queue: ArrayQueue::new(MAX_WAVE_TASKS),
        wave_epoch: AtomicU64::new(0),
        shutdown: AtomicBool::new(false),
        worker_exited: AtomicBool::new(false),
        worker_tasks_executed: AtomicU64::new(0),
    });
    let parked = Arc::new(AtomicBool::new(false));
    let wakeup = Arc::new(WorkerWakeup::new().unwrap());
    let exited = Arc::new(AtomicBool::new(false));
    let (mut req_tx, req_rx) = RingBuffer::new(4);
    // Capacity 1 reply queue, pre-filled and never drained so WaveDone spins in push_reply_until_shutdown.
    let (mut rep_tx, _rep_rx) = RingBuffer::new(1);
    rep_tx
        .push(WorkerReply::WaveDone(Arc::new(WaveClockWindow::default())))
        .unwrap();

    let worker_shared = Arc::clone(&shared);
    let worker_parked = Arc::clone(&parked);
    let worker_wakeup = Arc::clone(&wakeup);
    let worker_exited = Arc::clone(&exited);
    let handle = thread::Builder::new()
        .name("hex-dsp-wave-shutdown-test".into())
        .spawn(move || {
            worker_loop(
                worker_shared,
                worker_parked,
                worker_wakeup,
                worker_exited,
                req_rx,
                rep_tx,
                48_000,
            )
        })
        .unwrap();

    let clock = Arc::new(WaveClockWindow::default());
    shared
        .ready_queue
        .push((0, Box::new(WaveTaskSlot::new_idle())))
        .ok()
        .unwrap();
    req_tx.push(WorkerRequest::BeginWave(clock)).unwrap();
    shared.wave_epoch.fetch_add(1, SeqCst);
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

    // Wait until all workers finish HOT_SPIN_WINDOW (<= 150 us) and park on their OS semaphore.
    let park_deadline = Instant::now() + Duration::from_millis(200);
    while !pool.workers.iter().all(|w| w.parked.load(Acquire)) {
        assert!(
            Instant::now() < park_deadline,
            "workers must park on semaphore after bounded HOT_SPIN_WINDOW"
        );
        thread::sleep(Duration::from_micros(200));
    }
    assert!(HOT_SPIN_WINDOW <= Duration::from_micros(150));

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
                .push_task(idx, chain_s, &input, 0, 0, stages, false, &[])
                .ok()
                .unwrap(),
        );
        pool_slots.push(
            pool.push_task(idx, chain_p, &input, 0, 0, stages, false, &[])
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
fn stalled_worker_recovers_within_bounded_budget_and_falls_back_inline() {
    let mut pool = AudioWorkerPool::new(2, 48_000).unwrap();
    pool.stall_budget = Duration::from_millis(5);
    // Replace worker 0 with a live-looking but unconsumed request queue and
    // never-populated reply queue so worker 0 accepts BeginWave and never replies.
    let (stalled_tx, _stalled_rx) = RingBuffer::new(4);
    let (_unused_rep_tx, empty_rep_rx) = RingBuffer::new(4);
    let original_handle = pool.workers[0].handle.take();
    pool.workers[0].tx = stalled_tx;
    pool.workers[0].rx = empty_rep_rx;

    let input = [[0.5_f32, -0.25_f32]; 16];
    let clock = pool.prepare_clock().unwrap();
    clock.history_len = 0;
    clock.incoming_len = 0;
    let mut slots = Vec::new();
    for owner_index in 0..6 {
        let chain = utility_chain(owner_index as u64 + 1, owner_index as u64 + 300, 0.5);
        slots.push(
            pool.push_task(owner_index, chain, &input, 0, 0, 1, false, &[])
                .ok()
                .unwrap(),
        );
    }

    let start = Instant::now();
    pool.execute_staged();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "bounded stall recovery must exit promptly, took {elapsed:?}"
    );
    assert_eq!(
        pool.worker_count(),
        0,
        "stalled worker must degrade pool to safe inline fallback"
    );
    for (expected_owner, slot) in slots.into_iter().enumerate() {
        let mut out = [[0.0_f32; 2]; 16];
        let (owner, _chain, err) = pool.reclaim_task(slot, &mut out);
        assert_eq!(owner, expected_owner);
        assert!(err.is_none());
    }
    pool.finish_wave();

    // Restore handle before drop so the background thread joins cleanly.
    pool.workers[0].handle = original_handle;
    drop(pool);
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

fn setup_streamed_callback(
    worker_count: usize,
    wav: &TempStreamWav,
    track_count: usize,
) -> (
    crate::prepared::Control,
    crate::prepared::Callback,
    crate::AudioCandidateDomainToken,
) {
    const RATE: u32 = 48_000;
    const GENERATION: u64 = 11;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 128).unwrap();
    let mut definitions = Vec::with_capacity(track_count);
    let mut sources = BTreeMap::new();
    for i in 0..track_count {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::ImportPreparedAudioTrack {
                name: format!("stream-{i}"),
                path: wav.path.clone(),
                source_sample_rate: RATE,
                source_frames: wav.frames,
                playback_frames: wav.frames,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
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
            hex_devices::eq8::EQ8_DEFINITION.default_state().unwrap(),
            hex_devices::filter::DEFINITION.default_state().unwrap(),
            hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        ] {
            editor
                .execute(Command::InsertDevice {
                    track,
                    before: None,
                    state,
                })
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
            Arc::new(SineTable::new()),
            None,
            &hex_engine::audio_transform::AudioTransformPreparation::default(),
            &resources,
            100_000,
            &cancel,
        )
        .unwrap();
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources).unwrap();

    let (mut control, mut callback) = if worker_count == 0 {
        crate::prepared::channel(RATE).unwrap()
    } else {
        crate::prepared::channel_with_worker_pool(RATE, worker_count).unwrap()
    };
    control.enable_native_custody().unwrap();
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
