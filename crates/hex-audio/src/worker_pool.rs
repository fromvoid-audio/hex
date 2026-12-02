//! Bounded lock-free real-time worker pool implementing `hex_engine::WaveExecutor`.
//!
//! Spawns a bounded set of persistent worker threads on the control thread with
//! preallocated lock-free `ArrayQueue` work-stealing queues, per-worker SPSC
//! wave-framing channels, preallocated `WaveTaskSlot` buffers, and a single
//! shared read-only `Arc<WaveClockWindow>` whose strong count returns to 1 after
//! every wave (zero callback allocations, zero callback drops, zero mutexes).
//!
//! Workers spin for at most `HOT_SPIN_WINDOW` (`<= 150 us`) after completing a
//! wave and then park on an OS semaphore (`CoreAudioWorkerSemaphore` on macOS)
//! so cold-idle wakeups complete in microseconds without violating Mach RT
//! computation budgets. On macOS, active workers non-fatally borrow CoreAudio
//! Mach time-constraint scheduling via `cpal::platform::CoreAudioWorkerTimeConstraint`,
//! releasing it during sustained idle and re-entering off the synchronous
//! `BeginWave` critical path after completing a wave.

use crossbeam_queue::ArrayQueue;
use hex_engine::{
    Frame, Invalid,
    wave_executor::{
        MAX_WAVE_TASKS, PARALLEL_WAVE_MIN_TASKS, WaveClockWindow, WaveExecutor, WaveStageArrival,
        WaveTaskSlot,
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

/// Bounded micro-spin duration (`<= 150 us`) workers stay hot after completing a
/// wave before parking on the OS semaphore, keeping CPU use well within the 2 ms
/// Mach RT computation quantum.
const HOT_SPIN_WINDOW: Duration = Duration::from_micros(100);

/// Sustained idle duration before releasing Mach real-time time-constraint
/// scheduling, avoiding per-wave `thread_policy_set` syscalls on hot wakeups.
const DEADLINE_HOLD_WINDOW: Duration = Duration::from_millis(500);

/// Upper bound the audio callback will spin waiting on a dispatched worker before
/// declaring the pool degraded and recovering without deadlocking the device thread.
const DEFAULT_STALL_BUDGET: Duration = Duration::from_millis(50);

/// Per-worker SPSC wave-framing capacity (1 `BeginWave` / `WaveDone` per wave).
const WORKER_CONTROL_CAPACITY: usize = 4;

mod executor;
mod sync;
#[cfg(test)]
mod tests;
mod worker;

use sync::{
    ExitFlagGuard, WorkerDeadline, WorkerEndpoint, WorkerReply, WorkerRequest, WorkerShared,
    WorkerWakeup,
};
use worker::worker_loop;

/// Bounded lock-free real-time worker pool for topological wave DSP execution.
///
/// Construct and drop on the control thread; audio callbacks invoke only the
/// allocation-free `WaveExecutor` trait methods.
pub struct AudioWorkerPool {
    shared: Arc<WorkerShared>,
    workers: Vec<WorkerEndpoint>,
    clock: Arc<WaveClockWindow>,
    slots: Vec<Option<Box<WaveTaskSlot>>>,
    slot_owners: [usize; MAX_WAVE_TASKS],
    staged: usize,
    sample_rate: u32,
    stall_budget: Duration,
    #[cfg(test)]
    waves_executed: usize,
}

impl AudioWorkerPool {
    /// Spawn a bounded worker pool on control with `worker_count` background threads
    /// (clamped to `0..=MAX_WORKERS`). `worker_count == 0` runs serially inline.
    pub fn new(worker_count: usize, sample_rate: u32) -> Result<Self, Invalid> {
        let clamped_workers = worker_count.min(MAX_WORKERS);
        let shared = Arc::new(WorkerShared {
            ready_queue: ArrayQueue::new(MAX_WAVE_TASKS),
            done_queue: ArrayQueue::new(MAX_WAVE_TASKS),
            wave_epoch: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            worker_exited: AtomicBool::new(false),
            #[cfg(test)]
            worker_tasks_executed: AtomicU64::new(0),
        });
        let mut workers: Vec<WorkerEndpoint> = Vec::with_capacity(clamped_workers);
        for index in 0..clamped_workers {
            let (req_tx, req_rx) = RingBuffer::new(WORKER_CONTROL_CAPACITY);
            let (rep_tx, rep_rx) = RingBuffer::new(WORKER_CONTROL_CAPACITY);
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
            let builder = thread::Builder::new().name(format!("hex-dsp-wave-{index}"));
            let handle = builder
                .spawn(move || {
                    worker_loop(
                        worker_shared,
                        worker_parked,
                        worker_wakeup,
                        worker_exit_flag,
                        req_rx,
                        rep_tx,
                        sample_rate,
                    )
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
                parked,
                wakeup,
                exited,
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
            clock: Arc::new(WaveClockWindow::default()),
            slots,
            slot_owners: [0; MAX_WAVE_TASKS],
            staged: 0,
            sample_rate,
            stall_budget: DEFAULT_STALL_BUDGET,
            #[cfg(test)]
            waves_executed: 0,
        })
    }

    #[cfg(test)]
    pub(crate) fn waves_executed(&self) -> usize {
        self.waves_executed
    }

    /// Spawn a pool sized for the current machine (`available_parallelism - 1`, capped
    /// at `MAX_WORKERS`). Returns `None` on single-core machines or if spawning fails,
    /// allowing graceful single-thread fallback.
    pub fn for_hardware(sample_rate: u32) -> Option<Self> {
        let cores = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let worker_count = cores.saturating_sub(1).min(MAX_WORKERS);
        if worker_count == 0 {
            return None;
        }
        Self::new(worker_count, sample_rate).ok()
    }

    /// Configured sample rate used for real-time deadline period estimation.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn execute_inline(&mut self) {
        let clock = &*self.clock;
        for slot in self.slots[..self.staged].iter_mut().flatten() {
            slot.run(clock);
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
