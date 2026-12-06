//! Bounded offline parallel `WaveExecutor` for multi-track Arrangement and stem exports.
//!
//! Spawns a bounded set of worker threads for the lifetime of a single export job when
//! the prepared runtime contains at least one parallel-eligible wave of independent
//! native device chains. Tracks and returns are partitioned across the coordinator and
//! workers via Longest-Processing-Time-First (LPT) affinity binning into per-worker
//! cache-line-aligned channels so each chain's DSP state stays warm in the same core's
//! L1/L2 cache with zero shared atomic counters on the hot path. Small waves (such as
//! 2 Return buses) wake only the exact workers needed (`threads - 1`). All threads are
//! signaled and joined synchronously on `Drop`, including on cancellation or errors.
use hex_engine::{
    Frame, SessionPlayback,
    wave_executor::{
        DeviceContractError, MAX_WAVE_STAGES, MAX_WAVE_TASKS, NativeRuntimeChain,
        OFFLINE_WIDE_WAVE_FRAMES, PARALLEL_WAVE_MIN_TASKS, WaveClockWindow, WaveExecutor,
        WaveTaskSlot, WaveUniformClock,
    },
};
use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
            fence,
        },
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Minimum independent tasks in a single topological wave before dispatching
/// offline export workers (allows 2+ Return buses as well as track waves).
const OFFLINE_MIN_WAVE_TASKS: usize = 2;

/// Upper bound on offline export worker threads (the export control thread also
/// participates in work execution). Kept at 3 so all 4 active wave threads stay
/// on high-performance cores on heterogeneous CPUs instead of straggling on
/// efficiency cores.
const MAX_WORKERS: usize = 3;

/// Total participating threads (`coordinator + MAX_WORKERS`).
const MAX_THREADS: usize = MAX_WORKERS + 1;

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

enum BatchClockMode {
    /// Advance the worker's cached uniform base clock by `delta` frames (zero Arc/mutex).
    UniformDelta(u64),
    /// Install `WorkerBatch::uniform_base` on the worker and execute at delta 0.
    UniformBase,
    /// Non-uniform clock fallback (tempo changes, non-contiguous stamps).
    General(Arc<WaveClockWindow>),
}

#[repr(align(128))]
struct AlignedAtomicU64(AtomicU64);

#[repr(align(128))]
struct WorkerBatch {
    slots: [Option<Box<WaveTaskSlot>>; MAX_WAVE_TASKS],
    slot_indices: [u8; MAX_WAVE_TASKS],
    last_ns: [u32; MAX_WAVE_TASKS],
    len: usize,
    completed: usize,
    clock_mode: BatchClockMode,
    uniform_base: Option<WaveUniformClock>,
    clock_error: Option<&'static str>,
}

impl WorkerBatch {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            slot_indices: [0; MAX_WAVE_TASKS],
            last_ns: [0; MAX_WAVE_TASKS],
            len: 0,
            completed: 0,
            clock_mode: BatchClockMode::UniformDelta(0),
            uniform_base: None,
            clock_error: None,
        }
    }
}

#[repr(align(128))]
struct WorkerChannel {
    epoch: AtomicU64,
    parked: AtomicBool,
    sample_timing: AtomicBool,
    done_epoch: AlignedAtomicU64,
    batch: Mutex<WorkerBatch>,
}

impl WorkerChannel {
    fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            parked: AtomicBool::new(false),
            sample_timing: AtomicBool::new(false),
            done_epoch: AlignedAtomicU64(AtomicU64::new(0)),
            batch: Mutex::new(WorkerBatch::new()),
        }
    }
}

struct WaveShared {
    channels: Box<[WorkerChannel]>,
    shutdown: AtomicBool,
    degraded: AtomicBool,
    park_lock: Mutex<()>,
    park_cvar: Condvar,
}

