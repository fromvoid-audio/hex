//! Deterministic synthetic-backend tests for MIDI output worker, queue, and cleanup.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, mpsc::TryRecvError};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedPacket {
    port_id: u32,
    timestamp_ns: u64,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct SyntheticState {
    ports: Vec<OutputPort>,
    connected_ids: BTreeMap<u32, usize>,
    closed_ports: Vec<u32>,
    packets: Vec<RecordedPacket>,
    paused: bool,
    fail_send: Option<Box<dyn FnOnce() -> OutputSendError + Send>>,
    fail_connect_ids: Vec<u32>,
    notifier: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Clone)]
struct SyntheticFixture {
    inner: Arc<(Mutex<SyntheticState>, Condvar)>,
}

impl SyntheticFixture {
    fn new(ports: Vec<OutputPort>) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(SyntheticState {
                    ports,
                    ..SyntheticState::default()
                }),
                Condvar::new(),
            )),
        }
    }

    fn backend(&self) -> SyntheticBackend {
        SyntheticBackend {
            inner: Arc::clone(&self.inner),
        }
    }

    fn set_ports(&self, ports: Vec<OutputPort>) {
        let notifier = {
            let mut state = self.inner.0.lock().unwrap();
            state.ports = ports;
            state.notifier.clone()
        };
        if let Some(notify) = notifier {
            notify();
        }
    }

    fn set_paused(&self, paused: bool) {
        let mut state = self.inner.0.lock().unwrap();
        state.paused = paused;
        if !paused {
            self.inner.1.notify_all();
        }
    }

    fn fail_connect(&self, port_id: u32) {
        self.inner.0.lock().unwrap().fail_connect_ids.push(port_id);
    }

    fn packets(&self) -> Vec<RecordedPacket> {
        self.inner.0.lock().unwrap().packets.clone()
    }

    fn closed_ports(&self) -> Vec<u32> {
        self.inner.0.lock().unwrap().closed_ports.clone()
    }

    fn wait_for_packets(
        &self,
        limit: Duration,
        predicate: impl Fn(&[RecordedPacket]) -> bool,
    ) -> Vec<RecordedPacket> {
        let deadline = std::time::Instant::now() + limit;
        let mut state = self.inner.0.lock().unwrap();
        while !predicate(&state.packets) {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (next, _) = self.inner.1.wait_timeout(state, rem).unwrap();
            state = next;
        }
        state.packets.clone()
    }
}

struct SyntheticBackend {
    inner: Arc<(Mutex<SyntheticState>, Condvar)>,
}

impl OutputBackend for SyntheticBackend {
    type Endpoint = u32;

    fn install_setup_notifier(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
        self.inner.0.lock().unwrap().notifier = Some(notify);
    }

    fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
        Ok(self.inner.0.lock().unwrap().ports.clone())
    }

    fn connect(&mut self, port: &OutputPort) -> Result<Self::Endpoint, String> {
        let mut state = self.inner.0.lock().unwrap();
        if state.fail_connect_ids.contains(&port.id) {
            return Err("synthetic connect failure".into());
        }
        if !state.ports.iter().any(|p| p.id == port.id) {
            return Err("midi output port is unavailable".into());
        }
        *state.connected_ids.entry(port.id).or_default() += 1;
        Ok(port.id)
    }

    fn is_present(&mut self, endpoint: &Self::Endpoint) -> bool {
        self.inner
            .0
            .lock()
            .unwrap()
            .ports
            .iter()
            .any(|p| p.id == *endpoint)
    }

    fn send(
        &mut self,
        endpoint: &mut Self::Endpoint,
        timestamp_ns: u64,
        message: EncodedMidiMessage,
    ) -> Result<(), OutputSendError> {
        let mut state = self.inner.0.lock().unwrap();
        while state.paused {
            let (next, _) = self
                .inner
                .1
                .wait_timeout(state, Duration::from_millis(5))
                .unwrap();
            state = next;
        }
        if !state.ports.iter().any(|p| p.id == *endpoint) {
            return Err(OutputSendError::Disconnected(
                "midi output disconnected".into(),
            ));
        }
        if let Some(fail) = state.fail_send.take() {
            return Err(fail());
        }
        state.packets.push(RecordedPacket {
            port_id: *endpoint,
            timestamp_ns,
            bytes: message.as_slice().to_vec(),
        });
        self.inner.1.notify_all();
        Ok(())
    }

    fn close(&mut self, endpoint: Self::Endpoint) {
        let mut state = self.inner.0.lock().unwrap();
        if let Some(count) = state.connected_ids.get_mut(&endpoint) {
            *count = count.saturating_sub(1);
        }
        state.closed_ports.push(endpoint);
        self.inner.1.notify_all();
    }
}

fn next_event(handle: &OutputHandle) -> OutputEvent {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match handle.try_event() {
            Ok(event) => return event,
            Err(TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("expected output worker event: {error:?}"),
        }
    }
}

fn port(id: u32, name: &str) -> OutputPort {
    OutputPort {
        id,
        name: name.into(),
    }
}

