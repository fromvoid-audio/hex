//! Bounded lock-free real-time worker pool implementing `hex_engine::WaveExecutor`.
//!
//! Spawns a bounded set of persistent worker threads on the control thread with
//! per-worker cache-line-aligned lock-free `ArrayQueue`s, LPT core-affinity
//! partitioning (keeping each track's DSP state warm in the same core's L1/L2
//! cache while permitting idle sibling work-stealing), per-worker SPSC
//! wave-framing channels, preallocated `WaveTaskSlot` buffers, and a preallocated
//! ring of `Arc<WaveClockWindow>` snapshots plus zero-`Arc` `WaveUniformClock`
//! fast paths (zero callback allocations, zero callback drops, zero mutexes).
//!
//! Workers spin for at most `HOT_SPIN_WINDOW` (`<= 150 us`) with batched
//! monotonic-clock checks after completing a wave and then park on a lock-free
//! wakeup (`CoreAudioWorkerSemaphore` on macOS, `AtomicU64` + `Thread::unpark`
//! elsewhere) so cold-idle wakeups complete in microseconds without violating
//! Mach RT computation budgets. On macOS, active workers non-fatally borrow
//! CoreAudio Mach time-constraint scheduling via
//! `cpal::platform::CoreAudioWorkerTimeConstraint`, releasing it during
//! sustained idle and re-entering off the synchronous `BeginWave` critical path
//! after completing a wave. While they hold it they also join the output
//! device's workgroup, which ties them to the callback that waits for them.

