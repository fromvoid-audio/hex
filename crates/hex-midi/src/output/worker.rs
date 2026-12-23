//! Control-side MIDI output worker, active-note ledger, handle, and deterministic cleanup.
use super::cleanup::{
    ActiveOutput, CleanupOutcome, OUTPUT_RELEASE_RETRY_INTERVAL, emit_cleanup,
    flush_pending_retries,
};
use super::protocol::{
    EncodedMidiMessage, MAX_OUTPUT_PORT_NAME_BYTES, MAX_OUTPUT_PORTS, OUTPUT_MAX_EVENTS_PER_DRAIN,
    OutputBackend, OutputCommand, OutputConnectionState, OutputEvent, OutputPort, OutputSendError,
};
use super::queue::{OutputProducer, QueuedOutputItem, SharedOutputHandoff};
use crate::output_native;
use crate::wake::{IdleBackoff, WorkerWake};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender, TryRecvError},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const OUTPUT_COMMAND_CAPACITY: usize = 4;
const OUTPUT_EVENT_CAPACITY: usize = 4;
const OUTPUT_ACTIVE_POLL_INTERVAL: Duration = Duration::from_micros(500);
const OUTPUT_ACTIVE_WINDOW: Duration = Duration::from_millis(50);
const OUTPUT_IDLE_BACKOFF_SCHEDULE: &[Duration] = &[
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
    Duration::from_millis(50),
];
const OUTPUT_RETRY_INTERVAL: Duration = Duration::from_millis(20);
const OUTPUT_PRESENCE_FALLBACK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
struct OutputOutbox {
    ports: Option<(u64, Result<Vec<OutputPort>, String>)>,
    connection: Option<(u64, Result<OutputConnectionState, String>)>,
}

impl OutputOutbox {
    fn retain(&mut self, event: OutputEvent) {
        match event {
            OutputEvent::Ports { request_id, result } => {
                if self
                    .ports
                    .as_ref()
                    .is_none_or(|(held, _)| *held <= request_id)
                {
                    self.ports = Some((request_id, result));
                }
            }
            OutputEvent::Connection { activation, result } => {
                if self
                    .connection
                    .as_ref()
                    .is_none_or(|(held, _)| *held <= activation)
                {
                    self.connection = Some((activation, result));
                }
            }
        }
    }