#[test]
fn stable_id_selection_ignores_port_reordering_and_rejects_invalid_messages() {
    let fixture = SyntheticFixture::new(vec![port(101, "synth a"), port(202, "synth b")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();
    assert!(worker.take_producer().is_none());

    handle
        .send(OutputCommand::Discover { request_id: 1 })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Ports {
            request_id: 1,
            result: Ok(vec![port(101, "synth a"), port(202, "synth b")]),
        }
    );

    // Reorder endpoints so port 202 moves to index 0; selection must still bind to 202.
    fixture.set_ports(vec![port(202, "synth b"), port(101, "synth a")]);
    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(202, "synth b"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(port(202, "synth b"))),
        }
    );
    assert_eq!(producer.active_activation(), 1);

    // Invalid messages are rejected wait-free without reaching the wire.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10,
                message: OutputMessage::NoteOn {
                    channel: 16,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::InvalidMessage(OutputError::InvalidChannel)
    );
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 0,
                },
            },
        ),
        OutputEnqueueResult::InvalidMessage(OutputError::InvalidVelocity)
    );
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10,
                message: OutputMessage::PitchBend {
                    channel: 0,
                    value: 16_384,
                },
            },
        ),
        OutputEnqueueResult::InvalidMessage(OutputError::InvalidPitchBend)
    );

    // Valid ordered sequence arrives on port 202 with exact timestamps.
    let events = [
        TimestampedOutputMessage {
            timestamp_ns: 1_000,
            message: OutputMessage::NoteOn {
                channel: 2,
                pitch: 60,
                velocity: 105,
            },
        },
        TimestampedOutputMessage {
            timestamp_ns: 1_500,
            message: OutputMessage::PolyPressure {
                channel: 2,
                pitch: 60,
                value: 80,
            },
        },
        TimestampedOutputMessage {
            timestamp_ns: 2_000,
            message: OutputMessage::PitchBend {
                channel: 2,
                value: 12_000,
            },
        },
        TimestampedOutputMessage {
            timestamp_ns: 2_500,
            message: OutputMessage::NoteOff {
                channel: 2,
                pitch: 60,
                velocity: 33,
            },
        },
    ];
    for ev in events {
        assert_eq!(producer.try_send(1, ev), OutputEnqueueResult::Queued);
    }

    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| p.len() >= 4);
    assert_eq!(
        packets,
        vec![
            RecordedPacket {
                port_id: 202,
                timestamp_ns: 1_000,
                bytes: vec![0x92, 60, 105],
            },
            RecordedPacket {
                port_id: 202,
                timestamp_ns: 1_500,
                bytes: vec![0xa2, 60, 80],
            },
            RecordedPacket {
                port_id: 202,
                timestamp_ns: 2_000,
                bytes: vec![0xe2, (12_000 & 0x7f) as u8, ((12_000 >> 7) & 0x7f) as u8],
            },
            RecordedPacket {
                port_id: 202,
                timestamp_ns: 2_500,
                bytes: vec![0x82, 60, 33],
            },
        ]
    );
}

#[test]
fn queue_saturation_prioritizes_note_offs_and_stop_cleans_sounding_notes() {
    let fixture = SyntheticFixture::new(vec![port(10, "hw")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(10, "hw"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Play one sounding note and wait until the endpoint has received it.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 100,
                message: OutputMessage::NoteOn {
                    channel: 1,
                    pitch: 64,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    fixture.wait_for_packets(Duration::from_secs(2), |p| p.len() == 1);

    // Pause the backend on the next message, then fill the entire normal queue.
    fixture.set_paused(true);
    // Send one sentinel CC so the worker blocks inside backend.send.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 200,
                message: OutputMessage::ControlChange {
                    channel: 1,
                    cc: 1,
                    value: 1,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    // Give the worker a brief moment to pick up the sentinel and pause inside send.
    std::thread::sleep(Duration::from_millis(10));

    // Saturate the normal ring completely with CCs.
    let mut queued_normal = 0;
    let mut saw_overflow = false;
    for i in 0..(OUTPUT_NORMAL_CAPACITY + 4) {
        let res = producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 300 + i as u64,
                message: OutputMessage::ControlChange {
                    channel: 1,
                    cc: 74,
                    value: (i % 128) as u8,
                },
            },
        );
        match res {
            OutputEnqueueResult::Queued => queued_normal += 1,
            OutputEnqueueResult::Overflowed => {
                saw_overflow = true;
                break;
            }
            other => panic!("unexpected enqueue result while saturating: {other:?}"),
        }
    }
    assert!(queued_normal >= OUTPUT_NORMAL_CAPACITY - 1);
    assert!(saw_overflow);
    assert!(producer.overflow_count() >= 1);

    // Even while the normal queue is 100% saturated, NoteOff spills into the priority lane.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 9_000,
                message: OutputMessage::NoteOff {
                    channel: 1,
                    pitch: 64,
                    velocity: 0,
                },
            },
        ),
        OutputEnqueueResult::QueuedPriority
    );

    // Resume backend and verify the priority NoteOff arrives without being lost.
    fixture.set_paused(false);
    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| {
        p.iter().any(|pkt| pkt.bytes == [0x81, 64, 0])
    });
    assert!(packets.iter().any(|pkt| pkt.bytes == [0x81, 64, 0]));

    // Now start two notes + sustain, pause, fill queue with new NoteOns, and issue Stop.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10_000,
                message: OutputMessage::NoteOn {
                    channel: 3,
                    pitch: 48,
                    velocity: 90,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10_001,
                message: OutputMessage::ControlChange {
                    channel: 3,
                    cc: 64,
                    value: 127,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    fixture.wait_for_packets(Duration::from_secs(2), |p| {
        p.iter().any(|pkt| pkt.bytes == [0xb3, 64, 127])
    });

    fixture.set_paused(true);
    // Trigger worker into paused send with a harmless CC, then pack queued NoteOn(72).
    let _ = producer.try_send(
        1,
        TimestampedOutputMessage {
            timestamp_ns: 10_100,
            message: OutputMessage::ControlChange {
                channel: 3,
                cc: 1,
                value: 5,
            },
        },
    );
    std::thread::sleep(Duration::from_millis(10));
    for _ in 0..(OUTPUT_NORMAL_CAPACITY + 2) {
        let _ = producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10_200,
                message: OutputMessage::NoteOn {
                    channel: 3,
                    pitch: 72,
                    velocity: 110,
                },
            },
        );
    }
    // Stop succeeds even under 100% queue saturation.
    assert_eq!(
        producer.request_stop(1),
        OutputEnqueueResult::QueuedPriority
    );
    fixture.set_paused(false);

    let after_stop = fixture.wait_for_packets(Duration::from_secs(2), |p| {
        p.iter().any(|pkt| pkt.bytes == [0xb3, 120, 0])
    });
    // Queued NoteOn(72) must have been discarded by Stop.
    assert!(
        !after_stop.iter().any(|pkt| pkt.bytes == [0x93, 72, 110]),
        "Stop must discard queued NoteOns"
    );
    // Terminal cleanup must release sounding pitch 48, sustain CC64, AllNotesOff, AllSoundOff.
    let tail: Vec<Vec<u8>> = after_stop
        .iter()
        .rev()
        .take(4)
        .map(|p| p.bytes.clone())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert_eq!(
        tail,
        vec![
            vec![0x83, 48, 0],
            vec![0xb3, 64, 0],
            vec![0xb3, 123, 0],
            vec![0xb3, 120, 0],
        ]
    );
}

