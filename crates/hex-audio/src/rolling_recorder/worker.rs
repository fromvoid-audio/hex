//! Control-side worker custody for the always-on 60-second rolling RAM recorder
//! and its off-UI WAV keep writer.
//!
//! Dropping [`RollingWorker`] wakes the drain thread immediately via condvar
//! without blocking the caller thread; calling [`RollingWorker::shutdown`]
//! signals stop and joins the OS thread cleanly within a caller-provided bound.

use super::{ROLLING_WINDOW_SECONDS, Reader, RollingHistory, RollingSource};
use crate::sample_recording::Take;
use hex_engine::Invalid;
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Failure while snapshotting or writing a kept rolling capture to disk.
#[derive(Debug)]
pub enum RollingWriteError {
    /// Logical or storage-root error (buffer empty, epoch changed, root unavailable).
    Message(String),
    /// Filesystem I/O failure inside `directory`; partial files remain recoverable there.
    Io {
        directory: PathBuf,
        error: io::Error,
    },
}

/// Test-only construction parts for [`RollingWorker::from_test_parts`].
#[cfg(any(test, feature = "worker-test-support"))]
pub struct RollingWorkerTestParts {
    pub generation: u64,
    pub source: RollingSource,
    pub sample_rate: u32,
    pub history: Arc<Mutex<RollingHistory>>,
    pub buffered_frames: usize,
    pub epoch: u64,
    pub stop: Arc<AtomicBool>,
    pub wake: Arc<(Mutex<bool>, Condvar)>,
}

