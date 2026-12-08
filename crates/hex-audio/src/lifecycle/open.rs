//! Recovery and worker open queues, lifecycle service thread, and owner-fence dispatch.

use super::retirement::retire_prepared_output;
use super::{
    AudioLifecycleFailure, LIFECYCLE_STATUS, Lease, LifecycleStatus, OCCUPIED, OPEN_STATE,
    Retirement, SERVICE, SERVICE_QUEUE_SIGNAL, cleanup_failure,
};
use crate::device::{
    Opened, PreparedOutput, PreparedOutputKind, WorkerOutputProfile, WorkerPreparedOutput,
};
use crate::open_outcome::OutputOpenError;
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{AcqRel, Acquire, Release},
        },
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryOpenError {
    InvalidRate,
    Busy,
    QueueFull,
    WorkerClosed,
}
impl fmt::Display for RecoveryOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRate => write!(
                f,
                "recovery sample rate must be {}..{} hz",
                hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE,
                hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE,
            ),
            Self::Busy => f.write_str("audio recovery open is already pending"),
            Self::QueueFull => f.write_str("audio lifecycle queue is full"),
            Self::WorkerClosed => f.write_str("audio lifecycle worker is unavailable"),
        }
    }
}
impl std::error::Error for RecoveryOpenError {}

/// One nonblocking result slot for a requested output open.
pub struct RecoveryOpen {
    waiter: OpenWaiter<Opened>,
}
impl RecoveryOpen {
    /// Poll once; `None` means the lifecycle worker is still preparing the output.
    pub fn try_take(
        &mut self,
    ) -> Result<Option<Result<PreparedOutput, OutputOpenError>>, RecoveryOpenError> {
        Ok(self.waiter.try_take()?.map(|result| {
            result.and_then(|opened| opened.into_legacy().map_err(OutputOpenError::from))
        }))
    }
}

/// Worker-only completion on the same exclusive lifecycle open lane.
/// It must be polled and retained on the Session worker, never delivered to UI.
pub struct WorkerRecoveryOpen {
    waiter: OpenWaiter<Opened>,
}
impl WorkerRecoveryOpen {
    pub fn try_take(
        &mut self,
    ) -> Result<Option<Result<WorkerPreparedOutput, OutputOpenError>>, RecoveryOpenError> {
        Ok(self.waiter.try_take()?.map(|result| {
            result.and_then(|opened| opened.into_worker().map_err(OutputOpenError::from))
        }))
    }

    /// Block on the lifecycle open channel up to `timeout`, waking immediately
    /// when the open worker delivers its result instead of sleep-polling.
    pub fn wait_take_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<Option<Result<WorkerPreparedOutput, OutputOpenError>>, RecoveryOpenError> {
        Ok(self.waiter.wait_take_timeout(timeout)?.map(|result| {
            result.and_then(|opened| opened.into_worker().map_err(OutputOpenError::from))
        }))
    }
}

/// Queue a virgin worker-owned output. None negotiates the initial device rate;
/// Some validates the current document rate before exposing callbacks.
pub fn request_worker_open(
    expected_sample_rate: Option<u32>,
) -> Result<WorkerRecoveryOpen, RecoveryOpenError> {
    request_worker_open_with_profile(expected_sample_rate, WorkerOutputProfile::DeviceDefault)
}
/// Explicit profile on the same exclusive lifecycle lane. A finite plugin
/// profile must be selected before callback exposure; it grants no graph or
/// foreign-resource admission and does not measure delivered callback extent.
pub fn request_worker_open_with_profile(
    expected_sample_rate: Option<u32>,
    profile: WorkerOutputProfile,
) -> Result<WorkerRecoveryOpen, RecoveryOpenError> {
    request_worker_open_kind(expected_sample_rate, profile, false)
}

/// Queue an output with its reliable action reader selected before callback
/// exposure. This uses the same bounded exclusive lane and abandonment custody
/// as the ordinary worker open; callers must take and drain the unique reader.
pub fn request_worker_open_with_reliable_action_outcomes(
    expected_sample_rate: Option<u32>,
    profile: WorkerOutputProfile,
) -> Result<WorkerRecoveryOpen, RecoveryOpenError> {
    request_worker_open_with_selection(
        expected_sample_rate,
        profile,
        crate::output_devices::OutputDeviceSelection::default(),
        true,
    )
}