#[test]
fn stale_activation_and_failed_connect_preserve_active_endpoint() {
    let fixture = SyntheticFixture::new(vec![port(1, "alpha"), port(2, "broken")]);
    fixture.fail_connect(2);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 5,
            port: port(1, "alpha"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 5,
            result: Ok(OutputConnectionState::Connected(port(1, "alpha"))),
        }
    );

    // Stale producer activation is refused without touching the wire.
    assert_eq!(
        producer.try_send(
            4,
            TimestampedOutputMessage {
                timestamp_ns: 1,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::StaleActivation
    );
    assert_eq!(
        producer.request_stop(4),
        OutputEnqueueResult::StaleActivation
    );

    // Failed connect and stale connect/disconnect keep activation 5 intact.
    handle
        .send(OutputCommand::Connect {
            activation: 6,
            port: port(2, "broken"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 6,
            result: Err(_),
        }
    ));
    handle
        .send(OutputCommand::Connect {
            activation: 5,
            port: port(1, "alpha"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 5,
            result: Err(_),
        }
    ));
    handle
        .send(OutputCommand::Disconnect { activation: 4 })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 4,
            result: Ok(OutputConnectionState::Disconnected),
        }
    );

    // Activation 5 still owns port 1 and delivers normally.
    assert_eq!(producer.active_activation(), 5);
    assert_eq!(
        producer.try_send(
            5,
            TimestampedOutputMessage {
                timestamp_ns: 42,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 62,
                    velocity: 88,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| !p.is_empty());
    assert_eq!(
        packets,
        vec![RecordedPacket {
            port_id: 1,
            timestamp_ns: 42,
            bytes: vec![0x90, 62, 88],
        }]
    );
}

#[test]
fn device_removal_invalidates_producer_and_allows_clean_reconnect() {
    let fixture = SyntheticFixture::new(vec![port(77, "ext")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(77, "ext"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(port(77, "ext"))),
        }
    );

    // Remove endpoint asynchronously via setup notification.
    fixture.set_ports(Vec::new());
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Err(_),
        }
    ));
    assert_eq!(producer.active_activation(), 0);
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 1,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Disconnected
    );

    // Restore endpoint and reconnect cleanly with a fresh activation.
    fixture.set_ports(vec![port(77, "ext")]);
    handle
        .send(OutputCommand::Connect {
            activation: 2,
            port: port(77, "ext"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 2,
            result: Ok(OutputConnectionState::Connected(port(77, "ext"))),
        }
    );
    assert_eq!(producer.active_activation(), 2);
    assert_eq!(
        producer.try_send(
            2,
            TimestampedOutputMessage {
                timestamp_ns: 55,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 67,
                    velocity: 99,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| !p.is_empty());
    assert_eq!(packets[0].bytes, vec![0x90, 67, 99]);
}

#[test]
fn shutdown_emits_terminal_cleanup_for_overlapping_notes_and_returns_promptly() {
    let fixture = SyntheticFixture::new(vec![port(55, "poly")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(55, "poly"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Send overlapping same-pitch NoteOn twice, one NoteOff (still held), plus another pitch & sustain.
    for msg in [
        OutputMessage::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        },
        OutputMessage::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 110,
        },
        OutputMessage::NoteOff {
            channel: 0,
            pitch: 60,
            velocity: 0,
        },
        OutputMessage::NoteOn {
            channel: 4,
            pitch: 67,
            velocity: 90,
        },
        OutputMessage::ControlChange {
            channel: 4,
            cc: 64,
            value: 127,
        },
    ] {
        assert_eq!(
            producer.try_send(
                1,
                TimestampedOutputMessage {
                    timestamp_ns: 10,
                    message: msg,
                },
            ),
            OutputEnqueueResult::Queued
        );
    }
    fixture.wait_for_packets(Duration::from_secs(2), |p| p.len() == 5);

    let started = std::time::Instant::now();
    drop(worker);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(100), "{elapsed:?}");

    // Producer is permanently disconnected after shutdown.
    assert_eq!(producer.active_activation(), 0);
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 20,
                message: OutputMessage::NoteOff {
                    channel: 0,
                    pitch: 60,
                    velocity: 0,
                },
            },
        ),
        OutputEnqueueResult::Disconnected
    );
    assert_eq!(fixture.closed_ports(), vec![55]);

    let cleanup: Vec<Vec<u8>> = fixture
        .packets()
        .into_iter()
        .skip(5)
        .map(|p| p.bytes)
        .collect();
    assert_eq!(
        cleanup,
        vec![
            vec![0x80, 60, 0],
            vec![0xb0, 123, 0],
            vec![0xb0, 120, 0],
            vec![0x84, 67, 0],
            vec![0xb4, 64, 0],
            vec![0xb4, 123, 0],
            vec![0xb4, 120, 0],
        ]
    );
}

#[test]
fn priority_queue_overflow_latches_deterministic_cleanup() {
    let fixture = SyntheticFixture::new(vec![port(9, "burst")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(9, "burst"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 1,
                message: OutputMessage::NoteOn {
                    channel: 2,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    fixture.wait_for_packets(Duration::from_secs(2), |p| p.len() == 1);

    fixture.set_paused(true);
    let _ = producer.try_send(
        1,
        TimestampedOutputMessage {
            timestamp_ns: 2,
            message: OutputMessage::ControlChange {
                channel: 2,
                cc: 1,
                value: 1,
            },
        },
    );
    std::thread::sleep(Duration::from_millis(10));

    // Fill normal queue completely.
    for _ in 0..=OUTPUT_NORMAL_CAPACITY {
        let _ = producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 3,
                message: OutputMessage::ControlChange {
                    channel: 2,
                    cc: 1,
                    value: 2,
                },
            },
        );
    }
    // Fill priority queue completely with NoteOffs, then trigger priority overflow latch.
    let mut latched = false;
    for i in 0..=(OUTPUT_PRIORITY_CAPACITY + 2) {
        let res = producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10 + i as u64,
                message: OutputMessage::NoteOff {
                    channel: 2,
                    pitch: (i % 128) as u8,
                    velocity: 0,
                },
            },
        );
        if res == OutputEnqueueResult::PriorityOverflowCleanupLatched {
            latched = true;
            break;
        }
    }
    assert!(latched);

    fixture.set_paused(false);
    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| {
        p.iter().any(|pkt| pkt.bytes == [0xb2, 120, 0])
    });
    assert!(packets.iter().any(|pkt| pkt.bytes == [0x82, 60, 0]));
    assert!(packets.iter().any(|pkt| pkt.bytes == [0xb2, 123, 0]));
    assert!(packets.iter().any(|pkt| pkt.bytes == [0xb2, 120, 0]));
}

