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
        PARALLEL_WAVE_MIN_TASKS, WAVE_MAX_FRAMES, WaveClockWindow, WaveExecutor, WaveStageArrival,
        WaveTaskSlot,
    },
};
use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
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

#[repr(align(128))]
struct SlotCell {
    slot: Mutex<WaveTaskSlot>,
}

#[repr(align(128))]
struct WorkerChannel {
    epoch: AtomicU64,
    done_epoch: AtomicU64,
    parked: AtomicBool,
    sample_timing: AtomicBool,
    plan_len: AtomicUsize,
    plan_slots: [AtomicU8; MAX_WAVE_TASKS],
    clock: Mutex<Option<Arc<WaveClockWindow>>>,
}

impl WorkerChannel {
    fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            done_epoch: AtomicU64::new(0),
            parked: AtomicBool::new(false),
            sample_timing: AtomicBool::new(false),
            plan_len: AtomicUsize::new(0),
            plan_slots: std::array::from_fn(|_| AtomicU8::new(0)),
            clock: Mutex::new(None),
        }
    }
}

struct WaveShared {
    slots: Box<[SlotCell]>,
    channels: Box<[WorkerChannel]>,
    slot_done: [AtomicBool; MAX_WAVE_TASKS],
    slot_last_ns: [AtomicU32; MAX_WAVE_TASKS],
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
            let mut clock_slot = lock_unpoison(&ch.clock);
            *clock_slot = None;
            drop(clock_slot);
            if let Some(epoch) = self.active_epoch {
                ch.done_epoch.store(epoch, Release);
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

    loop {
        let current = ch.epoch.load(Acquire);
        if current != seen_epoch {
            seen_epoch = current;
            guard.active_epoch = Some(current);
            let clock = {
                let mut cell = lock_unpoison(&ch.clock);
                cell.take()
            };
            if let Some(clock) = clock {
                let count = ch.plan_len.load(Relaxed);
                let sample = ch.sample_timing.load(Relaxed);
                for k in 0..count {
                    let idx = usize::from(ch.plan_slots[k].load(Relaxed));
                    let mut task = lock_unpoison(&shared.slots[idx].slot);
                    if sample {
                        let t0 = Instant::now();
                        task.run(&clock);
                        let ns = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                        shared.slot_last_ns[idx].store(ns, Relaxed);
                    } else {
                        task.run(&clock);
                    }
                    drop(task);
                    shared.slot_done[idx].store(true, Release);
                }
                // Release the worker's Arc clone before signaling wave completion so
                // the coordinator regains unique ownership (`Arc::get_mut`) for the
                // next wave's clock snapshot.
                drop(clock);
            }
            guard.active_epoch = None;
            ch.done_epoch.store(current, Release);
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
    clock: Arc<WaveClockWindow>,
    staged: usize,
    worker_epochs: [u64; MAX_WORKERS],
    lpt_wave_count: u64,
    slot_owners: [usize; MAX_WAVE_TASKS],
    owner_ewma_ns: [u32; MAX_WAVE_TASKS],
    last_lpt_len: usize,
    last_lpt_sampled: bool,
    coord_plan_len: usize,
    coord_plan_slots: [u8; MAX_WAVE_TASKS],
    // Cached LPT partition for Track waves so steady-state waves skip sorting
    // and only update channels whose assigned slots changed since the last wave.
    lpt_plan_dirty: bool,
    lpt_cached_total: usize,
    lpt_cached_threads: usize,
    lpt_cached_owners: [usize; MAX_WAVE_TASKS],
    lpt_cached_coord_len: usize,
    lpt_cached_coord_slots: [u8; MAX_WAVE_TASKS],
    lpt_cached_worker_lens: [usize; MAX_WORKERS],
    lpt_cached_worker_slots: [[u8; MAX_WAVE_TASKS]; MAX_WORKERS],
    last_dispatched_lpt: bool,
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
        let slots = std::iter::repeat_with(|| SlotCell {
            slot: Mutex::new(WaveTaskSlot::new_idle()),
        })
        .take(clamped_slots)
        .collect::<Vec<_>>()
        .into_boxed_slice();
        let channels = std::iter::repeat_with(WorkerChannel::new)
            .take(clamped_workers)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let shared = Arc::new(WaveShared {
            slots,
            channels,
            slot_done: std::array::from_fn(|_| AtomicBool::new(false)),
            slot_last_ns: std::array::from_fn(|_| AtomicU32::new(0)),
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
            clock: Arc::new(WaveClockWindow::default()),
            staged: 0,
            worker_epochs: [0; MAX_WORKERS],
            lpt_wave_count: 0,
            slot_owners: [0; MAX_WAVE_TASKS],
            owner_ewma_ns: [0; MAX_WAVE_TASKS],
            last_lpt_len: 0,
            last_lpt_sampled: false,
            coord_plan_len: 0,
            coord_plan_slots: [0; MAX_WAVE_TASKS],
            lpt_plan_dirty: true,
            lpt_cached_total: 0,
            lpt_cached_threads: 0,
            lpt_cached_owners: [0; MAX_WAVE_TASKS],
            lpt_cached_coord_len: 0,
            lpt_cached_coord_slots: [0; MAX_WAVE_TASKS],
            lpt_cached_worker_lens: [0; MAX_WORKERS],
            lpt_cached_worker_slots: [[0; MAX_WAVE_TASKS]; MAX_WORKERS],
            last_dispatched_lpt: false,
        })
    }

    fn execute_inline(&mut self) {
        for cell in &self.shared.slots[..self.staged] {
            let mut task = lock_unpoison(&cell.slot);
            task.run(&self.clock);
        }
    }

    fn apply_plan_for_wave(&mut self, total: usize, threads: usize, use_lpt: bool) {
        if !use_lpt {
            if total == 2 && threads == 2 {
                self.coord_plan_len = 1;
                self.coord_plan_slots[0] = 0;
                let ch0 = &self.shared.channels[0];
                ch0.plan_slots[0].store(1, Relaxed);
                ch0.plan_len.store(1, Relaxed);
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
                    let len = self.shared.channels[w].plan_len.load(Relaxed);
                    self.lpt_cached_worker_lens[w] = len;
                    for k in 0..len {
                        self.lpt_cached_worker_slots[w][k] =
                            self.shared.channels[w].plan_slots[k].load(Relaxed);
                    }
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
            // Non-LPT Return waves may overwrite worker 0..N-1 plans; restore
            // cached LPT plans without re-sorting.
            for w in 0..(threads - 1) {
                let len = self.lpt_cached_worker_lens[w];
                let ch = &self.shared.channels[w];
                for k in 0..len {
                    ch.plan_slots[k].store(self.lpt_cached_worker_slots[w][k], Relaxed);
                }
                ch.plan_len.store(len, Relaxed);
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
                self.shared.channels[best_t - 1].plan_slots[pos].store(slot_idx, Relaxed);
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
            self.shared.channels[w - 1].plan_len.store(len, Relaxed);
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
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn stage_task_in_place(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        fallback: &mut [Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.shared.slots.len()
            || frames > WAVE_MAX_FRAMES
            || stage_end.saturating_sub(stage_start) > MAX_WAVE_STAGES
            || (compensated && stage_arrivals.len() < stage_end.saturating_sub(stage_start))
        {
            return Err(chain);
        }
        let slot_index = self.staged;
        let mut task = lock_unpoison(&self.shared.slots[slot_index].slot);
        if !fill(&mut task.buffer[..frames]) {
            return Err(chain);
        }
        task.load_in_place(
            owner_index,
            chain,
            frames,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
        drop(task);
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

        for idx in 0..total {
            self.shared.slot_done[idx].store(false, Relaxed);
        }
        self.apply_plan_for_wave(total, threads, use_lpt);

        let sample =
            use_lpt && (self.lpt_wave_count < 40 || self.lpt_wave_count.is_multiple_of(127));
        if use_lpt {
            self.lpt_wave_count = self.lpt_wave_count.wrapping_add(1);
            self.last_lpt_sampled = sample;
            self.last_lpt_len = total;
        }

        let mut need_notify = false;
        for w in 0..active_workers {
            let ch = &self.shared.channels[w];
            ch.sample_timing.store(sample, Relaxed);
            let mut slot = lock_unpoison(&ch.clock);
            *slot = Some(Arc::clone(&self.clock));
            drop(slot);
            let next_epoch = self.worker_epochs[w].wrapping_add(1);
            self.worker_epochs[w] = next_epoch;
            ch.epoch.store(next_epoch, SeqCst);
            if ch.parked.load(SeqCst) {
                need_notify = true;
            }
        }
        if need_notify {
            let guard = lock_unpoison(&self.shared.park_lock);
            self.shared.park_cvar.notify_all();
            drop(guard);
        }

        // Coordinator executes its pinned partition (`coord_plan_slots`).
        for k in 0..self.coord_plan_len {
            let idx = usize::from(self.coord_plan_slots[k]);
            let mut task = lock_unpoison(&self.shared.slots[idx].slot);
            if sample {
                let t0 = Instant::now();
                task.run(&self.clock);
                let ns = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                self.shared.slot_last_ns[idx].store(ns, Relaxed);
            } else {
                task.run(&self.clock);
            }
            drop(task);
            self.shared.slot_done[idx].store(true, Release);
        }

        // Wait only for the dispatched workers (`0..active_workers`) to finish and release their clocks.
        for w in 0..active_workers {
            let target = self.worker_epochs[w];
            let ch = &self.shared.channels[w];
            while ch.done_epoch.load(Acquire) != target {
                if self.shared.degraded.load(Acquire) {
                    for idx in 0..total {
                        if !self.shared.slot_done[idx].load(Acquire) {
                            let mut task = lock_unpoison(&self.shared.slots[idx].slot);
                            task.run(&self.clock);
                            drop(task);
                            self.shared.slot_done[idx].store(true, Release);
                        }
                    }
                    return;
                }
                std::hint::spin_loop();
            }
        }

        // Attribute measured durations while `self.slot_owners[..total]` matches
        // this exact wave, so prologue/steady/epilogue waves never misattribute EWMA.
        if sample {
            let fast_warmup = self.lpt_wave_count <= 40;
            for idx in 0..total {
                let measured = self.shared.slot_last_ns[idx].load(Relaxed);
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

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(cell) = self.shared.slots.get(slot) {
            let mut task = lock_unpoison(&cell.slot);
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
        self.shared.slots.len()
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
        let Created::ReturnTrack(ret_a) = editor
            .execute(Command::AddReturnTrack {
                name: "ret-a".into(),
            })
            .unwrap()
        else {
            panic!("return track a");
        };
        let Created::ReturnTrack(ret_b) = editor
            .execute(Command::AddReturnTrack {
                name: "ret-b".into(),
            })
            .unwrap()
        else {
            panic!("return track b");
        };
        editor
            .execute(Command::InsertReturnDevice {
                return_track: ret_a,
                before: None,
                state: default_native_device_state(DeviceTypeId::from_static("hex.reverb"))
                    .unwrap(),
            })
            .unwrap();
        editor
            .execute(Command::InsertReturnDevice {
                return_track: ret_b,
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
                    return_track: if idx % 2 == 0 { ret_a } else { ret_b },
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