struct WorkerExitGuard<'a> {
    shared: &'a WaveShared,
    worker_index: usize,
    active_epoch: Option<u64>,
    clean: bool,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        if !self.clean {
            self.shared.degraded.store(true, Release);
            let ch = &self.shared.channels[self.worker_index];
            let mut batch = lock_unpoison(&ch.batch);
            batch.clock_mode = BatchClockMode::UniformDelta(0);
            drop(batch);
            if let Some(epoch) = self.active_epoch {
                ch.done_epoch.0.store(epoch, Release);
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
        active_epoch: None,
        clean: false,
    };
    let ch = &shared.channels[worker_index];
    let mut seen_epoch = 0_u64;
    let mut last_active = Instant::now();
    let mut idle_spins = 0_u32;
    let mut local_uniform_base: Option<WaveUniformClock> = None;

    loop {
        let current = ch.epoch.load(Acquire);
        if current != seen_epoch {
            seen_epoch = current;
            guard.active_epoch = Some(current);
            let sample = ch.sample_timing.load(Relaxed);
            let mut batch = lock_unpoison(&ch.batch);
            let count = batch.len;
            batch.completed = 0;
            batch.clock_error = None;
            let clock_mode =
                std::mem::replace(&mut batch.clock_mode, BatchClockMode::UniformDelta(0));
            match clock_mode {
                BatchClockMode::UniformDelta(delta) => {
                    if let Some(uniform) = local_uniform_base.and_then(|base| base.advanced(delta))
                    {
                        for k in 0..count {
                            if let Some(task) = batch.slots[k].as_deref_mut() {
                                if sample {
                                    let t0 = Instant::now();
                                    task.run_uniform(&uniform);
                                    let ns =
                                        t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                                    batch.last_ns[k] = ns;
                                } else {
                                    task.run_uniform(&uniform);
                                }
                            }
                            batch.completed = k + 1;
                        }
                    } else {
                        batch.clock_error = Some("uniform wave clock advance overflow");
                        shared.degraded.store(true, Release);
                    }
                }
                BatchClockMode::UniformBase => {
                    local_uniform_base = batch.uniform_base;
                    if let Some(uniform) = batch.uniform_base {
                        for k in 0..count {
                            if let Some(task) = batch.slots[k].as_deref_mut() {
                                if sample {
                                    let t0 = Instant::now();
                                    task.run_uniform(&uniform);
                                    let ns =
                                        t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                                    batch.last_ns[k] = ns;
                                } else {
                                    task.run_uniform(&uniform);
                                }
                            }
                            batch.completed = k + 1;
                        }
                    } else {
                        batch.clock_error = Some("missing uniform wave clock base");
                        shared.degraded.store(true, Release);
                    }
                }
                BatchClockMode::General(clock) => {
                    for k in 0..count {
                        if let Some(task) = batch.slots[k].as_deref_mut() {
                            if sample {
                                let t0 = Instant::now();
                                task.run(&clock);
                                let ns = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                                batch.last_ns[k] = ns;
                            } else {
                                task.run(&clock);
                            }
                        }
                        batch.completed = k + 1;
                    }
                    drop(clock);
                }
            }
            drop(batch);
            guard.active_epoch = None;
            ch.done_epoch.0.store(current, Release);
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
        ch.parked.store(true, SeqCst);
        let parked_guard = if ch.epoch.load(SeqCst) == seen_epoch && !shared.shutdown.load(SeqCst) {
            match shared.park_cvar.wait(lock) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            }
        } else {
            lock
        };
        ch.parked.store(false, SeqCst);
        drop(parked_guard);
        idle_spins = 0;
    }

    guard.clean = true;
}

/// Bounded per-export worker pool implementing `hex_engine::WaveExecutor`.
pub(crate) struct OfflineWaveExecutor {
    shared: Arc<WaveShared>,
    workers: Vec<JoinHandle<()>>,
    /// Coordinator-owned task slots (unlocked during staging, reclaim, and
    /// coordinator DSP execution; only worker-assigned `Box<WaveTaskSlot>`
    /// pointers move across `WorkerChannel.batch` during `execute_staged`).
    local_slots: Box<[Option<Box<WaveTaskSlot>>]>,
    clock: Arc<WaveClockWindow>,
    /// Per-worker cached uniform base clock so steady uniform-tempo waves pass
    /// only a `u64` frame delta with zero `Arc::clone` / `Arc::drop` traffic.
    worker_uniform_bases: [Option<WaveUniformClock>; MAX_WORKERS],
    staged: usize,
    worker_epochs: [u64; MAX_WORKERS],
    lpt_wave_count: u64,
    slot_owners: [usize; MAX_WAVE_TASKS],
    owner_ewma_ns: [u32; MAX_WAVE_TASKS],
    last_lpt_len: usize,
    last_lpt_sampled: bool,
    coord_plan_len: usize,
    coord_plan_slots: [u8; MAX_WAVE_TASKS],
    worker_plan_lens: [usize; MAX_WORKERS],
    worker_plan_slots: [[u8; MAX_WAVE_TASKS]; MAX_WORKERS],
    // Cached LPT partition for Track waves so steady-state waves skip sorting.
    lpt_plan_dirty: bool,
    lpt_cached_total: usize,
    lpt_cached_threads: usize,
    lpt_cached_owners: [usize; MAX_WAVE_TASKS],
    lpt_cached_coord_len: usize,
    lpt_cached_coord_slots: [u8; MAX_WAVE_TASKS],
    lpt_cached_worker_lens: [usize; MAX_WORKERS],
    lpt_cached_worker_slots: [[u8; MAX_WAVE_TASKS]; MAX_WORKERS],
    last_dispatched_lpt: bool,
    last_clock_error: Option<&'static str>,
}