/// Bounded worker handle draining callback packets into a 60-second RAM circular buffer.
pub struct RollingWorker {
    generation: u64,
    source: RollingSource,
    sample_rate: u32,
    history: Arc<Mutex<RollingHistory>>,
    buffered_frames: Arc<AtomicUsize>,
    epoch: u64,
    buffered_epoch: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl RollingWorker {
    /// Start the rolling RAM drain worker for an active callback [`Reader`].
    pub fn start(
        mut reader: Reader,
        generation: u64,
        source: RollingSource,
    ) -> Result<Self, Invalid> {
        let rate = reader.sample_rate();
        let history = RollingHistory::new(rate, ROLLING_WINDOW_SECONDS)?;
        let history = Arc::new(Mutex::new(history));
        let buffered_frames = Arc::new(AtomicUsize::new(0));
        let epoch = reader.initial_epoch();
        let buffered_epoch = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let exited = Arc::new((Mutex::new(false), Condvar::new()));

        let thread_history = Arc::clone(&history);
        let thread_buffered = Arc::clone(&buffered_frames);
        let thread_epoch = Arc::clone(&buffered_epoch);
        let thread_stop = Arc::clone(&stop);
        let thread_wake = Arc::clone(&wake);
        let thread_exited = Arc::clone(&exited);

        let handle = thread::Builder::new()
            .name("hex-rolling-audio".into())
            .spawn(move || {
                const MAX_IDLE_POLL: Duration = Duration::from_millis(50);
                let base_poll = reader.poll_interval();
                let mut idle_poll = base_poll;
                while !thread_stop.load(Ordering::Acquire) {
                    let mut drained_frames = 0;
                    if let Ok(mut guard) = thread_history.lock() {
                        // History resets on the first packet of each epoch.
                        drained_frames = guard.drain(&mut reader);
                        thread_buffered.store(guard.buffered_frames(), Ordering::Release);
                        thread_epoch.store(guard.epoch(), Ordering::Release);
                    }
                    if reader.is_disconnected() || thread_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let wait_for = if drained_frames > 0 {
                        idle_poll = base_poll;
                        base_poll
                    } else {
                        let current = idle_poll;
                        idle_poll = idle_poll
                            .saturating_mul(2)
                            .min(MAX_IDLE_POLL.max(base_poll));
                        current
                    };
                    let (lock, cvar) = &*thread_wake;
                    if let Ok(stopped) = lock.lock()
                        && !*stopped
                    {
                        let _ = cvar.wait_timeout(stopped, wait_for);
                    }
                }
                let (lock, cvar) = &*thread_exited;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cvar.notify_all();
                }
            })
            .map_err(|_| Invalid("could not start rolling audio worker"))?;

        Ok(Self {
            generation,
            source,
            sample_rate: rate,
            history,
            buffered_frames,
            epoch,
            buffered_epoch,
            stop,
            wake,
            exited,
            handle: Some(handle),
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn source(&self) -> RollingSource {
        self.source
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Lock-free buffered frame count for the current capture epoch.
    pub fn current_frames(&self) -> usize {
        if self.buffered_epoch.load(Ordering::Acquire) == self.epoch {
            self.buffered_frames.load(Ordering::Acquire)
        } else {
            0
        }
    }

    /// Lock-free buffered duration in seconds for the current capture epoch.
    pub fn buffered_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.current_frames() as f64 / f64::from(self.sample_rate)
        }
    }

    /// Record a control-confirmed source or project-generation switch and wake the worker.
    pub fn switched(&mut self, generation: u64, source: RollingSource, epoch: u64) {
        self.generation = generation;
        self.source = source;
        self.epoch = epoch;
        self.notify_worker(false);
    }

    /// Snapshot the current rolling RAM history and write its WAV file on a dedicated
    /// `hex-audio` worker thread. Never locks `history` or performs filesystem I/O on
    /// the caller thread.
    pub fn spawn_keep(
        &self,
        resolve_root: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
        dir_name: String,
    ) -> io::Result<RollingKeepJob> {
        let epoch = self.epoch;
        let history = Arc::clone(&self.history);
        let (tx, result) = mpsc::sync_channel(1);
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_exited = Arc::clone(&exited);
        let handle = thread::Builder::new()
            .name("hex-rolling-keep".into())
            .spawn(move || {
                let outcome = (|| -> Result<Take, RollingWriteError> {
                    let snapshot = {
                        let history = history.lock().map_err(|_| {
                            RollingWriteError::Message("rolling audio buffer is unavailable".into())
                        })?;
                        if history.epoch() != epoch {
                            return Err(RollingWriteError::Message(
                                "rolling audio source changed before keep".into(),
                            ));
                        }
                        history
                            .try_snapshot()
                            .map_err(|error| RollingWriteError::Message(error.to_string()))?
                    };
                    if snapshot.frames.is_empty() {
                        return Err(RollingWriteError::Message(
                            "rolling audio buffer is empty".into(),
                        ));
                    }
                    let root = resolve_root().map_err(RollingWriteError::Message)?;
                    std::fs::create_dir_all(&root)
                        .map_err(|error| RollingWriteError::Message(error.to_string()))?;
                    let dir = root.join(&dir_name);
                    snapshot
                        .write_wav(&dir)
                        .map_err(|error| RollingWriteError::Io {
                            directory: dir,
                            error,
                        })
                })();
                let _ = tx.send(outcome);
                let (lock, cvar) = &*thread_exited;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cvar.notify_all();
                }
            })?;
        Ok(RollingKeepJob {
            result,
            exited,
            handle: Some(handle),
        })
    }

    /// Request stop and join the drain thread within `timeout`.
    /// Returns `true` when the thread exited and joined cleanly.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        self.notify_worker(true);
        join_bounded(&mut self.handle, &self.exited, timeout)
    }

    fn notify_worker(&self, stopping: bool) {
        let (lock, cvar) = &*self.wake;
        if let Ok(mut state) = lock.lock() {
            if stopping {
                *state = true;
            }
            cvar.notify_all();
        }
    }

