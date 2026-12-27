//! Platform-specific MIDI worker loop and CoreMIDI port connection.

#[cfg(any(target_os = "macos", test))]
use crate::aggregator::MultiPortAggregator;
#[cfg(any(target_os = "macos", test))]
use crate::held_notes::HeldNoteInput;
#[cfg(any(target_os = "macos", test))]
use crate::wake::{IdleBackoff, WorkerWake};
#[cfg(any(target_os = "macos", test))]
use crate::worker::Port;
#[cfg(target_os = "macos")]
use crate::worker::Sink;
use crate::worker::{Command, Event, Outbox, Request, cancel_queued};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
#[cfg(any(target_os = "macos", test))]
use std::time::Duration;

#[cfg(any(target_os = "macos", test))]
const MAX_INPUT_PORTS: usize = 127;
#[cfg(any(target_os = "macos", test))]
const MAX_INPUT_PORT_NAME_BYTES: usize = 1024;
#[cfg(any(target_os = "macos", test))]
const INPUT_PUMP_ACTIVE_POLL: Duration = Duration::from_micros(500);
#[cfg(any(target_os = "macos", test))]
const INPUT_PUMP_ACTIVE_WINDOW: Duration = Duration::from_millis(250);
#[cfg(any(target_os = "macos", test))]
const INPUT_PUMP_IDLE_BACKOFF_SCHEDULE: &[Duration] = &[
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
];

