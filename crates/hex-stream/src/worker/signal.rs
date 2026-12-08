//! Control-to-worker wakeup signaling, adaptive idle backoff, and worker queue ownership.
use crate::{
    endpoint::{PageBuffer, PageRequest},
    types::StreamFailure,
};
use rtrb::{Consumer, Producer};
use std::{
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Shared control-to-worker lifecycle and event-driven condvar wakeup gate.
/// Replaces flat 1 ms idle polling while preserving zero-lock, zero-syscall
/// real-time audio callbacks (only control calls `wake`, `set_idle_park`, or
/// `request_stop`).
pub(crate) struct WorkerSignal {
    pub(crate) catalog_checks: AtomicU64,
    stop: AtomicBool,
    idle_park: AtomicBool,
    wake_epoch: Mutex<u64>,
    wake_cv: Condvar,
}

impl WorkerSignal {
    pub(crate) fn new() -> Self {
        Self {
            catalog_checks: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            idle_park: AtomicBool::new(false),
            wake_epoch: Mutex::new(0),
            wake_cv: Condvar::new(),
        }
    }

    pub(crate) fn stop_flag(&self) -> &AtomicBool {
        &self.stop
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
    }

    pub(crate) fn set_idle_park(&self, idle: bool) {
        self.idle_park.store(idle, Ordering::Release);
        if !idle {
            self.wake();
        }
    }

    pub(crate) fn is_idle_parked(&self) -> bool {
        self.idle_park.load(Ordering::Acquire)
    }

    pub(crate) fn wake(&self) {
        let mut epoch = match self.wake_epoch.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *epoch = epoch.wrapping_add(1);
        self.wake_cv.notify_one();
    }

    pub(super) fn current_epoch(&self) -> u64 {
        let guard = match self.wake_epoch.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard
    }

    pub(super) fn wait_event(&self, seen_epoch: u64, timeout: Option<Duration>) -> u64 {
        let mut guard = match self.wake_epoch.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *guard != seen_epoch || self.is_stopped() {
            return *guard;
        }
        match timeout {
            Some(duration) => {
                let (next, _) = match self.wake_cv.wait_timeout(guard, duration) {
                    Ok(res) => res,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *next
            }
            None => {
                while *guard == seen_epoch && !self.is_stopped() && self.is_idle_parked() {
                    guard = match self.wake_cv.wait(guard) {
                        Ok(next) => next,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
                *guard
            }
        }
    }
}

/// Stack-only adaptive condvar wait for the stream I/O worker. Catches
/// multi-track request bursts via bounded yields, wakes promptly while active
/// or on any control `wake()` / `stop` signal, backs off exponentially when
/// idle (avoiding 1 kHz idle timer wakeups), and parks indefinitely on the
/// condvar when control marks playback stopped (`set_idle_park(true)`).
pub(super) struct IdleBackoff {
    last_activity: Instant,
    spins: u8,
    idle_step: u8,
}

impl IdleBackoff {
    const BURST_YIELDS: u8 = 8;
    const ACTIVE_WINDOW: Duration = Duration::from_millis(250);
    const ACTIVE_PARK: Duration = Duration::from_micros(150);
    const IDLE_SCHEDULE_MS: [u64; 6] = [1, 2, 4, 8, 16, 50];

    pub(super) fn new() -> Self {
        Self {
            last_activity: Instant::now(),
            spins: 0,
            idle_step: 0,
        }
    }

    pub(super) fn record_activity(&mut self) {
        self.last_activity = Instant::now();
        self.spins = 0;
        self.idle_step = 0;
    }

    pub(super) fn should_indefinitely_park(
        &self,
        signal: &WorkerSignal,
        allow_indefinite_park: bool,
        now: Instant,
    ) -> bool {
        allow_indefinite_park
            && signal.is_idle_parked()
            && now.saturating_duration_since(self.last_activity) >= Self::ACTIVE_WINDOW
    }

    pub(super) fn wait(
        &mut self,
        signal: &WorkerSignal,
        seen_epoch: u64,
        allow_indefinite_park: bool,
    ) -> u64 {
        if signal.is_stopped() {
            return seen_epoch;
        }
        let now = Instant::now();
        if self.should_indefinitely_park(signal, allow_indefinite_park, now) {
            self.spins = Self::BURST_YIELDS;
            let next_epoch = signal.wait_event(seen_epoch, None);
            if !signal.is_stopped() && (next_epoch != seen_epoch || !signal.is_idle_parked()) {
                self.record_activity();
            }
            return next_epoch;
        }
        if self.spins < Self::BURST_YIELDS {
            self.spins += 1;
            thread::yield_now();
            return seen_epoch;
        }
        let timeout = if now.saturating_duration_since(self.last_activity) < Self::ACTIVE_WINDOW {
            self.idle_step = 0;
            Self::ACTIVE_PARK
        } else {
            let idx = usize::from(self.idle_step).min(Self::IDLE_SCHEDULE_MS.len() - 1);
            self.idle_step = self
                .idle_step
                .saturating_add(1)
                .min((Self::IDLE_SCHEDULE_MS.len() - 1) as u8);
            Duration::from_millis(Self::IDLE_SCHEDULE_MS[idx])
        };
        let next_epoch = signal.wait_event(seen_epoch, Some(timeout));
        if !signal.is_stopped() && next_epoch != seen_epoch {
            self.record_activity();
        }
        next_epoch
    }
}

/// A child worker failure is a parent shutdown failure even if no PCM loan was
/// active; successful pool counts alone must not erase a failed join.
pub(crate) type WorkerExit = Result<Vec<Box<PageBuffer>>, crate::StreamRuntimeError>;

pub(crate) struct WorkerQueues {
    pub(crate) requests: Consumer<PageRequest>,
    pub(crate) ready: Producer<Box<PageBuffer>>,
    pub(crate) returns: Consumer<Box<PageBuffer>>,
    pub(crate) failures: Producer<StreamFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_park_waits_for_active_window_before_indefinite_sleep() {
        let signal = WorkerSignal::new();
        signal.set_idle_park(true);
        let mut backoff = IdleBackoff::new();
        let start = backoff.last_activity;

        // Immediately after activity (e.g. pause/stop fade still draining),
        // indefinite parking must NOT engage yet so in-flight requests drain.
        assert!(!backoff.should_indefinitely_park(&signal, true, start));
        assert!(!backoff.should_indefinitely_park(
            &signal,
            true,
            start + Duration::from_millis(10)
        ));

        let seen = signal.current_epoch();
        let before = Instant::now();
        let _ = backoff.wait(&signal, seen, true);
        assert!(
            before.elapsed() < Duration::from_millis(50),
            "active window must keep wait bounded even when idle_park is set"
        );

        // Once the active window has elapsed without new activity, 0 Hz park engages.
        let after_window = start + IdleBackoff::ACTIVE_WINDOW;
        assert!(backoff.should_indefinitely_park(&signal, true, after_window));
        assert!(!backoff.should_indefinitely_park(&signal, false, after_window));

        signal.set_idle_park(false);
        assert!(!backoff.should_indefinitely_park(&signal, true, after_window));
    }

    #[test]
    fn control_wake_refreshes_activity_after_idle_park_and_timed_backoff() {
        let stale = Instant::now()
            .checked_sub(IdleBackoff::ACTIVE_WINDOW + Duration::from_secs(1))
            .unwrap_or_else(Instant::now);

        // 1. Timed backoff wake: control wakes worker before first audio callback arrives.
        let signal = WorkerSignal::new();
        let mut backoff = IdleBackoff {
            last_activity: stale,
            spins: IdleBackoff::BURST_YIELDS,
            idle_step: (IdleBackoff::IDLE_SCHEDULE_MS.len() - 1) as u8,
        };
        let seen = signal.current_epoch();
        signal.wake();
        let next = backoff.wait(&signal, seen, false);
        assert_ne!(next, seen);
        assert_eq!(backoff.spins, 0);
        assert_eq!(backoff.idle_step, 0);
        assert!(backoff.last_activity.elapsed() < IdleBackoff::ACTIVE_WINDOW);

        // 2. Indefinite-park wake: wake while idle_park is still set must not re-park immediately.
        signal.set_idle_park(true);
        backoff.last_activity = stale;
        backoff.spins = IdleBackoff::BURST_YIELDS;
        backoff.idle_step = (IdleBackoff::IDLE_SCHEDULE_MS.len() - 1) as u8;
        let seen = signal.current_epoch();
        signal.wake();
        let next = backoff.wait(&signal, seen, true);
        assert_ne!(next, seen);
        assert_eq!(backoff.spins, 0);
        assert_eq!(backoff.idle_step, 0);
        assert!(
            !backoff.should_indefinitely_park(&signal, true, Instant::now()),
            "control wake must refresh active window so worker does not re-park immediately"
        );
    }
}