#[test]
fn output_producer_is_send_and_not_sync_and_never_unparks_or_drops_final_ring() {
    fn assert_send<T: Send>() {}
    assert_send::<OutputProducer>();

    // Compile-time / runtime check that OutputProducer is !Sync: an inherent
    // `const NOT_SYNC = false` for `T: Sync` shadows the blanket trait `true`.
    trait IsNotSync {
        const NOT_SYNC: bool = true;
    }
    impl<T: ?Sized> IsNotSync for T {}
    struct SyncProbe<T: ?Sized>(std::marker::PhantomData<T>);
    impl<T: Sync + ?Sized> SyncProbe<T> {
        #[allow(dead_code)]
        const NOT_SYNC: bool = false;
    }
    const _: () = assert!(SyncProbe::<OutputProducer>::NOT_SYNC);

    let fixture = SyntheticFixture::new(vec![port(1, "synth")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(1, "synth"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Verify try_send and request_stop do not touch OutputWake::parked (no Thread::unpark syscall).
    let wake = worker.wake_for_test();
    let handoff = worker.handoff_for_test();
    // Pause backend via a single message so worker cannot clear `parked` while we inspect it.
    fixture.set_paused(true);
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 1,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    std::thread::sleep(Duration::from_millis(5));
    wake.set_parked(true);
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 2,
                message: OutputMessage::ControlChange {
                    channel: 0,
                    cc: 1,
                    value: 64,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    assert!(
        wake.is_parked(),
        "try_send must not invoke WorkerWake::unpark_if_parked on the audio thread"
    );
    assert_eq!(
        producer.request_stop(1),
        OutputEnqueueResult::QueuedPriority
    );
    assert!(
        wake.is_parked(),
        "request_stop must not invoke WorkerWake::unpark_if_parked on the audio thread"
    );
    wake.set_parked(false);
    fixture.set_paused(false);

    // Control retains final drop custody of SharedOutputHandoff: returning or
    // dropping OutputProducer while OutputWorker is alive leaves strong_count >= 2
    // (worker + test clone + thread), never dropping the ring storage.
    let before_return = Arc::strong_count(&handoff);
    worker.return_producer(producer).unwrap();
    assert_eq!(Arc::strong_count(&handoff), before_return);
    let producer = worker.take_producer().unwrap();
    drop(producer);
    assert!(Arc::strong_count(&handoff) >= 2);
}

#[test]
fn stale_activation_slots_and_stop_latches_never_bleed_into_reconnected_port() {
    let fixture = SyntheticFixture::new(vec![port(1, "port a"), port(2, "port b")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(1, "port a"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Switch to port b (activation 2).
    handle
        .send(OutputCommand::Connect {
            activation: 2,
            port: port(2, "port b"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 2,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Simulate the exact TOCTOU race where a delayed producer thread passed the
    // `active_activation == 1` check before Connect(2) ran `discard_all()`, then
    // pushed into both normal and priority rings and latched stop/panic for
    // activation 1 after Connect(2) published activation 2.
    let handoff = worker.handoff_for_test();
    let stale_note_on = OutputMessage::NoteOn {
        channel: 0,
        pitch: 60,
        velocity: 100,
    }
    .encode()
    .unwrap();
    let stale_note_off = OutputMessage::NoteOff {
        channel: 0,
        pitch: 60,
        velocity: 0,
    }
    .encode()
    .unwrap();
    let seq1 = handoff
        .next_sequence
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        + 1;
    let seq2 = handoff
        .next_sequence
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        + 1;
    assert!(handoff.normal.push(1, seq1, 10, stale_note_on));
    assert!(handoff.priority.push(1, seq2, 11, stale_note_off));
    handoff
        .panic_cleanup_activation
        .store(1, std::sync::atomic::Ordering::Release);
    handoff
        .stop_activation
        .store(1, std::sync::atomic::Ordering::Release);
    handoff
        .stop_epoch
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);

    // Enqueue one legitimate activation-2 event immediately after.
    assert_eq!(
        producer.try_send(
            2,
            TimestampedOutputMessage {
                timestamp_ns: 20,
                message: OutputMessage::NoteOn {
                    channel: 3,
                    pitch: 72,
                    velocity: 90,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );

    let packets = fixture.wait_for_packets(Duration::from_secs(2), |p| {
        p.iter()
            .any(|pkt| pkt.port_id == 2 && pkt.bytes == [0x93, 72, 90])
    });
    assert_eq!(
        packets,
        vec![RecordedPacket {
            port_id: 2,
            timestamp_ns: 20,
            bytes: vec![0x93, 72, 90],
        }],
        "stale activation-1 slots/stops must be discarded without bleeding into port 2"
    );
}

#[test]
fn idle_worker_control_commands_never_stall_for_idle_timeout() {
    let fixture = SyntheticFixture::new(vec![port(1, "synth")]);
    let worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();

    // Send 150 sequential Discover commands while the worker has no active
    // connection (idle timeout = 500 ms). Even a single lost wake would exceed
    // the 400 ms total budget.
    let start = std::time::Instant::now();
    for request_id in 1..=150_u64 {
        handle.send(OutputCommand::Discover { request_id }).unwrap();
        assert_eq!(
            next_event(&handle),
            OutputEvent::Ports {
                request_id,
                result: Ok(vec![port(1, "synth")]),
            }
        );
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(400),
        "idle command round-trips stalled (possible lost wake): {elapsed:?}"
    );
}

#[test]
fn output_worker_skips_presence_queries_during_bursts_and_coalesces_batches() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct BatchingState {
        ports: Vec<OutputPort>,
        paused: bool,
        batch_sizes: Vec<usize>,
        sent_bytes: Vec<Vec<u8>>,
        notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    struct BatchingBackend {
        inner: Arc<(Mutex<BatchingState>, Condvar)>,
        presence_checks: Arc<AtomicUsize>,
        present: Arc<AtomicBool>,
    }

    impl OutputBackend for BatchingBackend {
        type Endpoint = u32;

        fn install_setup_notifier(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
            self.inner.0.lock().unwrap().notifier = Some(notify);
        }

        fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
            Ok(self.inner.0.lock().unwrap().ports.clone())
        }

        fn connect(&mut self, port: &OutputPort) -> Result<Self::Endpoint, String> {
            Ok(port.id)
        }

        fn is_present(&mut self, _endpoint: &Self::Endpoint) -> bool {
            self.presence_checks.fetch_add(1, Ordering::SeqCst);
            self.present.load(Ordering::SeqCst)
        }

        fn send(
            &mut self,
            _endpoint: &mut Self::Endpoint,
            _timestamp_ns: u64,
            _message: EncodedMidiMessage,
        ) -> Result<(), OutputSendError> {
            panic!("worker must use send_batch rather than single-message send");
        }

        fn send_batch(
            &mut self,
            _endpoint: &mut Self::Endpoint,
            messages: &[(u64, EncodedMidiMessage)],
        ) -> Result<(), (usize, OutputSendError)> {
            let mut state = self.inner.0.lock().unwrap();
            while state.paused {
                let (next, _) = self
                    .inner
                    .1
                    .wait_timeout(state, Duration::from_millis(5))
                    .unwrap();
                state = next;
            }
            state.batch_sizes.push(messages.len());
            for &(_, message) in messages {
                state.sent_bytes.push(message.as_slice().to_vec());
            }
            self.inner.1.notify_all();
            Ok(())
        }

        fn close(&mut self, _endpoint: Self::Endpoint) {}
    }

    let inner = Arc::new((
        Mutex::new(BatchingState {
            ports: vec![port(1, "batched synth")],
            paused: false,
            batch_sizes: Vec::new(),
            sent_bytes: Vec::new(),
            notifier: None,
        }),
        Condvar::new(),
    ));
    let presence_checks = Arc::new(AtomicUsize::new(0));
    let present = Arc::new(AtomicBool::new(true));

    let mut worker = OutputWorker::start_with_backend(BatchingBackend {
        inner: Arc::clone(&inner),
        presence_checks: Arc::clone(&presence_checks),
        present: Arc::clone(&present),
    })
    .unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(1, "batched synth"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Pause on the first message so a 16-message burst accumulates in the ring.
    inner.0.lock().unwrap().paused = true;
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 100,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    std::thread::sleep(Duration::from_millis(5));
    for i in 0..16_u8 {
        assert_eq!(
            producer.try_send(
                1,
                TimestampedOutputMessage {
                    timestamp_ns: 200 + u64::from(i) * 10,
                    message: OutputMessage::ControlChange {
                        channel: 0,
                        cc: 1,
                        value: i,
                    },
                },
            ),
            OutputEnqueueResult::Queued
        );
    }
    {
        let mut state = inner.0.lock().unwrap();
        state.paused = false;
        inner.1.notify_all();
    }

    // Wait for all 17 messages to land.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    {
        let mut state = inner.0.lock().unwrap();
        while state.sent_bytes.len() < 17 {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for batched messages");
            let (next, _) = inner.1.wait_timeout(state, rem).unwrap();
            state = next;
        }
        assert!(
            state.batch_sizes.contains(&16),
            "expected 16-message burst to coalesce into a single send_batch call, got {:?}",
            state.batch_sizes
        );
    }

    // Without a CoreMIDI setup notification (and well within the 1s fallback),
    // is_present() must NOT have been called on every burst iteration.
    assert_eq!(
        presence_checks.load(Ordering::SeqCst),
        0,
        "is_present must not run per burst when setup_changed is false"
    );

    // Firing the setup notifier immediately triggers is_present() and detects removal.
    present.store(false, Ordering::SeqCst);
    let notifier = inner.0.lock().unwrap().notifier.clone().unwrap();
    notifier();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Err(_),
        }
    ));
    assert!(presence_checks.load(Ordering::SeqCst) >= 1);
}

#[test]
fn output_wait_policy_parks_indefinitely_when_idle_or_disconnected_and_backs_off_when_open() {
    use super::worker::{OutputWait, compute_output_wait};
    use crate::wake::IdleBackoff;

    const SCHEDULE: &[Duration] = &[
        Duration::from_millis(1),
        Duration::from_millis(2),
        Duration::from_millis(4),
        Duration::from_millis(50),
    ];

    let now = std::time::Instant::now();
    let mut backoff = IdleBackoff::new_at(
        Duration::from_millis(50),
        Duration::from_micros(500),
        SCHEDULE,
        now,
    );

    // Disconnected with empty outbox parks indefinitely (0 wakeups/sec).
    assert_eq!(
        compute_output_wait(false, false, false, &mut backoff),
        OutputWait::ParkIndefinitely
    );
    // Disconnected with retained outbox reply retries at 20 ms.
    assert_eq!(
        compute_output_wait(false, true, false, &mut backoff),
        OutputWait::Timeout(Duration::from_millis(20))
    );
    // Open port with idle_park=true and empty outbox parks indefinitely (0 wakeups/sec).
    assert_eq!(
        compute_output_wait(true, false, true, &mut backoff),
        OutputWait::ParkIndefinitely
    );
    // Open port with idle_park=true still flushes retained outbox replies.
    assert_eq!(
        compute_output_wait(true, true, true, &mut backoff),
        OutputWait::Timeout(Duration::from_millis(20))
    );
    // Open active port stays sub-millisecond inside active window.
    assert_eq!(
        compute_output_wait(true, false, false, &mut backoff),
        OutputWait::Timeout(Duration::from_micros(500))
    );
    // Open quiet port past active window backs off out of 500 us polling.
    let mut quiet = IdleBackoff::new_at(Duration::ZERO, Duration::from_micros(500), SCHEDULE, now);
    assert_eq!(
        compute_output_wait(true, false, false, &mut quiet),
        OutputWait::Timeout(Duration::from_millis(1))
    );
    assert_eq!(
        compute_output_wait(true, false, false, &mut quiet),
        OutputWait::Timeout(Duration::from_millis(2))
    );
    assert_eq!(
        compute_output_wait(true, false, false, &mut quiet),
        OutputWait::Timeout(Duration::from_millis(4))
    );
    assert_eq!(
        compute_output_wait(true, false, false, &mut quiet),
        OutputWait::Timeout(Duration::from_millis(50))
    );
    // Pending outbox caps long idle backoff to the 20 ms retry interval.
    assert_eq!(
        compute_output_wait(true, true, false, &mut quiet),
        OutputWait::Timeout(Duration::from_millis(20))
    );
}

#[test]
fn idle_open_output_port_parks_without_spinning_and_wakes_immediately_on_enqueue_or_stop() {
    let fixture = SyntheticFixture::new(vec![port(1, "idle synth")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();
    let wake = worker.wake_for_test();

    // 1. Disconnected worker enters indefinite park with zero further wakeups.
    let wait_parked = |wake: &crate::wake::WorkerWake| {
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !wake.is_parked() {
            assert!(
                std::time::Instant::now() < deadline,
                "worker did not enter parked state"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait_parked(&wake);
    let disconnected_parks = worker.park_count_for_test();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        worker.park_count_for_test(),
        disconnected_parks,
        "disconnected output worker must park indefinitely with 0 wakeups/sec"
    );

    // A setup notification without an endpoint must not leave the worker spinning.
    fixture.set_ports(vec![port(1, "idle synth")]);
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while worker.park_count_for_test() == disconnected_parks {
        assert!(
            std::time::Instant::now() < deadline,
            "setup wake did not repark"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    // 2. Connect port and mark idle_park=true: open port must generate 0 wakeups/sec.
    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(1, "idle synth"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(port(1, "idle synth"))),
        }
    );
    handle.set_idle_park(true);
    // Allow any single active->idle_park transition wakeup to settle into indefinite park.
    std::thread::sleep(Duration::from_millis(5));
    wait_parked(&wake);
    let parked_before = worker.park_count_for_test();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        worker.park_count_for_test(),
        parked_before,
        "idle-parked open output port must generate 0 wakeups/sec"
    );

    // 3. Enqueue a NoteOn and wake from idle_park: delivers immediately.
    let wake_start = std::time::Instant::now();
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 100,
                message: OutputMessage::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    handle.set_idle_park(false);
    let packets = fixture.wait_for_packets(Duration::from_secs(1), |p| !p.is_empty());
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].bytes, vec![0x90, 60, 100]);
    assert!(
        wake_start.elapsed() < Duration::from_millis(50),
        "idle-parked output port took too long to wake on enqueue: {:?}",
        wake_start.elapsed()
    );

    // 4. Park idle again, then issue Stop command: wakes immediately and emits cleanup.
    handle.set_idle_park(true);
    std::thread::sleep(Duration::from_millis(5));
    wait_parked(&wake);
    let parked_before_stop = worker.park_count_for_test();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(worker.park_count_for_test(), parked_before_stop);

    let stop_start = std::time::Instant::now();
    handle.send(OutputCommand::Stop { activation: 1 }).unwrap();
    let after_stop = fixture.wait_for_packets(Duration::from_secs(1), |p| {
        p.iter().any(|pkt| pkt.bytes == [0xb0, 120, 0])
    });
    assert!(after_stop.iter().any(|pkt| pkt.bytes == [0x80, 60, 0]));
    assert!(
        stop_start.elapsed() < Duration::from_millis(50),
        "idle-parked output port took too long to wake on stop: {:?}",
        stop_start.elapsed()
    );
}

#[test]
fn open_idle_output_port_backs_off_from_500us_polling_and_drains_syscall_free_producer() {
    let fixture = SyntheticFixture::new(vec![port(2, "backoff synth")]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(2, "backoff synth"),
        })
        .unwrap();
    assert_eq!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(port(2, "backoff synth"))),
        }
    );

    // Wait past the 50 ms active window + exponential backoff ramp (~31 ms).
    std::thread::sleep(Duration::from_millis(100));
    let parks_before = worker.park_count_for_test();
    std::thread::sleep(Duration::from_millis(120));
    let idle_parks = worker.park_count_for_test().saturating_sub(parks_before);
    // Flat 500 us polling would produce ~240 wakeups in 120 ms; backed off to 50 ms
    // it produces only ~2-3 wakeups.
    assert!(
        idle_parks <= 8,
        "expected open idle output port to back off out of 500 us polling, observed {idle_parks} parks in 120 ms"
    );

    // Wait-free, syscall-free producer enqueue still wakes and delivers without any control call.
    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 500,
                message: OutputMessage::NoteOn {
                    channel: 1,
                    pitch: 64,
                    velocity: 96,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    let packets = fixture.wait_for_packets(Duration::from_secs(1), |p| !p.is_empty());
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].bytes, vec![0x91, 64, 96]);
}

#[test]
fn transient_send_error_does_not_trigger_quadratic_suffix_retry_storm() {
    struct CountingTransientBackend {
        port: OutputPort,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl OutputBackend for CountingTransientBackend {
        type Endpoint = ();
        fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
            Ok(vec![self.port.clone()])
        }
        fn connect(&mut self, _port: &OutputPort) -> Result<Self::Endpoint, String> {
            Ok(())
        }
        fn is_present(&mut self, _endpoint: &Self::Endpoint) -> bool {
            true
        }
        fn send(
            &mut self,
            _endpoint: &mut Self::Endpoint,
            _timestamp_ns: u64,
            _message: EncodedMidiMessage,
        ) -> Result<(), OutputSendError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(OutputSendError::Transient("busy".into()))
        }
        fn send_batch(
            &mut self,
            _endpoint: &mut Self::Endpoint,
            _messages: &[(u64, EncodedMidiMessage)],
        ) -> Result<(), (usize, OutputSendError)> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err((0, OutputSendError::Transient("busy".into())))
        }
        fn close(&mut self, _endpoint: Self::Endpoint) {}
    }

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let backend = CountingTransientBackend {
        port: port(33, "transient"),
        calls: Arc::clone(&calls),
    };
    let mut worker = OutputWorker::start_with_backend(backend).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(33, "transient"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Enqueue 32 messages in a tight burst. Even if split across a few polls,
    // each batch hitting Transient must execute once (never O(N^2) suffix retries).
    for i in 0..32_u8 {
        assert_eq!(
            producer.try_send(
                1,
                TimestampedOutputMessage {
                    timestamp_ns: 100 + u64::from(i),
                    message: OutputMessage::ControlChange {
                        channel: 0,
                        cc: 1,
                        value: i,
                    },
                },
            ),
            OutputEnqueueResult::Queued
        );
    }
    // Wait briefly for the worker to drain, then drop (which also triggers cleanup).
    let deadline = std::time::Instant::now() + Duration::from_millis(200);
    while calls.load(std::sync::atomic::Ordering::SeqCst) == 0
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(worker);
    let total_calls = calls.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        (1..=32).contains(&total_calls),
        "expected linear/single-shot send_batch attempts on Transient, observed {total_calls}"
    );
}

struct FailOnceBackend {
    port: OutputPort,
    fail_next: Arc<std::sync::atomic::AtomicBool>,
    delivered: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
}

impl OutputBackend for FailOnceBackend {
    type Endpoint = ();
    fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
        Ok(vec![self.port.clone()])
    }
    fn connect(&mut self, _port: &OutputPort) -> Result<Self::Endpoint, String> {
        Ok(())
    }
    fn is_present(&mut self, _endpoint: &Self::Endpoint) -> bool {
        true
    }
    fn send(
        &mut self,
        _endpoint: &mut Self::Endpoint,
        _timestamp_ns: u64,
        message: EncodedMidiMessage,
    ) -> Result<(), OutputSendError> {
        if self
            .fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(OutputSendError::Transient("congested".into()));
        }
        self.delivered
            .lock()
            .unwrap()
            .push(message.as_slice().to_vec());
        Ok(())
    }
    fn send_batch(
        &mut self,
        _endpoint: &mut Self::Endpoint,
        messages: &[(u64, EncodedMidiMessage)],
    ) -> Result<(), (usize, OutputSendError)> {
        if self
            .fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err((0, OutputSendError::Transient("congested".into())));
        }
        let mut guard = self.delivered.lock().unwrap();
        for &(_, message) in messages {
            guard.push(message.as_slice().to_vec());
        }
        Ok(())
    }
    fn close(&mut self, _endpoint: Self::Endpoint) {}
}