impl OfflineWaveExecutor {
    /// Conservative upper bound on heap storage owned by one offline wave pool,
    /// included in `control_storage_allowance`.
    pub(crate) const fn max_storage_bytes() -> usize {
        std::mem::size_of::<WaveShared>()
            + std::mem::size_of::<WaveClockWindow>()
            + MAX_WAVE_TASKS
                * (std::mem::size_of::<Option<Box<WaveTaskSlot>>>()
                    + std::mem::size_of::<WaveTaskSlot>()
                    + std::mem::size_of::<[Frame; OFFLINE_WIDE_WAVE_FRAMES]>())
            + MAX_WORKERS * std::mem::size_of::<WorkerChannel>()
    }

    /// Create an offline wave executor sized to `playback` when the runtime has
    /// parallel-eligible native waves and the export span justifies worker threads.
    /// Returns `None` to fall back cleanly to single-threaded rendering.
    pub(crate) fn for_playback(playback: &SessionPlayback, frames: u64) -> Option<Self> {
        if frames < MIN_PARALLEL_EXPORT_FRAMES {
            return None;
        }
        let max_tasks = playback.max_pipelined_wave_tasks();
        if max_tasks < OFFLINE_MIN_WAVE_TASKS {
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
        let local_slots = std::iter::repeat_with(|| {
            Some(Box::new(WaveTaskSlot::new_idle_with_frames(
                OFFLINE_WIDE_WAVE_FRAMES,
            )))
        })
        .take(clamped_slots)
        .collect::<Vec<_>>()
        .into_boxed_slice();
        let channels = std::iter::repeat_with(WorkerChannel::new)
            .take(clamped_workers)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let shared = Arc::new(WaveShared {
            channels,
            shutdown: AtomicBool::new(false),
            degraded: AtomicBool::new(false),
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
            local_slots,
            clock: Arc::new(WaveClockWindow::default()),
            worker_uniform_bases: [None; MAX_WORKERS],
            staged: 0,
            worker_epochs: [0; MAX_WORKERS],
            lpt_wave_count: 0,
            slot_owners: [0; MAX_WAVE_TASKS],
            owner_ewma_ns: [0; MAX_WAVE_TASKS],
            last_lpt_len: 0,
            last_lpt_sampled: false,
            coord_plan_len: 0,
            coord_plan_slots: [0; MAX_WAVE_TASKS],
            worker_plan_lens: [0; MAX_WORKERS],
            worker_plan_slots: [[0; MAX_WAVE_TASKS]; MAX_WORKERS],
            lpt_plan_dirty: true,
            lpt_cached_total: 0,
            lpt_cached_threads: 0,
            lpt_cached_owners: [0; MAX_WAVE_TASKS],
            lpt_cached_coord_len: 0,
            lpt_cached_coord_slots: [0; MAX_WAVE_TASKS],
            lpt_cached_worker_lens: [0; MAX_WORKERS],
            lpt_cached_worker_slots: [[0; MAX_WAVE_TASKS]; MAX_WORKERS],
            last_dispatched_lpt: false,
            last_clock_error: None,
        })
    }

    #[cfg(test)]
    fn clock_error(&self) -> Option<&'static str> {
        self.last_clock_error
    }

    fn execute_inline(&mut self) {
        if let Some(uniform) = self.clock.uniform_clock() {
            for slot in &mut self.local_slots[..self.staged] {
                if let Some(task) = slot.as_deref_mut() {
                    task.run_uniform(&uniform);
                }
            }
        } else {
            for slot in &mut self.local_slots[..self.staged] {
                if let Some(task) = slot.as_deref_mut() {
                    task.run(&self.clock);
                }
            }
        }
    }