use crate::{audio_diagnostics::WorkerTiming, callback_clock::CallbackClock};
use crossbeam_queue::ArrayQueue;
use hex_engine::{
    Frame, Invalid,
    wave_executor::{
        MAX_WAVE_TASKS, PARALLEL_WAVE_MIN_TASKS, WaveClockWindow, WaveExecutor, WaveTaskSlot,
        WaveUniformClock,
    },
};
use hex_lattice::NativeRuntimeChain;
use hex_lattice_contract::DeviceContractError;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Upper bound on persistent background worker threads (caller thread also participates,
/// giving up to 8 concurrent DSP threads).
pub const MAX_WORKERS: usize = 7;

/// Total participating threads (`coordinator + MAX_WORKERS`).
const MAX_THREADS: usize = MAX_WORKERS + 1;

/// Bounded micro-spin duration (`<= 150 us`) workers stay hot after completing a
/// wave before parking on the OS wakeup, keeping CPU use well within the 2 ms
/// Mach RT computation quantum.
const HOT_SPIN_WINDOW: Duration = Duration::from_micros(20);

/// Spin iterations before reading the monotonic clock inside coordinator
/// wait loops, avoiding `clock_gettime` calls on normal hot waves.
const SPIN_BEFORE_CLOCK_CHECK: u32 = 1024;

/// Bitmask controlling how often the monotonic clock is sampled once the
/// initial spin window elapses (`every 256 spins`).
const SPIN_CLOCK_CHECK_MASK: u32 = 0xff;

/// Sustained idle duration before releasing Mach real-time time-constraint
/// scheduling, avoiding per-wave `thread_policy_set` syscalls on hot wakeups.
const DEADLINE_HOLD_WINDOW: Duration = Duration::from_millis(500);

/// Synchronous callers without a device deadline can wait for their result.
/// Prepared callbacks share one host deadline across all waves and chunks.
const DEFAULT_STALL_BUDGET: Duration = Duration::from_millis(50);

/// On a prepared callback this is a watchdog across buffers, never a spin
/// budget. Standalone synchronous executors wait for the chain in place.
const DEFAULT_LIVE_WORKER_RECOVERY_BUDGET: Duration = Duration::from_secs(2);

/// Per-worker SPSC wave-framing capacity (1 `BeginWave` / `WaveDone` per wave).
const WORKER_CONTROL_CAPACITY: usize = 4;

/// Preallocated clock snapshot slots so a late worker still returning an older
/// `WaveClockWindow` `Arc` can never wedge `prepare_clock()` on subsequent waves.
const CLOCK_POOL_SIZE: usize = WORKER_CONTROL_CAPACITY + 2;

/// Number of cached LPT wave schedules kept warm for multi-pass hybrid waves
/// and return/group waves without thrashing.
const LPT_CACHE_SIZE: usize = 4;

mod executor;
mod sync;
#[cfg(test)]
mod tests;
mod worker;

pub(crate) use sync::{DeviceWorkgroup, device_workgroup_on_control};
use sync::{
    ExitFlagGuard, WaveClockSpec, WorkerDeadline, WorkerEndpoint, WorkerQueue, WorkerReply,
    WorkerRequest, WorkerShared, WorkerWakeup,
};
use worker::{WorkerLoopArgs, worker_loop};

#[derive(Clone, Copy)]
struct LptCachedPlan {
    total: usize,
    threads: usize,
    owners: [usize; MAX_WAVE_TASKS],
    coord_len: usize,
    coord_slots: [u8; MAX_WAVE_TASKS],
    worker_lens: [usize; MAX_WORKERS],
    worker_slots: [[u8; MAX_WAVE_TASKS]; MAX_WORKERS],
}

impl LptCachedPlan {
    const EMPTY: Self = Self {
        total: 0,
        threads: 0,
        owners: [0; MAX_WAVE_TASKS],
        coord_len: 0,
        coord_slots: [0; MAX_WAVE_TASKS],
        worker_lens: [0; MAX_WORKERS],
        worker_slots: [[0; MAX_WAVE_TASKS]; MAX_WORKERS],
    };

    fn matches(&self, total: usize, threads: usize, owners: &[usize]) -> bool {
        self.total == total && self.threads == threads && self.owners[..total] == owners[..total]
    }
}

/// The pool and the hosted endpoints are borrowed separately by the engine,
/// but only the callback coordinator touches this state. Pair them on control.
/// A physical callback can either hold a late wave or stage hosted input.
/// Once a reply has been consumed, rolling back the graph cannot put it back.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Default)]
pub(crate) struct CallbackWave(Arc<std::sync::atomic::AtomicU8>);

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl CallbackWave {
    const OPEN: u8 = 0;
    const STAGING: u8 = 1;
    const HELD: u8 = 2;

    pub(crate) fn begin(&self) {
        self.0.store(Self::OPEN, Relaxed);
    }

    pub(crate) fn stage(&self) -> bool {
        if self.held() {
            return false;
        }
        self.0.store(Self::STAGING, Relaxed);
        true
    }

    pub(crate) fn held(&self) -> bool {
        self.0.load(Relaxed) == Self::HELD
    }

    fn staging(&self) -> bool {
        self.0.load(Relaxed) == Self::STAGING
    }

    fn hold(&self) {
        self.0.store(Self::HELD, Relaxed);
    }
}

/// Bounded lock-free real-time worker pool for topological wave DSP execution.
///
/// Construct and drop on the control thread; audio callbacks invoke only the
/// allocation-free `WaveExecutor` trait methods.
pub struct AudioWorkerPool {
    shared: Arc<WorkerShared>,
    workers: Vec<WorkerEndpoint>,
    clocks: [Arc<WaveClockWindow>; CLOCK_POOL_SIZE],
    active_clock: usize,
    slots: Vec<Option<Box<WaveTaskSlot>>>,
    slot_owners: [usize; MAX_WAVE_TASKS],
    staged: usize,
    sample_rate: u32,
    callback_join_budget: Duration,
    callback_start: Option<Instant>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) callback_wave: CallbackWave,
    late_wave: Option<LateWave>,
    stall_budget: Duration,
    live_worker_recovery_budget: Duration,
    last_wave_epoch: u64,
    timing: Option<(CallbackClock, WorkerTiming)>,
    // LPT core-affinity planner state (fixed inline storage, zero callback allocation).
    lpt_wave_count: u64,
    owner_ewma_ns: [u32; MAX_WAVE_TASKS],
    coord_plan_len: usize,
    coord_plan_slots: [u8; MAX_WAVE_TASKS],
    worker_plan_lens: [usize; MAX_WORKERS],
    worker_plan_slots: [[u8; MAX_WAVE_TASKS]; MAX_WORKERS],
    lpt_plan_dirty: bool,
    lpt_cache: [LptCachedPlan; LPT_CACHE_SIZE],
    lpt_cache_next: usize,
    lpt_last_hit: Option<usize>,
    #[cfg(test)]
    waves_executed: usize,
}

/// Workers share the physical callback deadline. Keep the existing maximum
/// wave period for larger buffers and hosts without a fixed device request.
pub(crate) fn worker_period(
    sample_rate: u32,
    device_rate: u32,
    hardware_buffer: Option<u32>,
) -> Duration {
    let rate = sample_rate.clamp(
        hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE,
        hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE,
    );
    let maximum = Duration::from_secs_f64(
        hex_engine::wave_executor::WAVE_MAX_FRAMES as f64 / f64::from(rate),
    );
    match hardware_buffer {
        Some(frames) if frames > 0 && device_rate > 0 => maximum.min(Duration::from_secs_f64(
            f64::from(frames) / f64::from(device_rate),
        )),
        _ => maximum,
    }
}