#[test]
fn transient_send_error_preserves_unsent_note_off_and_sustain_for_bounded_retry() {
    let fail_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let delivered = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let backend = FailOnceBackend {
        port: port(34, "transient-release"),
        fail_next: Arc::clone(&fail_next),
        delivered: Arc::clone(&delivered),
    };
    let mut worker = OutputWorker::start_with_backend(backend).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(34, "transient-release"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    // Deliver NoteOn + SustainOn first.
    for msg in [
        OutputMessage::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        },
        OutputMessage::ControlChange {
            channel: 0,
            cc: 64,
            value: 127,
        },
    ] {
        assert_eq!(
            producer.try_send(
                1,
                TimestampedOutputMessage {
                    timestamp_ns: 10,
                    message: msg,
                },
            ),
            OutputEnqueueResult::Queued
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while delivered.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(delivered.lock().unwrap().len(), 2);

    // Inject one Transient error on the next batch containing CC1 + NoteOff + SustainOff.
    fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    for msg in [
        OutputMessage::ControlChange {
            channel: 0,
            cc: 1,
            value: 55,
        },
        OutputMessage::NoteOff {
            channel: 0,
            pitch: 60,
            velocity: 0,
        },
        OutputMessage::ControlChange {
            channel: 0,
            cc: 64,
            value: 0,
        },
    ] {
        assert_eq!(
            producer.try_send(
                1,
                TimestampedOutputMessage {
                    timestamp_ns: 20,
                    message: msg,
                },
            ),
            OutputEnqueueResult::Queued
        );
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while delivered.lock().unwrap().len() < 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    let after_retry = delivered.lock().unwrap().clone();
    assert!(
        after_retry.contains(&vec![0x80, 60, 0]),
        "unsent NoteOff must be delivered on bounded retry: {after_retry:?}"
    );
    assert!(
        after_retry.contains(&vec![0xb0, 64, 0]),
        "unsent sustain release must be delivered on bounded retry: {after_retry:?}"
    );
    assert!(
        !after_retry.contains(&vec![0xb0, 1, 55]),
        "non-release CC1 should not be retried on Transient: {after_retry:?}"
    );
    drop(worker);
}

#[test]
fn emit_cleanup_transient_preserves_ledger_and_retries_bounded() {
    let fail_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let delivered = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let backend = FailOnceBackend {
        port: port(35, "transient-cleanup"),
        fail_next: Arc::clone(&fail_next),
        delivered: Arc::clone(&delivered),
    };
    let mut worker = OutputWorker::start_with_backend(backend).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();

    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: port(35, "transient-cleanup"),
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection {
            activation: 1,
            result: Ok(OutputConnectionState::Connected(_)),
        }
    ));

    assert_eq!(
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 10,
                message: OutputMessage::NoteOn {
                    channel: 2,
                    pitch: 64,
                    velocity: 100,
                },
            },
        ),
        OutputEnqueueResult::Queued
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while delivered.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }

    // Fail the first Stop cleanup transiently even while idle_park is requested.
    fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    handle.set_idle_park(true);
    handle.send(OutputCommand::Stop { activation: 1 }).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while delivered.lock().unwrap().len() < 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    let cleanup: Vec<Vec<u8>> = delivered.lock().unwrap().iter().skip(1).cloned().collect();
    assert_eq!(
        cleanup,
        vec![vec![0x82, 64, 0], vec![0xb2, 123, 0], vec![0xb2, 120, 0]],
        "Stop cleanup must preserve ActiveNoteLedger on Transient and retry"
    );
    drop(worker);
}

