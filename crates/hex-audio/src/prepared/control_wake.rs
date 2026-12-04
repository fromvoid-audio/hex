//! Lightweight condvar wakeup primitive for control-side audio waits.
//!
//! Strictly off the realtime audio callback: callbacks never lock or signal
//! this primitive. Control workers and publication polls use it to wake
//! promptly on control-side state transitions rather than busy-sleeping.
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

#[derive(Default)]
pub struct ControlWakeSignal {
    state: Mutex<u64>,
    cvar: Condvar,
}

impl ControlWakeSignal {
    /// Pre-initialize the underlying OS mutex/condvar during construction so
    /// later control-side probes never observe lazy first-lock allocation.
    pub(crate) fn prewarm(&self) {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        drop(guard);
        self.cvar.notify_all();
    }

    /// Capture the current notification sequence before checking a condition.
    pub fn snapshot(&self) -> u64 {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wake all control-side waiters observing a sequence prior to this signal.
    pub fn notify(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = guard.wrapping_add(1);
        self.cvar.notify_all();
    }

    /// Wait up to `timeout` for a notification after `seen`.
    /// Returns immediately if a notification already occurred since `seen`.
    pub fn wait_since(&self, seen: u64, timeout: Duration) {
        if timeout.is_zero() {
            return;
        }
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *guard == seen {
            let _ = self
                .cvar
                .wait_timeout_while(guard, timeout, |seq| *seq == seen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn control_wake_signal_wakes_immediately_before_or_during_wait() {
        let signal = Arc::new(ControlWakeSignal::default());
        signal.prewarm();

        let seq = signal.snapshot();
        signal.notify();
        let t0 = Instant::now();
        signal.wait_since(seq, Duration::from_secs(2));
        assert!(t0.elapsed() < Duration::from_millis(50));

        let seq = signal.snapshot();
        let notifier = Arc::clone(&signal);
        let handle = std::thread::spawn(move || {
            notifier.notify();
        });
        let t1 = Instant::now();
        signal.wait_since(seq, Duration::from_secs(2));
        assert!(t1.elapsed() < Duration::from_millis(200));
        handle.join().unwrap();
    }

    #[test]
    fn control_wake_signal_recovers_after_mutex_poison() {
        let signal = Arc::new(ControlWakeSignal::default());
        signal.notify();
        let before = signal.snapshot();

        let poisoner = Arc::clone(&signal);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.state.lock().unwrap();
            panic!("intentional poison for ControlWakeSignal recovery test");
        })
        .join();
        assert!(signal.state.is_poisoned());

        assert_eq!(signal.snapshot(), before);
        signal.notify();
        assert_eq!(signal.snapshot(), before.wrapping_add(1));
    }
}
