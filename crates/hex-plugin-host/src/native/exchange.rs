//! Shared non-RT control/worker exchange helpers used by both [`ControlClient`]
//! (out-of-band control socket) and [`Prepared`] (serialized worker socket).
//! Consolidates edit polling, controller parameter-page begin/poll, and live
//! state capture begin/poll without changing wire framing or error semantics.
use super::*;
use crate::protocol::{ControllerRequest, ParameterPageProgress};

pub(super) struct ExchangeChannel<'a> {
    pub channel: &'a mut Channel,
    pub packet: &'a mut Packet,
    pub config: &'a Configuration,
    pub cancellation: &'a Cancellation,
    pub exchange_limit: Duration,
}

#[derive(Clone, Copy)]
pub(super) enum EditSequenceMode {
    /// Serialized audio lane requires the exact current sequence.
    Exact(u64),
    /// Out-of-band control lane accepts any sequence `>= min_sequence`.
    AtLeast(u64),
}

#[derive(Clone, Copy)]
pub(super) enum EditPollKind {
    Standard,
    Recovery,
    FlushIdle,
}

#[derive(Clone, Copy)]
pub(super) struct EditPollRequest {
    pub sequence_mode: EditSequenceMode,
    pub operation: u64,
    pub previous: (u64, u64),
    pub kind: EditPollKind,
}

pub(super) fn poll_edits_exchange(
    io: &mut ExchangeChannel<'_>,
    poll: EditPollRequest,
) -> Result<(protocol::RecoveryEdits, u64)> {
    let EditPollRequest {
        sequence_mode,
        operation,
        previous,
        kind,
    } = poll;
    let request_sequence = match sequence_mode {
        EditSequenceMode::Exact(seq) | EditSequenceMode::AtLeast(seq) => seq,
    };
    let recovery = matches!(kind, EditPollKind::Recovery | EditPollKind::FlushIdle);
    let request = match kind {
        EditPollKind::FlushIdle => {
            protocol::idle_editor_edit_request(io.config, request_sequence, operation)?
        }
        EditPollKind::Recovery => {
            protocol::recovery_edit_request(io.config, request_sequence, operation)?
        }
        EditPollKind::Standard => protocol::edit_request(io.config, request_sequence, operation)?,
    };
    let until = end_after(io.exchange_limit)?;
    let token = io.cancellation.clone();
    io.channel.send(&request, until, &mut || token.check())?;
    io.channel.read(io.packet, until, &mut || token.check())?;
    if io.packet.magic() == b"HXVIER01" {
        return Err(Error::Worker(protocol::error(
            io.packet.body()?,
            io.config.binding,
        )?));
    }
    let magic = if recovery { b"HXVIGE02" } else { b"HXVIGE01" };
    if io.packet.magic() != magic {
        return Err(Error::Protocol("missing parameter edit acknowledgement"));
    }
    let body = io.packet.body()?;
    match (sequence_mode, recovery) {
        (EditSequenceMode::Exact(seq), true) => Ok((
            protocol::recovery_edits(body, io.config, seq, operation, previous)?,
            seq,
        )),
        (EditSequenceMode::Exact(seq), false) => Ok((
            protocol::RecoveryEdits {
                edits: protocol::parameter_edits(body, io.config, seq, operation, previous)?,
                pending_latency_restart: None,
            },
            seq,
        )),
        (EditSequenceMode::AtLeast(min_seq), true) => {
            protocol::recovery_edits_at_least(body, io.config, min_seq, operation, previous)
        }
        (EditSequenceMode::AtLeast(min_seq), false) => {
            let (edits, observed_sequence) =
                protocol::parameter_edits_at_least(body, io.config, min_seq, operation, previous)?;
            Ok((
                protocol::RecoveryEdits {
                    edits,
                    pending_latency_restart: None,
                },
                observed_sequence,
            ))
        }
    }
}