    #[cfg(any(test, feature = "worker-test-support"))]
    pub fn from_test_parts(parts: RollingWorkerTestParts) -> Self {
        Self {
            generation: parts.generation,
            source: parts.source,
            sample_rate: parts.sample_rate,
            history: parts.history,
            buffered_frames: Arc::new(AtomicUsize::new(parts.buffered_frames)),
            epoch: parts.epoch,
            buffered_epoch: Arc::new(AtomicU64::new(parts.epoch)),
            stop: parts.stop,
            wake: parts.wake,
            exited: Arc::new((Mutex::new(true), Condvar::new())),
            handle: None,
        }
    }

    #[cfg(any(test, feature = "worker-test-support"))]
    pub fn set_epoch_for_test(&mut self, epoch: u64) {
        self.epoch = epoch;
    }
}

impl Drop for RollingWorker {
    fn drop(&mut self) {
        // Wake the sleeping drain thread immediately via condvar without stalling
        // the UI thread; join opportunistically if the thread already finished.
        self.stop.store(true, Ordering::Release);
        self.notify_worker(true);
        if self.handle.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

/// Owned background WAV writer handle for a kept rolling capture.
pub struct RollingKeepJob {
    result: Receiver<Result<Take, RollingWriteError>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl RollingKeepJob {
    /// Poll for completion without blocking. Reaps the worker thread once complete.
    pub fn try_recv(&mut self) -> Result<Result<Take, RollingWriteError>, TryRecvError> {
        let received = self.result.try_recv();
        if !matches!(received, Err(TryRecvError::Empty)) {
            let _ = join_bounded(&mut self.handle, &self.exited, Duration::from_millis(50));
        }
        received
    }

    /// Wait up to `timeout` for the background keep writer to finish and join its thread.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        join_bounded(&mut self.handle, &self.exited, timeout)
    }
}

impl Drop for RollingKeepJob {
    fn drop(&mut self) {
        if self.handle.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

fn join_bounded(
    handle: &mut Option<JoinHandle<()>>,
    exited: &(Mutex<bool>, Condvar),
    timeout: Duration,
) -> bool {
    let Some(thread) = handle.as_ref() else {
        return true;
    };
    let deadline = Instant::now().checked_add(timeout);
    while !thread.is_finished() {
        let (lock, cvar) = exited;
        let Ok(done) = lock.lock() else {
            break;
        };
        if *done || thread.is_finished() {
            break;
        }
        let Some(remaining) = deadline.and_then(|d| d.checked_duration_since(Instant::now()))
        else {
            return false;
        };
        let _ = cvar.wait_timeout(done, remaining.min(Duration::from_millis(2)));
    }
    if let Some(thread) = handle.take() {
        let _ = thread.join();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rolling_recorder;

    #[test]
    fn rolling_worker_drains_keeps_wav_and_joins_cleanly_on_shutdown() {
        let (mut control, mut callback) = rolling_recorder::channel(48_000);
        let reader = control.start(1, RollingSource::Main).unwrap();
        let mut worker = RollingWorker::start(reader, 1, RollingSource::Main).unwrap();

        let frames = [[0.25_f32, -0.25_f32]; 128];
        callback.begin(128, Some(1), 48_000);
        callback.observe_main(&frames);
        callback.finish(true);

        let deadline = Instant::now() + Duration::from_millis(500);
        while worker.current_frames() < 128 {
            assert!(
                Instant::now() < deadline,
                "rolling worker did not drain captured frames"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(worker.current_frames(), 128);

        let root = std::env::temp_dir().join(format!(
            "hex-rolling-worker-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root_for_job = root.clone();
        let mut keep = worker
            .spawn_keep(move || Ok(root_for_job), "rolling-take".into())
            .unwrap();
        assert!(keep.shutdown(Duration::from_millis(500)));
        let take = keep.try_recv().unwrap().unwrap();
        assert_eq!(take.frames, 128);
        assert!(take.path.exists());

        control.stop();
        assert!(worker.shutdown(Duration::from_millis(500)));
        // Idempotent second shutdown succeeds immediately.
        assert!(worker.shutdown(Duration::from_millis(10)));

        let _ = std::fs::remove_dir_all(&root);
    }
}
