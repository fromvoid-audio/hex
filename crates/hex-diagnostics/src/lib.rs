//! # Purpose
//! Own bounded asynchronous per-session diagnostic logging and recent retention.
//!
//! # Dependencies
//! Standard library, pinned `flate2` for bounded report-bundle gzip
//! compression, and pinned `rustix` (`fs`) on Linux/macOS for
//! `O_NOFOLLOW | O_NONBLOCK` segment reads. No GPUI or realtime audio dependencies. Desktop owns startup
//! and shutdown; control producers enqueue bounded records. Producers may wait
//! for another producer's bounded, allocation-free enqueue critical section, so
//! they must never be called from a realtime/audio thread.
//!
//! # Does not own
//! No audio/project authority, action replay, source admission or musical ACK.
//! Enqueue success is not durable delivery. Producer wall/monotonic times and
//! sequence precede writing; loss and truncation are explicit. Sequence orders
//! enqueue attempts, not independent actions on different threads. New files
//! use schema 3: event rows include fixed lowercase `level` and `category`
//! tokens before the schema-2 timestamp, sequence, truncation and quoted message
//! fields. The legacy `record` entry point assigns info/uncategorised; older
//! schema-2 files have no classification and are not rewritten. Recent files
//! roll at 8 MiB with four segments/session and ten retained sessions (320 MiB
//! for new-format files, plus a bounded rollover header per session); older
//! unbounded logs expire through normal retention.
//! Startup and shutdown use two-second writer waits. Shutdown closes admission,
//! observes the last enqueue, then drains at most `EVENT_CAPACITY` accepted records. Stalled
//! OS I/O may outlive a reported timeout
//! on its detached worker; it never blocks audio or owns project/media files.

mod event;
pub mod paths;
pub mod reader;
pub mod report;
mod rolling;

use event::{Context, Record};
use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, TryLockError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const EVENT_CAPACITY: usize = 512;
pub const MAX_EVENT_BYTES: usize = 4096;
pub const RETAINED_SESSIONS: usize = 10;
pub const MAX_SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
pub const RETAINED_SEGMENTS: usize = 4;

/// Severity of a control-side diagnostic event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}
impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// Parse a recorded lowercase diagnostic severity token.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }

    /// Whether `self` is at least as severe as `minimum` (`Error` most severe, `Trace` least).
    pub const fn meets_minimum(self, minimum: Self) -> bool {
        (self as u8) <= (minimum as u8)
    }
}

/// Stable, bounded subsystem names for diagnostic filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Uncategorised,
    Startup,
    Ui,
    Session,
    Audio,
    Transport,
    Persistence,
    Plugin,
    Media,
}
impl Category {
    fn as_str(self) -> &'static str {
        match self {
            Self::Uncategorised => "uncategorised",
            Self::Startup => "startup",
            Self::Ui => "ui",
            Self::Session => "session",
            Self::Audio => "audio",
            Self::Transport => "transport",
            Self::Persistence => "persistence",
            Self::Plugin => "plugin",
            Self::Media => "media",
        }
    }
}
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const ADMISSION_POLL_INTERVAL: Duration = Duration::from_millis(1);
const FLUSH_BATCH_RECORDS: usize = 32;

enum WorkerMessage {
    Record(Record),
    Shutdown,
}

#[cfg(test)]
use paths::{
    PlatformPaths, logs_dir_for_platform as default_directory_for_platform,
    logs_dir_from as default_directory_from,
};