/// Queue a worker-owned output using an explicit output device UID and/or hardware
/// buffer size selection on the same exclusive lifecycle lane.
pub fn request_worker_open_with_selection(
    expected_sample_rate: Option<u32>,
    profile: WorkerOutputProfile,
    selection: crate::output_devices::OutputDeviceSelection,
    reliable: bool,
) -> Result<WorkerRecoveryOpen, RecoveryOpenError> {
    if expected_sample_rate
        .is_some_and(|rate| !hex_lattice_contract::is_supported_device_sample_rate(rate))
    {
        return Err(RecoveryOpenError::InvalidRate);
    }
    let sender = service().map_err(|_| RecoveryOpenError::WorkerClosed)?;
    let kind = if reliable {
        PreparedOutputKind::WorkerReliable(profile)
    } else {
        PreparedOutputKind::Worker(profile)
    };
    let waiter =
        enqueue_open_kind_with_selection(sender, state(), expected_sample_rate, kind, selection)?;
    Ok(WorkerRecoveryOpen { waiter })
}

pub(super) fn request_worker_open_kind(
    expected_sample_rate: Option<u32>,
    profile: WorkerOutputProfile,
    reliable: bool,
) -> Result<WorkerRecoveryOpen, RecoveryOpenError> {
    request_worker_open_with_selection(
        expected_sample_rate,
        profile,
        crate::output_devices::OutputDeviceSelection::default(),
        reliable,
    )
}

#[cfg(test)]
pub(super) fn enqueue_worker_open<T: Send + 'static, R: Send + 'static>(
    sender: &SyncSender<LifecycleMessage<T, R>>,
    state: &Arc<OpenState>,
    expected_sample_rate: Option<u32>,
    profile: WorkerOutputProfile,
    reliable: bool,
) -> Result<OpenWaiter<T>, RecoveryOpenError> {
    let kind = if reliable {
        PreparedOutputKind::WorkerReliable(profile)
    } else {
        PreparedOutputKind::Worker(profile)
    };
    enqueue_open_kind(sender, state, expected_sample_rate, kind)
}

/// Queue a default-device reopen for the expected project rate without waiting.
/// Drop the handle to abandon interest in its result; any late stream is retired
/// by the lifecycle worker.
pub fn request_recovery_open(expected_sample_rate: u32) -> Result<RecoveryOpen, RecoveryOpenError> {
    if !hex_lattice_contract::is_supported_device_sample_rate(expected_sample_rate) {
        return Err(RecoveryOpenError::InvalidRate);
    }
    request_open(Some(expected_sample_rate))
}

/// Queue the first default-device open without assuming a project sample rate.
/// The returned output reports the device's actual negotiated rate.
pub fn request_initial_open() -> Result<RecoveryOpen, RecoveryOpenError> {
    request_open(None)
}

pub(super) fn request_open(
    expected_sample_rate: Option<u32>,
) -> Result<RecoveryOpen, RecoveryOpenError> {
    let sender = service().map_err(|_| RecoveryOpenError::WorkerClosed)?;
    let waiter = enqueue_open_kind(
        sender,
        state(),
        expected_sample_rate,
        PreparedOutputKind::Legacy,
    )?;
    Ok(RecoveryOpen { waiter })
}

pub(super) struct OpenState {
    next_id: AtomicU64,
    pub(super) reserved: AtomicU64,
    pub(super) in_service: AtomicBool,
}
impl OpenState {
    pub(super) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            reserved: AtomicU64::new(0),
            in_service: AtomicBool::new(false),
        }
    }

    fn release(&self, id: u64) {
        let _ = self.reserved.compare_exchange(id, 0, AcqRel, Acquire);
    }
}

fn state() -> &'static Arc<OpenState> {
    OPEN_STATE.get_or_init(|| Arc::new(OpenState::new()))
}

pub(super) struct OpenWaiter<T> {
    receiver: Receiver<Result<T, OutputOpenError>>,
    state: Arc<OpenState>,
    id: u64,
    canceled: Arc<AtomicBool>,
    consumed: Arc<AtomicBool>,
    abandoned: Arc<AtomicBool>,
    released: bool,
}
impl<T> OpenWaiter<T> {
    pub(super) fn try_take(
        &mut self,
    ) -> Result<Option<Result<T, OutputOpenError>>, RecoveryOpenError> {
        match self.receiver.try_recv() {
            Ok(result) => {
                self.consumed.store(true, Release);
                self.released = true;
                Ok(Some(result))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.abandoned.store(true, Release);
                self.canceled.store(true, Release);
                // The lifecycle thread is gone, so it cannot finish this reservation.
                // No queued operation can still produce a late stream in this case.
                self.state.release(self.id);
                self.state.in_service.store(false, Release);
                self.released = true;
                Err(RecoveryOpenError::WorkerClosed)
            }
        }
    }