/// Consumer-side MIDI input pump loop fed by wait-free, syscall-free per-port
/// SPSC queues and an atomic generation counter (`signal_epoch`).
///
/// The CoreMIDI real-time Mach callback never invokes `Thread::unpark()` or
/// touches `pump_wake`; it only pushes packets into `PortPacketQueue` and
/// increments `signal_epoch` (`Ordering::Release`). `pump_wake` is reserved
/// strictly for immediate control-side shutdown from `Active::drop`.
#[cfg(any(target_os = "macos", test))]
fn run_input_pump(
    aggregator: Arc<MultiPortAggregator>,
    notes: Arc<HeldNoteInput>,
    signal_epoch: Arc<AtomicU64>,
    pump_stop: Arc<AtomicBool>,
    pump_wake: Arc<WorkerWake>,
    #[cfg(test)] park_count: Option<Arc<AtomicU64>>,
) {
    pump_wake.register_current();
    let mut backoff = IdleBackoff::new(
        INPUT_PUMP_ACTIVE_WINDOW,
        INPUT_PUMP_ACTIVE_POLL,
        INPUT_PUMP_IDLE_BACKOFF_SCHEDULE,
    );
    let mut seen_epoch = 0_u64;
    let mut drain_scratch = crate::aggregator::DrainScratch::new();
    if aggregator.drain_queued_ports_with(&mut drain_scratch) > 0 {
        backoff.record_activity();
    }
    while !pump_stop.load(Ordering::SeqCst) && !notes.is_cancelled() {
        let current_epoch = signal_epoch.load(Ordering::Acquire);
        if current_epoch != seen_epoch {
            seen_epoch = current_epoch;
            if aggregator.drain_queued_ports_with(&mut drain_scratch) > 0 {
                backoff.record_activity();
            }
            continue;
        }
        pump_wake.set_parked(true);
        if signal_epoch.load(Ordering::Acquire) != seen_epoch
            || pump_stop.load(Ordering::SeqCst)
            || notes.is_cancelled()
        {
            pump_wake.set_parked(false);
            continue;
        }
        #[cfg(test)]
        if let Some(counter) = &park_count {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        std::thread::park_timeout(backoff.next_wait());
        pump_wake.set_parked(false);
    }
}

/// Filters raw OS source metadata into valid [`Port`] descriptors, skipping
/// individual malformed endpoints instead of failing discovery for all ports.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn filter_discovered_input_ports<I>(candidates: I) -> Result<Vec<Port>, String>
where
    I: IntoIterator<Item = (Option<u32>, Option<String>)>,
{
    let mut ports = Vec::new();
    for (id, name) in candidates {
        let Some(id) = id else {
            continue;
        };
        let Some(name) = name else {
            continue;
        };
        if name.is_empty() || name.len() > MAX_INPUT_PORT_NAME_BYTES {
            continue;
        }
        if ports.len() >= MAX_INPUT_PORTS {
            return Err("controller input exceeds 127 ports".into());
        }
        ports.push(Port { id, name });
    }
    Ok(ports)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::aggregator::{MAX_AGGREGATED_PORTS, MultiPortAggregator};
    use crate::framing::ChannelFilter;
    use crate::held_notes::HeldNoteInput;
    use crate::mpe::MpeConfig;
    use crate::timebase::MachTimebase;
    use coremidi::{Client, InputPort, Notification, Source, Sources};
    use std::thread::JoinHandle;

    struct Active {
        activation: u64,
        // Drop input ports and CoreMIDI client before joining the pump thread
        // so all Mach callbacks stop cleanly before teardown completes.
        ports: Option<Vec<InputPort>>,
        client: Option<Client>,
        pump_stop: Arc<AtomicBool>,
        pump_wake: Arc<WorkerWake>,
        pump_thread: Option<JoinHandle<()>>,
        setup_changed: Arc<AtomicBool>,
        aggregator: Arc<MultiPortAggregator>,
        sources: Vec<Source>,
        cancel: Box<dyn Fn() + Send>,
        is_cancelled: Box<dyn Fn() -> bool + Send>,
        notes: Arc<HeldNoteInput>,
    }

    impl Drop for Active {
        fn drop(&mut self) {
            self.notes.cancel();
            self.pump_stop.store(true, Ordering::SeqCst);
            // Close CoreMIDI input ports and client first so no Mach callback
            // can still run while the pump thread drains and exits.
            self.ports.take();
            self.client.take();
            self.pump_wake.force_unpark();
            if let Some(thread) = self.pump_thread.take() {
                let _ = thread.join();
            }
            (self.cancel)();
        }
    }

    fn source_by_id(id: u32) -> Option<Source> {
        Sources
            .into_iter()
            .take(128)
            .find(|source| source.unique_id() == Some(id))
    }

    /// Keeps the notification client alive.
    pub(crate) struct PortWatch(#[allow(dead_code)] Client);

    pub(crate) fn watch_ports(changed: Arc<AtomicBool>) -> Result<PortWatch, String> {
        Client::new_with_notifications("hex midi ports", move |notification: &Notification| {
            if matches!(
                notification,
                Notification::SetupChanged
                    | Notification::ObjectAdded(_)
                    | Notification::ObjectRemoved(_)
            ) {
                changed.store(true, Ordering::Release);
            }
        })
        .map(PortWatch)
        .map_err(|status| format!("midi port notifications failed: {status}"))
    }

    fn discover() -> Result<Vec<Port>, String> {
        let candidates = Sources
            .into_iter()
            .map(|source| (source.unique_id(), source.display_name()));
        filter_discovered_input_ports(candidates)
    }

    enum ConnectMode {
        Channel(ChannelFilter),
        Mpe(MpeConfig),
    }

    struct Monitor {
        ports: Vec<Port>,
        // Drop input ports before the CoreMIDI client so callbacks stop cleanly.
        _inputs: Vec<InputPort>,
        _client: Client,
    }

    fn monitor_ports(ports: Vec<Port>, activity: Arc<crate::motion::Activity>) -> Option<Monitor> {
        if ports.is_empty() || ports.len() > MAX_AGGREGATED_PORTS {
            return None;
        }
        let mut seen_ids = std::collections::HashSet::with_capacity(ports.len());
        let mut sources = Vec::with_capacity(ports.len());
        for port in &ports {
            if !seen_ids.insert(port.id) {
                continue;
            }
            if let Some(source) = source_by_id(port.id) {
                sources.push(source);
            }
        }
        if sources.is_empty() {
            return None;
        }
        let client = Client::new("hex midi activity monitor").ok()?;
        let mut inputs = Vec::with_capacity(sources.len());
        for (port_index, source) in sources.iter().enumerate() {
            let mut reader = crate::motion::Reader::default();
            let mut pads = crate::pads::Reader::new(source.unique_id().unwrap_or_default());
            let counter = Arc::clone(&activity);
            let port_name = format!("hex midi activity monitor {port_index}");
            let input = client
                .input_port(&port_name, move |packets| {
                    // Wait-free CoreMIDI Mach callback: zero mutexes, zero allocations.
                    let mut active = false;
                    for packet in packets.iter().take(crate::framing::CALLBACK_PACKETS) {
                        pads.observe(&counter.pads, packet.data(), |bytes| {
                            reader.observe(&counter, bytes);
                        });
                        active |= crate::framing::packet_has_midi_activity(packet.data());
                    }
                    if active {
                        counter.count.fetch_add(1, Ordering::Relaxed);
                    }
                })
                .ok()?;
            input.connect_source(source).ok()?;
            inputs.push(input);
        }
        Some(Monitor {
            ports,
            _inputs: inputs,
            _client: client,
        })
    }

    pub(super) fn active_connection_termination(
        present: bool,
        notes_cancelled: bool,
        sink_cancelled: bool,
    ) -> Option<Result<bool, String>> {
        if !present {
            Some(Err("controller input disconnected".into()))
        } else if notes_cancelled || sink_cancelled {
            // Hardware endpoint is still present; the audio/host sink retired or
            // cancelled its own lease rather than a CoreMIDI port disconnect.
            Some(Ok(false))
        } else {
            None
        }
    }

    fn connect_ports(
        activation: u64,
        ports: Vec<Port>,
        mode: ConnectMode,
        sink: Sink,
        wake_tx: &SyncSender<Request>,
        activity: &Arc<crate::motion::Activity>,
    ) -> Result<Option<Active>, String> {
        if sink.notes.is_cancelled() || (sink.is_cancelled)() {
            sink.notes.cancel();
            (sink.cancel)();
            return Ok(None);
        }
        let setup_changed = Arc::new(AtomicBool::new(false));
        let pump_stop = Arc::new(AtomicBool::new(false));
        let pump_wake = Arc::new(WorkerWake::new());
        let result = (|| {
            if ports.is_empty() || ports.len() > MAX_AGGREGATED_PORTS {
                return Err("controller port count must be between 1 and 16".into());
            }
            match mode {
                ConnectMode::Channel(filter) => {
                    if !filter.is_valid() {
                        return Err("controller channel is invalid".into());
                    }
                }
                ConnectMode::Mpe(config) => {
                    if !config.is_valid() {
                        return Err("controller mpe zone configuration is invalid".into());
                    }
                }
            }
            let mut seen_ids = std::collections::HashSet::with_capacity(ports.len());
            let mut sources = Vec::with_capacity(ports.len());
            for port in &ports {
                if !seen_ids.insert(port.id) {
                    return Err("controller port list contains duplicate port ids".into());
                }
                let source = source_by_id(port.id).ok_or("controller port is unavailable")?;
                sources.push(source);
            }
            let notify_flag = Arc::clone(&setup_changed);
            let notify_tx = wake_tx.clone();
            let client = Client::new_with_notifications(
                "hex controller input",
                move |notification: &Notification| {
                    if matches!(
                        notification,
                        Notification::SetupChanged
                            | Notification::ObjectAdded(_)
                            | Notification::ObjectRemoved(_)
                            | Notification::IoError(_)
                    ) {
                        notify_flag.store(true, Ordering::Release);
                        let _ = notify_tx.try_send(Request::SetupChanged);
                    }
                },
            )
            .map_err(|status| format!("controller client failed: {status}"))?;
            let aggregator = match mode {
                ConnectMode::Channel(filter) => MultiPortAggregator::new(
                    sources.len(),
                    filter,
                    MachTimebase::host(),
                    Arc::clone(&sink.notes),
                    sink.publish,
                    sink.note,
                ),
                ConnectMode::Mpe(config) => MultiPortAggregator::new_mpe(
                    sources.len(),
                    config,
                    MachTimebase::host(),
                    Arc::clone(&sink.notes),
                    sink.publish,
                    sink.note,
                ),
            }
            .map(Arc::new)
            .map_err(str::to_owned)?;
            let pump_signal_epoch = Arc::new(AtomicU64::new(0));
            let mut inputs = Vec::with_capacity(sources.len());
            for (port_index, source) in sources.iter().enumerate() {
                let Some(queue) = aggregator.port_queue(port_index) else {
                    return Err("controller port queue unavailable".into());
                };
                let signal_epoch = Arc::clone(&pump_signal_epoch);
                let stop_flag = Arc::clone(&pump_stop);
                let mut reader = crate::motion::Reader::default();
                let mut pads = crate::pads::Reader::new(source.unique_id().unwrap_or_default());
                let counter = Arc::clone(activity);
                let port_name = format!("hex controller input {port_index}");
                let input = client
                    .input_port(&port_name, move |packets| {
                        // Wait-free CoreMIDI Mach callback: zero mutexes, zero
                        // allocations, zero OS wake syscalls, zero caller closures.
                        if stop_flag.load(Ordering::Acquire) {
                            return;
                        }
                        let mut pushed = false;
                        let mut saw_activity = false;
                        for packet in packets.iter() {
                            let data = packet.data();
                            if !saw_activity && crate::framing::packet_has_midi_activity(data) {
                                saw_activity = true;
                            }
                            pads.observe(&counter.pads, data, |bytes| {
                                reader.observe(&counter, bytes);
                                pushed |= queue.enqueue_packet(packet.timestamp(), bytes);
                            });
                        }
                        if saw_activity {
                            counter.count.fetch_add(1, Ordering::Relaxed);
                        }
                        if pushed {
                            signal_epoch.fetch_add(1, Ordering::Release);
                        }
                    })
                    .map_err(|status| format!("controller port creation failed: {status}"))?;
                input
                    .connect_source(source)
                    .map_err(|status| format!("controller connection failed: {status}"))?;
                inputs.push(input);
            }
            // Spawn the pump thread only after every CoreMIDI port is connected so
            // partial port-connection errors never detach an unjoined pump thread.
            let thread_agg = Arc::clone(&aggregator);
            let thread_stop = Arc::clone(&pump_stop);
            let thread_wake = Arc::clone(&pump_wake);
            let thread_notes = Arc::clone(&sink.notes);
            let thread_signal_epoch = Arc::clone(&pump_signal_epoch);
            let pump_thread = std::thread::Builder::new()
                .name("hex-midi-pump".into())
                .spawn(move || {
                    run_input_pump(
                        thread_agg,
                        thread_notes,
                        thread_signal_epoch,
                        thread_stop,
                        thread_wake,
                        #[cfg(test)]
                        None,
                    );
                })
                .map_err(|error| format!("controller pump thread failed: {error}"))?;
            Ok((inputs, client, pump_thread, aggregator, sources))
        })();
        match result {
            Ok((inputs, client, pump_thread, aggregator, sources)) => Ok(Some(Active {
                activation,
                ports: Some(inputs),
                client: Some(client),
                pump_stop,
                pump_wake,
                pump_thread: Some(pump_thread),
                setup_changed,
                aggregator,
                sources,
                cancel: sink.cancel,
                is_cancelled: sink.is_cancelled,
                notes: sink.notes,
            })),
            Err(error) => {
                // publish/note may have moved into the aggregator; stop any pump
                // thread cleanly before cancelling remaining owners.
                pump_stop.store(true, Ordering::SeqCst);
                pump_wake.force_unpark();
                sink.notes.cancel();
                (sink.cancel)();
                Err(error)
            }
        }
    }

    pub(super) fn run_with_outbox(
        requests: Receiver<Request>,
        wake_tx: SyncSender<Request>,
        events: SyncSender<Event>,
        stop: Arc<AtomicBool>,
        activity: Arc<crate::motion::Activity>,
        mut outbox: Outbox,
    ) {
        let mut active: Option<Active> = None;
        let mut monitor: Option<Monitor> = None;
        while !stop.load(Ordering::Acquire) {
            outbox.flush(&events);
            #[cfg(test)]
            outbox.notify_idle_wait();
            let mut check_presence = false;
            let received = if active.is_none() && !outbox.has_pending() {
                requests
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                requests.recv_timeout(outbox.wait())
            };
            match received {
                Ok(Request::Shutdown) => break,
                Ok(Request::SetupChanged) => {
                    check_presence = true;
                }
                Ok(Request::Command(Command::Discover { request_id })) => {
                    outbox.send(
                        &events,
                        Event::Ports {
                            request_id,
                            result: discover(),
                        },
                    );
                }
                Ok(Request::Command(Command::Connect {
                    activation,
                    port,
                    channel,
                    sink,
                })) => {
                    active.take();
                    monitor.take();
                    let result = match connect_ports(
                        activation,
                        vec![port],
                        ConnectMode::Channel(ChannelFilter::Single(channel)),
                        sink,
                        &wake_tx,
                        &activity,
                    ) {
                        Ok(Some(connection)) => {
                            active = Some(connection);
                            Ok(true)
                        }
                        Ok(None) => Ok(false),
                        Err(error) => Err(error),
                    };
                    outbox.send(&events, Event::Connection { activation, result });
                }
                Ok(Request::Command(Command::ConnectPorts {
                    activation,
                    ports,
                    channel_filter,
                    sink,
                })) => {
                    active.take();
                    monitor.take();
                    let result = match connect_ports(
                        activation,
                        ports,
                        ConnectMode::Channel(channel_filter),
                        sink,
                        &wake_tx,
                        &activity,
                    ) {
                        Ok(Some(connection)) => {
                            active = Some(connection);
                            Ok(true)
                        }
                        Ok(None) => Ok(false),
                        Err(error) => Err(error),
                    };
                    outbox.send(&events, Event::Connection { activation, result });
                }
                Ok(Request::Command(Command::ConnectMpe {
                    activation,
                    ports,
                    config,
                    sink,
                })) => {
                    active.take();
                    monitor.take();
                    let result = match connect_ports(
                        activation,
                        ports,
                        ConnectMode::Mpe(config),
                        sink,
                        &wake_tx,
                        &activity,
                    ) {
                        Ok(Some(connection)) => {
                            active = Some(connection);
                            Ok(true)
                        }
                        Ok(None) => Ok(false),
                        Err(error) => Err(error),
                    };
                    outbox.send(&events, Event::Connection { activation, result });
                }
                Ok(Request::Command(Command::SetMpePitchBendRanges {
                    activation,
                    member_semitones,
                    master_semitones,
                })) => {
                    if let Some(connection) = active
                        .as_ref()
                        .filter(|active| active.activation == activation)
                    {
                        let _ = connection
                            .aggregator
                            .set_mpe_pitch_bend_ranges(member_semitones, master_semitones);
                    }
                }
                Ok(Request::Command(Command::Disconnect { activation })) => {
                    if active
                        .as_ref()
                        .is_some_and(|active| active.activation == activation)
                    {
                        active.take();
                    }
                    outbox.send(
                        &events,
                        Event::Connection {
                            activation,
                            result: Ok(false),
                        },
                    );
                }
                Ok(Request::Command(Command::MonitorPorts { ports })) => {
                    if ports.is_empty() || active.is_some() {
                        monitor.take();
                    } else if monitor
                        .as_ref()
                        .is_none_or(|current| current.ports != ports)
                    {
                        monitor = monitor_ports(ports, Arc::clone(&activity));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if let Some(connection) = &active {
                let setup_notified =
                    check_presence || connection.setup_changed.swap(false, Ordering::AcqRel);
                let present = if setup_notified {
                    // Check endpoint identity/presence only in response to CoreMIDI
                    // setup/object notifications rather than 500 ms polling.
                    connection.sources.iter().all(|connected| {
                        connected
                            .unique_id()
                            .and_then(source_by_id)
                            .is_some_and(|source| source == *connected)
                    })
                } else {
                    true
                };
                if let Some(result) = active_connection_termination(
                    present,
                    connection.notes.is_cancelled(),
                    (connection.is_cancelled)(),
                ) {
                    let activation = connection.activation;
                    active.take();
                    outbox.send(&events, Event::Connection { activation, result });
                }
            }
        }
        active.take();
        monitor.take();
        cancel_queued(&requests);
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    pub(crate) struct PortWatch;

    pub(crate) fn watch_ports(_changed: Arc<AtomicBool>) -> Result<PortWatch, String> {
        Err("controller input currently supports macos only".into())
    }

    pub(super) fn run_with_outbox(
        requests: Receiver<Request>,
        _wake_tx: SyncSender<Request>,
        events: SyncSender<Event>,
        stop: Arc<AtomicBool>,
        _activity: Arc<crate::motion::Activity>,
        mut outbox: Outbox,
    ) {
        while !stop.load(Ordering::Acquire) {
            outbox.flush(&events);
            #[cfg(test)]
            outbox.notify_idle_wait();
            let received = if !outbox.has_pending() {
                requests
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                requests.recv_timeout(outbox.wait())
            };
            match received {
                Ok(Request::Shutdown) => break,
                Ok(Request::Command(
                    Command::Connect {
                        activation, sink, ..
                    }
                    | Command::ConnectPorts {
                        activation, sink, ..
                    }
                    | Command::ConnectMpe {
                        activation, sink, ..
                    },
                )) => {
                    sink.cancel();
                    outbox.send(
                        &events,
                        Event::Connection {
                            activation,
                            result: Err("controller input currently supports macos only".into()),
                        },
                    );
                }
                Ok(Request::Command(Command::Discover { request_id })) => {
                    outbox.send(
                        &events,
                        Event::Ports {
                            request_id,
                            result: Err("controller input currently supports macos only".into()),
                        },
                    );
                }
                Ok(Request::Command(
                    Command::Disconnect { .. }
                    | Command::SetMpePitchBendRanges { .. }
                    | Command::MonitorPorts { .. },
                )) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        cancel_queued(&requests);
    }
}

pub(crate) use platform::{PortWatch, watch_ports};

pub(crate) fn run(
    requests: Receiver<Request>,
    wake_tx: SyncSender<Request>,
    events: SyncSender<Event>,
    stop: Arc<AtomicBool>,
    activity: Arc<crate::motion::Activity>,
) {
    platform::run_with_outbox(requests, wake_tx, events, stop, activity, Outbox::default());
}

#[cfg(test)]
pub(crate) fn run_with_retain_signal(
    requests: Receiver<Request>,
    wake_tx: SyncSender<Request>,
    events: SyncSender<Event>,
    stop: Arc<AtomicBool>,
    activity: Arc<crate::motion::Activity>,
    on_full_retain: SyncSender<()>,
) {
    platform::run_with_outbox(
        requests,
        wake_tx,
        events,
        stop,
        activity,
        Outbox::with_full_retain(on_full_retain),
    );
}

#[cfg(test)]
pub(crate) fn run_with_idle_signal(
    requests: Receiver<Request>,
    wake_tx: SyncSender<Request>,
    events: SyncSender<Event>,
    stop: Arc<AtomicBool>,
    activity: Arc<crate::motion::Activity>,
    on_idle_wait: SyncSender<()>,
) {
    platform::run_with_outbox(
        requests,
        wake_tx,
        events,
        stop,
        activity,
        Outbox::with_idle_wait(on_idle_wait),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_discover_skips_malformed_endpoints_and_preserves_valid_ports() {
        let oversized = "a".repeat(MAX_INPUT_PORT_NAME_BYTES + 1);
        let discovered = filter_discovered_input_ports(vec![
            (None, Some("no id".into())),
            (Some(1), Some("controller a".into())),
            (Some(2), None),
            (Some(3), Some(String::new())),
            (Some(4), Some(oversized)),
            (Some(5), Some("controller b".into())),
        ])
        .unwrap();
        assert_eq!(
            discovered,
            vec![
                Port {
                    id: 1,
                    name: "controller a".into(),
                },
                Port {
                    id: 5,
                    name: "controller b".into(),
                },
            ]
        );
    }

    #[test]
    fn input_discover_still_enforces_maximum_valid_port_limit() {
        let too_many =
            (1..=(MAX_INPUT_PORTS as u32 + 1)).map(|id| (Some(id), Some(format!("input {id}"))));
        let err = filter_discovered_input_ports(too_many).unwrap_err();
        assert!(err.contains("127"));
    }

    #[test]
    fn input_pump_observes_wait_free_atomic_signal_and_shuts_down_promptly() {
        use crate::framing::ChannelFilter;
        use crate::note_events::NoteEvent;
        use crate::timebase::{MachTimebase, TimestampedNoteEvent};
        use std::sync::{Condvar, Mutex};
        use std::time::Instant;

        let delivered = Arc::new((
            Mutex::new(Vec::<TimestampedNoteEvent>::new()),
            Condvar::new(),
        ));
        let delivered_sink = Arc::clone(&delivered);
        let notes = Arc::new(HeldNoteInput::default());
        let aggregator = Arc::new(
            MultiPortAggregator::new(
                1,
                ChannelFilter::Single(0),
                MachTimebase::NANOSECONDS,
                Arc::clone(&notes),
                Box::new(|_| {}),
                Box::new(move |ev| {
                    let mut guard = delivered_sink.0.lock().unwrap();
                    guard.push(ev);
                    delivered_sink.1.notify_all();
                }),
            )
            .unwrap(),
        );
        let queue = aggregator.port_queue(0).unwrap();
        let signal_epoch = Arc::new(AtomicU64::new(0));
        let pump_stop = Arc::new(AtomicBool::new(false));
        let pump_wake = Arc::new(WorkerWake::new());
        let park_count = Arc::new(AtomicU64::new(0));

        let thread = std::thread::spawn({
            let aggregator = Arc::clone(&aggregator);
            let notes = Arc::clone(&notes);
            let signal_epoch = Arc::clone(&signal_epoch);
            let pump_stop = Arc::clone(&pump_stop);
            let pump_wake = Arc::clone(&pump_wake);
            let park_count = Arc::clone(&park_count);
            move || {
                run_input_pump(
                    aggregator,
                    notes,
                    signal_epoch,
                    pump_stop,
                    pump_wake,
                    Some(park_count),
                );
            }
        });

        // Wait until the pump thread has parked at least once before enqueuing.
        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while park_count.load(Ordering::Relaxed) == 0 && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }

        // Simulate the wait-free CoreMIDI Mach input callback: enqueue + atomic
        // epoch increment ONLY (never touching `pump_wake`).
        assert!(queue.enqueue_packet(1_000, &[0x90, 60, 100]));
        signal_epoch.fetch_add(1, Ordering::Release);
        assert!(queue.enqueue_packet(2_000, &[0x80, 60, 0]));
        signal_epoch.fetch_add(1, Ordering::Release);

        let deadline = Instant::now() + Duration::from_secs(1);
        let events = {
            let mut guard = delivered.0.lock().unwrap();
            while guard.len() < 2 {
                let rem = deadline.saturating_duration_since(Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for input pump delivery");
                let (next, _) = delivered.1.wait_timeout(guard, rem).unwrap();
                guard = next;
            }
            guard.clone()
        };
        assert_eq!(
            events,
            vec![
                TimestampedNoteEvent {
                    timestamp_ns: 1_000,
                    event: NoteEvent::On {
                        channel: 0,
                        pitch: 60,
                        velocity: 100,
                    },
                },
                TimestampedNoteEvent {
                    timestamp_ns: 2_000,
                    event: NoteEvent::Off {
                        channel: 0,
                        pitch: 60,
                        velocity: 0,
                    },
                },
            ]
        );

        // Control-side shutdown wakes the pump immediately without racing.
        let shutdown_start = Instant::now();
        pump_stop.store(true, Ordering::SeqCst);
        pump_wake.force_unpark();
        thread.join().unwrap();
        assert!(
            shutdown_start.elapsed() < Duration::from_millis(100),
            "input pump shutdown stalled: {:?}",
            shutdown_start.elapsed()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sink_cancellation_while_port_present_reports_clean_disconnect_not_port_error() {
        assert_eq!(
            platform::active_connection_termination(true, false, false),
            None
        );
        assert_eq!(
            platform::active_connection_termination(true, false, true),
            Some(Ok(false))
        );
        assert_eq!(
            platform::active_connection_termination(true, true, false),
            Some(Ok(false))
        );
        assert_eq!(
            platform::active_connection_termination(false, false, false),
            Some(Err("controller input disconnected".into()))
        );
        assert_eq!(
            platform::active_connection_termination(false, false, true),
            Some(Err("controller input disconnected".into()))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn connect_with_precancelled_sink_emits_clean_disconnected_without_error() {
        let worker = crate::Worker::start().unwrap();
        let handle = worker.handle();
        let held = Arc::new(HeldNoteInput::default());
        let cancel_called = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel_called);
        let sink = Sink {
            publish: Box::new(|_| {}),
            note: Box::new(|_| {}),
            notes: Arc::clone(&held),
            cancel: Box::new(move || cancel_flag.store(true, Ordering::SeqCst)),
            is_cancelled: Box::new(|| true),
        };
        handle
            .send(Command::Connect {
                activation: 17,
                port: Port {
                    id: u32::MAX,
                    name: "synthetic".into(),
                },
                channel: 0,
                sink,
            })
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let event = loop {
            match handle.try_event() {
                Ok(event) => break event,
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::yield_now();
                }
                Err(err) => panic!("expected connection event: {err:?}"),
            }
        };
        assert!(
            matches!(
                event,
                Event::Connection {
                    activation: 17,
                    result: Ok(false),
                }
            ),
            "unexpected event: {event:?}"
        );
        assert!(held.is_cancelled());
        assert!(cancel_called.load(Ordering::SeqCst));
    }
}
