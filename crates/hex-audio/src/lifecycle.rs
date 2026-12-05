//! Bounded output lifecycle worker for retirement and recovery opens.
//!
//! The exclusive output Lease stays held until its actual retirement path completes. Stream
//! pause/destruction, source cleanup and replacement device creation never run on realtime. Open,
//! coalesced cleanup and leased retirement use the existing bounded lane; no UI poll is needed to
//! finish already accepted cleanup. Persistent custody precedes every destructive take. Missing
//! releases, panic or incomplete cleanup keep the lane occupied rather than allowing another
//! output to escape the barrier.

#[cfg(test)]
mod candidate_retirement_tests;
mod open;
mod retirement;
#[cfg(test)]
mod tests;

pub use open::{
    RecoveryOpen, RecoveryOpenError, WorkerRecoveryOpen, request_initial_open,
    request_recovery_open, request_worker_open, request_worker_open_with_profile,
    request_worker_open_with_reliable_action_outcomes, request_worker_open_with_selection,
};
#[cfg(all(test, feature = "allocation-probe"))]
pub(crate) use retirement::test_dispose_backend;
pub(crate) use retirement::{prepare_candidate_cleanup, request_candidate_cleanup};

use crate::device::Opened;
use crate::spectrum_worker::SpectrumReaper;
use cpal::traits::StreamTrait;
use open::{LifecycleMessage, OpenState, service};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicU8, AtomicU64,
            Ordering::{AcqRel, Acquire, Release},
        },
        mpsc::{SyncSender, TrySendError},
    },
    time::Duration,
};

/// Confirmed terminal failure on the exclusive lifecycle lane. This is an
/// observation only: custody remains retained until process exit. Ordinary
/// shutdown, device-open errors and queue pressure are not terminal failures.
///
/// # Recoverability (#4132)
///
/// Every kind stays latched for the life of the process; none is cleared by a
/// later pass, a restart request or another output's success. Each records
/// custody the lane deliberately never releases, so clearing the observation
/// could not make a reopen possible. It would only replace "save your project
/// and restart hex" with an open that waits forever.
///
/// - `Retirement`: a stream that could not be proved disposed (a destructor
///   unwound, or an exposed backend lost its handle) or a quarantined
///   retirement. Its callback may still be reachable, so the exclusive output
///   lease stays with that custody and the destructor is never retried.
/// - `Cleanup`: a candidate/domain owner failed or unwound. Failed owners are
///   retained and never re-run, so no later pass can complete them. Their
///   root's retirement therefore never completes, and the lease stays held.
/// - `MismatchedOwner`: the lane received a root other than its retained
///   cleanup root. It keeps both owners and stops dispatching, so it cannot
///   serve another open.
///
/// - `RetiringEditor`: original VST editor custody could not be resolved
///   when its Session closed. The exact source and all retained receipts stay
///   with the failed Root and audio reopen is refused.
///
/// Recoverable conditions are not lifecycle failures and never set this
/// status. These are device-open errors (including the typed rate mismatch),
/// a busy or full queue (including bounded retirement enqueue retries), a
/// stream pause the backend transiently refused, and auxiliary post-disposal
/// spectrum worker panics after callback custody is already retired. They use
/// the ordinary bounded restart/recovery open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioLifecycleFailure {
    /// Stream/native retirement failed or entered permanent quarantine.
    Retirement = 1,
    /// A retained candidate/domain cleanup owner failed or unwound.
    Cleanup = 2,
    /// The lane received a root different from its retained cleanup root.
    MismatchedOwner = 3,
    /// Original editor receipts need disposition before audio can reopen.
    RetiringEditor = 4,
}

pub(crate) struct LifecycleStatus(AtomicU8);
impl LifecycleStatus {
    pub(crate) const fn new() -> Self {
        Self(AtomicU8::new(0))
    }
    fn fail(&self, failure: AudioLifecycleFailure) {
        // Preserve the first failing owner. There is deliberately no reset or
        // retry operation (see `AudioLifecycleFailure` recoverability).
        let _ = self.0.compare_exchange(0, failure as u8, AcqRel, Acquire);
    }
    pub(crate) fn failure(&self) -> Option<AudioLifecycleFailure> {
        match self.0.load(Acquire) {
            1 => Some(AudioLifecycleFailure::Retirement),
            2 => Some(AudioLifecycleFailure::Cleanup),
            3 => Some(AudioLifecycleFailure::MismatchedOwner),
            4 => Some(AudioLifecycleFailure::RetiringEditor),
            _ => None,
        }
    }
}
static LIFECYCLE_STATUS: LifecycleStatus = LifecycleStatus::new();

pub(crate) fn finish_retirement_cleanup(root: &crate::candidate_custody::CandidateRoot) -> bool {
    finish_cleanup_observed(root, &LIFECYCLE_STATUS)
}

pub(crate) fn finish_cleanup_observed(
    root: &crate::candidate_custody::CandidateRoot,
    status: &LifecycleStatus,
) -> bool {
    let complete = root.finish_on_control();
    if root.cleanup_failed() {
        status.fail(cleanup_failure(root));
        return false;
    }
    complete
}