/// When polling an already-admitted query or live capture, always perform one
/// bounded I/O exchange before enforcing `deadline`: if the host control thread
/// was stalled (e.g. during a long offline bounce), a healthy helper that
/// already finished delivers its terminal instead of being falsely killed.
fn exchange_deadline(exchange_limit: Duration, deadline: Instant, poll: bool) -> Result<Instant> {
    let io_until = end_after(exchange_limit)?;
    Ok(if poll {
        io_until
    } else {
        io_until.min(deadline)
    })
}

pub(super) fn parameter_page_exchange(
    io: &mut ExchangeChannel<'_>,
    sequence: u64,
    operation: u64,
    query: ControllerRequest,
    deadline: Instant,
    poll: bool,
) -> Result<ParameterPageProgress> {
    let request = protocol::parameter_page_request(io.config, sequence, operation, query, poll)?;
    let until = exchange_deadline(io.exchange_limit, deadline, poll)?;
    let token = io.cancellation.clone();
    io.channel.send(&request, until, &mut || token.check())?;
    io.channel.read(io.packet, until, &mut || token.check())?;
    if io.packet.magic() == b"HXVIER01" {
        return Err(Error::Worker(protocol::error(
            io.packet.body()?,
            io.config.binding,
        )?));
    }
    if io.packet.magic() != b"HXVIMD03" {
        return Err(Error::Protocol("missing controller page acknowledgement"));
    }
    let progress =
        protocol::parameter_page(io.packet.body()?, io.config, sequence, operation, query)?;
    if poll && matches!(progress, ParameterPageProgress::Pending) && Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    Ok(progress)
}

