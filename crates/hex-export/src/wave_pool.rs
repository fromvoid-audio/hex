//! Bounded offline parallel `WaveExecutor` for multi-track Arrangement and stem exports.
//!
//! Spawns a bounded set of worker threads for the lifetime of a single export job when
//! the prepared runtime contains at least one parallel-eligible wave of independent
//! native device chains (`>= PARALLEL_WAVE_MIN_TASKS`). Workers execute disjoint
//! preallocated `WaveTaskSlot` entries via an atomic work-stealing cursor and share a
//! single read-only `Arc<WaveClockWindow>` whose strong count returns to 1 before every
//! wave barrier completes. All threads are signaled and joined synchronously on `Drop`,
//! including on cancellation or render errors.
use hex_engine::{
    Frame, SessionPlayback,
    wave_executor::{
        DeviceContractError, MAX_WAVE_STAGES, MAX_WAVE_TASKS, NativeRuntimeChain,
        PARALLEL_WAVE_MIN_TASKS, WAVE_MAX_FRAMES, WaveClockWindow, WaveExecutor, WaveStageArrival,
        WaveTaskSlot,
    },
};
use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicU64, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
        },
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Upper bound on offline export worker threads (the export control thread also
/// participates in work stealing). Kept at 3 so all 4 active wave threads stay
/// on high-performance cores on heterogeneous CPUs instead of straggling on
/// efficiency cores.
const MAX_WORKERS: usize = 3;

/// Minimum export span (in frames) before spawning background workers so short
/// exports avoid thread-spawn overhead.
const MIN_PARALLEL_EXPORT_FRAMES: u64 = 4096;

/// Bounded hot-spin duration workers stay awake between back-to-back export blocks
/// before parking on the condition variable.
const HOT_SPIN_WINDOW: Duration = Duration::from_millis(2);

/// Spin iterations before reading the monotonic clock inside the worker idle
/// loop, avoiding `clock_gettime` calls entirely between back-to-back export blocks.
const SPIN_BEFORE_CLOCK_CHECK: u32 = 4096;

/// Spin iterations between subsequent monotonic clock checks once the initial
/// fast spin window elapses.
const SPIN_CLOCK_CHECK_MASK: u32 = 0xff;

#[repr(align(128))]
struct SlotCell {
    slot: Mutex<WaveTaskSlot>,
}

#[repr(align(128))]
struct WorkerClockCell {
    clock: Mutex<Option<Arc<WaveClockWindow>>>,
}

#[repr(align(128))]
struct PaddedAtomicU64(AtomicU64);

#[repr(align(128))]
struct PaddedAtomicUsize(AtomicUsize);

struct WaveShared {
    slots: Box<[SlotCell]>,
    worker_clocks: Box<[WorkerClockCell]>,
    wave_epoch: PaddedAtomicU64,
    wave_len: PaddedAtomicUsize,
    next_task: PaddedAtomicUsize,
    completed_tasks: PaddedAtomicUsize,
    workers_done: PaddedAtomicUsize,
    shutdown: AtomicBool,
    degraded: AtomicBool,
    parked_workers: AtomicUsize,
    park_lock: Mutex<()>,
    park_cvar: Condvar,
}

struct WorkerExitGuard<'a> {
    shared: &'a WaveShared,
    worker_index: usize,
    in_wave: bool,
    clean: bool,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        if !self.clean {
            self.shared.degraded.store(true, Release);
            let mut clock_slot = lock_unpoison(&self.shared.worker_clocks[self.worker_index].clock);
            *clock_slot = None;
            drop(clock_slot);
            if self.in_wave {
                self.shared.workers_done.0.fetch_add(1, Release);
            }
        }
    }
}

