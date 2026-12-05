//! Control-side MIDI output worker, active-note ledger, handle, and deterministic cleanup.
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
const CHANNEL_COUNT: usize = 16;
const PITCH_COUNT: usize = 128;

/// Fixed-size active-note and sustain-pedal tracker owned solely by the output
/// worker thread for deterministic terminal cleanup (zero heap allocation).
struct ActiveNoteLedger {
    counts: [u8; CHANNEL_COUNT * PITCH_COUNT],
    sustain_held: [bool; CHANNEL_COUNT],
    active_channels: u16,
}

impl Default for ActiveNoteLedger {
    fn default() -> Self {
        Self {
            counts: [0; CHANNEL_COUNT * PITCH_COUNT],
            sustain_held: [false; CHANNEL_COUNT],
            active_channels: 0,
        }
    }
}

impl ActiveNoteLedger {
    fn observe_sent(&mut self, msg: EncodedMidiMessage) {
        if msg.len < 3 {
            return;
        }
        let status = msg.bytes[0];
        let channel = usize::from(status & 0x0f);
        let d1 = msg.bytes[1];
        let d2 = msg.bytes[2];
        if d1 > 127 || d2 > 127 {
            return;
        }
        let row = channel * PITCH_COUNT;
        match status & 0xf0 {
            0x90 if d2 != 0 => {
                let count = &mut self.counts[row + usize::from(d1)];
                *count = count.saturating_add(1);
                self.active_channels |= 1_u16 << channel;
            }
            0x80 | 0x90 => {
                let count = &mut self.counts[row + usize::from(d1)];
                *count = count.saturating_sub(1);
            }
            0xb0 if d1 == 64 => {
                if d2 >= 64 {
                    self.sustain_held[channel] = true;
                    self.active_channels |= 1_u16 << channel;
                } else {
                    self.sustain_held[channel] = false;
                }
            }
            0xb0 if matches!(d1, 120 | 123..=127) => {
                self.counts[row..row + PITCH_COUNT].fill(0);
            }
            0xb0 if d1 == 121 => {
                self.sustain_held[channel] = false;
            }
            _ => {}
        }
    }

    fn drain_cleanup(&mut self, mut emit: impl FnMut(EncodedMidiMessage)) {
        for channel in 0..CHANNEL_COUNT {
            let row = channel * PITCH_COUNT;
            let mut channel_had_notes = false;
            for pitch in 0..PITCH_COUNT {
                if self.counts[row + pitch] != 0 {
                    self.counts[row + pitch] = 0;
                    channel_had_notes = true;
                    emit(EncodedMidiMessage {
                        bytes: [0x80 | (channel as u8), pitch as u8, 0],
                        len: 3,
                    });
                }
            }
            let had_sustain = self.sustain_held[channel];
            if had_sustain {
                self.sustain_held[channel] = false;
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 64, 0],
                    len: 3,
                });
            }
            if channel_had_notes || had_sustain || (self.active_channels & (1_u16 << channel) != 0)
            {
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 123, 0],
                    len: 3,
                });
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 120, 0],
                    len: 3,
                });
            }
        }
        self.active_channels = 0;
    }
}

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