    fn flush(&mut self, events: &SyncSender<OutputEvent>) {
        let ports = self
            .ports
            .take()
            .map(|(request_id, result)| OutputEvent::Ports { request_id, result });
        let connection = self
            .connection
            .take()
            .map(|(activation, result)| OutputEvent::Connection { activation, result });
        for event in [ports, connection].into_iter().flatten() {
            match events.try_send(event) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(event)) => self.retain(event),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    *self = Self::default();
                    return;
                }
            }
        }
    }

    fn send(&mut self, events: &SyncSender<OutputEvent>, event: OutputEvent) {
        self.retain(event);
        self.flush(events);
    }

    fn has_pending(&self) -> bool {
        self.ports.is_some() || self.connection.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputWait {
    ParkIndefinitely,
    Timeout(Duration),
}

pub(super) fn compute_output_wait(
    has_active_connection: bool,
    has_pending_outbox: bool,
    idle_parked: bool,
    backoff: &mut IdleBackoff,
) -> OutputWait {
    if !has_active_connection || idle_parked {
        if has_pending_outbox {
            OutputWait::Timeout(OUTPUT_RETRY_INTERVAL)
        } else {
            OutputWait::ParkIndefinitely
        }
    } else {
        let poll = backoff.next_wait();
        if has_pending_outbox {
            OutputWait::Timeout(poll.min(OUTPUT_RETRY_INTERVAL))
        } else {
            OutputWait::Timeout(poll)
        }
    }
}

struct OutputSignal {
    stopping: AtomicBool,
    command_epoch: AtomicU64,
    idle_park: AtomicBool,
    wake_epoch: AtomicU64,
    wake: Arc<WorkerWake>,
    #[cfg(test)]
    park_count: AtomicU64,
}

impl OutputSignal {
    fn new() -> Self {
        Self {
            stopping: AtomicBool::new(false),
            command_epoch: AtomicU64::new(0),
            idle_park: AtomicBool::new(false),
            wake_epoch: AtomicU64::new(0),
            wake: Arc::new(WorkerWake::new()),
            #[cfg(test)]
            park_count: AtomicU64::new(0),
        }
    }
}

enum OutputRequest {
    Command(OutputCommand),
    Shutdown,
}

/// Cloneable control-side command/event handle to one [`OutputWorker`].
#[derive(Clone)]
pub struct OutputHandle {
    commands: SyncSender<OutputRequest>,
    events: Arc<std::sync::Mutex<Receiver<OutputEvent>>>,
    signal: Arc<OutputSignal>,
}

impl OutputHandle {
    pub fn send(&self, command: OutputCommand) -> Result<(), &'static str> {
        match self.commands.try_send(OutputRequest::Command(command)) {
            Ok(()) => {
                self.signal.command_epoch.fetch_add(1, Ordering::SeqCst);
                self.signal.wake.unpark_if_parked();
                Ok(())
            }
            Err(_) => Err("midi output worker is busy or unavailable"),
        }
    }

    /// Enables or disables indefinite idle parking when an output port is open
    /// and no outbound MIDI events are expected (for example while transport is
    /// stopped). Passing `false` immediately wakes the worker into its active
    /// sub-millisecond polling window.
    pub fn set_idle_park(&self, idle: bool) {
        let prev = self.signal.idle_park.swap(idle, Ordering::SeqCst);
        if !idle {
            self.signal.wake_epoch.fetch_add(1, Ordering::SeqCst);
            self.signal.wake.unpark_if_parked();
        } else if !prev {
            self.signal.wake.unpark_if_parked();
        }
    }

    /// Control-side wake hint that immediately wakes a parked or backed-off
    /// output worker and resets it into its active sub-millisecond window.
    pub fn wake(&self) {
        self.signal.wake_epoch.fetch_add(1, Ordering::SeqCst);
        self.signal.wake.unpark_if_parked();
    }

    pub fn try_event(&self) -> Result<OutputEvent, TryRecvError> {
        self.events
            .lock()
            .map_err(|_| TryRecvError::Disconnected)?
            .try_recv()
    }
}

fn validate_port(port: &OutputPort) -> Result<(), String> {
    if port.name.is_empty() || port.name.len() > MAX_OUTPUT_PORT_NAME_BYTES {
        return Err("midi output port name is invalid".into());
    }
    Ok(())
}

fn validate_discovered_ports(ports: Vec<OutputPort>) -> Result<Vec<OutputPort>, String> {
    if ports.len() > MAX_OUTPUT_PORTS {
        return Err("midi output exceeds 127 ports".into());
    }
    for port in &ports {
        validate_port(port)?;
    }
    Ok(ports)
}

/// Finish a drain decision from the sole consumer's first normal-lane peek.
/// Only the producer may advance either queue between that peek and this call.
pub(super) fn pop_next_in_order(
    handoff: &SharedOutputHandoff,
    normal: Option<QueuedOutputItem>,
) -> Option<QueuedOutputItem> {
    let Some(priority) = handoff.priority.peek() else {
        return normal.and_then(|_| handoff.normal.pop());
    };
    // Acquiring the spill also observes all earlier normal pushes. If the
    // first peek found an empty lane, it may have filled before that spill.
    if normal
        .or_else(|| handoff.normal.peek())
        .is_some_and(|item| item.sequence <= priority.sequence)
    {
        handoff.normal.pop()
    } else {
        handoff.priority.pop()
    }
}