    pub(super) fn wait_take_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<Option<Result<T, OutputOpenError>>, RecoveryOpenError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(result) => {
                self.consumed.store(true, Release);
                self.released = true;
                Ok(Some(result))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.abandoned.store(true, Release);
                self.canceled.store(true, Release);
                self.state.release(self.id);
                self.state.in_service.store(false, Release);
                self.released = true;
                Err(RecoveryOpenError::WorkerClosed)
            }
        }
    }

    fn abandon(&mut self) {
        if !self.released {
            self.canceled.store(true, Release);
            self.abandoned.store(true, Release);
            self.released = true;
        }
    }
}
impl<T> Drop for OpenWaiter<T> {
    fn drop(&mut self) {
        self.abandon();
    }
}

#[cfg(test)]
pub(super) fn enqueue_open<T: Send + 'static, R: Send + 'static>(
    sender: &SyncSender<LifecycleMessage<T, R>>,
    state: &Arc<OpenState>,
    expected_sample_rate: Option<u32>,
) -> Result<OpenWaiter<T>, RecoveryOpenError> {
    enqueue_open_kind(
        sender,
        state,
        expected_sample_rate,
        PreparedOutputKind::Legacy,
    )
}

pub(super) fn enqueue_open_kind<T: Send + 'static, R: Send + 'static>(
    sender: &SyncSender<LifecycleMessage<T, R>>,
    state: &Arc<OpenState>,
    expected_sample_rate: Option<u32>,
    kind: PreparedOutputKind,
) -> Result<OpenWaiter<T>, RecoveryOpenError> {
    enqueue_open_kind_with_selection(
        sender,
        state,
        expected_sample_rate,
        kind,
        crate::output_devices::OutputDeviceSelection::default(),
    )
}

pub(super) fn enqueue_open_kind_with_selection<T: Send + 'static, R: Send + 'static>(
    sender: &SyncSender<LifecycleMessage<T, R>>,
    state: &Arc<OpenState>,
    expected_sample_rate: Option<u32>,
    kind: PreparedOutputKind,
    selection: crate::output_devices::OutputDeviceSelection,
) -> Result<OpenWaiter<T>, RecoveryOpenError> {
    if state.in_service.load(Acquire) {
        return Err(RecoveryOpenError::Busy);
    }
    let id = state.next_id.fetch_add(1, AcqRel).max(1);
    state
        .reserved
        .compare_exchange(0, id, AcqRel, Acquire)
        .map_err(|_| RecoveryOpenError::Busy)?;
    if state
        .in_service
        .compare_exchange(false, true, AcqRel, Acquire)
        .is_err()
    {
        state.release(id);
        return Err(RecoveryOpenError::Busy);
    }

    let (completion, receiver) = mpsc::sync_channel(1);
    let canceled = Arc::new(AtomicBool::new(false));
    let consumed = Arc::new(AtomicBool::new(false));
    let abandoned = Arc::new(AtomicBool::new(false));
    let request = OpenRequest {
        id,
        expected_sample_rate,
        kind,
        selection,
        completion,
        canceled: Arc::clone(&canceled),
        consumed: Arc::clone(&consumed),
        abandoned: Arc::clone(&abandoned),
        state: Arc::clone(state),
    };
    match sender.try_send(LifecycleMessage::Open(request)) {
        Ok(()) => Ok(OpenWaiter {
            receiver,
            state: Arc::clone(state),
            id,
            canceled,
            consumed,
            abandoned,
            released: false,
        }),
        Err(TrySendError::Full(LifecycleMessage::Open(request))) => {
            finish_request(&request);
            Err(RecoveryOpenError::QueueFull)
        }
        Err(TrySendError::Disconnected(LifecycleMessage::Open(request))) => {
            finish_request(&request);
            Err(RecoveryOpenError::WorkerClosed)
        }
        Err(TrySendError::Full(LifecycleMessage::Retire(_, _)))
        | Err(TrySendError::Disconnected(LifecycleMessage::Retire(_, _)))
        | Err(TrySendError::Full(LifecycleMessage::Cleanup(_)))
        | Err(TrySendError::Disconnected(LifecycleMessage::Cleanup(_))) => {
            state.in_service.store(false, Release);
            state.release(id);
            Err(RecoveryOpenError::QueueFull)
        }
    }
}

pub(super) struct OpenRequest<T> {
    id: u64,
    pub(super) expected_sample_rate: Option<u32>,
    pub(super) kind: PreparedOutputKind,
    selection: crate::output_devices::OutputDeviceSelection,
    completion: SyncSender<Result<T, OutputOpenError>>,
    canceled: Arc<AtomicBool>,
    consumed: Arc<AtomicBool>,
    abandoned: Arc<AtomicBool>,
    state: Arc<OpenState>,
}
pub(super) fn finish_request<T>(request: &OpenRequest<T>) {
    request.state.in_service.store(false, Release);
    request.state.release(request.id);
}