struct ActiveOutput<E> {
    activation: u64,
    endpoint: E,
    ledger: ActiveNoteLedger,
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

fn emit_cleanup<B: OutputBackend>(
    backend: &mut B,
    active: &mut ActiveOutput<B::Endpoint>,
    batch: &mut Vec<(u64, EncodedMidiMessage)>,
) {
    batch.clear();
    active.ledger.drain_cleanup(|msg| {
        batch.push((0, msg));
    });
    if batch.is_empty() {
        return;
    }
    let mut offset = 0;
    while offset < batch.len() {
        match backend.send_batch(&mut active.endpoint, &batch[offset..]) {
            Ok(()) => break,
            Err((_, OutputSendError::Disconnected(_))) => break,
            Err((sent, OutputSendError::Transient(_))) => {
                offset = offset.saturating_add(sent).saturating_add(1);
            }
        }
    }
    batch.clear();
}

fn pop_next_in_order(handoff: &SharedOutputHandoff) -> Option<QueuedOutputItem> {
    match (handoff.normal.peek(), handoff.priority.peek()) {
        (Some(n), Some(p)) => {
            if n.sequence <= p.sequence {
                handoff.normal.pop()
            } else {
                handoff.priority.pop()
            }
        }
        (Some(_), None) => handoff.normal.pop(),
        (None, Some(_)) => handoff.priority.pop(),
        (None, None) => None,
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
                                    emit_cleanup(&mut backend, &mut old, &mut batch);
                                    backend.close(old.endpoint);
                                }
                                highest_activation = activation;
                                handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
                                last_presence_check = Instant::now();
                                let _ = setup_changed.swap(false, Ordering::SeqCst);
                                backoff.record_activity();
                                active = Some(ActiveOutput {
                                    activation,
                                    endpoint: new_endpoint,
                                    ledger: ActiveNoteLedger::default(),
                                });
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
                            emit_cleanup(&mut backend, &mut old, &mut batch);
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
                        emit_cleanup(&mut backend, current, &mut batch);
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
        let mut lost_endpoint: Option<(u64, String)> = None;
        if let Some(current) = active.as_mut() {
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
                emit_cleanup(&mut backend, current, &mut batch);
                backoff.record_activity();
            } else {
                batch.clear();
                let mut preempted_by_stop = false;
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
                        emit_cleanup(&mut backend, current, &mut batch);
                        backoff.record_activity();
                        preempted_by_stop = true;
                        break;
                    }
                    let Some(item) = pop_next_in_order(&handoff) else {
                        break;
                    };
                    // Drop any stale-activation slot pushed concurrently across a reconnect.
                    if item.activation != current.activation {
                        continue;
                    }
                    batch.push((item.timestamp_ns, item.message));
                }
                if !preempted_by_stop && !batch.is_empty() {
                    backoff.record_activity();
                    let mut offset = 0;
                    while offset < batch.len() {
                        match backend.send_batch(&mut current.endpoint, &batch[offset..]) {
                            Ok(()) => {
                                for &(_, message) in &batch[offset..] {
                                    current.ledger.observe_sent(message);
                                }
                                break;
                            }
                            Err((sent, OutputSendError::Disconnected(reason))) => {
                                let delivered_end = offset.saturating_add(sent).min(batch.len());
                                for &(_, message) in &batch[offset..delivered_end] {
                                    current.ledger.observe_sent(message);
                                }
                                lost_endpoint = Some((current.activation, reason));
                                break;
                            }
                            Err((sent, OutputSendError::Transient(_))) => {
                                let delivered_end = offset.saturating_add(sent).min(batch.len());
                                for &(_, message) in &batch[offset..delivered_end] {
                                    current.ledger.observe_sent(message);
                                }
                                offset = delivered_end.saturating_add(1);
                            }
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
        if lost_endpoint.is_none()
            && let Some(current) = active.as_ref()
        {
            let setup_dirty = setup_changed.swap(false, Ordering::SeqCst);
            if setup_dirty || last_presence_check.elapsed() >= OUTPUT_PRESENCE_FALLBACK_INTERVAL {
                last_presence_check = Instant::now();
                if !backend.is_present(&current.endpoint) {
                    lost_endpoint = Some((current.activation, "midi output disconnected".into()));
                }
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

        // 4. Park only when no pending producer work, command, wake, or setup change exists.
        // Use SeqCst around `wake.parked` and re-check both the event rings and the
        // `requests` command channel so Store-Load reordering on ARM64 cannot lose a wake.
        if handoff.has_pending_work(handled_stop_epoch)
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
            || handoff.has_pending_work(handled_stop_epoch)
            || setup_changed.load(Ordering::SeqCst)
            || signal.stopping.load(Ordering::SeqCst)
            || signal.command_epoch.load(Ordering::SeqCst) != seen_command_epoch
            || signal.wake_epoch.load(Ordering::SeqCst) != handled_wake_epoch
        {
            signal.wake.set_parked(false);
            continue;
        }
        #[cfg(test)]
        signal.park_count.fetch_add(1, Ordering::Relaxed);
        match compute_output_wait(
            active.is_some(),
            outbox.has_pending(),
            idle_parked,
            &mut backoff,
        ) {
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
            emit_cleanup(&mut backend, &mut old, &mut batch);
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