struct LateWave {
    started: Instant,
    missing: usize,
    failed: bool,
}

impl AudioWorkerPool {
    /// Spawn a bounded worker pool on control with `worker_count` background threads
    /// (clamped to `0..=MAX_WORKERS`). `worker_count == 0` runs serially inline.
    pub fn new(worker_count: usize, sample_rate: u32) -> Result<Self, Invalid> {
        Self::with_period(
            worker_count,
            sample_rate,
            worker_period(sample_rate, sample_rate, None),
            None,
        )
    }

    fn with_period(
        worker_count: usize,
        sample_rate: u32,
        period: Duration,
        workgroup: Option<&DeviceWorkgroup>,
    ) -> Result<Self, Invalid> {
        let clamped_workers = worker_count.min(MAX_WORKERS);
        let worker_queues = std::iter::repeat_with(WorkerQueue::new)
            .take(clamped_workers)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let shared = Arc::new(WorkerShared {
            worker_queues,
            wave_epoch: AtomicU64::new(0),
            abort_wave_epoch: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            worker_exited: AtomicBool::new(false),
            longest_pause_ns: AtomicU64::new(0),
            #[cfg(test)]
            worker_tasks_executed: AtomicU64::new(0),
            #[cfg(test)]
            hold_one_task: AtomicBool::new(false),
            #[cfg(test)]
            task_held: AtomicBool::new(false),
        });
        let mut workers: Vec<WorkerEndpoint> = Vec::with_capacity(clamped_workers);
        for index in 0..clamped_workers {
            let (req_tx, req_rx) = RingBuffer::new(WORKER_CONTROL_CAPACITY);
            let (rep_tx, rep_rx) = RingBuffer::new(WORKER_CONTROL_CAPACITY);
            let (done_tx, done_rx) = RingBuffer::new(MAX_WAVE_TASKS);
            let worker_shared = Arc::clone(&shared);
            let parked = Arc::new(AtomicBool::new(false));
            let worker_parked = Arc::clone(&parked);
            let wakeup = Arc::new(WorkerWakeup::new().inspect_err(|_| {
                shared.shutdown.store(true, SeqCst);
                shared.wave_epoch.fetch_add(1, SeqCst);
                for mut spawned in workers.drain(..) {
                    spawned.wakeup.signal();
                    if let Some(handle) = spawned.handle.take() {
                        let _ = handle.join();
                    }
                }
            })?);
            let worker_wakeup = Arc::clone(&wakeup);
            let exited = Arc::new(AtomicBool::new(false));
            let worker_exit_flag = Arc::clone(&exited);
            let workgroup = workgroup.cloned();
            let builder = thread::Builder::new().name(format!("hex-dsp-wave-{index}"));
            let handle = builder
                .spawn(move || {
                    worker_loop(WorkerLoopArgs {
                        shared: worker_shared,
                        worker_index: index,
                        parked: worker_parked,
                        wakeup: worker_wakeup,
                        worker_exited: worker_exit_flag,
                        rx: req_rx,
                        tx: rep_tx,
                        done_tx,
                        period,
                        workgroup,
                    })
                })
                .map_err(|_| {
                    shared.shutdown.store(true, SeqCst);
                    shared.wave_epoch.fetch_add(1, SeqCst);
                    for mut spawned in workers.drain(..) {
                        spawned.wakeup.signal();
                        if let Some(handle) = spawned.handle.take() {
                            let _ = handle.join();
                        }
                    }
                    Invalid("could not spawn audio dsp wave worker thread")
                })?;
            workers.push(WorkerEndpoint {
                tx: req_tx,
                rx: rep_rx,
                done_rx,
                parked,
                wakeup,
                exited,
                outstanding_waves: 0,
                handle: Some(handle),
            });
        }
        let mut slots = Vec::with_capacity(MAX_WAVE_TASKS);
        for _ in 0..MAX_WAVE_TASKS {
            slots.push(Some(Box::new(WaveTaskSlot::new_idle())));
        }
        Ok(Self {
            shared,
            workers,
            clocks: std::array::from_fn(|_| Arc::new(WaveClockWindow::default())),
            active_clock: 0,
            slots,
            slot_owners: [0; MAX_WAVE_TASKS],
            staged: 0,
            sample_rate,
            // Leave time for the graph to roll back and the adapter to
            // silence the output after abandoning a late wave.
            callback_join_budget: period - period / 8,
            callback_start: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            callback_wave: CallbackWave::default(),
            late_wave: None,
            stall_budget: DEFAULT_STALL_BUDGET,
            live_worker_recovery_budget: DEFAULT_LIVE_WORKER_RECOVERY_BUDGET,
            last_wave_epoch: 0,
            timing: None,
            lpt_wave_count: 0,
            owner_ewma_ns: [0; MAX_WAVE_TASKS],
            coord_plan_len: 0,
            coord_plan_slots: [0; MAX_WAVE_TASKS],
            worker_plan_lens: [0; MAX_WORKERS],
            worker_plan_slots: [[0; MAX_WAVE_TASKS]; MAX_WORKERS],
            lpt_plan_dirty: true,
            lpt_cache: [LptCachedPlan::EMPTY; LPT_CACHE_SIZE],
            lpt_cache_next: 0,
            lpt_last_hit: None,
            #[cfg(test)]
            waves_executed: 0,
        })
    }

