//! One control-owned publication worker. No journal is shared between threads.
use super::PreparedCheckpoint;
use crate::service::WakeSignal;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Publication = (
    Option<hex_storage::Journal>,
    Result<Option<PathBuf>, String>,
    std::time::Instant,
);

struct Job {
    checkpoint: PreparedCheckpoint,
    journal: Option<hex_storage::Journal>,
    reply: SyncSender<Publication>,
}

/// At most one admitted publication. The control owner joins on destruction.
pub(super) struct CheckpointWorker {
    sender: Option<SyncSender<Job>>,
    pending: Option<Receiver<Publication>>,
    thread: Option<JoinHandle<()>>,
    ready: Arc<AtomicBool>,
    ready_signal: Arc<WakeSignal>,
}

impl CheckpointWorker {
    pub(super) fn new() -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel::<Job>(1);
        let ready = Arc::new(AtomicBool::new(false));
        let ready_signal = Arc::new(WakeSignal::default());
        let worker_ready = Arc::clone(&ready);
        let worker_signal = Arc::clone(&ready_signal);
        let thread = thread::Builder::new()
            .name("hex-recovery-checkpoint".into())
            .spawn(move || {
                while let Ok(mut job) = receiver.recv() {
                    let result = job.checkpoint.publish(&mut job.journal);
                    let completed = std::time::Instant::now();
                    // Publish readiness before the one-slot reply and wake any
                    // blocked durability fence immediately via condvar.
                    worker_ready.store(true, Ordering::Release);
                    let _ = job.reply.send((job.journal, result, completed));
                    worker_signal.notify();
                }
                worker_signal.notify();
            })
            .map_err(|error| format!("could not start recovery checkpoint worker: {error}"))?;
        Ok(Self {
            sender: Some(sender),
            pending: None,
            thread: Some(thread),
            ready,
            ready_signal,
        })
    }

    /// Refusal retains journal custody on control. A pending result occupies the
    /// only slot until collected, even if the worker has already finished.
    pub(super) fn start(
        &mut self,
        checkpoint: PreparedCheckpoint,
        journal: &mut Option<hex_storage::Journal>,
    ) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("recovery checkpoint is already pending".into());
        }
        let sender = self
            .sender
            .as_ref()
            .ok_or("recovery checkpoint worker is closed")?;
        let (reply, receiver) = mpsc::sync_channel(1);
        self.ready.store(false, Ordering::Release);
        let job = Job {
            checkpoint,
            journal: journal.take(),
            reply,
        };
        match sender.try_send(job) {
            Ok(()) => {
                self.pending = Some(receiver);
                Ok(())
            }
            Err(TrySendError::Full(job)) => {
                *journal = job.journal;
                Err("recovery checkpoint worker is full".into())
            }
            Err(TrySendError::Disconnected(job)) => {
                *journal = job.journal;
                Err("recovery checkpoint worker is unavailable".into())
            }
        }
    }

    /// A pending result is collectable, or the worker exited before replying.
    pub(super) fn ready(&self) -> bool {
        self.pending.is_some()
            && (self.ready.load(Ordering::Acquire)
                || self.thread.as_ref().is_some_and(JoinHandle::is_finished))
    }

    /// Block up to `timeout` until a pending checkpoint completes, waking
    /// immediately on the worker's condvar notification instead of sleeping.
    pub(super) fn wait_ready(&self, timeout: Duration) {
        let seq = self.ready_signal.snapshot();
        if !self.ready() {
            self.ready_signal.wait_since(seq, timeout);
        }
    }

    /// Wait only on the service control worker; publication itself owns the journal.
    pub(super) fn finish(
        &mut self,
        journal: &mut Option<hex_storage::Journal>,
    ) -> Result<Option<PathBuf>, String> {
        self.finish_timed(journal).1
    }

    /// Return the publication time separately from any delay in collecting it.
    pub(super) fn finish_timed(
        &mut self,
        journal: &mut Option<hex_storage::Journal>,
    ) -> (std::time::Instant, Result<Option<PathBuf>, String>) {
        if journal.is_some() {
            return (
                std::time::Instant::now(),
                Err("cannot replace existing recovery journal custody".into()),
            );
        }
        let Some(pending) = self.pending.take() else {
            return (
                std::time::Instant::now(),
                Err("no recovery checkpoint is pending".into()),
            );
        };
        match pending.recv() {
            Ok((returned, result, completed)) => {
                *journal = returned;
                (completed, result)
            }
            Err(_) => (std::time::Instant::now(), Err("recovery checkpoint worker stopped before returning journal custody; check the recovery file before restarting".into())),
        }
    }
}