#[inline]
fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn worker_loop(shared: Arc<WaveShared>, worker_index: usize) {
    let mut guard = WorkerExitGuard {
        shared: &shared,
        worker_index,
        in_wave: false,
        clean: false,
    };
    let mut seen_epoch = 0_u64;
    let mut last_active = Instant::now();
    let mut idle_spins = 0_u32;

    loop {
        let current = shared.wave_epoch.0.load(Acquire);
        if current != seen_epoch {
            seen_epoch = current;
            guard.in_wave = true;
            let clock = {
                let mut cell = lock_unpoison(&shared.worker_clocks[worker_index].clock);
                cell.take()
            };
            if let Some(clock) = clock {
                let wave_len = shared.wave_len.0.load(Relaxed);
                loop {
                    let idx = shared.next_task.0.fetch_add(1, AcqRel);
                    if idx >= wave_len {
                        break;
                    }
                    let mut task = lock_unpoison(&shared.slots[idx].slot);
                    task.run(&clock);
                    drop(task);
                    shared.completed_tasks.0.fetch_add(1, Release);
                }
                // Release the worker's Arc clone before signaling wave completion so
                // the coordinator regains unique ownership (`Arc::get_mut`) for the
                // next wave's clock snapshot.
                drop(clock);
            }
            guard.in_wave = false;
            shared.workers_done.0.fetch_add(1, Release);
            idle_spins = 0;
            continue;
        }

        if shared.shutdown.load(Acquire) {
            break;
        }

        idle_spins = idle_spins.saturating_add(1);
        if idle_spins < SPIN_BEFORE_CLOCK_CHECK {
            std::hint::spin_loop();
            continue;
        }
        if idle_spins == SPIN_BEFORE_CLOCK_CHECK {
            last_active = Instant::now();
            std::hint::spin_loop();
            continue;
        }
        if (idle_spins & SPIN_CLOCK_CHECK_MASK) != 0 || last_active.elapsed() < HOT_SPIN_WINDOW {
            std::hint::spin_loop();
            continue;
        }

        let lock = lock_unpoison(&shared.park_lock);
        shared.parked_workers.fetch_add(1, SeqCst);
        let parked_guard =
            if shared.wave_epoch.0.load(SeqCst) == seen_epoch && !shared.shutdown.load(SeqCst) {
                match shared.park_cvar.wait(lock) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                }
            } else {
                lock
            };
        shared.parked_workers.fetch_sub(1, SeqCst);
        drop(parked_guard);
        idle_spins = 0;
    }

    guard.clean = true;
}

/// Bounded per-export worker pool implementing `hex_engine::WaveExecutor`.
pub(crate) struct OfflineWaveExecutor {
    shared: Arc<WaveShared>,
    workers: Vec<JoinHandle<()>>,
    clock: Arc<WaveClockWindow>,
    staged: usize,
    local_epoch: u64,
}

impl OfflineWaveExecutor {
    /// Conservative upper bound on heap storage owned by one offline wave pool,
    /// included in `control_storage_allowance`.
    pub(crate) const fn max_storage_bytes() -> usize {
        std::mem::size_of::<WaveShared>()
            + std::mem::size_of::<WaveClockWindow>()
            + MAX_WAVE_TASKS
                * (std::mem::size_of::<SlotCell>()
                    + std::mem::size_of::<[Frame; WAVE_MAX_FRAMES]>())
            + MAX_WORKERS * std::mem::size_of::<WorkerClockCell>()
    }

    /// Create an offline wave executor sized to `playback` when the runtime has
    /// parallel-eligible native waves and the export span justifies worker threads.
    /// Returns `None` to fall back cleanly to single-threaded rendering.
    pub(crate) fn for_playback(playback: &SessionPlayback, frames: u64) -> Option<Self> {
        if frames < MIN_PARALLEL_EXPORT_FRAMES {
            return None;
        }
        let max_tasks = playback.max_parallel_wave_tasks();
        if max_tasks < PARALLEL_WAVE_MIN_TASKS {
            return None;
        }
        let cores = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let worker_count = cores
            .saturating_sub(1)
            .min(MAX_WORKERS)
            .min(max_tasks.saturating_sub(1));
        if worker_count == 0 {
            return None;
        }
        Self::new(worker_count, max_tasks)
    }

