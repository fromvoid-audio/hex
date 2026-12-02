//! Per-worker SPSC wave-framing channels, OS semaphore wakeups, and Mach RT deadline guards.
use super::*;

pub(super) enum WorkerRequest {
    BeginWave(Arc<WaveClockWindow>),
}

pub(super) enum WorkerReply {
    WaveDone(Arc<WaveClockWindow>),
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
    state: std::sync::Mutex<u64>,
    cvar: std::sync::Condvar,
}

#[cfg(not(target_os = "macos"))]
impl WorkerWakeup {
    pub(super) fn new() -> Result<Self, Invalid> {
        Ok(Self {
            state: std::sync::Mutex::new(0),
            cvar: std::sync::Condvar::new(),
        })
    }

    #[inline]
    pub(super) fn signal(&self) {
        if let Ok(mut tokens) = self.state.lock() {
            *tokens = tokens.saturating_add(1);
            self.cvar.notify_one();
        }
    }

    pub(super) fn wait(&self) {
        if let Ok(mut tokens) = self.state.lock() {
            while *tokens == 0 {
                match self.cvar.wait(tokens) {
                    Ok(guard) => tokens = guard,
                    Err(_) => return,
                }
            }
            *tokens -= 1;
        }
    }

    pub(super) fn wait_timeout(&self, timeout: Duration) -> bool {
        if let Ok(mut tokens) = self.state.lock() {
            if *tokens > 0 {
                *tokens -= 1;
                return true;
            }
            if let Ok((mut guard, _)) = self.cvar.wait_timeout(tokens, timeout) {
                if *guard > 0 {
                    *guard -= 1;
                    return true;
                }
            }
        }
        false
    }
}

pub(super) struct WorkerEndpoint {
    pub(super) tx: Producer<WorkerRequest>,
    pub(super) rx: Consumer<WorkerReply>,
    pub(super) parked: Arc<AtomicBool>,
    pub(super) wakeup: Arc<WorkerWakeup>,
    pub(super) exited: Arc<AtomicBool>,
    pub(super) handle: Option<JoinHandle<()>>,
}

pub(super) struct WorkerShared {
    pub(super) ready_queue: ArrayQueue<(usize, Box<WaveTaskSlot>)>,
    pub(super) done_queue: ArrayQueue<(usize, Box<WaveTaskSlot>)>,
    pub(super) wave_epoch: AtomicU64,
    pub(super) shutdown: AtomicBool,
    pub(super) worker_exited: AtomicBool,
    #[cfg(test)]
    pub(super) worker_tasks_executed: AtomicU64,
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

#[cfg(target_os = "macos")]
pub(super) struct WorkerDeadline {
    policy: Option<cpal::platform::CoreAudioWorkerTimeConstraint>,
    active: bool,
    refused: bool,
}

#[cfg(target_os = "macos")]
impl WorkerDeadline {
    pub(super) fn for_current_thread(sample_rate: u32) -> Self {
        let rate = sample_rate.clamp(8_000, 192_000) as f64;
        let period = Duration::from_secs_f64(256.0 / rate);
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
    pub(super) fn for_current_thread(_sample_rate: u32) -> Self {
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