fn run_output_worker<B: OutputBackend>(
    mut backend: B,
    requests: Receiver<OutputRequest>,
    events: SyncSender<OutputEvent>,
    handoff: Arc<SharedOutputHandoff>,
    signal: Arc<OutputSignal>,
) {
    signal.wake.register_current();
    let setup_changed = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&setup_changed);
        let notify_wake = Arc::clone(&signal.wake);
        backend.install_setup_notifier(Arc::new(move || {
            flag.store(true, Ordering::SeqCst);
            notify_wake.unpark_if_parked();
        }));
    }

    let mut outbox = OutputOutbox::default();
    let mut active: Option<ActiveOutput<B::Endpoint>> = None;
    let mut highest_activation: u64 = 0;
    let mut handled_stop_epoch: u64 = handoff.stop_epoch.load(Ordering::Acquire);
    let mut handled_wake_epoch: u64 = signal.wake_epoch.load(Ordering::SeqCst);
    let mut pending_request: Option<OutputRequest> = None;
    let mut last_presence_check = Instant::now();
    let mut backoff = IdleBackoff::new(
        OUTPUT_ACTIVE_WINDOW,
        OUTPUT_ACTIVE_POLL_INTERVAL,
        OUTPUT_IDLE_BACKOFF_SCHEDULE,
    );
    let mut batch: Vec<(u64, EncodedMidiMessage)> = Vec::with_capacity(OUTPUT_MAX_EVENTS_PER_DRAIN);

    while !signal.stopping.load(Ordering::SeqCst) {
        outbox.flush(&events);

        let current_wake_epoch = signal.wake_epoch.load(Ordering::SeqCst);
        if current_wake_epoch != handled_wake_epoch {
            handled_wake_epoch = current_wake_epoch;
            backoff.record_activity();
        }

        let mut lost_endpoint = None;
        // 1. Drain bounded control commands without blocking.
        let mut seen_command_epoch = signal.command_epoch.load(Ordering::SeqCst);
        let mut shutdown_requested = false;
        for _ in 0..=OUTPUT_COMMAND_CAPACITY {
            let next = match pending_request.take() {
                Some(request) => Ok(request),
                None => requests.try_recv(),
            };
            match next {
                Ok(OutputRequest::Shutdown) => {
                    shutdown_requested = true;
                    break;
                }
                Ok(OutputRequest::Command(OutputCommand::Discover { request_id })) => {
                    let result = backend.discover().and_then(validate_discovered_ports);
                    outbox.send(&events, OutputEvent::Ports { request_id, result });
                }
                Ok(OutputRequest::Command(OutputCommand::Connect { activation, port })) => {
                    let result = if activation == 0 || activation <= highest_activation {
                        Err("stale midi output activation".into())
                    } else if let Err(error) = validate_port(&port) {
                        Err(error)
                    } else {
                        match backend.connect(&port) {
                            Ok(new_endpoint) => {
                                // Suspend producer writes before retiring the previous endpoint
                                // so old-activation events cannot bleed into the new endpoint.
                                handoff.active_activation.store(0, Ordering::Release);
                                handoff.normal.discard_all();
                                handoff.priority.discard_all();
                                handoff.panic_cleanup_activation.store(0, Ordering::Release);
                                if let Some(mut old) = active.take() {
                                    let _ = emit_cleanup(&mut backend, &mut old, &mut batch, false);
                                    backend.close(old.endpoint);
                                }
                                highest_activation = activation;
                                handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
                                last_presence_check = Instant::now();
                                let _ = setup_changed.swap(false, Ordering::SeqCst);
                                backoff.record_activity();
                                active = Some(ActiveOutput::new(activation, new_endpoint));
                                handoff
                                    .active_activation
                                    .store(activation, Ordering::Release);
                                Ok(OutputConnectionState::Connected(port))
                            }
                            Err(error) => Err(error),
                        }
                    };
                    outbox.send(&events, OutputEvent::Connection { activation, result });
                }
                Ok(OutputRequest::Command(OutputCommand::Disconnect { activation })) => {
                    if active
                        .as_ref()
                        .is_some_and(|current| current.activation == activation)
                    {
                        handoff.active_activation.store(0, Ordering::Release);
                        handoff.normal.discard_all();
                        handoff.priority.discard_all();
                        handoff.panic_cleanup_activation.store(0, Ordering::Release);
                        if let Some(mut old) = active.take() {
                            let _ = emit_cleanup(&mut backend, &mut old, &mut batch, false);
                            backend.close(old.endpoint);
                        }
                    }
                    outbox.send(
                        &events,
                        OutputEvent::Connection {
                            activation,
                            result: Ok(OutputConnectionState::Disconnected),
                        },
                    );
                }
                Ok(OutputRequest::Command(OutputCommand::Stop { activation })) => {
                    if let Some(current) = active
                        .as_mut()
                        .filter(|current| current.activation == activation)
                    {
                        handoff.normal.discard_all();
                        handoff.priority.discard_all();
                        handoff.panic_cleanup_activation.store(0, Ordering::Release);
                        handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
                        if let CleanupOutcome::Disconnected(reason) =
                            emit_cleanup(&mut backend, current, &mut batch, true)
                        {
                            lost_endpoint = Some((activation, reason));
                            break;
                        }
                        backoff.record_activity();
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutdown_requested = true;
                    break;
                }
            }
            seen_command_epoch = signal.command_epoch.load(Ordering::SeqCst);
        }
        if shutdown_requested || signal.stopping.load(Ordering::SeqCst) {
            break;
        }

        // 2. Handle priority Stop / priority-overflow cleanup and drain bounded events.
        if let Some(current) = active.as_mut().filter(|_| lost_endpoint.is_none()) {
            let current_stop = handoff.stop_epoch.load(Ordering::Acquire);
            let stop_triggered = current_stop != handled_stop_epoch && {
                handled_stop_epoch = current_stop;
                handoff.stop_activation.load(Ordering::Acquire) == current.activation
            };
            let panic_cleanup =
                handoff.panic_cleanup_activation.swap(0, Ordering::AcqRel) == current.activation;
            if stop_triggered || panic_cleanup {
                handoff.normal.discard_all();
                handoff.priority.discard_all();
                if let CleanupOutcome::Disconnected(reason) =
                    emit_cleanup(&mut backend, current, &mut batch, true)
                {
                    lost_endpoint = Some((current.activation, reason));
                }
                backoff.record_activity();
            } else {
                if let Some(reason) = flush_pending_retries(&mut backend, current, &mut batch) {
                    lost_endpoint = Some((current.activation, reason));
                }
                batch.clear();
                // A late release or cleanup would silence a newer note.
                let mut skip_batch = lost_endpoint.is_some() || current.has_pending_retry();
                if !skip_batch {
                    for _ in 0..OUTPUT_MAX_EVENTS_PER_DRAIN {
                        // Re-check Stop before every event so Stop preempts even mid-drain.
                        let latest_stop = handoff.stop_epoch.load(Ordering::Acquire);
                        let mid_stop = latest_stop != handled_stop_epoch && {
                            handled_stop_epoch = latest_stop;
                            handoff.stop_activation.load(Ordering::Acquire) == current.activation
                        };
                        let mid_panic = handoff.panic_cleanup_activation.swap(0, Ordering::AcqRel)
                            == current.activation;
                        if mid_stop || mid_panic {
                            batch.clear();
                            handoff.normal.discard_all();
                            handoff.priority.discard_all();
                            if let CleanupOutcome::Disconnected(reason) =
                                emit_cleanup(&mut backend, current, &mut batch, true)
                            {
                                lost_endpoint = Some((current.activation, reason));
                            }
                            backoff.record_activity();
                            skip_batch = true;
                            break;
                        }
                        let Some(item) = pop_next_in_order(&handoff, handoff.normal.peek()) else {
                            break;
                        };
                        // Drop any stale-activation slot pushed concurrently across a reconnect.
                        if item.activation != current.activation {
                            continue;
                        }
                        batch.push((item.timestamp_ns, item.message));
                    }
                }
                if !skip_batch && !batch.is_empty() {
                    backoff.record_activity();
                    match backend.send_batch(&mut current.endpoint, &batch) {
                        Ok(()) => {
                            for &(_, message) in &batch {
                                current.ledger.observe_sent(message);
                            }
                        }
                        Err((sent, OutputSendError::Disconnected(reason))) => {
                            let delivered_end = sent.min(batch.len());
                            for &(_, message) in &batch[..delivered_end] {
                                current.ledger.observe_sent(message);
                            }
                            lost_endpoint = Some((current.activation, reason));
                        }
                        Err((sent, OutputSendError::Transient(_))) => {
                            // Record any confirmed prefix and schedule bounded retry
                            // strictly for unsent release/cleanup messages so hardware
                            // notes do not stick without causing O(N^2) retry storms.
                            let delivered_end = sent.min(batch.len());
                            for &(_, message) in &batch[..delivered_end] {
                                current.ledger.observe_sent(message);
                            }
                            current.schedule_unsent_releases(&batch[delivered_end..]);
                        }
                    }
                    batch.clear();
                }
            }
        } else {
            // No active connection; keep queues clean.
            handoff.normal.discard_all();
            handoff.priority.discard_all();
            handoff.panic_cleanup_activation.store(0, Ordering::Release);
            handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
        }

        // 3. Check endpoint presence only on OS setup change or periodic fallback,
        // avoiding expensive CoreMIDI destination IPC enumeration on every burst.
        let setup_dirty = setup_changed.swap(false, Ordering::SeqCst);
        if lost_endpoint.is_none()
            && let Some(current) = active.as_ref()
            && (setup_dirty || last_presence_check.elapsed() >= OUTPUT_PRESENCE_FALLBACK_INTERVAL)
        {
            last_presence_check = Instant::now();
            if !backend.is_present(&current.endpoint) {
                lost_endpoint = Some((current.activation, "midi output disconnected".into()));
            }
        }

        if let Some((activation, reason)) = lost_endpoint {
            handoff.active_activation.store(0, Ordering::Release);
            handoff.normal.discard_all();
            handoff.priority.discard_all();
            handoff.panic_cleanup_activation.store(0, Ordering::Release);
            if let Some(old) = active.take() {
                backend.close(old.endpoint);
            }
            outbox.send(
                &events,
                OutputEvent::Connection {
                    activation,
                    result: Err(reason),
                },
            );
        }

        outbox.flush(&events);

        // While a retry owns delivery, queued notes wait for its deadline.
        // Stop and panic cleanup must still preempt that wait.
        let retry_pending = active.as_ref().is_some_and(ActiveOutput::has_pending_retry);
        // Use SeqCst around `wake.parked` and re-check both the event rings and the
        // `requests` command channel so Store-Load reordering on ARM64 cannot lose a wake.
        if handoff.has_pending_work(handled_stop_epoch, retry_pending)
            || setup_changed.load(Ordering::SeqCst)
            || signal.stopping.load(Ordering::SeqCst)
            || signal.command_epoch.load(Ordering::SeqCst) != seen_command_epoch
            || signal.wake_epoch.load(Ordering::SeqCst) != handled_wake_epoch
        {
            continue;
        }
        signal.wake.set_parked(true);
        let command_arrived = match requests.try_recv() {
            Ok(request) => {
                pending_request = Some(request);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                signal.wake.set_parked(false);
                break;
            }
        };
        let idle_parked = signal.idle_park.load(Ordering::SeqCst);
        if command_arrived
            || handoff.has_pending_work(handled_stop_epoch, retry_pending)
            || setup_changed.load(Ordering::SeqCst)
            || signal.stopping.load(Ordering::SeqCst)
            || signal.command_epoch.load(Ordering::SeqCst) != seen_command_epoch
            || signal.wake_epoch.load(Ordering::SeqCst) != handled_wake_epoch
        {
            signal.wake.set_parked(false);
            continue;
        }
        let pending_retry_wait = active.as_ref().and_then(|current| {
            current.has_pending_retry().then(|| {
                current
                    .next_retry_at
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(OUTPUT_RELEASE_RETRY_INTERVAL)
            })
        });
        if pending_retry_wait.is_some_and(|wait| wait.is_zero()) {
            signal.wake.set_parked(false);
            continue;
        }
        #[cfg(test)]
        signal.park_count.fetch_add(1, Ordering::Relaxed);
        let wait = match compute_output_wait(
            active.is_some(),
            outbox.has_pending(),
            idle_parked,
            &mut backoff,
        ) {
            OutputWait::ParkIndefinitely => pending_retry_wait
                .map(OutputWait::Timeout)
                .unwrap_or(OutputWait::ParkIndefinitely),
            OutputWait::Timeout(duration) => OutputWait::Timeout(
                pending_retry_wait
                    .map(|retry| duration.min(retry))
                    .unwrap_or(duration),
            ),
        };
        match wait {
            OutputWait::ParkIndefinitely => std::thread::park(),
            OutputWait::Timeout(duration) => std::thread::park_timeout(duration),
        }
        signal.wake.set_parked(false);
    }

    // Control-side shutdown: close producer, perform deterministic terminal note
    // cleanup on the active endpoint, and close endpoint before returning.
    handoff.closed.store(true, Ordering::Release);
    handoff.active_activation.store(0, Ordering::Release);
    handoff.normal.discard_all();
    handoff.priority.discard_all();
    if let Some(mut old) = active.take() {
        if backend.is_present(&old.endpoint) {
            let _ = emit_cleanup(&mut backend, &mut old, &mut batch, false);
        }
        backend.close(old.endpoint);
    }
}

