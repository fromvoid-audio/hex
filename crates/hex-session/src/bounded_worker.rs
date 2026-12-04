//! Bounded single-thread background worker with deterministic shutdown custody.
//!
//! Callers submit finite jobs into a bounded synchronous FIFO without blocking
//! and drain replies non-blockingly on control. Explicit [`BoundedWorker::shutdown`]
//! disconnects both queues and joins the OS thread within a caller-provided bound.
//! Dropping a worker without calling `shutdown` disconnects the channels immediately
//! so the worker wakes and exits promptly without stalling a UI thread, and joins
//! opportunistically if the thread has already finished.

use std::{
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Single-thread bounded-queue worker owned by `hex-session` on behalf of
/// control-side background analysis tasks (for example, waveform overrange queries).
pub struct BoundedWorker<Job, Reply> {
    sender: Option<SyncSender<Job>>,
    replies: Option<Receiver<Reply>>,
    handle: Option<JoinHandle<()>>,
    exited: Arc<AtomicBool>,
    exit_signal: Arc<(Mutex<bool>, Condvar)>,
}

impl<Job, Reply> BoundedWorker<Job, Reply>
where
    Job: Send + 'static,
    Reply: Send + 'static,
{
    /// Spawn a named background worker thread processing `Job -> Option<Reply>`.
    /// Returning `None` from `process` skips publishing a reply (for example, when
    /// a job was cancelled mid-flight).
    pub fn spawn<F>(name: &str, capacity: usize, mut process: F) -> io::Result<Self>
    where
        F: FnMut(Job) -> Option<Reply> + Send + 'static,
    {
        let (sender, jobs) = mpsc::sync_channel::<Job>(capacity);
        let (reply_tx, replies) = mpsc::sync_channel::<Reply>(capacity);
        let exited = Arc::new(AtomicBool::new(false));
        let exit_signal = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_exited = Arc::clone(&exited);
        let thread_signal = Arc::clone(&exit_signal);
        let handle = thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(job) = jobs.recv() {
                if let Some(reply) = process(job) {
                    // Only this background thread may wait for a full reply queue.
                    // Dropping `replies` wakes it immediately during shutdown.
                    if reply_tx.send(reply).is_err() {
                        break;
                    }
                }
            }
            thread_exited.store(true, Ordering::Release);
            let (lock, cvar) = &*thread_signal;
            if let Ok(mut done) = lock.lock() {
                *done = true;
                cvar.notify_all();
            }
        })?;
        Ok(Self {
            sender: Some(sender),
            replies: Some(replies),
            handle: Some(handle),
            exited,
            exit_signal,
        })
    }
}

impl<Job, Reply> BoundedWorker<Job, Reply> {
    /// Construct a disconnected test worker backed by caller-owned channels
    /// without spawning an OS thread.
    pub fn from_channels(sender: SyncSender<Job>, replies: Receiver<Reply>) -> Self {
        Self {
            sender: Some(sender),
            replies: Some(replies),
            handle: None,
            exited: Arc::new(AtomicBool::new(false)),
            exit_signal: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    /// Non-blocking enqueue into the bounded job queue.
    pub fn try_send(&self, job: Job) -> Result<(), TrySendError<Job>> {
        match &self.sender {
            Some(sender) => sender.try_send(job),
            None => Err(TrySendError::Disconnected(job)),
        }
    }

    /// Non-blocking dequeue of one completed reply.
    pub fn try_recv(&self) -> Result<Reply, TryRecvError> {
        match &self.replies {
            Some(replies) => replies.try_recv(),
            None => Err(TryRecvError::Disconnected),
        }
    }

    /// Receive one reply with a bounded timeout (useful in deterministic tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Reply, mpsc::RecvTimeoutError> {
        match &self.replies {
            Some(replies) => replies.recv_timeout(timeout),
            None => Err(mpsc::RecvTimeoutError::Disconnected),
        }
    }

    /// Observer flag set to `true` immediately before the worker thread exits.
    pub fn exit_observer(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.exited)
    }

    /// Disconnect both channels and join the worker thread within `timeout`.
    /// Returns `true` when the worker has cleanly exited and joined (or had no thread).
    /// Idempotent: after a timeout, a later call can still join the thread.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.sender = None;
        self.replies = None;
        let Some(handle) = self.handle.as_ref() else {
            return true;
        };
        let deadline = Instant::now().checked_add(timeout);
        while !handle.is_finished() {
            let (lock, cvar) = &*self.exit_signal;
            let Ok(done) = lock.lock() else {
                break;
            };
            if *done || handle.is_finished() {
                break;
            }
            let Some(remaining) = deadline.and_then(|d| d.checked_duration_since(Instant::now()))
            else {
                return false;
            };
            let _ = cvar.wait_timeout(done, remaining.min(Duration::from_millis(2)));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        true
    }
}

impl<Job, Reply> Drop for BoundedWorker<Job, Reply> {
    fn drop(&mut self) {
        self.sender = None;
        self.replies = None;
        if self.handle.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_processes_jobs_and_joins_cleanly_on_shutdown() {
        let mut worker = BoundedWorker::spawn("hex-test-bounded", 4, |value: u32| {
            value.is_multiple_of(2).then_some(value * 10)
        })
        .unwrap();
        let exited = worker.exit_observer();
        worker.try_send(3).unwrap();
        worker.try_send(4).unwrap();
        assert_eq!(worker.recv_timeout(Duration::from_millis(500)).unwrap(), 40);
        assert!(worker.shutdown(Duration::from_millis(500)));
        assert!(exited.load(Ordering::Acquire));
        assert!(worker.shutdown(Duration::from_millis(10)));
        assert!(matches!(
            worker.try_send(2),
            Err(TrySendError::Disconnected(2))
        ));
    }

    #[test]
    fn worker_exits_promptly_when_dropped_even_if_reply_queue_is_full() {
        let (started_tx, started_rx) = mpsc::sync_channel(4);
        let mut worker = BoundedWorker::spawn("hex-test-full-reply", 1, move |value: u32| {
            let _ = started_tx.send(value);
            Some(value)
        })
        .unwrap();
        let exited = worker.exit_observer();
        worker.try_send(1).unwrap();
        assert_eq!(
            started_rx.recv_timeout(Duration::from_millis(500)).unwrap(),
            1
        );
        // Job 1 occupies the 1-slot reply queue; job 2 blocks in `reply_tx.send`.
        worker.try_send(2).unwrap();
        assert_eq!(
            started_rx.recv_timeout(Duration::from_millis(500)).unwrap(),
            2
        );
        // Do not read replies; shutdown must disconnect receiver to wake the blocked send.
        assert!(worker.shutdown(Duration::from_millis(500)));
        assert!(exited.load(Ordering::Acquire));
    }
}
