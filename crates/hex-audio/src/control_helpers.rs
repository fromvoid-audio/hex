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

/// Wait up to `timeout` for a worker thread signaling `exited` to finish, then join it.
pub(crate) fn join_bounded(
    handle: &mut Option<std::thread::JoinHandle<()>>,
    exited: &(std::sync::Mutex<bool>, std::sync::Condvar),
    timeout: std::time::Duration,
) -> bool {
    let Some(thread) = handle.as_ref() else {
        return true;
    };
    let deadline = std::time::Instant::now().checked_add(timeout);
    while !thread.is_finished() {
        let (lock, cvar) = exited;
        let Ok(done) = lock.lock() else {
            break;
        };
        if *done || thread.is_finished() {
            break;
        }
        let Some(remaining) =
            deadline.and_then(|d| d.checked_duration_since(std::time::Instant::now()))
        else {
            return false;
        };
        let _ = cvar.wait_timeout(done, remaining.min(std::time::Duration::from_millis(20)));
    }
    if let Some(thread) = handle.take() {
        let _ = thread.join();
    }
    true
}
