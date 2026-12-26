//! Per-worker SPSC wave-framing channels, lock-free wakeups, cache-line-aligned
//! queues, and Mach RT deadline guards.
use super::*;
#[cfg(any(test, not(target_os = "macos")))]
use std::sync::OnceLock;

/// Clock specification passed from callback to worker in `WorkerRequest`.
///
/// Stores `WaveUniformClock` inline rather than boxing it so audio-callback
/// wave dispatch performs zero heap allocations and zero `Arc` traffic on
/// constant-tempo waves.
pub(super) struct WaveClockSpec {
    /// Constant-tempo contiguous frame window — zero `Arc::clone`/`Arc::drop` traffic.
    uniform: Option<WaveUniformClock>,
    /// General per-frame clock snapshot (tempo ramps or discontinuities).
    general: Option<Arc<WaveClockWindow>>,
}

impl WaveClockSpec {
    #[inline]
    pub(super) fn uniform(clock: WaveUniformClock) -> Self {
        Self {
            uniform: Some(clock),
            general: None,
        }
    }

    #[inline]
    pub(super) fn general(window: Arc<WaveClockWindow>) -> Self {
        Self {
            uniform: None,
            general: Some(window),
        }
    }

    #[inline]
    pub(super) fn as_uniform(&self) -> Option<&WaveUniformClock> {
        self.uniform.as_ref()
    }

    #[inline]
    pub(super) fn as_general(&self) -> Option<&Arc<WaveClockWindow>> {
        self.general.as_ref()
    }

    #[inline]
    pub(super) fn into_general(self) -> Option<Arc<WaveClockWindow>> {
        self.general
    }
}

pub(super) enum WorkerRequest {
    BeginWave {
        wave_epoch: u64,
        clock: WaveClockSpec,
        sample_timing: bool,
        watch_pauses: bool,
        worker_count: usize,
    },
}

pub(super) enum WorkerReply {
    WaveDone {
        /// Returns the borrowed `Arc<WaveClockWindow>` when the wave used
        /// `WaveClockSpec::General`, or `None` on uniform waves (8 bytes total).
        clock: Option<Arc<WaveClockWindow>>,
    },
}

/// Lock-free portable counting wakeup backed by `AtomicU64` + `thread::Thread::unpark`.
///
/// Acquires zero `Mutex` locks and performs zero heap allocations on `signal()`.
/// Compiled on all platforms so unit tests exercise it even on macOS.
#[cfg(any(test, not(target_os = "macos")))]
pub(super) struct PortableWakeup {
    tokens: AtomicU64,
    waiter: OnceLock<thread::Thread>,
}

#[cfg(any(test, not(target_os = "macos")))]
impl PortableWakeup {
    pub(super) fn new() -> Self {
        Self {
            tokens: AtomicU64::new(0),
            waiter: OnceLock::new(),
        }
    }

    pub(super) fn register_current_thread(&self) {
        let _ = self.waiter.set(thread::current());
    }

    #[inline]
    fn try_acquire(&self) -> bool {
        self.tokens
            .fetch_update(Acquire, Relaxed, |v| v.checked_sub(1))
            .is_ok()
    }

    #[inline]
    pub(super) fn signal(&self) {
        self.tokens.fetch_add(1, Release);
        if let Some(thread) = self.waiter.get() {
            thread.unpark();
        }
    }

    pub(super) fn wait(&self) {
        let _ = self.waiter.get_or_init(thread::current);
        loop {
            if self.try_acquire() {
                return;
            }
            thread::park();
        }
    }

    pub(super) fn wait_timeout(&self, timeout: Duration) -> bool {
        let _ = self.waiter.get_or_init(thread::current);
        if self.try_acquire() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return self.try_acquire();
            }
            thread::park_timeout(deadline.saturating_duration_since(now));
            if self.try_acquire() {
                return true;
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) struct WorkerWakeup {
    sem: cpal::platform::CoreAudioWorkerSemaphore,
}

#[cfg(target_os = "macos")]
impl WorkerWakeup {
    pub(super) fn new() -> Result<Self, Invalid> {
        let sem = cpal::platform::CoreAudioWorkerSemaphore::new()
            .map_err(|_| Invalid("could not create CoreAudio worker semaphore"))?;
        Ok(Self { sem })
    }

    #[inline]
    pub(super) fn register_current_thread(&self) {}

    #[inline]
    pub(super) fn signal(&self) {
        self.sem.signal();
    }

    #[inline]
    pub(super) fn wait(&self) {
        self.sem.wait();
    }

    #[inline]
    pub(super) fn wait_timeout(&self, timeout: Duration) -> bool {
        self.sem.wait_timeout(timeout)
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) struct WorkerWakeup {
    inner: PortableWakeup,
}

#[cfg(not(target_os = "macos"))]
impl WorkerWakeup {
    pub(super) fn new() -> Result<Self, Invalid> {
        Ok(Self {
            inner: PortableWakeup::new(),
        })
    }

    #[inline]
    pub(super) fn register_current_thread(&self) {
        self.inner.register_current_thread();
    }

    #[inline]
    pub(super) fn signal(&self) {
        self.inner.signal();
    }

    #[inline]
    pub(super) fn wait(&self) {
        self.inner.wait();
    }