    /// Spawn a bounded offline wave pool with `worker_count` background threads
    /// and `slot_capacity` preallocated task slots.
    pub(crate) fn new(worker_count: usize, slot_capacity: usize) -> Option<Self> {
        let clamped_workers = worker_count.min(MAX_WORKERS);
        let clamped_slots = slot_capacity.clamp(1, MAX_WAVE_TASKS);
        let slots = std::iter::repeat_with(|| SlotCell {
            slot: Mutex::new(WaveTaskSlot::new_idle()),
        })
        .take(clamped_slots)
        .collect::<Vec<_>>()
        .into_boxed_slice();
        let worker_clocks = std::iter::repeat_with(|| WorkerClockCell {
            clock: Mutex::new(None),
        })
        .take(clamped_workers)
        .collect::<Vec<_>>()
        .into_boxed_slice();
        let shared = Arc::new(WaveShared {
            slots,
            worker_clocks,
            wave_epoch: PaddedAtomicU64(AtomicU64::new(0)),
            wave_len: PaddedAtomicUsize(AtomicUsize::new(0)),
            next_task: PaddedAtomicUsize(AtomicUsize::new(0)),
            completed_tasks: PaddedAtomicUsize(AtomicUsize::new(0)),
            workers_done: PaddedAtomicUsize(AtomicUsize::new(0)),
            shutdown: AtomicBool::new(false),
            degraded: AtomicBool::new(false),
            parked_workers: AtomicUsize::new(0),
            park_lock: Mutex::new(()),
            park_cvar: Condvar::new(),
        });
        let mut workers = Vec::with_capacity(clamped_workers);
        for index in 0..clamped_workers {
            let worker_shared = Arc::clone(&shared);
            let builder = thread::Builder::new().name(format!("hex-export-wave-{index}"));
            match builder.spawn(move || worker_loop(worker_shared, index)) {
                Ok(handle) => workers.push(handle),
                Err(_) => {
                    shared.shutdown.store(true, SeqCst);
                    let guard = lock_unpoison(&shared.park_lock);
                    shared.park_cvar.notify_all();
                    drop(guard);
                    for handle in workers.drain(..) {
                        let _ = handle.join();
                    }
                    return None;
                }
            }
        }
        Some(Self {
            shared,
            workers,
            clock: Arc::new(WaveClockWindow::default()),
            staged: 0,
            local_epoch: 0,
        })
    }

    fn execute_inline(&mut self) {
        for cell in &self.shared.slots[..self.staged] {
            let mut task = lock_unpoison(&cell.slot);
            task.run(&self.clock);
        }
    }
}

impl WaveExecutor for OfflineWaveExecutor {
    fn worker_count(&self) -> usize {
        if self.shared.degraded.load(Relaxed) {
            0
        } else {
            self.workers.len()
        }
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Arc::get_mut(&mut self.clock)
    }

    fn push_task(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.shared.slots.len()
            || audio.len() > WAVE_MAX_FRAMES
            || stage_end.saturating_sub(stage_start) > MAX_WAVE_STAGES
            || (compensated && stage_arrivals.len() < stage_end.saturating_sub(stage_start))
        {
            return Err(chain);
        }
        let slot_index = self.staged;
        let mut task = lock_unpoison(&self.shared.slots[slot_index].slot);
        task.load(
            owner_index,
            chain,
            audio,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
        drop(task);
        self.staged += 1;
        Ok(slot_index)
    }

    fn execute_staged(&mut self) {
        let total = self.staged;
        if total < PARALLEL_WAVE_MIN_TASKS
            || self.workers.is_empty()
            || self.shared.degraded.load(Acquire)
        {
            self.execute_inline();
            return;
        }

        let worker_count = self.workers.len();
        self.shared.wave_len.0.store(total, Relaxed);
        self.shared.next_task.0.store(0, Relaxed);
        self.shared.completed_tasks.0.store(0, Relaxed);
        self.shared.workers_done.0.store(0, Relaxed);
        for cell in &self.shared.worker_clocks {
            let mut slot = lock_unpoison(&cell.clock);
            *slot = Some(Arc::clone(&self.clock));
        }

        self.local_epoch = self.local_epoch.wrapping_add(1);
        self.shared.wave_epoch.0.store(self.local_epoch, SeqCst);
        if self.shared.parked_workers.load(SeqCst) > 0 {
            let guard = lock_unpoison(&self.shared.park_lock);
            self.shared.park_cvar.notify_all();
            drop(guard);
        }

        // Coordinator participates in the same atomic work-stealing loop.
        loop {
            let idx = self.shared.next_task.0.fetch_add(1, AcqRel);
            if idx >= total {
                break;
            }
            let mut task = lock_unpoison(&self.shared.slots[idx].slot);
            task.run(&self.clock);
            drop(task);
            self.shared.completed_tasks.0.fetch_add(1, Release);
        }

        // Wait for all tasks and every worker's Arc<WaveClockWindow> release.
        while self.shared.completed_tasks.0.load(Acquire) < total
            || self.shared.workers_done.0.load(Acquire) < worker_count
        {
            if self.shared.degraded.load(Acquire) {
                loop {
                    let idx = self.shared.next_task.0.fetch_add(1, AcqRel);
                    if idx >= total {
                        break;
                    }
                    let mut task = lock_unpoison(&self.shared.slots[idx].slot);
                    task.run(&self.clock);
                    drop(task);
                    self.shared.completed_tasks.0.fetch_add(1, Release);
                }
                break;
            }
            std::hint::spin_loop();
        }
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(cell) = self.shared.slots.get(slot) {
            let mut task = lock_unpoison(&cell.slot);
            task.take_result(audio_out)
        } else {
            (
                0,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::InvalidDescriptor),
            )
        }
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }
}