pub(super) enum LifecycleMessage<T, R> {
    Retire(R, Option<crate::candidate_custody::CandidateRoot>),
    Cleanup(crate::candidate_custody::CandidateRoot),
    Open(OpenRequest<T>),
}

#[cfg(test)]
pub(super) fn run_lifecycle<T: Send + 'static, R: Send + 'static>(
    receiver: Receiver<LifecycleMessage<T, R>>,
    is_occupied: impl Fn() -> bool,
    mut try_open: impl FnMut(Option<u32>) -> Option<Result<T, OutputOpenError>>,
    retire: impl FnMut(R),
) {
    run_lifecycle_selected(receiver, is_occupied, |rate, _| try_open(rate), retire)
}

#[cfg(test)]
pub(super) fn run_lifecycle_selected<T: Send + 'static, R: Send + 'static>(
    receiver: Receiver<LifecycleMessage<T, R>>,
    is_occupied: impl Fn() -> bool,
    try_open: impl FnMut(Option<u32>, PreparedOutputKind) -> Option<Result<T, OutputOpenError>>,
    retire: impl FnMut(R),
) {
    run_lifecycle_observed(
        receiver,
        is_occupied,
        try_open,
        retire,
        &LifecycleStatus::new(),
    )
}

#[cfg(test)]
pub(super) fn run_lifecycle_observed<T: Send + 'static, R: Send + 'static>(
    receiver: Receiver<LifecycleMessage<T, R>>,
    is_occupied: impl Fn() -> bool,
    mut try_open: impl FnMut(Option<u32>, PreparedOutputKind) -> Option<Result<T, OutputOpenError>>,
    retire: impl FnMut(R),
    status: &LifecycleStatus,
) {
    run_lifecycle_observed_with_selection(
        receiver,
        is_occupied,
        |rate, kind, _| try_open(rate, kind),
        retire,
        status,
        &crate::WakeSignal::new(),
    )
}