#[test]
fn reset_controllers_uses_release_lane_when_normal_queue_is_full() {
    let shared = Arc::new(queue::SharedOutputHandoff::new());
    shared
        .active_activation
        .store(1, std::sync::atomic::Ordering::Release);
    let mut producer = OutputProducer::new(shared);
    let mut enqueue = |message| {
        producer.try_send(
            1,
            TimestampedOutputMessage {
                timestamp_ns: 1,
                message,
            },
        )
    };
    for _ in 0..OUTPUT_NORMAL_CAPACITY {
        assert_eq!(
            enqueue(OutputMessage::ChannelPressure {
                channel: 1,
                value: 10
            }),
            OutputEnqueueResult::Queued
        );
    }
    for reset in [
        OutputMessage::ResetAllControllers { channel: 1 },
        OutputMessage::ControlChange {
            channel: 1,
            cc: 121,
            value: 0,
        },
    ] {
        assert_eq!(enqueue(reset), OutputEnqueueResult::QueuedPriority);
    }
}

#[test]
fn reset_controllers_retries_sustain_release_after_transient_failure() {
    let mut backend = FailOnceBackend {
        port: port(1, "synth"),
        fail_next: Arc::default(),
        delivered: Arc::default(),
    };
    let mut active = cleanup::ActiveOutput::new(1, ());
    let reset = OutputMessage::ResetAllControllers { channel: 1 }
        .encode()
        .unwrap();
    let wheel = OutputMessage::ControlChange {
        channel: 1,
        cc: 1,
        value: 55,
    }
    .encode()
    .unwrap();
    active.schedule_unsent_releases(&[(1, wheel), (2, reset)]);
    active.next_retry_at = None;
    cleanup::flush_pending_retries(&mut backend, &mut active, &mut Vec::new());
    assert_eq!(*backend.delivered.lock().unwrap(), [vec![0xb1, 121, 0]]);
}