fn cleanup_failure(root: &crate::candidate_custody::CandidateRoot) -> AudioLifecycleFailure {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if root.retiring_editor_shutdown_failed() {
        return AudioLifecycleFailure::RetiringEditor;
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let _ = root;
    AudioLifecycleFailure::Cleanup
}

/// Read the first confirmed retained failure without starting a worker, locking,
/// allocating or releasing the output lease. `None` does not imply readiness:
/// opening and ordinary cleanup may still be pending. Control-side diagnostics
/// may read this even when no recovery request could be queued (Busy/QueueFull).
pub fn audio_lifecycle_failure() -> Option<AudioLifecycleFailure> {
    LIFECYCLE_STATUS.failure()
}

static OCCUPIED: AtomicBool = AtomicBool::new(false);
static LEASE_SIGNAL: crate::WakeSignal = crate::WakeSignal::new();
static OPEN_STATE: OnceLock<Arc<OpenState>> = OnceLock::new();
static SERVICE: OnceLock<Result<SyncSender<LifecycleMessage<Opened, Retirement>>, String>> =
    OnceLock::new();
static SERVICE_QUEUE_SIGNAL: crate::WakeSignal = crate::WakeSignal::new();
static RETIREMENT_PROGRESS: crate::WakeSignal = crate::WakeSignal::new();
// Defensive fallback if the service unexpectedly exits or a genuine callback
// custody violation occurs. Static storage retains fenced retirements until
// process exit so their exclusive lease stays held and no second stream can
// UAF an orphaned callback.
static QUARANTINE: Mutex<Vec<Retirement>> = Mutex::new(Vec::new());
// Auxiliary spectrum shutdown errors observed after stream and native callback
// custody were already proved disposed. Recoverable: never bricks audio.
static SPECTRUM_SHUTDOWN_FAILURES: AtomicU64 = AtomicU64::new(0);
const RETIRE_ENQUEUE_TIMEOUT: Duration = Duration::from_millis(500);

fn quarantine_retirement(retirement: Retirement) {
    let mut quarantine = match QUARANTINE.lock() {
        Ok(guard) => guard,
        Err(poison) => poison.into_inner(),
    };
    quarantine.push(retirement);
}

fn try_send_retirement_bounded<T, R>(
    sender: &SyncSender<LifecycleMessage<T, R>>,
    signal: &crate::WakeSignal,
    mut retirement: R,
    mut cleanup: Option<crate::candidate_custody::CandidateRoot>,
    timeout: Duration,
) -> Result<(), R> {
    let deadline = std::time::Instant::now() + timeout;
    let mut backoff = Duration::from_millis(1);
    loop {
        let seen = signal.snapshot();
        match sender.try_send(LifecycleMessage::Retire(retirement, cleanup)) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Full(LifecycleMessage::Retire(value, root))) => {
                let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now())
                else {
                    return Err(value);
                };
                if remaining.is_zero() {
                    return Err(value);
                }
                retirement = value;
                cleanup = root;
                signal.wait_since(seen, remaining.min(backoff));
                backoff = (backoff * 2).min(Duration::from_millis(20));
            }
            Err(TrySendError::Disconnected(LifecycleMessage::Retire(value, _))) => {
                return Err(value);
            }
            Err(
                TrySendError::Full(LifecycleMessage::Open(_) | LifecycleMessage::Cleanup(_))
                | TrySendError::Disconnected(
                    LifecycleMessage::Open(_) | LifecycleMessage::Cleanup(_),
                ),
            ) => return Ok(()),
        }
    }
}

#[cfg(feature = "worker-test-support")]
pub(crate) fn notify_retirement_progress() {
    RETIREMENT_PROGRESS.notify();
}

pub(crate) struct Lease;
impl Lease {
    pub fn acquire() -> Result<Self, String> {
        service()?;
        Self::try_acquire().ok_or_else(|| "audio output is open or still shutting down".into())
    }

    fn try_acquire() -> Option<Self> {
        OCCUPIED
            .compare_exchange(false, true, AcqRel, Acquire)
            .ok()
            .map(|_| Self)
    }

    #[cfg(feature = "worker-test-support")]
    pub(crate) fn release_generation() -> u64 {
        LEASE_SIGNAL.snapshot()
    }

    #[cfg(feature = "worker-test-support")]
    pub(crate) fn wait_released_since(seen: u64, timeout: Duration) -> u64 {
        LEASE_SIGNAL.wait_since(seen, timeout)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        OCCUPIED.store(false, Release);
        LEASE_SIGNAL.notify();
    }
}