pub fn default_directory() -> Result<PathBuf, String> {
    paths::logs_dir()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishError {
    Full,
    Closed,
}

/// Cumulative observations, not a coherent transactional snapshot. Counts
/// include rejected attempts; a footer covers only activity before shutdown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogStatistics {
    pub last_sequence: u64,
    pub written: u64,
    pub queue_full: u64,
    pub closed: u64,
    pub truncated: u64,
    pub write_failed: u64,
    pub abandoned: u64,
}
struct FlushState {
    flushed_sequence: u64,
    exited: bool,
}
struct Shared {
    started: Instant,
    started_unix: u128,
    closing: AtomicBool,
    failed: AtomicBool,
    written: AtomicU64,
    admission: Mutex<()>,
    sequence: AtomicU64,
    enqueued_sequence: AtomicU64,
    flush_state: Mutex<FlushState>,
    flush_ready: Condvar,
    queue_full: AtomicU64,
    closed: AtomicU64,
    truncated: AtomicU64,
    write_failed: AtomicU64,
    abandoned: AtomicU64,
    last_error: Mutex<Option<String>>,
}
impl Shared {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            started_unix: unix_nanos(),
            closing: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            written: AtomicU64::new(0),
            admission: Mutex::new(()),
            sequence: AtomicU64::new(0),
            enqueued_sequence: AtomicU64::new(0),
            flush_state: Mutex::new(FlushState {
                flushed_sequence: 0,
                exited: false,
            }),
            flush_ready: Condvar::new(),
            queue_full: AtomicU64::new(0),
            closed: AtomicU64::new(0),
            truncated: AtomicU64::new(0),
            write_failed: AtomicU64::new(0),
            abandoned: AtomicU64::new(0),
            last_error: Mutex::new(None),
        }
    }
    fn mark_flushed(&self, sequence: u64) {
        if let Ok(mut state) = self.flush_state.lock() {
            if sequence > state.flushed_sequence {
                state.flushed_sequence = sequence;
            }
            self.flush_ready.notify_all();
        }
    }
    fn mark_worker_exited(&self) {
        if let Ok(mut state) = self.flush_state.lock() {
            state.exited = true;
            self.flush_ready.notify_all();
        }
    }
    fn next_sequence(&self) -> Option<u64> {
        self.sequence
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .ok()
            .and_then(|previous| previous.checked_add(1))
    }
    fn statistics(&self) -> LogStatistics {
        LogStatistics {
            last_sequence: self.sequence.load(Ordering::Relaxed),
            written: self.written.load(Ordering::Relaxed),
            queue_full: self.queue_full.load(Ordering::Relaxed),
            closed: self.closed.load(Ordering::Relaxed),
            truncated: self.truncated.load(Ordering::Relaxed),
            write_failed: self.write_failed.load(Ordering::Relaxed),
            abandoned: self.abandoned.load(Ordering::Relaxed),
        }
    }
    fn fail(&self, message: String) {
        self.closing.store(true, Ordering::Release);
        if let Ok(mut error) = self.last_error.try_lock() {
            *error = Some(event::bounded(&message).to_owned());
        }
        self.failed.store(true, Ordering::Release);
    }
}

/// Control-only producer: at most 4096 UTF-8 message bytes, a bounded queue of
/// `EVENT_CAPACITY` records and explicit rejection when it is full. Concurrent producers wait for the
/// enqueue gate instead of dropping records; its critical section performs no
/// allocation, formatting or I/O and never blocks on the queue. Never format or
/// call on a realtime/audio thread.
#[derive(Clone)]
pub struct DiagnosticsHandle {
    sender: SyncSender<WorkerMessage>,
    shared: Arc<Shared>,
    path: Arc<PathBuf>,
}
impl DiagnosticsHandle {
    /// Map an already observed monotonic instant to the elapsed-nanosecond field
    /// written by this session. A sample before the session has no elapsed time.
    pub fn elapsed_nanos_at(&self, observed: Instant) -> Option<u128> {
        observed
            .checked_duration_since(self.shared.started)
            .map(|elapsed| elapsed.as_nanos())
    }

    /// Record a legacy unclassified message. This is control-side only.
    pub fn record(&self, message: &str) -> Result<(), PublishError> {
        self.record_typed(Level::Info, Category::Uncategorised, message)
    }

    /// Record an explicitly classified message. Never call from the audio thread.
    pub fn record_typed(
        &self,
        level: Level,
        category: Category,
        message: &str,
    ) -> Result<(), PublishError> {
        if self.shared.closing.load(Ordering::Acquire) {
            self.shared.closed.fetch_add(1, Ordering::Relaxed);
            return Err(PublishError::Closed);
        }
        // Allocate before admission: neither another producer nor shutdown
        // waits on formatting/I/O while this producer holds the gate.
        let bounded = event::bounded(message).to_owned();
        // Waiting is bounded by another producer's short, allocation-free
        // section. Dropping instead lost lifecycle records whenever a holder
        // was preempted (#4204). The shutdown drain still only try-locks.
        let Ok(_admission) = self.shared.admission.lock() else {
            self.shared.fail("session log admission failed".into());
            return Err(PublishError::Closed);
        };
        if self.shared.closing.load(Ordering::Acquire) {
            self.shared.closed.fetch_add(1, Ordering::Relaxed);
            return Err(PublishError::Closed);
        }
        let Some(sequence) = self.shared.next_sequence() else {
            self.shared.fail("session log sequence exhausted".into());
            return Err(PublishError::Closed);
        };
        if bounded.len() < message.len() {
            self.shared.truncated.fetch_add(1, Ordering::Relaxed);
        }
        let record = Record {
            level,
            category,
            sequence,
            unix_nanos: unix_nanos(),
            elapsed_nanos: self.shared.started.elapsed().as_nanos(),
            original_bytes: message.len(),
            message: bounded,
        };
        match self.sender.try_send(WorkerMessage::Record(record)) {
            Ok(()) => {
                self.shared
                    .enqueued_sequence
                    .store(sequence, Ordering::Release);
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                self.shared.queue_full.fetch_add(1, Ordering::Relaxed);
                Err(PublishError::Full)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.shared.closed.fetch_add(1, Ordering::Relaxed);
                self.shared.fail("session log worker is unavailable".into());
                Err(PublishError::Closed)
            }
        }
    }
    /// Stable active filename. Older recent segments use .1.log through .3.log.
    pub fn path(&self) -> PathBuf {
        self.path.as_ref().clone()
    }
    /// Backpressure losses from a full queue.
    pub fn overflow_count(&self) -> u64 {
        self.shared.queue_full.load(Ordering::Relaxed)
    }
    pub fn statistics(&self) -> LogStatistics {
        self.shared.statistics()
    }
    pub fn failure(&self) -> Option<String> {
        self.shared
            .last_error
            .try_lock()
            .ok()
            .and_then(|error| error.clone())
            .or_else(|| {
                self.shared
                    .failed
                    .load(Ordering::Acquire)
                    .then(|| "session log failure · details unavailable".into())
            })
    }
}