/// Owner of the control-side hardware MIDI output thread.
///
/// Dropping [`OutputWorker`] signals shutdown, wakes the worker promptly,
/// releases all sounding notes and held sustain pedals on any active endpoint,
/// closes the endpoint, and joins the worker thread.
pub struct OutputWorker {
    handle: OutputHandle,
    producer: Option<OutputProducer>,
    /// Control-owned strong reference to the SPSC ring storage so dropping or
    /// returning `OutputProducer` while `OutputWorker` is alive never performs
    /// the final deallocation on the audio callback thread.
    handoff: Arc<SharedOutputHandoff>,
    signal: Arc<OutputSignal>,
    thread: Option<JoinHandle<()>>,
}

impl OutputWorker {
    /// Starts an idle hardware MIDI output worker using the host platform
    /// backend (CoreMIDI destinations on macOS; explicit unsupported refusal on
    /// other targets).
    pub fn start() -> Result<Self, String> {
        Self::start_with_backend(output_native::PlatformOutputBackend::new())
    }

    /// Starts an idle MIDI output worker driven by an explicit [`OutputBackend`]
    /// (used for deterministic synthetic endpoint fixtures and integration tests).
    pub fn start_with_backend<B: OutputBackend>(backend: B) -> Result<Self, String> {
        let (commands, requests) = mpsc::sync_channel(OUTPUT_COMMAND_CAPACITY);
        let (events, results) = mpsc::sync_channel(OUTPUT_EVENT_CAPACITY);
        let signal = Arc::new(OutputSignal::new());
        let handoff = Arc::new(SharedOutputHandoff::new());

        let thread_handoff = Arc::clone(&handoff);
        let thread_signal = Arc::clone(&signal);
        let thread = std::thread::Builder::new()
            .name("hex-midi-out".into())
            .spawn(move || {
                run_output_worker(backend, requests, events, thread_handoff, thread_signal)
            })
            .map_err(|error| error.to_string())?;

        Ok(Self {
            handle: OutputHandle {
                commands,
                events: Arc::new(std::sync::Mutex::new(results)),
                signal: Arc::clone(&signal),
            },
            producer: Some(OutputProducer::new(Arc::clone(&handoff))),
            handoff,
            signal,
            thread: Some(thread),
        })
    }