impl Drop for CheckpointWorker {
    fn drop(&mut self) {
        self.sender.take();
        // A pending reply has capacity one, so joining cannot wait for its receiver.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SaveImage;
    use super::*;
    use crate::Session;
    use hex_project::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn path() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "hex-checkpoint-worker-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn capture(session: &Session, path: &std::path::Path) -> PreparedCheckpoint {
        PreparedCheckpoint {
            path: path.to_path_buf(),
            untitled: true,
            image: SaveImage::capture(session, None).unwrap(),
        }
    }

    #[test]
    fn bounded_worker_returns_custody_and_preserves_conflicting_bytes() {
        let directory = path();
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("recovery.hex-journal");
        let other = directory.join("other.hex-journal");
        let mut session = Session::new(48_000, 8, 1024).unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::AddTrack {
                name: "one".into(),
            }))
            .unwrap();
        let expected = session.project().clone();
        let mut journal = None;
        let mut worker = CheckpointWorker::new().unwrap();
        worker
            .start(capture(&session, &target), &mut journal)
            .unwrap();
        let mut other_journal = Some(hex_storage::Journal::open_empty(other.clone()).unwrap());
        assert!(
            worker
                .start(capture(&session, &other), &mut other_journal)
                .is_err()
        );
        assert_eq!(other_journal.as_ref().unwrap().path(), other);
        assert!(worker.finish(&mut other_journal).is_err());
        assert_eq!(other_journal.as_ref().unwrap().path(), other);
        worker.finish(&mut journal).unwrap();
        assert_eq!(journal.as_ref().unwrap().path(), target);
        assert_eq!(hex_storage::load_journal(&target).unwrap(), expected);
        let foreign = b"another writer";
        std::fs::write(&target, foreign).unwrap();
        worker
            .start(capture(&session, &target), &mut journal)
            .unwrap();
        assert!(worker.finish(&mut journal).is_err());
        assert!(journal.is_some());
        assert_eq!(std::fs::read(&target).unwrap(), foreign);
        drop(worker);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn closed_worker_refuses_without_taking_journal() {
        let target = path();
        let session = Session::new(48_000, 8, 1024).unwrap();
        let mut journal = Some(hex_storage::Journal::open_empty(target.clone()).unwrap());
        let mut worker = CheckpointWorker::new().unwrap();
        worker.sender.take();
        assert!(
            worker
                .start(capture(&session, &target), &mut journal)
                .is_err()
        );
        assert_eq!(journal.as_ref().unwrap().path(), target);
        drop(worker);
        assert!(!target.exists());
    }

    #[test]
    fn dropping_worker_joins_the_admitted_publication() {
        let directory = path();
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("recovery.hex-journal");
        let mut session = Session::new(48_000, 8, 1024).unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::AddTrack {
                name: "one".into(),
            }))
            .unwrap();
        let expected = session.project().clone();
        let mut journal = None;
        let mut worker = CheckpointWorker::new().unwrap();
        worker
            .start(capture(&session, &target), &mut journal)
            .unwrap();
        drop(worker);
        assert_eq!(hex_storage::load_journal(&target).unwrap(), expected);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn publication_time_does_not_include_delayed_collection() {
        let directory = path();
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("recovery.hex-journal");
        let session = Session::new(48_000, 8, 1024).unwrap();
        let mut journal = None;
        let mut worker = CheckpointWorker::new().unwrap();
        worker
            .start(capture(&session, &target), &mut journal)
            .unwrap();
        let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
        while !worker.ready() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let observed = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let (completed, result) = worker.finish_timed(&mut journal);
        assert!(result.is_ok());
        assert!(completed <= observed);
        drop(worker);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