pub(super) fn live_capture_exchange(
    io: &mut ExchangeChannel<'_>,
    sequence: u64,
    operation: u64,
    deadline: Instant,
    poll: bool,
) -> Result<Option<NativeDeviceState>> {
    let request = protocol::live_capture_request(io.config, sequence, operation, poll)?;
    let until = exchange_deadline(io.exchange_limit, deadline, poll)?;
    let token = io.cancellation.clone();
    io.channel.send(&request, until, &mut || token.check())?;
    io.channel.read(io.packet, until, &mut || token.check())?;
    let reply = protocol::live_capture_reply(
        io.packet.magic(),
        io.packet.body()?,
        io.config,
        sequence,
        operation,
    );
    io.packet.shrink_to_pcm();
    // Cancellation wins over a decoded reply or refusal; a worker error or
    // malformed frame stays the terminal cause.
    if matches!(reply, Ok(_) | Err(Error::CaptureRefused(_))) {
        token.check()?;
    }
    if poll && matches!(reply, Ok(None)) && Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    reply
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::protocol::{CAPTURE_REFUSAL_MAGIC, PluginEditorState, StateCaptureRefusal};
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    fn test_config() -> Configuration {
        Configuration {
            binding: Binding {
                root: 1,
                instance: 1371,
                graph: 10,
                epoch: 1502,
            },
            identity: Identity {
                class: ClassId::new([7; 16]).unwrap(),
                binary: BinaryIdentity {
                    executable_sha256: [1; 32],
                    info_sha256: [2; 32],
                },
            },
            bundle: "/tmp/FixtureSynth.vst3".into(),
            executable: "Contents/MacOS/FixtureSynth".into(),
            sample_rate: 48_000.0,
            quantum: 128,
            input_channels: 2,
            output_channels: 2,
            restore: None,
        }
    }

    fn prefix_body(config: &Configuration, sequence: u64, operation: u64) -> Vec<u8> {
        let frames = sequence * u64::from(config.quantum);
        let mut body = Vec::new();
        protocol::stamp(&mut body, config.binding);
        for word in [sequence, frames, operation] {
            body.extend_from_slice(&word.to_le_bytes());
        }
        body
    }

    #[test]
    fn poll_parameter_page_delivers_completed_reply_after_expired_deadline_and_times_out_pending() {
        let config = test_config();
        let cancellation = PreparationCancellation::new_on_control().unwrap().token;
        let past_deadline = Instant::now() - Duration::from_secs(5);

        // Case 1: Caller thread was stalled past `deadline`, but helper already
        // finished `EditorVisibility` and replies `Editor(Open)`.
        {
            let (host_stream, mut peer) = UnixStream::pair().unwrap();
            let mut channel = Channel::new(host_stream).unwrap();
            let mut packet = Packet::new().unwrap();
            let mut body = prefix_body(&config, 10, 1);
            body.push(4); // editor status
            body.push(1); // PluginEditorState::Open
            peer.write_all(&protocol::control(*b"HXVIMD03", &body).unwrap())
                .unwrap();

            let mut io = ExchangeChannel {
                channel: &mut channel,
                packet: &mut packet,
                config: &config,
                cancellation: &cancellation,
                exchange_limit: Duration::from_secs(1),
            };
            let result = parameter_page_exchange(
                &mut io,
                10,
                1,
                ControllerRequest::EditorVisibility,
                past_deadline,
                true,
            );
            assert_eq!(
                result.expect("completed terminal must succeed despite delayed poll"),
                ParameterPageProgress::Editor(PluginEditorState::Open)
            );
        }

        // Case 2: Helper is still reporting `Pending` past `deadline` -> Timeout.
        {
            let (host_stream, mut peer) = UnixStream::pair().unwrap();
            let mut channel = Channel::new(host_stream).unwrap();
            let mut packet = Packet::new().unwrap();
            let mut body = prefix_body(&config, 10, 1);
            body.push(0); // Pending
            peer.write_all(&protocol::control(*b"HXVIMD03", &body).unwrap())
                .unwrap();

            let mut io = ExchangeChannel {
                channel: &mut channel,
                packet: &mut packet,
                config: &config,
                cancellation: &cancellation,
                exchange_limit: Duration::from_secs(1),
            };
            let result = parameter_page_exchange(
                &mut io,
                10,
                1,
                ControllerRequest::EditorVisibility,
                past_deadline,
                true,
            );
            assert!(matches!(result, Err(Error::Timeout)));
        }
    }

    #[test]
    fn poll_live_capture_delivers_terminal_after_expired_deadline_and_times_out_pending() {
        let config = test_config();
        let cancellation = PreparationCancellation::new_on_control().unwrap().token;
        let past_deadline = Instant::now() - Duration::from_secs(5);

        // Case 1: Helper already produced a non-terminal refusal (`StillChanging`).
        {
            let (host_stream, mut peer) = UnixStream::pair().unwrap();
            let mut channel = Channel::new(host_stream).unwrap();
            let mut packet = Packet::new().unwrap();
            let mut body = prefix_body(&config, 10, 2);
            body.push(2); // STATE_STILL_CHANGING
            peer.write_all(&protocol::control(CAPTURE_REFUSAL_MAGIC, &body).unwrap())
                .unwrap();

            let mut io = ExchangeChannel {
                channel: &mut channel,
                packet: &mut packet,
                config: &config,
                cancellation: &cancellation,
                exchange_limit: Duration::from_secs(1),
            };
            let result = live_capture_exchange(&mut io, 10, 2, past_deadline, true);
            assert!(matches!(
                result,
                Err(Error::CaptureRefused(StateCaptureRefusal::StillChanging))
            ));
        }

        // Case 2: Helper still reports `Pending` past `deadline` -> Timeout.
        {
            let (host_stream, mut peer) = UnixStream::pair().unwrap();
            let mut channel = Channel::new(host_stream).unwrap();
            let mut packet = Packet::new().unwrap();
            let mut body = prefix_body(&config, 10, 2);
            body.extend_from_slice(&[0; 5]); // pending = 0, payload_len = 0
            peer.write_all(&protocol::control(*b"HXVLCA02", &body).unwrap())
                .unwrap();

            let mut io = ExchangeChannel {
                channel: &mut channel,
                packet: &mut packet,
                config: &config,
                cancellation: &cancellation,
                exchange_limit: Duration::from_secs(1),
            };
            let result = live_capture_exchange(&mut io, 10, 2, past_deadline, true);
            assert!(matches!(result, Err(Error::Timeout)));
        }
    }
}