/// Only lifecycle's completed stream-handle frontier constructs this witness.
/// Missing/exposed handles and pending/panicking Drop cannot produce one.
pub(crate) struct CompletedStreamHandle {
    root: u64,
}
impl CompletedStreamHandle {
    pub(crate) fn matches(&self, root: u64) -> bool {
        self.root == root
    }
}
struct Retirement {
    stream: Option<cpal::Stream>,
    #[cfg(feature = "worker-test-support")]
    headless_backend: Option<()>,
    #[cfg(feature = "worker-test-support")]
    headless: bool,
    spectrum_reaper: Option<SpectrumReaper>,
    _lease: Lease,
    native: Option<crate::native_callback_owner::NativeRetirement>,
    backend_exposed: bool,
    stream_drop_pending: bool,
    stream_disposed: bool,
}

pub(crate) struct StreamOwner {
    retirement: Option<Retirement>,
}
impl StreamOwner {
    pub fn new(stream: cpal::Stream, lease: Lease) -> Self {
        Self::with_spectrum(stream, lease, None)
    }

    pub fn with_spectrum(
        stream: cpal::Stream,
        lease: Lease,
        spectrum_reaper: Option<SpectrumReaper>,
    ) -> Self {
        Self {
            retirement: Some(Retirement {
                stream: Some(stream),
                #[cfg(feature = "worker-test-support")]
                headless_backend: None,
                #[cfg(feature = "worker-test-support")]
                headless: false,
                spectrum_reaper,
                _lease: lease,
                native: None,
                backend_exposed: true,
                stream_drop_pending: false,
                stream_disposed: false,
            }),
        }
    }
    pub(crate) fn prepared_custody(
        lease: Lease,
        spectrum_reaper: Option<SpectrumReaper>,
        native: crate::native_callback_owner::NativeRetirement,
    ) -> Self {
        native.bind_spectrum_reaper(spectrum_reaper.as_ref());
        Self::unexposed_custody(lease, spectrum_reaper, Some(native))
    }
    pub(crate) fn failed_preparation_custody(
        lease: Lease,
        spectrum_reaper: Option<SpectrumReaper>,
    ) -> Self {
        Self::unexposed_custody(lease, spectrum_reaper, None)
    }
    fn unexposed_custody(
        lease: Lease,
        spectrum_reaper: Option<SpectrumReaper>,
        native: Option<crate::native_callback_owner::NativeRetirement>,
    ) -> Self {
        Self {
            retirement: Some(Retirement {
                stream: None,
                #[cfg(feature = "worker-test-support")]
                headless_backend: None,
                #[cfg(feature = "worker-test-support")]
                headless: false,
                spectrum_reaper,
                _lease: lease,
                native,
                backend_exposed: false,
                stream_drop_pending: false,
                stream_disposed: false,
            }),
        }
    }
    #[cfg(feature = "worker-test-support")]
    pub(crate) fn expose_headless_backend(&mut self) {
        if let Some(retirement) = self.retirement.as_mut() {
            retirement.headless = true;
            retirement.headless_backend = Some(());
            retirement.backend_exposed = true;
        }
    }
    pub(crate) fn set_stream(&mut self, stream: cpal::Stream) {
        if let Some(retirement) = self.retirement.as_mut() {
            retirement.stream = Some(stream);
            retirement.backend_exposed = true;
        }
    }
    /// Control-only borrow from the original backend custody. No ownership or
    /// retirement authority transfers to the device timing query.
    #[cfg(target_os = "macos")]
    pub(crate) fn stream_on_control(&self) -> Option<&cpal::Stream> {
        self.retirement.as_ref()?.stream.as_ref()
    }

    pub(crate) fn play(&self) -> Result<(), String> {
        self.retirement
            .as_ref()
            .and_then(|r| r.stream.as_ref())
            .ok_or_else(|| "audio stream is unavailable".to_owned())?
            .play()
            .map_err(|error| error.to_string())
    }
}
impl Drop for StreamOwner {
    fn drop(&mut self) {
        let Some(retirement) = self.retirement.take() else {
            return;
        };
        if let Some(reaper) = retirement.spectrum_reaper.as_ref() {
            reaper.request_stop();
        }
        let cleanup = retirement.native.as_ref().map(|native| native.root());
        if let Some(root) = cleanup.as_ref() {
            root.announce_retirement();
        }
        // Capacity three: one Open, one coalesced Cleanup, one leased Retire.
        // Cleanup send and retirement announcement serialize on the root bank.
        // Retry transient QueueFull briefly on control so momentary contention
        // never quarantines a healthy stream or bricks audio for the process.
        let retirement = match service() {
            Ok(sender) => {
                match try_send_retirement_bounded(
                    sender,
                    &SERVICE_QUEUE_SIGNAL,
                    retirement,
                    cleanup,
                    RETIRE_ENQUEUE_TIMEOUT,
                ) {
                    Ok(()) => return,
                    Err(value) => value,
                }
            }
            Err(_) => retirement,
        };
        if let Some(reaper) = retirement.spectrum_reaper.as_ref() {
            reaper.request_stop();
        }
        if let Some(native) = retirement.native.as_ref() {
            native.fail_retained_receipts();
        }
        quarantine_retirement(retirement);
        LIFECYCLE_STATUS.fail(AudioLifecycleFailure::Retirement);
    }
}