pub(super) fn run_lifecycle_observed_with_selection<T: Send + 'static, R: Send + 'static>(
    receiver: Receiver<LifecycleMessage<T, R>>,
    is_occupied: impl Fn() -> bool,
    mut try_open: impl FnMut(
        Option<u32>,
        PreparedOutputKind,
        &crate::output_devices::OutputDeviceSelection,
    ) -> Option<Result<T, OutputOpenError>>,
    mut retire: impl FnMut(R),
    status: &LifecycleStatus,
    queue_signal: &crate::WakeSignal,
) {
    enum Phase {
        Queued,
        Delivered,
    }
    struct Active<T> {
        request: OpenRequest<T>,
        phase: Phase,
    }
    let mut active: Option<Active<T>> = None;
    let mut cleanup: Option<crate::candidate_custody::CandidateRoot> = None;
    // On an impossible mismatched-root dispatch, retain all owning messages
    // instead of releasing a lease or replacing the pending root, and block on
    // channel receive instead of spinning in a 250 ms sleep loop.
    let mut failed_retirement: Option<R> = None;
    let mut extra_failed_retirements: Vec<R> = Vec::new();
    let mut failed_cleanup: Option<crate::candidate_custody::CandidateRoot> = None;
    loop {
        if failed_retirement.is_some() || failed_cleanup.is_some() {
            if let Some(current) = active.take() {
                current.request.abandoned.store(true, Release);
                finish_request(&current.request);
                let _ = current
                    .request
                    .completion
                    .try_send(Err("audio lifecycle ownership mismatch".into()));
            }
            match receiver.recv() {
                Ok(LifecycleMessage::Open(request)) => {
                    queue_signal.notify();
                    request.abandoned.store(true, Release);
                    finish_request(&request);
                    let _ = request
                        .completion
                        .try_send(Err("audio lifecycle ownership mismatch".into()));
                }
                Ok(LifecycleMessage::Retire(value, root)) => {
                    queue_signal.notify();
                    if failed_retirement.is_none() {
                        failed_retirement = Some(value);
                    } else {
                        extra_failed_retirements.push(value);
                    }
                    if let Some(root) = root
                        && failed_cleanup.is_none()
                    {
                        failed_cleanup = Some(root);
                    }
                }
                Ok(LifecycleMessage::Cleanup(root)) => {
                    queue_signal.notify();
                    if failed_cleanup.is_none() {
                        failed_cleanup = Some(root);
                    }
                }
                Err(_) => {
                    queue_signal.notify();
                    return;
                }
            }
            continue;
        }
        if let Some(root) = cleanup.as_ref() {
            root.advance_on_control();
            if root.cleanup_failed() {
                status.fail(cleanup_failure(root));
            }
            if root.job_idle() {
                cleanup = None;
            }
        }
        if let Some(current) = active.as_mut() {
            match current.phase {
                Phase::Queued if current.request.canceled.load(Acquire) => {
                    if !is_occupied() {
                        finish_request(&current.request);
                        active = None;
                    }
                }
                Phase::Queued => {
                    if let Some(result) = try_open(
                        current.request.expected_sample_rate,
                        current.request.kind,
                        &current.request.selection,
                    ) {
                        if current.request.canceled.load(Acquire) {
                            drop(result);
                            current.phase = Phase::Delivered;
                        } else {
                            match current.request.completion.try_send(result) {
                                Ok(()) => current.phase = Phase::Delivered,
                                Err(
                                    TrySendError::Full(result) | TrySendError::Disconnected(result),
                                ) => {
                                    drop(result);
                                    current.request.abandoned.store(true, Release);
                                    current.phase = Phase::Delivered;
                                }
                            }
                        }
                    }
                }
                Phase::Delivered if current.request.consumed.load(Acquire) => {
                    finish_request(&current.request);
                    active = None;
                }
                Phase::Delivered if current.request.abandoned.load(Acquire) && !is_occupied() => {
                    finish_request(&current.request);
                    active = None;
                }
                Phase::Delivered => {}
            }
        }

        let next = if active.is_none() && cleanup.is_none() {
            receiver
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            receiver.recv_timeout(Duration::from_millis(5))
        };
        match next {
            Ok(LifecycleMessage::Retire(value, root)) => {
                queue_signal.notify();
                if let Some(root) = root {
                    if mismatched_cleanup(cleanup.as_ref(), &root, status) {
                        failed_retirement = Some(value);
                        failed_cleanup = Some(root);
                        continue;
                    }
                    // FIFO + announcement-before-enqueue ensures no old cleanup
                    // can trail this Retire or overlap the next output's lease.
                    cleanup = None;
                    root.adopt_retirement_job();
                }
                retire(value);
            }
            Ok(LifecycleMessage::Cleanup(root)) => {
                queue_signal.notify();
                if mismatched_cleanup(cleanup.as_ref(), &root, status) {
                    failed_cleanup = Some(root);
                    continue;
                }
                if cleanup.is_none() {
                    cleanup = Some(root);
                }
            }
            Ok(LifecycleMessage::Open(request)) => {
                queue_signal.notify();
                if active.is_none() {
                    active = Some(Active {
                        request,
                        phase: Phase::Queued,
                    });
                } else {
                    request.abandoned.store(true, Release);
                    finish_request(&request);
                    let _ = request
                        .completion
                        .try_send(Err("another recovery open is pending".into()));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                queue_signal.notify();
                return;
            }
        }
    }
}

pub(super) fn mismatched_cleanup(
    pending: Option<&crate::candidate_custody::CandidateRoot>,
    incoming: &crate::candidate_custody::CandidateRoot,
    status: &LifecycleStatus,
) -> bool {
    let mismatched = pending.is_some_and(|pending| !pending.same_root(incoming));
    if mismatched {
        status.fail(AudioLifecycleFailure::MismatchedOwner);
    }
    mismatched
}

pub(super) fn service() -> Result<&'static SyncSender<LifecycleMessage<Opened, Retirement>>, String>
{
    SERVICE
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<LifecycleMessage<Opened, Retirement>>(3);
            thread::Builder::new()
                .name("hex-audio-lifecycle".into())
                // Retirement can synchronously collect a bounded controller
                // page through the native host. Reserve this control thread's
                // stack independently of the process default and audio callback.
                .stack_size(8 * 1024 * 1024)
                .spawn(move || {
                    run_lifecycle_observed_with_selection(
                        receiver,
                        || OCCUPIED.load(Acquire),
                        |expected_rate, kind, selection| {
                            let lease = Lease::try_acquire()?;
                            Some(crate::device::open_prepared_with_selection(
                                expected_rate,
                                selection,
                                lease,
                                kind,
                            ))
                        },
                        retire_prepared_output,
                        &LIFECYCLE_STATUS,
                        &SERVICE_QUEUE_SIGNAL,
                    );
                })
                .map_err(|error| format!("could not start audio lifecycle worker: {error}"))?;
            Ok(sender)
        })
        .as_ref()
        .map_err(Clone::clone)
}
