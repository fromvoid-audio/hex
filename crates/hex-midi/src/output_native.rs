//! Platform-specific hardware MIDI output backend (CoreMIDI destinations on
//! macOS; explicit unsupported refusal on non-macOS targets).

#[cfg(target_os = "macos")]
use crate::output::OUTPUT_MAX_EVENTS_PER_DRAIN;
use crate::output::{EncodedMidiMessage, OutputBackend, OutputPort, OutputSendError};
#[cfg(any(target_os = "macos", test))]
use crate::output::{MAX_OUTPUT_PORT_NAME_BYTES, MAX_OUTPUT_PORTS};
#[cfg(target_os = "macos")]
use std::sync::Arc;

/// Filters raw OS destination metadata into valid [`OutputPort`] descriptors,
/// skipping individual malformed endpoints (missing unique ID, missing/empty/
/// oversized display name) rather than failing discovery for all valid ports.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn filter_discovered_output_ports<I>(candidates: I) -> Result<Vec<OutputPort>, String>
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
        if name.is_empty() || name.len() > MAX_OUTPUT_PORT_NAME_BYTES {
            continue;
        }
        if ports.len() >= MAX_OUTPUT_PORTS {
            return Err("midi output exceeds 127 ports".into());
        }
        ports.push(OutputPort { id, name });
    }
    Ok(ports)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::timebase::MachTimebase;
    use coremidi::{
        Client, Destination, Destinations, Notification, OutputPort as CoreMidiOutputPort,
        PacketBuffer,
    };

    const PACKET_BUFFER_CAPACITY_BYTES: usize = OUTPUT_MAX_EVENTS_PER_DRAIN * 24;

    pub(super) fn flush_packet_batches<E>(
        packet_buffer: &mut PacketBuffer,
        timebase: MachTimebase,
        messages: &[(u64, EncodedMidiMessage)],
        mut send_buffer: impl FnMut(&PacketBuffer) -> Result<(), E>,
    ) -> Result<(), (usize, E)> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut delivered = 0_usize;
        let mut pending = 0_usize;
        let mut last_ticks: Option<u64> = None;
        packet_buffer.clear();

        for &(timestamp_ns, message) in messages {
            let ticks = if timestamp_ns == 0 {
                0
            } else {
                timebase.nanos_to_ticks_saturating(timestamp_ns)
            };
            // CoreMIDI requires non-decreasing timestamps within one PacketList.
            if last_ticks.is_some_and(|prev| ticks < prev) && pending > 0 {
                if let Err(error) = send_buffer(packet_buffer) {
                    packet_buffer.clear();
                    return Err((delivered, error));
                }
                delivered += pending;
                pending = 0;
                packet_buffer.clear();
            }
            packet_buffer.push_data(ticks, message.as_slice());
            last_ticks = Some(ticks);
            pending += 1;
        }

        if pending > 0 {
            if let Err(error) = send_buffer(packet_buffer) {
                packet_buffer.clear();
                return Err((delivered, error));
            }
            packet_buffer.clear();
        }
        Ok(())
    }

    pub(crate) struct CoreMidiEndpoint {
        port_id: u32,
        // Drop output port before CoreMIDI client.
        output_port: CoreMidiOutputPort,
        _client: Client,
        destination: Destination,
        timebase: MachTimebase,
        packet_buffer: PacketBuffer,
    }

    pub(crate) struct PlatformOutputBackend {
        notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl PlatformOutputBackend {
        pub(crate) fn new() -> Self {
            Self { notifier: None }
        }
    }

    fn destination_by_id(id: u32) -> Option<Destination> {
        Destinations
            .into_iter()
            .take(MAX_OUTPUT_PORTS + 1)
            .find(|destination| destination.unique_id() == Some(id))
    }

    impl OutputBackend for PlatformOutputBackend {
        type Endpoint = CoreMidiEndpoint;

        fn install_setup_notifier(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
            self.notifier = Some(notify);
        }

        fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
            let candidates = Destinations
                .into_iter()
                .map(|destination| (destination.unique_id(), destination.display_name()));
            filter_discovered_output_ports(candidates)
        }

        fn connect(&mut self, port: &OutputPort) -> Result<Self::Endpoint, String> {
            let destination =
                destination_by_id(port.id).ok_or("midi output port is unavailable")?;
            let notifier = self.notifier.clone();
            let client = Client::new_with_notifications(
                "hex midi output",
                move |notification: &Notification| {
                    if matches!(
                        notification,
                        Notification::SetupChanged
                            | Notification::ObjectAdded(_)
                            | Notification::ObjectRemoved(_)
                            | Notification::IoError(_)
                    ) && let Some(notify) = notifier.as_ref()
                    {
                        notify();
                    }
                },
            )
            .map_err(|status| format!("midi output client failed: {status}"))?;
            let output_port = client
                .output_port("hex midi output")
                .map_err(|status| format!("midi output port creation failed: {status}"))?;
            Ok(CoreMidiEndpoint {
                port_id: port.id,
                output_port,
                _client: client,
                destination,
                timebase: MachTimebase::host(),
                packet_buffer: PacketBuffer::with_capacity(PACKET_BUFFER_CAPACITY_BYTES),
            })
        }

        fn is_present(&mut self, endpoint: &Self::Endpoint) -> bool {
            endpoint
                .destination
                .unique_id()
                .filter(|&id| id == endpoint.port_id)
                .and_then(destination_by_id)
                .is_some_and(|current| current == endpoint.destination)
        }

        fn send(
            &mut self,
            endpoint: &mut Self::Endpoint,
            timestamp_ns: u64,
            message: EncodedMidiMessage,
        ) -> Result<(), OutputSendError> {
            self.send_batch(endpoint, &[(timestamp_ns, message)])
                .map_err(|(_, error)| error)
        }

        fn send_batch(
            &mut self,
            endpoint: &mut Self::Endpoint,
            messages: &[(u64, EncodedMidiMessage)],
        ) -> Result<(), (usize, OutputSendError)> {
            let output_port = &endpoint.output_port;
            let destination = &endpoint.destination;
            let timebase = endpoint.timebase;
            let result =
                flush_packet_batches(&mut endpoint.packet_buffer, timebase, messages, |buffer| {
                    output_port.send(destination, buffer)
                });
            result.map_err(|(delivered, status)| {
                let error = self.classify_send_error(endpoint, status);
                (delivered, error)
            })
        }

        fn close(&mut self, endpoint: Self::Endpoint) {
            drop(endpoint);
        }
    }

    impl PlatformOutputBackend {
        fn classify_send_error(
            &mut self,
            endpoint: &CoreMidiEndpoint,
            status: i32,
        ) -> OutputSendError {
            if !self.is_present(endpoint) {
                OutputSendError::Disconnected(format!("midi output disconnected: {status}"))
            } else {
                OutputSendError::Transient(format!("midi output send failed: {status}"))
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    pub(crate) struct UnsupportedEndpoint;

    pub(crate) struct PlatformOutputBackend;

    impl PlatformOutputBackend {
        pub(crate) fn new() -> Self {
            Self
        }
    }

    impl OutputBackend for PlatformOutputBackend {
        type Endpoint = UnsupportedEndpoint;

        fn discover(&mut self) -> Result<Vec<OutputPort>, String> {
            Err("hardware midi output currently supports macos only".into())
        }

        fn connect(&mut self, _port: &OutputPort) -> Result<Self::Endpoint, String> {
            Err("hardware midi output currently supports macos only".into())
        }

        fn is_present(&mut self, _endpoint: &Self::Endpoint) -> bool {
            false
        }

        fn send(
            &mut self,
            _endpoint: &mut Self::Endpoint,
            _timestamp_ns: u64,
            _message: EncodedMidiMessage,
        ) -> Result<(), OutputSendError> {
            Err(OutputSendError::Disconnected(
                "hardware midi output currently supports macos only".into(),
            ))
        }

        fn close(&mut self, _endpoint: Self::Endpoint) {}
    }
}

pub(crate) use platform::PlatformOutputBackend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_skips_malformed_endpoints_and_preserves_valid_ports() {
        let oversized = "x".repeat(MAX_OUTPUT_PORT_NAME_BYTES + 1);
        let discovered = filter_discovered_output_ports(vec![
            (None, Some("missing id".into())),
            (Some(10), Some("valid synth".into())),
            (Some(20), None),
            (Some(30), Some(String::new())),
            (Some(40), Some(oversized)),
            (Some(50), Some("valid drum".into())),
        ])
        .unwrap();
        assert_eq!(
            discovered,
            vec![
                OutputPort {
                    id: 10,
                    name: "valid synth".into(),
                },
                OutputPort {
                    id: 50,
                    name: "valid drum".into(),
                },
            ]
        );
    }

    #[test]
    fn discover_still_enforces_maximum_valid_port_limit() {
        let too_many =
            (1..=(MAX_OUTPUT_PORTS as u32 + 1)).map(|id| (Some(id), Some(format!("port {id}"))));
        let err = filter_discovered_output_ports(too_many).unwrap_err();
        assert!(err.contains("127"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn packet_buffer_batches_monotonic_burst_into_one_send_and_splits_on_regression() {
        use crate::output::OutputMessage;
        use crate::timebase::MachTimebase;
        use coremidi::PacketBuffer;

        let mut buffer = PacketBuffer::with_capacity(OUTPUT_MAX_EVENTS_PER_DRAIN * 24);
        let initial_cap = buffer.capacity();
        let timebase = MachTimebase::host();
        let note_on = OutputMessage::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        }
        .encode()
        .unwrap();
        let cc = OutputMessage::ControlChange {
            channel: 0,
            cc: 1,
            value: 64,
        }
        .encode()
        .unwrap();
        let note_off = OutputMessage::NoteOff {
            channel: 0,
            pitch: 60,
            velocity: 0,
        }
        .encode()
        .unwrap();

        // 1. Monotonic burst sends as one single PacketBuffer without growing capacity.
        let mut flushes = 0_usize;
        let mut total_bytes = 0_usize;
        platform::flush_packet_batches(
            &mut buffer,
            timebase,
            &[(1_000, note_on), (1_000, cc), (2_000, note_off)],
            |packets| {
                flushes += 1;
                for pkt in packets.iter() {
                    total_bytes += pkt.data().len();
                }
                Ok::<(), i32>(())
            },
        )
        .unwrap();
        assert_eq!(flushes, 1);
        assert_eq!(total_bytes, 9);
        assert_eq!(buffer.capacity(), initial_cap);

        // 2. A decreasing timestamp (e.g. immediate 0 after future timestamp) splits cleanly.
        let mut split_flushes = 0_usize;
        platform::flush_packet_batches(
            &mut buffer,
            timebase,
            &[(5_000_000, note_on), (0, note_off)],
            |_| {
                split_flushes += 1;
                Ok::<(), i32>(())
            },
        )
        .unwrap();
        assert_eq!(split_flushes, 2);
    }
}
