//! Shared control-side queue, wake and join operations.
/// Retry pushing one pending control command into a bounded SPSC producer.
/// Returns `true` if no command was pending or the push succeeded.
pub(crate) fn retry_pending_push<T: Copy>(
    pending: &mut Option<T>,
    producer: &mut rtrb::Producer<T>,
) -> bool {
    let Some(command) = *pending else {
        return true;
    };
    match producer.push(command) {
        Ok(()) => {
            *pending = None;
            true
        }
        Err(_) => false,
    }
}

/// Control/worker-side generation condvar for event-driven wakeups without
/// `thread::sleep`. Never lock or signal from a real-time audio callback.
pub(crate) struct WakeSignal {
    generation: std::sync::Mutex<u64>,
    changed: std::sync::Condvar,
}

impl WakeSignal {
    pub(crate) const fn new() -> Self {
        Self {
            generation: std::sync::Mutex::new(0),
            changed: std::sync::Condvar::new(),
        }
    }

    pub(crate) fn snapshot(&self) -> u64 {
        *self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn notify(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    /// Block up to `timeout` while the generation still matches `seen`.
    /// Returns immediately if `notify()` already advanced the generation.
    pub(crate) fn wait_since(&self, seen: u64, timeout: std::time::Duration) -> u64 {
        if timeout.is_zero() {
            return self.snapshot();
        }
        let guard = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard != seen {
            return *guard;
        }
        let (guard, _) = self
            .changed
            .wait_timeout(guard, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

impl Default for WakeSignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Reap a completed worker on control. A result can arrive before thread
/// teardown, so only the handle establishes completion. Keep it on timeout
/// for a later retry. A consumed, panicked worker reports failure.
pub(crate) fn join_bounded(
    handle: &mut Option<std::thread::JoinHandle<()>>,
    timeout: std::time::Duration,
) -> bool {
    let Some(thread) = handle.as_ref() else {
        return true;
    };
    let start = std::time::Instant::now();
    while !thread.is_finished() {
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(1)));
    }
    handle.take().is_some_and(|thread| thread.join().is_ok())
}

#[cfg(test)]
mod tests {
    use super::join_bounded;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn early_signal_does_not_consume_a_live_worker() {
        let (ready, result) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut handle = Some(thread::spawn(move || {
            ready.send(()).unwrap();
            // Bound the old blocking join even if the regression returns.
            let _ = wait.recv_timeout(Duration::from_millis(250));
        }));
        result.recv().unwrap();
        assert!(!join_bounded(&mut handle, Duration::ZERO));
        assert!(!join_bounded(&mut handle, Duration::from_millis(5)));
        assert!(handle.is_some());
        release.send(()).unwrap();
        assert!(join_bounded(&mut handle, Duration::from_millis(500)));
        assert!(handle.is_none());
    }

    #[test]
    fn panicked_worker_is_not_a_clean_shutdown() {
        let mut handle = Some(thread::spawn(|| panic!("worker failed")));
        assert!(!join_bounded(&mut handle, Duration::from_millis(500)));
        assert!(handle.is_none());
    }
}