fn sounding_output() -> (SyntheticFixture, OutputWorker, OutputProducer) {
    let synth = port(1, "synth");
    let fixture = SyntheticFixture::new(vec![synth.clone()]);
    let mut worker = OutputWorker::start_with_backend(fixture.backend()).unwrap();
    let handle = worker.handle();
    let mut producer = worker.take_producer().unwrap();
    handle
        .send(OutputCommand::Connect {
            activation: 1,
            port: synth,
        })
        .unwrap();
    assert!(matches!(
        next_event(&handle),
        OutputEvent::Connection { result: Ok(_), .. }
    ));
    assert_eq!(
        producer.try_send(1, test_note(60)),
        OutputEnqueueResult::Queued
    );
    assert_eq!(
        fixture
            .wait_for_packets(Duration::from_millis(500), |p| !p.is_empty())
            .len(),
        1
    );
    (fixture, worker, producer)
}

fn test_note(pitch: u8) -> TimestampedOutputMessage {
    TimestampedOutputMessage {
        timestamp_ns: 10,
        message: OutputMessage::NoteOn {
            channel: 0,
            pitch,
            velocity: 100,
        },
    }
}

#[test]
fn stop_failure_retries_before_new_notes() {
    let (fixture, worker, mut producer) = sounding_output();
    fixture.inner.0.lock().unwrap().fail_send = Some(Box::new(move || {
        assert_eq!(
            producer.try_send(1, test_note(62)),
            OutputEnqueueResult::Queued
        );
        OutputSendError::Transient("busy".into())
    }));
    worker
        .handle()
        .send(OutputCommand::Stop { activation: 1 })
        .unwrap();
    let packets = fixture.wait_for_packets(Duration::from_millis(500), |p| p.len() >= 5);
    assert_eq!(
        packets.into_iter().map(|p| p.bytes).collect::<Vec<_>>(),
        [
            vec![0x90, 60, 100],
            vec![0x80, 60, 0],
            vec![0xb0, 123, 0],
            vec![0xb0, 120, 0],
            vec![0x90, 62, 100]
        ]
    );
}