    fn apply_plan_for_wave(&mut self, total: usize, threads: usize, use_lpt: bool) {
        if !use_lpt {
            if total == 2 && threads == 2 {
                self.coord_plan_len = 1;
                self.coord_plan_slots[0] = 0;
                self.worker_plan_lens[0] = 1;
                self.worker_plan_slots[0][0] = 1;
            } else {
                self.build_affinity_plans(total, threads, false);
            }
            self.last_dispatched_lpt = false;
            return;
        }

        let cache_hit = !self.lpt_plan_dirty
            && self.lpt_cached_total == total
            && self.lpt_cached_threads == threads
            && self.lpt_cached_owners[..total] == self.slot_owners[..total];
        if !cache_hit {
            self.build_affinity_plans(total, threads, true);
            if total >= self.lpt_cached_total || self.lpt_plan_dirty {
                self.lpt_plan_dirty = false;
                self.lpt_cached_total = total;
                self.lpt_cached_threads = threads;
                self.lpt_cached_owners[..total].copy_from_slice(&self.slot_owners[..total]);
                self.lpt_cached_coord_len = self.coord_plan_len;
                self.lpt_cached_coord_slots[..self.coord_plan_len]
                    .copy_from_slice(&self.coord_plan_slots[..self.coord_plan_len]);
                for w in 0..(threads - 1) {
                    let len = self.worker_plan_lens[w];
                    self.lpt_cached_worker_lens[w] = len;
                    self.lpt_cached_worker_slots[w][..len]
                        .copy_from_slice(&self.worker_plan_slots[w][..len]);
                }
                self.last_dispatched_lpt = true;
            } else {
                // Prologue waves (fewer tasks than steady pipelined waves) run
                // without evicting the steady-state cached LPT partition.
                self.last_dispatched_lpt = false;
            }
            return;
        }

        if !self.last_dispatched_lpt {
            self.coord_plan_len = self.lpt_cached_coord_len;
            self.coord_plan_slots[..self.coord_plan_len]
                .copy_from_slice(&self.lpt_cached_coord_slots[..self.coord_plan_len]);
            for w in 0..(threads - 1) {
                let len = self.lpt_cached_worker_lens[w];
                self.worker_plan_lens[w] = len;
                self.worker_plan_slots[w][..len]
                    .copy_from_slice(&self.lpt_cached_worker_slots[w][..len]);
            }
            self.last_dispatched_lpt = true;
        }
    }