/// Desktop/control owner. Stop producers before shutdown. A failed/timed-out
/// shutdown reports incomplete logging; detached disk work owns only its files.
pub struct SessionLog {
    handle: DiagnosticsHandle,
    worker: Option<JoinHandle<()>>,
    completed: Receiver<()>,
}
impl SessionLog {
    pub fn start(directory: PathBuf) -> Result<Self, String> {
        Self::start_with_context(directory, "")
    }
    /// Immutable bounded build/configuration context is repeated on every
    /// segment, so a rolling capture retains provenance without the first file.
    pub fn start_with_context(directory: PathBuf, context: &str) -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel(EVENT_CAPACITY);
        let (startup_sender, startup_receiver) = mpsc::sync_channel(1);
        let (done_sender, completed) = mpsc::sync_channel(1);
        let shared = Arc::new(Shared::new());
        let worker_shared = Arc::clone(&shared);
        let context = Context::new(context);
        let worker = thread::Builder::new()
            .name("hex-diagnostics".into())
            .spawn(move || {
                run_worker(directory, context, receiver, startup_sender, worker_shared);
                let _ = done_sender.try_send(());
            })
            .map_err(|error| format!("could not start session log worker: {error}"))?;
        let (path, worker) = await_startup(startup_receiver, worker, &shared, SHUTDOWN_TIMEOUT)?;
        Ok(Self {
            handle: DiagnosticsHandle {
                sender,
                shared,
                path: Arc::new(path),
            },
            worker: Some(worker),
            completed,
        })
    }
    pub fn handle(&self) -> DiagnosticsHandle {
        self.handle.clone()
    }
    pub fn path(&self) -> PathBuf {
        self.handle.path()
    }
    /// Wait up to the bounded shutdown timeout for all records already enqueued
    /// to be written and flushed to disk without closing the session log.
    pub fn flush(&self) -> Result<(), String> {
        self.flush_with_timeout(SHUTDOWN_TIMEOUT)
    }
    fn flush_with_timeout(&self, timeout: Duration) -> Result<(), String> {
        let target = self.handle.shared.enqueued_sequence.load(Ordering::Acquire);
        let deadline = Instant::now() + timeout;
        let Ok(mut state) = self.handle.shared.flush_state.lock() else {
            return Err("session log flush state unavailable".into());
        };
        while state.flushed_sequence < target && !state.exited {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(
                    "session log flush timed out · recent records may still be buffered".into(),
                );
            }
            let Ok((next, wait_result)) = self
                .handle
                .shared
                .flush_ready
                .wait_timeout(state, remaining)
            else {
                return Err("session log flush wait interrupted".into());
            };
            state = next;
            if wait_result.timed_out() && state.flushed_sequence < target && !state.exited {
                return Err(
                    "session log flush timed out · recent records may still be buffered".into(),
                );
            }
        }
        drop(state);
        self.handle.failure().map_or(Ok(()), Err)
    }
    pub fn shutdown(&mut self) -> Result<(), String> {
        self.shutdown_with_timeout(SHUTDOWN_TIMEOUT)
    }
    fn shutdown_with_timeout(&mut self, timeout: Duration) -> Result<(), String> {
        if let Some(worker) = self.worker.take() {
            let deadline = Instant::now() + timeout;
            self.handle.shared.closing.store(true, Ordering::Release);
            let _ = self.handle.sender.try_send(WorkerMessage::Shutdown);
            match self
                .completed
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                    if worker.join().is_err() {
                        self.handle
                            .shared
                            .fail("session log worker stopped unexpectedly".into());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.handle.shared.fail(
                        "session log shutdown timed out · final records may be missing".into(),
                    );
                    drop(worker);
                    return Err(
                        "session log shutdown timed out · final records may be missing".into(),
                    );
                }
            }
        }
        self.handle.failure().map_or(Ok(()), Err)
    }
}
impl Drop for SessionLog {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// A slow filesystem must not hold the application composition thread forever.
/// On timeout, closing prevents the detached startup worker from pruning logs
/// or accepting records when it eventually makes progress.
fn await_startup(
    receiver: Receiver<Result<PathBuf, String>>,
    worker: JoinHandle<()>,
    shared: &Shared,
    timeout: Duration,
) -> Result<(PathBuf, JoinHandle<()>), String> {
    match receiver.recv_timeout(timeout) {
        Ok(Ok(path)) => Ok((path, worker)),
        Ok(Err(reason)) => {
            let _ = worker.join();
            Err(format!("could not start session log: {reason}"))
        }
        Err(RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            Err("session log worker exited before creating the session file".into())
        }
        Err(RecvTimeoutError::Timeout) => {
            shared.fail("session log startup timed out · logging is unavailable".into());
            drop(worker);
            Err("session log startup timed out · logging is unavailable".into())
        }
    }
}

trait LogWriter {
    fn line(&mut self, value: &str) -> std::io::Result<()>;
    fn flush(&mut self) -> std::io::Result<()>;
}
fn run_worker(
    directory: PathBuf,
    context: Context,
    receiver: Receiver<WorkerMessage>,
    startup: SyncSender<Result<PathBuf, String>>,
    shared: Arc<Shared>,
) {
    run_worker_with_pruner(
        directory,
        context,
        receiver,
        startup,
        shared,
        rolling::prune,
    );
}
fn run_worker_with_pruner(
    directory: PathBuf,
    context: Context,
    receiver: Receiver<WorkerMessage>,
    startup: SyncSender<Result<PathBuf, String>>,
    shared: Arc<Shared>,
    prune: impl FnOnce(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) {
    if shared.closing.load(Ordering::Acquire) {
        return;
    }
    let mut writer = match rolling::SessionWriter::create(&directory, context, &shared) {
        Ok(writer) => writer,
        Err(error) => {
            let _ = startup.send(Err(error.to_string()));
            return;
        }
    };
    if shared.closing.load(Ordering::Acquire) {
        return;
    }
    // Retention pruning failure is non-fatal: record a warning line in the new
    // session file without closing admission so the active session keeps logging.
    if let Err(error) = prune(&directory, writer.path()) {
        let mut line = format!(
            "diagnostics_retention_warning writer_unix_nanos={} elapsed_nanos={} error=",
            unix_nanos(),
            shared.started.elapsed().as_nanos(),
        );
        event::quoted(&mut line, event::bounded(&error.to_string()));
        line.push('\n');
        if let Err(write_error) = writer.line(&line).and_then(|()| writer.flush()) {
            let _ = startup.send(Err(write_error.to_string()));
            return;
        }
    }
    if startup.send(Ok(writer.path().to_owned())).is_err() {
        return;
    }
    run_records(&mut writer, &receiver, &shared);
}
struct WorkerExitGuard<'a>(&'a Shared);
impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        self.0.mark_worker_exited();
    }
}
fn run_records(writer: &mut impl LogWriter, receiver: &Receiver<WorkerMessage>, shared: &Shared) {
    let _exit_guard = WorkerExitGuard(shared);
    let mut reported = LogStatistics::default();
    let mut last_written_seq = 0_u64;
    loop {
        // A producer may have passed the closing check while holding the
        // enqueue gate. Only the worker's observation of that gate released
        // authorizes the final bounded drain; new producers recheck closing.
        let closing = shared.closing.load(Ordering::Acquire);
        let closed = if closing {
            match shared.admission.try_lock() {
                Ok(_gate) => true,
                Err(TryLockError::WouldBlock) => false,
                Err(TryLockError::Poisoned(_)) => {
                    shared.fail("session log admission failed during drain".into());
                    true
                }
            }
        } else {
            false
        };
        if closed {
            for _ in 0..EVENT_CAPACITY {
                match receiver.try_recv() {
                    Ok(WorkerMessage::Record(record)) => {
                        if !write_record(writer, &record, shared) {
                            abandon(receiver, shared);
                            return;
                        }
                        last_written_seq = last_written_seq.max(record.sequence);
                    }
                    Ok(WorkerMessage::Shutdown) => {}
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
            if write_statistics(writer, shared, "session_finished", &mut reported, true)
                && flush_writer(writer, shared)
            {
                shared.mark_flushed(last_written_seq);
            }
            return;
        }
        // Park at 0 Hz when idle via blocking `recv()`. Only poll briefly if
        // shutdown has already been requested while an in-flight producer still
        // holds the short, allocation-free admission gate.
        let received = if closing {
            match receiver.recv_timeout(ADMISSION_POLL_INTERVAL) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => None,
            }
        } else {
            receiver.recv().ok()
        };
        match received {
            Some(WorkerMessage::Shutdown) => continue,
            Some(WorkerMessage::Record(first)) => {
                if !write_record(writer, &first, shared) {
                    abandon(receiver, shared);
                    return;
                }
                last_written_seq = last_written_seq.max(first.sequence);
                let mut disconnected = false;
                for _ in 1..FLUSH_BATCH_RECORDS {
                    match receiver.try_recv() {
                        Ok(WorkerMessage::Record(record)) => {
                            if !write_record(writer, &record, shared) {
                                abandon(receiver, shared);
                                return;
                            }
                            last_written_seq = last_written_seq.max(record.sequence);
                        }
                        Ok(WorkerMessage::Shutdown) | Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected {
                    if write_statistics(writer, shared, "session_finished", &mut reported, true)
                        && flush_writer(writer, shared)
                    {
                        shared.mark_flushed(last_written_seq);
                    }
                    return;
                }
                if !write_statistics(writer, shared, "diagnostics_loss", &mut reported, false) {
                    abandon(receiver, shared);
                    return;
                }
                if !flush_writer(writer, shared) {
                    abandon(receiver, shared);
                    return;
                }
                shared.mark_flushed(last_written_seq);
            }
            None => {
                if write_statistics(writer, shared, "session_finished", &mut reported, true)
                    && flush_writer(writer, shared)
                {
                    shared.mark_flushed(last_written_seq);
                }
                return;
            }
        }
    }
}
fn flush_writer(writer: &mut impl LogWriter, shared: &Shared) -> bool {
    if let Err(error) = writer.flush() {
        shared.write_failed.fetch_add(1, Ordering::Relaxed);
        shared.fail(format!("session log flush failed: {error}"));
        false
    } else {
        true
    }
}
fn write_record(writer: &mut impl LogWriter, record: &Record, shared: &Shared) -> bool {
    if let Err(error) = writer.line(&record.line()) {
        shared.write_failed.fetch_add(1, Ordering::Relaxed);
        shared.fail(format!("session log write failed: {error}"));
        false
    } else {
        shared.written.fetch_add(1, Ordering::Relaxed);
        true
    }
}
fn write_statistics(
    writer: &mut impl LogWriter,
    shared: &Shared,
    stage: &str,
    reported: &mut LogStatistics,
    force: bool,
) -> bool {
    let stats = shared.statistics();
    let changed = stats.queue_full != reported.queue_full
        || stats.truncated != reported.truncated
        || stats.closed != reported.closed;
    if !force && !changed {
        return true;
    }
    let mut line = format!(
        "{stage} writer_unix_nanos={} elapsed_nanos={} failed={} statistics={stats:?} failure=",
        unix_nanos(),
        shared.started.elapsed().as_nanos(),
        shared.failed.load(Ordering::Acquire)
    );
    let failure = shared
        .last_error
        .try_lock()
        .ok()
        .and_then(|error| error.clone());
    let detail = failure
        .as_deref()
        .unwrap_or(if shared.failed.load(Ordering::Acquire) {
            "details unavailable"
        } else {
            "none"
        });
    event::quoted(&mut line, detail);
    line.push('\n');
    match writer.line(&line) {
        Ok(()) => {
            *reported = stats;
            true
        }
        Err(error) => {
            shared.write_failed.fetch_add(1, Ordering::Relaxed);
            shared.fail(format!("session log status write failed: {error}"));
            false
        }
    }
}
fn abandon(receiver: &Receiver<WorkerMessage>, shared: &Shared) {
    for _ in 0..EVENT_CAPACITY {
        match receiver.try_recv() {
            Ok(WorkerMessage::Record(_)) => {
                shared.abandoned.fetch_add(1, Ordering::Relaxed);
            }
            Ok(WorkerMessage::Shutdown) => {}
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
}
fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos()
}

#[cfg(test)]
mod tests;