#[test]
fn stop_failure_retires_disconnected_endpoint() {
    let (fixture, worker, producer) = sounding_output();
    fixture.inner.0.lock().unwrap().fail_send =
        Some(Box::new(|| OutputSendError::Disconnected("gone".into())));
    let handle = worker.handle();
    handle.send(OutputCommand::Stop { activation: 1 }).unwrap();
    handle
        .send(OutputCommand::Discover { request_id: 2 })
        .unwrap();
    assert!(
        matches!(next_event(&handle), OutputEvent::Connection {activation: 1, result: Err(reason)} if reason == "gone")
    );
    assert_eq!(producer.active_activation(), 0);
    assert_eq!(fixture.closed_ports(), [1]);
}

#[test]
fn priority_release_cannot_overtake_a_concurrent_normal_refill() {
    let shared = Arc::new(queue::SharedOutputHandoff::new());
    shared
        .active_activation
        .store(1, std::sync::atomic::Ordering::Release);
    let mut producer = OutputProducer::new(Arc::clone(&shared));
    let empty = shared.normal.peek();
    for _ in 0..OUTPUT_NORMAL_CAPACITY {
        assert_eq!(
            producer.try_send(1, test_note(60)),
            OutputEnqueueResult::Queued
        );
    }
    let off = TimestampedOutputMessage {
        timestamp_ns: 11,
        message: OutputMessage::NoteOff {
            channel: 0,
            pitch: 60,
            velocity: 0,
        },
    };
    assert_eq!(
        producer.try_send(1, off),
        OutputEnqueueResult::QueuedPriority
    );
    assert_eq!(
        worker::pop_next_in_order(&shared, empty).unwrap().sequence,
        1
    );
    assert_eq!(
        producer.try_send(1, test_note(62)),
        OutputEnqueueResult::Queued
    );
    for expected in 2..=OUTPUT_NORMAL_CAPACITY as u64 + 2 {
        assert_eq!(
            worker::pop_next_in_order(&shared, shared.normal.peek())
                .unwrap()
                .sequence,
            expected
        );
    }
}