    #[inline]
    pub(super) fn wait_timeout(&self, timeout: Duration) -> bool {
        self.inner.wait_timeout(timeout)
    }
}

/// Cache-line-aligned per-worker lock-free ready queue so LPT-pinned track tasks
/// stay core-local without cross-worker contention while remaining stealable.
#[repr(align(128))]
pub(super) struct WorkerQueue {
    pub(super) ready: ArrayQueue<(usize, Box<WaveTaskSlot>)>,
}

impl WorkerQueue {
    pub(super) fn new() -> Self {
        Self {
            ready: ArrayQueue::new(MAX_WAVE_TASKS),
        }
    }
}

pub(super) struct WorkerEndpoint {
    pub(super) tx: Producer<WorkerRequest>,
    pub(super) rx: Consumer<WorkerReply>,
    pub(super) done_rx: Consumer<(usize, Box<WaveTaskSlot>, u32)>,
    pub(super) parked: Arc<AtomicBool>,
    pub(super) wakeup: Arc<WorkerWakeup>,
    pub(super) exited: Arc<AtomicBool>,
    pub(super) outstanding_waves: usize,
    pub(super) handle: Option<JoinHandle<()>>,
}

pub(super) struct WorkerShared {
    pub(super) worker_queues: Box<[WorkerQueue]>,
    pub(super) wave_epoch: AtomicU64,
    pub(super) abort_wave_epoch: AtomicU64,
    pub(super) shutdown: AtomicBool,
    pub(super) worker_exited: AtomicBool,
    /// Longest time a worker held a task without running since the last reset.
    pub(super) longest_pause_ns: AtomicU64,
    #[cfg(test)]
    pub(super) worker_tasks_executed: AtomicU64,
    #[cfg(test)]
    pub(super) hold_one_task: AtomicBool,
    #[cfg(test)]
    pub(super) task_held: AtomicBool,
}

/// Guard ensuring both per-worker and pool-wide exit flags are raised if a worker
/// thread ever terminates early so the callback wait loop can never deadlock.
pub(super) struct ExitFlagGuard<'a> {
    pub(super) pool_flag: &'a AtomicBool,
    pub(super) worker_flag: &'a AtomicBool,
    pub(super) clean: bool,
}

impl Drop for ExitFlagGuard<'_> {
    fn drop(&mut self) {
        if !self.clean {
            self.worker_flag.store(true, Release);
            self.pool_flag.store(true, Release);
        }
    }
}

/// Scheduling group of the output device's callback thread. Workers join it
/// so macOS schedules them together with the callback that waits for them.
#[cfg(target_os = "macos")]
pub(crate) type DeviceWorkgroup = cpal::platform::CoreAudioWorkerWorkgroup;
#[cfg(not(target_os = "macos"))]
pub(crate) type DeviceWorkgroup = std::convert::Infallible;

/// The device's workgroup, if the platform and device have one.
#[cfg(target_os = "macos")]
pub(crate) fn device_workgroup_on_control(device: &cpal::Device) -> Option<DeviceWorkgroup> {
    let cpal::platform::DeviceInner::CoreAudio(device) = device.as_inner();
    device.worker_workgroup().ok()
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn device_workgroup_on_control(_device: &cpal::Device) -> Option<DeviceWorkgroup> {
    None
}

#[cfg(target_os = "macos")]
pub(super) struct WorkerDeadline {
    // Declared first: a thread leaves the group before it leaves real time.
    membership: Option<cpal::platform::CoreAudioWorkerWorkgroupMembership>,
    policy: Option<cpal::platform::CoreAudioWorkerTimeConstraint>,
    active: bool,
    refused: bool,
}

#[cfg(target_os = "macos")]
impl WorkerDeadline {
    pub(super) fn for_current_thread(period: Duration, group: Option<DeviceWorkgroup>) -> Self {
        let constraint = period.mul_f64(0.8).min(Duration::from_millis(4));
        let computation = period
            .mul_f64(0.4)
            .min(Duration::from_millis(2))
            .min(constraint / 2);
        let policy = cpal::platform::CoreAudioWorkerTimeConstraint::for_current_thread(
            period,
            computation,
            constraint,
        )
        .ok();
        Self {
            membership: group
                .map(cpal::platform::CoreAudioWorkerWorkgroupMembership::for_current_thread),
            policy,
            active: false,
            refused: false,
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    pub(super) fn enter(&mut self) {
        if !self.active
            && !self.refused
            && let Some(policy) = self.policy.as_mut()
        {
            if policy.enter().is_ok() {
                self.active = true;
                // A removed device cancels its group. The deadline still holds.
                if let Some(membership) = &mut self.membership {
                    let _ = membership.join();
                }
            } else {
                self.refused = true;
            }
        }
    }

    pub(super) fn leave(&mut self) {
        if self.active
            && let Some(policy) = self.policy.as_mut()
        {
            self.active = false;
            if let Some(membership) = &mut self.membership {
                membership.leave();
            }
            if policy.leave().is_err() {
                self.refused = true;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) struct WorkerDeadline {
    active: bool,
}

#[cfg(not(target_os = "macos"))]
impl WorkerDeadline {
    pub(super) fn for_current_thread(_period: Duration, _group: Option<DeviceWorkgroup>) -> Self {
        Self { active: false }
    }
    pub(super) fn is_active(&self) -> bool {
        self.active
    }
    pub(super) fn enter(&mut self) {
        self.active = true;
    }
    pub(super) fn leave(&mut self) {
        self.active = false;
    }
}