    /// Cloneable control-side command/event handle.
    pub fn handle(&self) -> OutputHandle {
        self.handle.clone()
    }

    /// Takes sole ownership of the single-producer wait-free handoff handle.
    ///
    /// Returns `None` if the single producer has already been taken.
    /// Callers should return or drop the producer before dropping
    /// [`OutputWorker`] so final ring deallocation always occurs on control.
    pub fn take_producer(&mut self) -> Option<OutputProducer> {
        self.producer.take()
    }

    /// Returns a previously taken [`OutputProducer`] to control custody.
    ///
    /// Returns `Err(producer)` if the producer does not belong to this worker
    /// or if this worker already holds its producer.
    pub fn return_producer(&mut self, producer: OutputProducer) -> Result<(), OutputProducer> {
        if self.producer.is_some() || !Arc::ptr_eq(&self.handoff, &producer.shared) {
            return Err(producer);
        }
        self.producer = Some(producer);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn handoff_for_test(&self) -> Arc<SharedOutputHandoff> {
        Arc::clone(&self.handoff)
    }

    #[cfg(test)]
    pub(super) fn wake_for_test(&self) -> Arc<WorkerWake> {
        Arc::clone(&self.signal.wake)
    }

    #[cfg(test)]
    pub(super) fn park_count_for_test(&self) -> u64 {
        self.signal.park_count.load(Ordering::Relaxed)
    }
}

impl Drop for OutputWorker {
    fn drop(&mut self) {
        self.signal.stopping.store(true, Ordering::SeqCst);
        let _ = self.handle.commands.try_send(OutputRequest::Shutdown);
        self.signal.command_epoch.fetch_add(1, Ordering::SeqCst);
        self.signal.wake.force_unpark();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
