//! Lifecycle-side shutdown and join owner for the background spectrum worker.

use super::{NativeSpectrumIdentity, SpectrumWorkerError};
use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// Control/worker-only stop and activity signal that wakes the spectrum worker
/// immediately on shutdown, drop, or target activation, and parks at 0 Hz when
/// no spectrum targets are active. Never accessed by the real-time audio callback.
pub(super) struct StopSignal {
    stopped: AtomicBool,
    active: AtomicBool,
    lock: Mutex<()>,
    changed: Condvar,
}

impl StopSignal {
    pub(super) fn new(stopped: bool) -> Self {
        Self {
            stopped: AtomicBool::new(stopped),
            active: AtomicBool::new(true),
            lock: Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn set_active(&self, active: bool) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = self.active.swap(active, Ordering::AcqRel);
        if active && !prev {
            self.changed.notify_all();
        }
    }

    pub(super) fn request_stop(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.stopped.store(true, Ordering::Release);
        self.changed.notify_all();
    }

    pub(super) fn wait_while_inactive(&self) {
        if self.is_stopped() || self.is_active() {
            return;
        }
        let mut guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !self.stopped.load(Ordering::Acquire) && !self.active.load(Ordering::Acquire) {
            guard = self
                .changed
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn wait_timeout(&self, timeout: Duration) {
        if self.is_stopped() || timeout.is_zero() {
            return;
        }
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let _ = self.changed.wait_timeout(guard, timeout);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReaperPhase {
    Ready,
    Pending,
    Complete,
    Failed,
}

/// Lifecycle-side worker shutdown owner. The stream owner must first pause and
/// drop the stream, which destroys its callback-held producer, then join here.
pub struct SpectrumReaper {
    pub(super) stop: Arc<StopSignal>,
    pub(super) join: Option<JoinHandle<()>>,
    pub(super) native: Option<NativeSpectrumIdentity>,
    pub(super) phase: ReaperPhase,
    pub(super) first_panic: Option<Box<dyn std::any::Any + Send>>,
}

impl SpectrumReaper {
    /// Request exit without joining. Safe to use while retaining a quarantined
    /// stream and callback; all destruction still waits for successful pause.
    pub fn request_stop(&self) {
        self.stop.request_stop();
    }

    /// Stop and join after the callback producer has been destroyed by stream
    /// disposal. The worker consumer and queue allocation are reclaimed here.
    pub fn shutdown_and_join(mut self) -> Result<(), SpectrumWorkerError> {
        self.advance_shutdown_on_control()
    }

    /// Persistent lifecycle seam. No owner take before Pending, no ordinary
    /// mutex is held, and a worker panic keeps its exact first payload here.
    pub(crate) fn advance_shutdown_on_control(&mut self) -> Result<(), SpectrumWorkerError> {
        self.request_stop();
        match self.phase {
            ReaperPhase::Complete => return Ok(()),
            ReaperPhase::Pending | ReaperPhase::Failed => {
                return Err(SpectrumWorkerError::ThreadPanicked);
            }
            ReaperPhase::Ready => {}
        }
        self.phase = ReaperPhase::Pending;
        let Some(join) = self.join.take() else {
            return Err(SpectrumWorkerError::ThreadPanicked);
        };
        match join.join() {
            Ok(()) => {
                self.phase = ReaperPhase::Complete;
                Ok(())
            }
            Err(payload) => {
                self.first_panic = Some(payload);
                self.phase = ReaperPhase::Failed;
                Err(SpectrumWorkerError::ThreadPanicked)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn failed_for_test() -> Self {
        Self {
            stop: Arc::new(StopSignal::new(true)),
            join: None,
            native: None,
            phase: ReaperPhase::Failed,
            first_panic: None,
        }
    }
}

impl Drop for SpectrumReaper {
    fn drop(&mut self) {
        // Dropping the control handle requests worker exit but never joins it.
        // Owners needing lifecycle confirmation must call shutdown_and_join.
        self.stop.request_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_set_active_never_diverges_or_wedges_wait_while_inactive() {
        let signal = Arc::new(StopSignal::new(false));
        let waiter_signal = Arc::clone(&signal);
        let waiter = std::thread::spawn(move || {
            while !waiter_signal.is_stopped() {
                waiter_signal.wait_while_inactive();
                std::thread::yield_now();
            }
        });
        let toggle_a = Arc::clone(&signal);
        let toggle_b = Arc::clone(&signal);
        let a = std::thread::spawn(move || {
            for _ in 0..2_000 {
                toggle_a.set_active(false);
                toggle_a.set_active(true);
            }
        });
        let b = std::thread::spawn(move || {
            for _ in 0..2_000 {
                toggle_b.set_active(true);
                toggle_b.set_active(false);
            }
        });
        a.join().unwrap();
        b.join().unwrap();
        signal.set_active(true);
        assert!(signal.is_active());
        signal.wait_while_inactive();
        signal.request_stop();
        waiter.join().unwrap();
    }
}