impl Drop for OfflineWaveExecutor {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, SeqCst);
        let guard = lock_unpoison(&self.shared.park_lock);
        self.shared.park_cvar.notify_all();
        drop(guard);
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_engine::{
        Audio, OutputCapture, OutputCaptureId, PreparedRevision, SerialWaveExecutor,
        SessionPlaybackCommand, SineTable, default_native_device_state,
    };
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    fn build_six_track_revision() -> (Arc<PreparedRevision>, Vec<hex_project::TrackId>) {
        let rate = 48_000_u32;
        let frames = 2048_usize;
        let mut editor = Editor::new(Project::new(rate).unwrap(), 32).unwrap();
        let Created::ReturnTrack(ret) = editor
            .execute(Command::AddReturnTrack { name: "ret".into() })
            .unwrap()
        else {
            panic!("return track");
        };
        editor
            .execute(Command::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: default_native_device_state(DeviceTypeId::from_static("hex.delay")).unwrap(),
            })
            .unwrap();
        editor
            .execute(Command::InsertMainDevice {
                before: None,
                state: default_native_device_state(DeviceTypeId::from_static("hex.eq8")).unwrap(),
            })
            .unwrap();

        let chains: [&[&str]; 6] = [
            &["hex.eq8", "hex.compressor"],
            &["hex.filter", "hex.utility"],
            &["hex.eq8", "hex.delay"],
            &["hex.gate", "hex.compressor"],
            &["hex.filter", "hex.overdrive"],
            &["hex.eq8", "hex.auto-pan"],
        ];
        let mut media = BTreeMap::new();
        let mut tracks = Vec::with_capacity(chains.len());
        for (idx, devs) in chains.iter().enumerate() {
            let Created::Imported { track, asset, .. } = editor
                .execute(Command::ImportPreparedAudioTrack {
                    name: format!("t-{idx}"),
                    path: format!("memory/t-{idx}.wav").into(),
                    source_sample_rate: rate,
                    source_frames: frames as u64,
                    playback_frames: frames as u64,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                })
                .unwrap()
            else {
                panic!("import");
            };
            let freq = 140.0 + idx as f32 * 55.0;
            let samples: Vec<[f32; 2]> = (0..frames)
                .map(|i| {
                    let s = (std::f32::consts::TAU * freq * (i as f32 / rate as f32)).sin() * 0.15;
                    [s, -s * 0.7]
                })
                .collect();
            media.insert(asset, Audio::new(rate, samples).unwrap());
            for dev in *devs {
                editor
                    .execute(Command::InsertDevice {
                        track,
                        before: None,
                        state: default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
                    })
                    .unwrap();
            }
            editor
                .execute(Command::SetReturnSend {
                    track,
                    return_track: ret,
                    gain: 0.2,
                })
                .unwrap();
            tracks.push(track);
        }
        let rev = Arc::new(
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        (rev, tracks)
    }

    #[test]
    fn offline_wave_executor_is_bit_exact_for_main_and_captured_stems() {
        let (rev, tracks) = build_six_track_revision();

        let make_playback = || {
            let mut pb = SessionPlayback::new_linear_arrangement_export(Arc::clone(&rev)).unwrap();
            pb.apply(SessionPlaybackCommand::Play).unwrap();
            pb.enable_offline_direct_commit();
            pb
        };

        let mut serial_pb = make_playback();
        let mut parallel_pb = make_playback();
        assert_eq!(parallel_pb.max_parallel_wave_tasks(), 6);
        assert!(OfflineWaveExecutor::for_playback(&parallel_pb, 1024).is_none());

        let mut serial_exec = SerialWaveExecutor::new(6);
        let mut parallel_exec = OfflineWaveExecutor::new(3, 6).unwrap();
        assert_eq!(parallel_exec.worker_count(), 3);

        let ids = [
            OutputCaptureId::Track(tracks[0]),
            OutputCaptureId::Track(tracks[4]),
        ];
        let plan_s = serial_pb.output_capture_plan(&ids, 256).unwrap();
        let plan_p = parallel_pb.output_capture_plan(&ids, 256).unwrap();

        for _ in 0..8 {
            let mut main_s = [[0.0_f32; 2]; 256];
            let mut main_p = [[0.0_f32; 2]; 256];
            let mut buf_s0 = [[0.0_f32; 2]; 256];
            let mut buf_s1 = [[0.0_f32; 2]; 256];
            let mut buf_p0 = [[0.0_f32; 2]; 256];
            let mut buf_p1 = [[0.0_f32; 2]; 256];
            let mut slices_s: [&mut [Frame]; 2] = [&mut buf_s0[..], &mut buf_s1[..]];
            let mut slices_p: [&mut [Frame]; 2] = [&mut buf_p0[..], &mut buf_p1[..]];
            let mut cap_s = OutputCapture::new(&plan_s, &mut slices_s);
            let mut cap_p = OutputCapture::new(&plan_p, &mut slices_p);

            serial_pb
                .render_with_capture_and_wave(&mut main_s, &mut cap_s, Some(&mut serial_exec))
                .unwrap();
            parallel_pb
                .render_with_capture_and_wave(&mut main_p, &mut cap_p, Some(&mut parallel_exec))
                .unwrap();

            for i in 0..256 {
                assert_eq!(main_s[i][0].to_bits(), main_p[i][0].to_bits());
                assert_eq!(main_s[i][1].to_bits(), main_p[i][1].to_bits());
            }
            for idx in 0..ids.len() {
                let s_out = cap_s.output(idx).unwrap();
                let p_out = cap_p.output(idx).unwrap();
                for i in 0..256 {
                    assert_eq!(s_out[i][0].to_bits(), p_out[i][0].to_bits());
                    assert_eq!(s_out[i][1].to_bits(), p_out[i][1].to_bits());
                }
            }
        }
    }

    #[test]
    fn offline_wave_executor_enforces_capacity_and_shuts_down_after_idle_park() {
        let mut exec = OfflineWaveExecutor::new(2, 2).unwrap();
        assert!(exec.prepare_clock().is_some());
        let audio = [[0.5_f32, -0.25_f32]; 16];
        let s0 = exec
            .push_task(0, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
            .ok()
            .unwrap();
        let s1 = exec
            .push_task(1, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
            .ok()
            .unwrap();
        // Exceeding slot capacity returns the chain cleanly without dropping it.
        assert!(
            exec.push_task(2, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
                .is_err()
        );
        // Oversized audio slice is rejected cleanly.
        let oversized = [[0.0_f32; 2]; WAVE_MAX_FRAMES + 1];
        assert!(
            exec.push_task(
                2,
                NativeRuntimeChain::empty(),
                &oversized,
                0,
                0,
                0,
                false,
                &[],
            )
            .is_err()
        );
        exec.execute_staged();
        let mut out = [[0.0_f32; 2]; 16];
        let (owner0, _, err0) = exec.reclaim_task(s0, &mut out);
        assert_eq!(owner0, 0);
        assert!(err0.is_none());
        assert_eq!(out, audio);
        let (owner1, _, err1) = exec.reclaim_task(s1, &mut out);
        assert_eq!(owner1, 1);
        assert!(err1.is_none());
        exec.finish_wave();
        assert!(exec.prepare_clock().is_some());
        // Drop joins workers cleanly even while hot-spinning or parked.
        drop(exec);
    }

    #[test]
    fn offline_wave_executor_skips_small_graphs() {
        let project = Project::new(48_000).unwrap();
        let rev = Arc::new(
            PreparedRevision::prepare(&project, &BTreeMap::new(), Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        let pb = SessionPlayback::new_linear_arrangement_export(rev).unwrap();
        assert_eq!(pb.max_parallel_wave_tasks(), 0);
        assert!(OfflineWaveExecutor::for_playback(&pb, 48_000).is_none());
    }
}
