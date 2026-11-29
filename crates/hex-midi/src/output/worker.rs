//! Control-side MIDI output worker, active-note ledger, handle, and deterministic cleanup.
use super::protocol::{
    EncodedMidiMessage, MAX_OUTPUT_PORT_NAME_BYTES, MAX_OUTPUT_PORTS, OUTPUT_MAX_EVENTS_PER_DRAIN,
    OutputBackend, OutputCommand, OutputConnectionState, OutputEvent, OutputPort, OutputSendError,
};
use super::queue::{OutputProducer, OutputWake, QueuedOutputItem, SharedOutputHandoff};
use crate::output_native;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender, TryRecvError},
};
use std::thread::JoinHandle;
use std::time::Duration;

const OUTPUT_COMMAND_CAPACITY: usize = 4;
const OUTPUT_EVENT_CAPACITY: usize = 4;
const OUTPUT_RETRY_INTERVAL: Duration = Duration::from_millis(20);
const OUTPUT_IDLE_INTERVAL: Duration = Duration::from_millis(500);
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

    fn wait(&self) -> Duration {
        if self.ports.is_some() || self.connection.is_some() {
            OUTPUT_RETRY_INTERVAL
        } else {
            OUTPUT_IDLE_INTERVAL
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
    wake: Arc<OutputWake>,
}

impl OutputHandle {
    pub fn send(&self, command: OutputCommand) -> Result<(), &'static str> {
        match self.commands.try_send(OutputRequest::Command(command)) {
            Ok(()) => {
                self.wake.unpark_if_parked();
                Ok(())
            }
            Err(_) => Err("midi output worker is busy or unavailable"),
        }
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

fn emit_cleanup<B: OutputBackend>(backend: &mut B, active: &mut ActiveOutput<B::Endpoint>) {
    let mut disconnected = false;
    active.ledger.drain_cleanup(|msg| {
        if !disconnected
            && matches!(
                backend.send(&mut active.endpoint, 0, msg),
                Err(OutputSendError::Disconnected(_))
            )
        {
            disconnected = true;
        }
    });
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
    stopping: Arc<AtomicBool>,
    wake: Arc<OutputWake>,
) {
    wake.register_current();
    let setup_changed = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&setup_changed);
        let notify_wake = Arc::clone(&wake);
        backend.install_setup_notifier(Arc::new(move || {
            flag.store(true, Ordering::Release);
            notify_wake.unpark_if_parked();
        }));
    }

    let mut outbox = OutputOutbox::default();
    let mut active: Option<ActiveOutput<B::Endpoint>> = None;
    let mut highest_activation: u64 = 0;
    let mut handled_stop_epoch: u64 = handoff.stop_epoch.load(Ordering::Acquire);

    while !stopping.load(Ordering::Acquire) {
        outbox.flush(&events);

        // 1. Drain bounded control commands without blocking.
        let mut shutdown_requested = false;
        for _ in 0..=OUTPUT_COMMAND_CAPACITY {
            match requests.try_recv() {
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
                                handoff
                                    .panic_cleanup_latched
                                    .store(false, Ordering::Release);
                                if let Some(mut old) = active.take() {
                                    emit_cleanup(&mut backend, &mut old);
                                    backend.close(old.endpoint);
                                }
                                highest_activation = activation;
                                handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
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
                        handoff
                            .panic_cleanup_latched
                            .store(false, Ordering::Release);
                        if let Some(mut old) = active.take() {
                            emit_cleanup(&mut backend, &mut old);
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
                        handoff
                            .panic_cleanup_latched
                            .store(false, Ordering::Release);
                        handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
                        emit_cleanup(&mut backend, current);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutdown_requested = true;
                    break;
                }
            }
        }
        if shutdown_requested || stopping.load(Ordering::Acquire) {
            break;
        }

        // 2. Handle priority Stop / priority-overflow cleanup and drain bounded events.
        let mut lost_endpoint: Option<(u64, String)> = None;
        if let Some(current) = active.as_mut() {
            let current_stop = handoff.stop_epoch.load(Ordering::Acquire);
            let panic_cleanup = handoff.panic_cleanup_latched.swap(false, Ordering::AcqRel);
            if current_stop != handled_stop_epoch || panic_cleanup {
                handled_stop_epoch = current_stop;
                handoff.normal.discard_all();
                handoff.priority.discard_all();
                emit_cleanup(&mut backend, current);
            } else {
                for _ in 0..OUTPUT_MAX_EVENTS_PER_DRAIN {
                    // Re-check Stop before every event so Stop preempts even mid-drain.
                    let latest_stop = handoff.stop_epoch.load(Ordering::Acquire);
                    if latest_stop != handled_stop_epoch
                        || handoff.panic_cleanup_latched.swap(false, Ordering::AcqRel)
                    {
                        handled_stop_epoch = latest_stop;
                        handoff.normal.discard_all();
                        handoff.priority.discard_all();
                        emit_cleanup(&mut backend, current);
                        break;
                    }
                    let Some(item) = pop_next_in_order(&handoff) else {
                        break;
                    };
                    match backend.send(&mut current.endpoint, item.timestamp_ns, item.message) {
                        Ok(()) => current.ledger.observe_sent(item.message),
                        Err(OutputSendError::Disconnected(reason)) => {
                            lost_endpoint = Some((current.activation, reason));
                            break;
                        }
                        Err(OutputSendError::Transient(_)) => {}
                    }
                }
            }
        } else {
            // No active connection; keep queues clean.
            handoff.normal.discard_all();
            handoff.priority.discard_all();
            handoff
                .panic_cleanup_latched
                .store(false, Ordering::Release);
            handled_stop_epoch = handoff.stop_epoch.load(Ordering::Acquire);
        }

        // 3. Check OS setup changes or endpoint presence.
        if lost_endpoint.is_none()
            && let Some(current) = active.as_ref()
        {
            let _ = setup_changed.swap(false, Ordering::AcqRel);
            if !backend.is_present(&current.endpoint) {
                lost_endpoint = Some((current.activation, "midi output disconnected".into()));
            }
        }

        if let Some((activation, reason)) = lost_endpoint {
            handoff.active_activation.store(0, Ordering::Release);
            handoff.normal.discard_all();
            handoff.priority.discard_all();
            handoff
                .panic_cleanup_latched
                .store(false, Ordering::Release);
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

        // 4. Park only when no pending producer work, command, or setup change exists.
        if handoff.has_pending_work(handled_stop_epoch)
            || setup_changed.load(Ordering::Acquire)
            || stopping.load(Ordering::Acquire)
        {
            continue;
        }
        wake.parked.store(true, Ordering::Release);
        if handoff.has_pending_work(handled_stop_epoch)
            || setup_changed.load(Ordering::Acquire)
            || stopping.load(Ordering::Acquire)
        {
            wake.parked.store(false, Ordering::Release);
            continue;
        }
        std::thread::park_timeout(outbox.wait());
        wake.parked.store(false, Ordering::Release);
    }

    // Control-side shutdown: close producer, perform deterministic terminal note
    // cleanup on the active endpoint, and close endpoint before returning.
    handoff.closed.store(true, Ordering::Release);
    handoff.active_activation.store(0, Ordering::Release);
    handoff.normal.discard_all();
    handoff.priority.discard_all();
    if let Some(mut old) = active.take() {
        if backend.is_present(&old.endpoint) {
            emit_cleanup(&mut backend, &mut old);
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
    stopping: Arc<AtomicBool>,
    wake: Arc<OutputWake>,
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
        let stopping = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(OutputWake::new());
        let handoff = Arc::new(SharedOutputHandoff::new(Arc::clone(&wake)));

        let thread_handoff = Arc::clone(&handoff);
        let thread_stop = Arc::clone(&stopping);
        let thread_wake = Arc::clone(&wake);
        let thread = std::thread::Builder::new()
            .name("hex-midi-out".into())
            .spawn(move || {
                run_output_worker(
                    backend,
                    requests,
                    events,
                    thread_handoff,
                    thread_stop,
                    thread_wake,
                )
            })
            .map_err(|error| error.to_string())?;

        Ok(Self {
            handle: OutputHandle {
                commands,
                events: Arc::new(std::sync::Mutex::new(results)),
                wake: Arc::clone(&wake),
            },
            producer: Some(OutputProducer { shared: handoff }),
            stopping,
            wake,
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
    pub fn take_producer(&mut self) -> Option<OutputProducer> {
        self.producer.take()
    }
}

impl Drop for OutputWorker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let _ = self.handle.commands.try_send(OutputRequest::Shutdown);
        self.wake.force_unpark();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