    fn build_affinity_plans(&mut self, total: usize, threads: usize, use_lpt: bool) {
        let mut order = [0u8; MAX_WAVE_TASKS];
        for (i, slot) in order.iter_mut().enumerate().take(total) {
            *slot = i as u8;
        }
        if use_lpt {
            // Insertion-sort descending by estimated owner duration (LPT),
            // preserving canonical order on ties for stable core affinity.
            for i in 1..total {
                let key = order[i];
                let key_owner = self.slot_owners[usize::from(key)];
                let key_cost = if key_owner < MAX_WAVE_TASKS {
                    self.owner_ewma_ns[key_owner]
                } else {
                    0
                };
                let mut j = i;
                while j > 0 {
                    let prev_owner = self.slot_owners[usize::from(order[j - 1])];
                    let prev_cost = if prev_owner < MAX_WAVE_TASKS {
                        self.owner_ewma_ns[prev_owner]
                    } else {
                        0
                    };
                    if prev_cost >= key_cost {
                        break;
                    }
                    order[j] = order[j - 1];
                    j -= 1;
                }
                order[j] = key;
            }
        }

        let mut counts = [0usize; MAX_THREADS];
        let mut loads = [0u64; MAX_THREADS];
        for &slot_idx in order.iter().take(total) {
            let mut best_t = 0usize;
            let mut best_load = loads[0];
            for (t, &load) in loads.iter().enumerate().take(threads).skip(1) {
                if load < best_load {
                    best_load = load;
                    best_t = t;
                }
            }
            let pos = counts[best_t];
            if best_t == 0 {
                self.coord_plan_slots[pos] = slot_idx;
            } else {
                self.worker_plan_slots[best_t - 1][pos] = slot_idx;
            }
            counts[best_t] = pos + 1;
            let owner = self.slot_owners[usize::from(slot_idx)];
            let cost = if use_lpt && owner < MAX_WAVE_TASKS && self.owner_ewma_ns[owner] > 0 {
                u64::from(self.owner_ewma_ns[owner])
            } else {
                1
            };
            loads[best_t] = loads[best_t].saturating_add(cost);
        }
        self.coord_plan_len = counts[0];
        for (w, &len) in counts.iter().enumerate().skip(1).take(threads - 1) {
            self.worker_plan_lens[w - 1] = len;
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

    fn min_parallel_tasks(&self) -> usize {
        OFFLINE_MIN_WAVE_TASKS
    }

    fn max_wave_frames(&self) -> usize {
        OFFLINE_WIDE_WAVE_FRAMES
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Arc::get_mut(&mut self.clock)
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.local_slots.len()
            || audio.len() > OFFLINE_WIDE_WAVE_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot_index = self.staged;
        let Some(task) = self.local_slots[slot_index].as_deref_mut() else {
            return Err(spec.chain);
        };
        let owner_index = spec.owner_index;
        task.load(audio, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn stage_task_in_place(
        &mut self,
        fallback: &mut [Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.local_slots.len()
            || frames > OFFLINE_WIDE_WAVE_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot_index = self.staged;
        let Some(task) = self.local_slots[slot_index].as_deref_mut() else {
            return Err(spec.chain);
        };
        if !fill(&mut task.buffer[..frames]) {
            return Err(spec.chain);
        }
        let owner_index = spec.owner_index;
        task.load_in_place(frames, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn execute_staged(&mut self) {
        let total = self.staged;
        if total < OFFLINE_MIN_WAVE_TASKS
            || self.workers.is_empty()
            || self.shared.degraded.load(Acquire)
        {
            self.execute_inline();
            return;
        }

        let threads = (self.workers.len() + 1).min(total);
        let active_workers = threads - 1;
        let use_lpt = total >= PARALLEL_WAVE_MIN_TASKS;

        self.apply_plan_for_wave(total, threads, use_lpt);

        let sample =
            use_lpt && (self.lpt_wave_count < 40 || self.lpt_wave_count.is_multiple_of(127));
        if use_lpt {
            self.lpt_wave_count = self.lpt_wave_count.wrapping_add(1);
            self.last_lpt_sampled = sample;
            self.last_lpt_len = total;
        }

        let current_uniform = self.clock.uniform_clock();
        for w in 0..active_workers {
            let ch = &self.shared.channels[w];
            ch.sample_timing.store(sample, Relaxed);
            let count = self.worker_plan_lens[w];
            let mut batch = lock_unpoison(&ch.batch);
            batch.len = count;
            batch.completed = 0;
            for k in 0..count {
                let idx = self.worker_plan_slots[w][k];
                batch.slot_indices[k] = idx;
                batch.slots[k] = self.local_slots[usize::from(idx)].take();
            }
            batch.clock_mode = match current_uniform {
                Some(uniform) => {
                    if let Some(delta) = self.worker_uniform_bases[w].as_ref().and_then(|base| {
                        let delta = uniform.frame_delta_from(base)?;
                        base.advanced(delta)?;
                        Some(delta)
                    }) {
                        BatchClockMode::UniformDelta(delta)
                    } else {
                        self.worker_uniform_bases[w] = Some(uniform);
                        batch.uniform_base = Some(uniform);
                        BatchClockMode::UniformBase
                    }
                }
                None => BatchClockMode::General(Arc::clone(&self.clock)),
            };
            drop(batch);
            let next_epoch = self.worker_epochs[w].wrapping_add(1);
            self.worker_epochs[w] = next_epoch;
            ch.epoch.store(next_epoch, Release);
        }
        // Single SeqCst fence pairs with each worker's `parked.store(true, SeqCst)`
        // + `epoch.load(SeqCst)` so no worker can park after missing a dispatch.
        fence(SeqCst);
        let mut need_notify = false;
        for w in 0..active_workers {
            if self.shared.channels[w].parked.load(Relaxed) {
                need_notify = true;
            }
        }
        if need_notify {
            let guard = lock_unpoison(&self.shared.park_lock);
            self.shared.park_cvar.notify_all();
            drop(guard);
        }

        let mut sampled_ns = [0_u32; MAX_WAVE_TASKS];
        // Coordinator executes its pinned partition directly with zero mutex locks.
        if let Some(uniform) = current_uniform {
            for k in 0..self.coord_plan_len {
                let idx = usize::from(self.coord_plan_slots[k]);
                if let Some(task) = self.local_slots[idx].as_deref_mut() {
                    if sample {
                        let t0 = Instant::now();
                        task.run_uniform(&uniform);
                        sampled_ns[idx] = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                    } else {
                        task.run_uniform(&uniform);
                    }
                }
            }
        } else {
            for k in 0..self.coord_plan_len {
                let idx = usize::from(self.coord_plan_slots[k]);
                if let Some(task) = self.local_slots[idx].as_deref_mut() {
                    if sample {
                        let t0 = Instant::now();
                        task.run(&self.clock);
                        sampled_ns[idx] = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                    } else {
                        task.run(&self.clock);
                    }
                }
            }
        }

        // Wait for each dispatched worker and immediately reclaim its slot pointers.
        let mut degraded = false;
        for w in 0..active_workers {
            let target = self.worker_epochs[w];
            let ch = &self.shared.channels[w];
            while ch.done_epoch.0.load(Acquire) != target {
                if self.shared.degraded.load(Acquire) {
                    degraded = true;
                    break;
                }
                std::hint::spin_loop();
            }
            let mut batch = lock_unpoison(&ch.batch);
            let count = batch.len;
            let completed = batch.completed;
            if let Some(err) = batch.clock_error.take() {
                self.last_clock_error = Some(err);
                self.worker_uniform_bases[w] = None;
                degraded = true;
            }
            for k in 0..count {
                let idx = usize::from(batch.slot_indices[k]);
                if sample && k < completed {
                    sampled_ns[idx] = batch.last_ns[k];
                }
                if let Some(mut slot) = batch.slots[k].take() {
                    if k >= completed {
                        if let Some(uniform) = current_uniform {
                            slot.run_uniform(&uniform);
                        } else {
                            slot.run(&self.clock);
                        }
                    }
                    self.local_slots[idx] = Some(slot);
                }
            }
            batch.len = 0;
            batch.completed = 0;
            batch.clock_mode = BatchClockMode::UniformDelta(0);
            drop(batch);
        }

        if degraded || self.shared.degraded.load(Acquire) {
            return;
        }

        // Attribute measured durations while `self.slot_owners[..total]` matches
        // this exact wave, so prologue/steady/epilogue waves never misattribute EWMA.
        if sample {
            let fast_warmup = self.lpt_wave_count <= 40;
            for (idx, &measured) in sampled_ns.iter().enumerate().take(total) {
                let owner = self.slot_owners[idx];
                if measured > 0 && owner < MAX_WAVE_TASKS {
                    let prev = self.owner_ewma_ns[owner];
                    self.owner_ewma_ns[owner] = if prev == 0 {
                        measured
                    } else {
                        // Clamp single-wave OS preemption spikes before updating EWMA.
                        let clamped = measured.min(prev.saturating_mul(3));
                        if fast_warmup {
                            ((u64::from(prev) + u64::from(clamped)) / 2) as u32
                        } else {
                            ((u64::from(prev) * 3 + u64::from(clamped)) / 4) as u32
                        }
                    };
                }
            }
            self.lpt_plan_dirty = true;
        }
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(Some(task)) = self.local_slots.get_mut(slot) {
            task.take_result(audio_out)
        } else {
            (
                0,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::InvalidDescriptor),
            )
        }
    }

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(Some(task)) = self.local_slots.get_mut(slot) {
            task.take_result_in_place(consume)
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

    fn slot_capacity(&self) -> usize {
        self.local_slots.len()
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
    use hex_devices::SineTable;
    use hex_engine::{
        Audio, OutputCapture, OutputCaptureId, PreparedRevision, SerialWaveExecutor,
        SessionPlaybackCommand, default_native_device_state,
    };
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    fn build_six_track_revision() -> (Arc<PreparedRevision>, Vec<hex_project::TrackId>) {
        let rate = 48_000_u32;
        let frames = 2048_usize;
        let mut editor = Editor::new(Project::new(rate).unwrap(), 32).unwrap();
        let Created::ReturnTrack(ret_a) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "ret-a".into(),
            }))
            .unwrap()
        else {
            panic!("return track a");
        };
        let Created::ReturnTrack(ret_b) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "ret-b".into(),
            }))
            .unwrap()
        else {
            panic!("return track b");
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret_a,
                    before: None,
                    state: default_native_device_state(DeviceTypeId::from_static("hex.reverb"))
                        .unwrap(),
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret_b,
                    before: None,
                    state: default_native_device_state(DeviceTypeId::from_static("hex.delay"))
                        .unwrap(),
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: default_native_device_state(DeviceTypeId::from_static("hex.eq8"))
                        .unwrap(),
                },
            ))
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
                .execute(Command::from(
                    hex_project::ClipCommand::ImportPreparedAudioTrack {
                        name: format!("t-{idx}"),
                        path: format!("memory/t-{idx}.wav").into(),
                        source_sample_rate: rate,
                        source_frames: frames as u64,
                        playback_frames: frames as u64,
                        conversion_version: hex_project::IDENTITY_CONVERSION,
                    },
                ))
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
                    .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                        track,
                        before: None,
                        state: default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
                    }))
                    .unwrap();
            }
            editor
                .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                    track,
                    return_track: if idx % 2 == 0 { ret_a } else { ret_b },
                    gain: 0.2,
                }))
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
            .push_task(
                &audio,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 0,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        let s1 = exec
            .push_task(
                &audio,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 1,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        // Exceeding slot capacity returns the chain cleanly without dropping it.
        assert!(
            exec.push_task(
                &audio,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 2,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[]
                }
            )
            .is_err()
        );
        // Oversized audio slice is rejected cleanly.
        let oversized = [[0.0_f32; 2]; OFFLINE_WIDE_WAVE_FRAMES + 1];
        assert!(
            exec.push_task(
                &oversized,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 2,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[]
                }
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

    #[test]
    fn uniform_delta_clock_overflow_reports_explicit_error_and_degrades_pool() {
        let mut exec = OfflineWaveExecutor::new(1, 2).unwrap();
        let audio = [[0.25_f32, -0.5_f32]; 16];
        let s0 = exec
            .push_task(
                &audio,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 0,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        let s1 = exec
            .push_task(
                &audio,
                hex_engine::wave_executor::WaveSlotSpec {
                    owner_index: 1,
                    chain: NativeRuntimeChain::empty(),
                    frame_offset: 0,
                    stage_start: 0,
                    stage_end: 0,
                    compensated: false,
                    stage_arrivals: &[],
                },
            )
            .ok()
            .unwrap();
        // Force a UniformDelta dispatch onto worker 0 without a compatible base so
        // `local_uniform_base.and_then(|b| b.advanced(delta))` overflows / returns None.
        let ch = &exec.shared.channels[0];
        {
            let mut batch = lock_unpoison(&ch.batch);
            batch.len = 1;
            batch.completed = 0;
            batch.slot_indices[0] = s1 as u8;
            batch.slots[0] = exec.local_slots[s1].take();
            batch.clock_mode = BatchClockMode::UniformDelta(u64::MAX);
        }
        exec.worker_epochs[0] = 1;
        ch.epoch.store(1, Release);
        fence(SeqCst);
        {
            let _guard = lock_unpoison(&exec.shared.park_lock);
            exec.shared.park_cvar.notify_all();
        }
        while ch.done_epoch.0.load(Acquire) != 1 {
            std::hint::spin_loop();
        }
        let mut batch = lock_unpoison(&ch.batch);
        assert_eq!(batch.completed, 0);
        assert_eq!(
            batch.clock_error,
            Some("uniform wave clock advance overflow")
        );
        assert!(exec.shared.degraded.load(Acquire));
        assert_eq!(exec.worker_count(), 0);
        exec.last_clock_error = batch.clock_error.take();
        exec.local_slots[s1] = batch.slots[0].take();
        batch.len = 0;
        drop(batch);
        assert_eq!(
            exec.clock_error(),
            Some("uniform wave clock advance overflow")
        );
        // Subsequent execution degrades safely to inline execution with zero dropped tasks.
        exec.execute_staged();
        let mut out0 = [[0.0_f32; 2]; 16];
        let mut out1 = [[0.0_f32; 2]; 16];
        assert!(exec.reclaim_task(s0, &mut out0).2.is_none());
        assert!(exec.reclaim_task(s1, &mut out1).2.is_none());
        assert_eq!(out0, audio);
        assert_eq!(out1, audio);
        exec.finish_wave();
    }
}