    #[cfg(test)]
    pub(crate) fn waves_executed(&self) -> usize {
        self.waves_executed
    }

    /// Wait for every wave acknowledgement. Until they arrive, the next wave
    /// runs inline by design, which a loaded machine makes likely.
    #[cfg(test)]
    pub(crate) fn wait_for_acknowledgements(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.drain_late_replies();
            if self
                .workers
                .iter()
                .all(|worker| worker.outstanding_waves == 0)
            {
                return;
            }
            assert!(Instant::now() < deadline, "workers never acknowledged");
            std::thread::yield_now();
        }
    }

    #[cfg(test)]
    pub(crate) fn set_live_worker_recovery_budget(&mut self, budget: Duration) {
        self.live_worker_recovery_budget = budget;
    }

    /// Spawn a pool sized for the current machine (`available_parallelism - 1`, capped
    /// at `MAX_WORKERS`). Returns `None` on single-core machines or if spawning fails,
    /// allowing graceful single-thread fallback.
    pub fn for_hardware(sample_rate: u32) -> Option<Self> {
        Self::for_output(sample_rate, sample_rate, None, None)
    }

    pub(crate) fn for_output(
        sample_rate: u32,
        device_rate: u32,
        hardware_buffer: Option<u32>,
        workgroup: Option<&DeviceWorkgroup>,
    ) -> Option<Self> {
        let cores = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let worker_count = cores.saturating_sub(1).min(MAX_WORKERS);
        if worker_count == 0 {
            return None;
        }
        let period = worker_period(sample_rate, device_rate, hardware_buffer);
        let pool = Self::with_period(worker_count, sample_rate, period, workgroup).ok()?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let pool = {
            let mut pool = pool;
            if hex_engine::wave_executor::prime_playback_on_control(sample_rate, &mut pool).is_err()
            {
                // Warmup is optional. Never hand a partially staged pool to the device.
                drop(pool);
                return Self::with_period(worker_count, sample_rate, period, workgroup).ok();
            }
            // Keep the worker threads warm, but let the real tracks establish
            // their own costs and scheduling plan from the first callback.
            pool.lpt_wave_count = 0;
            pool.owner_ewma_ns.fill(0);
            pool.lpt_plan_dirty = true;
            pool
        };
        Some(pool)
    }

    /// Configured sample rate used for real-time deadline period estimation.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) fn begin_callback_timing(&mut self, clock: Option<CallbackClock>) {
        self.shared.longest_pause_ns.store(0, Relaxed);
        self.timing = clock.map(|clock| {
            (
                clock,
                WorkerTiming {
                    parallel_waves: 0,
                    inline_waves: 0,
                    join_ns: clock.is_available().then_some(0),
                    worker_paused_ns: None,
                },
            )
        });
    }

    pub(crate) fn callback_timing(&self) -> Option<WorkerTiming> {
        self.timing.map(|(_, timing)| WorkerTiming {
            worker_paused_ns: cfg!(all(target_os = "macos", target_arch = "aarch64"))
                .then(|| self.shared.longest_pause_ns.load(Acquire)),
            ..timing
        })
    }

    fn execute_inline(&mut self) {
        if let Some((_, timing)) = &mut self.timing {
            timing.inline_waves = timing.inline_waves.saturating_add(1);
        }
        let clock = &self.clocks[self.active_clock];
        if let Some(uniform) = clock.uniform_clock() {
            for slot in self.slots[..self.staged].iter_mut().flatten() {
                slot.run_uniform(&uniform);
            }
        } else {
            for slot in self.slots[..self.staged].iter_mut().flatten() {
                slot.run(clock);
            }
        }
    }
}

impl Drop for AudioWorkerPool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, SeqCst);
        self.shared.wave_epoch.fetch_add(1, SeqCst);
        for worker in &self.workers {
            worker.wakeup.signal();
        }
        for worker in &mut self.workers {
            if let Some(handle) = worker.handle.take() {
                let _ = handle.join();
            }
        }
    }
}
