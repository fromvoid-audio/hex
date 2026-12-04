//! Shared lock-free thread wake primitive for MIDI input pump and output worker threads.
//!
//! Uses `SeqCst` around the `parked` flag so Store-Load reordering on weakly
//! ordered architectures (such as ARM64) cannot lose a wakeup between a
//! notifier's state update and the worker's pre-park check.

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::thread::Thread;

/// Lock-free wake primitive shared between control/notification threads and one
/// parkable MIDI worker thread.
pub(crate) struct WorkerWake {
    parked: AtomicBool,
    thread: OnceLock<Thread>,
}

impl WorkerWake {
    pub(crate) fn new() -> Self {
        Self {
            parked: AtomicBool::new(false),
            thread: OnceLock::new(),
        }
    }

    pub(crate) fn register_current(&self) {
        let _ = self.thread.set(std::thread::current());
    }

    pub(crate) fn set_parked(&self, parked: bool) {
        self.parked.store(parked, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn is_parked(&self) -> bool {
        self.parked.load(Ordering::SeqCst)
    }

    pub(crate) fn unpark_if_parked(&self) {
        if self.parked.swap(false, Ordering::SeqCst)
            && let Some(thread) = self.thread.get()
        {
            thread.unpark();
        }
    }

    pub(crate) fn force_unpark(&self) {
        self.parked.store(false, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }
}
