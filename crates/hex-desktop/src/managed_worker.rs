//! Shared bounded-timeout shutdown lifecycle for desktop-owned control workers.

use std::{
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) const DEFAULT_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

struct ExitSignal(Arc<(Mutex<bool>, Condvar)>);

impl Drop for ExitSignal {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.0;
        let mut finished = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        *finished = true;
        condvar.notify_all();
    }
}

/// Owned handle for a desktop control worker thread with wake-on-shutdown
/// and a bounded join timeout so process exit never hangs.
pub(super) struct ManagedWorker {
    stop: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    wake: Option<Box<dyn FnOnce() + Send>>,
    thread: Option<JoinHandle<()>>,
    join_timeout: Duration,
}

impl ManagedWorker {
    pub(super) fn spawn(
        name: &str,
        wake: impl FnOnce() + Send + 'static,
        body: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn_with_timeout(name, DEFAULT_JOIN_TIMEOUT, wake, body)
    }

    pub(super) fn spawn_with_timeout(
        name: &str,
        join_timeout: Duration,
        wake: impl FnOnce() + Send + 'static,
        body: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker_done = Arc::clone(&done);
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _exit = ExitSignal(worker_done);
                body(worker_stop);
            })?;
        Ok(Self {
            stop,
            done,
            wake: Some(Box::new(wake)),
            thread: Some(thread),
            join_timeout,
        })
    }

    /// Request shutdown, wake the blocked worker, and wait up to `join_timeout`
    /// for it to exit. Returns `true` when the thread has been joined (or was
    /// already joined).
    pub(super) fn shutdown(&mut self) -> bool {
        let Some(thread) = self.thread.take() else {
            return true;
        };
        self.stop.store(true, Ordering::Release);
        if let Some(wake) = self.wake.take() {
            wake();
        }
        let (lock, condvar) = &*self.done;
        let deadline = Instant::now() + self.join_timeout;
        let mut finished = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        while !*finished {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let (guard, result) = condvar
                .wait_timeout(finished, remaining)
                .unwrap_or_else(|poison| poison.into_inner());
            finished = guard;
            if result.timed_out() {
                break;
            }
        }
        let exited = *finished;
        drop(finished);
        if exited {
            let _ = thread.join();
            true
        } else {
            // Bounded wait expired; leave the thread detached rather than hanging process exit.
            false
        }
    }
}

impl Drop for ManagedWorker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
