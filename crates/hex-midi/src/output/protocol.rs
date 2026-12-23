//! Public MIDI output protocol types, encoding, constants, and backend trait.
use std::sync::Arc;

/// Maximum number of hardware MIDI output ports enumerated by one discovery call.
pub const MAX_OUTPUT_PORTS: usize = 127;
/// Maximum byte length of a validated MIDI output port display name.
pub const MAX_OUTPUT_PORT_NAME_BYTES: usize = 1024;
/// Fixed power-of-two capacity of the normal timestamped output SPSC ring.
pub const OUTPUT_NORMAL_CAPACITY: usize = 512;
/// Fixed power-of-two capacity of the priority NoteOff/release SPSC ring.
pub const OUTPUT_PRIORITY_CAPACITY: usize = 256;
/// Maximum queued output events drained per worker wakeup before re-checking
/// control commands, stop requests, and endpoint presence.
pub const OUTPUT_MAX_EVENTS_PER_DRAIN: usize = 256;

/// Stable hardware MIDI output endpoint descriptor.
///
/// Selection is strictly by [`Self::id`] (CoreMIDI `kMIDIPropertyUniqueID` on
/// macOS), never by list index or display name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OutputPort {
    pub id: u32,
    pub name: String,
}

/// Validation errors for outbound MIDI 1.0 channel messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputError {
    InvalidChannel,
    InvalidDataByte,
    InvalidVelocity,
    InvalidPitchBend,
}

/// Validated 2- or 3-byte MIDI 1.0 wire message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedMidiMessage {
    pub bytes: [u8; 3],
    pub len: u8,
}

impl EncodedMidiMessage {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len).min(3)]
    }

    pub(super) fn pack(self) -> u32 {
        u32::from(self.bytes[0])
            | (u32::from(self.bytes[1]) << 8)
            | (u32::from(self.bytes[2]) << 16)
            | (u32::from(self.len) << 24)
    }

    pub(super) fn unpack(word: u32) -> Self {
        Self {
            bytes: [
                (word & 0xff) as u8,
                ((word >> 8) & 0xff) as u8,
                ((word >> 16) & 0xff) as u8,
            ],
            len: ((word >> 24) & 0xff).min(3) as u8,
        }
    }
}

/// Typed outbound MIDI 1.0 channel voice and channel mode messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMessage {
    NoteOn {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    PolyPressure {
        channel: u8,
        pitch: u8,
        value: u8,
    },
    ControlChange {
        channel: u8,
        cc: u8,
        value: u8,
    },
    ProgramChange {
        channel: u8,
        program: u8,
    },
    ChannelPressure {
        channel: u8,
        value: u8,
    },
    /// 14-bit unsigned MIDI pitch bend (`0..=16383`, center `8192`).
    PitchBend {
        channel: u8,
        value: u16,
    },
    AllNotesOff {
        channel: u8,
    },
    AllSoundOff {
        channel: u8,
    },
    ResetAllControllers {
        channel: u8,
    },
}

// CC121 releases sustain too. Keep queue admission and wire retries in sync.
pub(super) fn is_release_cc(cc: u8, value: u8) -> bool {
    use crate::note_events::ControlChange;
    (cc == ControlChange::SUSTAIN && value < 64)
        || cc == ControlChange::RESET_ALL_CONTROLLERS
        || crate::note_events::is_all_notes_off_cc(cc)
}

impl OutputMessage {
    pub fn channel(self) -> u8 {
        match self {
            Self::NoteOn { channel, .. }
            | Self::NoteOff { channel, .. }
            | Self::PolyPressure { channel, .. }
            | Self::ControlChange { channel, .. }
            | Self::ProgramChange { channel, .. }
            | Self::ChannelPressure { channel, .. }
            | Self::PitchBend { channel, .. }
            | Self::AllNotesOff { channel }
            | Self::AllSoundOff { channel }
            | Self::ResetAllControllers { channel } => channel,
        }
    }

    pub fn is_note_off_or_release(self) -> bool {
        match self {
            Self::NoteOff { .. }
            | Self::AllNotesOff { .. }
            | Self::AllSoundOff { .. }
            | Self::ResetAllControllers { .. } => true,
            Self::ControlChange { cc, value, .. } => is_release_cc(cc, value),
            _ => false,
        }
    }

    pub fn encode(self) -> Result<EncodedMidiMessage, OutputError> {
        let ch = self.channel();
        if ch > 15 {
            return Err(OutputError::InvalidChannel);
        }
        match self {
            Self::NoteOn {
                pitch, velocity, ..
            } => {
                if pitch > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                if velocity == 0 || velocity > 127 {
                    return Err(OutputError::InvalidVelocity);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0x90 | ch, pitch, velocity],
                    len: 3,
                })
            }
            Self::NoteOff {
                pitch, velocity, ..
            } => {
                if pitch > 127 || velocity > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0x80 | ch, pitch, velocity],
                    len: 3,
                })
            }
            Self::PolyPressure { pitch, value, .. } => {
                if pitch > 127 || value > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0xa0 | ch, pitch, value],
                    len: 3,
                })
            }
            Self::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0xb0 | ch, cc, value],
                    len: 3,
                })
            }
            Self::ProgramChange { program, .. } => {
                if program > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0xc0 | ch, program, 0],
                    len: 2,
                })
            }
            Self::ChannelPressure { value, .. } => {
                if value > 127 {
                    return Err(OutputError::InvalidDataByte);
                }
                Ok(EncodedMidiMessage {
                    bytes: [0xd0 | ch, value, 0],
                    len: 2,
                })
            }
            Self::PitchBend { value, .. } => {
                if value > 16_383 {
                    return Err(OutputError::InvalidPitchBend);
                }
                let lsb = (value & 0x7f) as u8;
                let msb = ((value >> 7) & 0x7f) as u8;
                Ok(EncodedMidiMessage {
                    bytes: [0xe0 | ch, lsb, msb],
                    len: 3,
                })
            }
            Self::AllNotesOff { .. } => Ok(EncodedMidiMessage {
                bytes: [0xb0 | ch, 123, 0],
                len: 3,
            }),
            Self::AllSoundOff { .. } => Ok(EncodedMidiMessage {
                bytes: [0xb0 | ch, 120, 0],
                len: 3,
            }),
            Self::ResetAllControllers { .. } => Ok(EncodedMidiMessage {
                bytes: [0xb0 | ch, 121, 0],
                len: 3,
            }),
        }
    }
}

/// Outbound MIDI message paired with its monotonic nanosecond delivery timestamp
/// (`0` requests immediate delivery).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimestampedOutputMessage {
    pub timestamp_ns: u64,
    pub message: OutputMessage,
}

/// Result of a wait-free producer enqueue or stop request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputEnqueueResult {
    Queued,
    QueuedPriority,
    InvalidMessage(OutputError),
    StaleActivation,
    Disconnected,
    Overflowed,
    PriorityOverflowCleanupLatched,
}

/// Backend send error distinguishing endpoint disappearance from transient I/O errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputSendError {
    Disconnected(String),
    Transient(String),
}

/// Connection state emitted in [`OutputEvent::Connection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputConnectionState {
    Connected(OutputPort),
    Disconnected,
}

/// Control-side commands accepted by [`OutputHandle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputCommand {
    Discover { request_id: u64 },
    Connect { activation: u64, port: OutputPort },
    Disconnect { activation: u64 },
    Stop { activation: u64 },
}

/// Replies emitted by the control-side [`OutputWorker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputEvent {
    Ports {
        request_id: u64,
        result: Result<Vec<OutputPort>, String>,
    },
    Connection {
        activation: u64,
        result: Result<OutputConnectionState, String>,
    },
}

/// Platform or synthetic MIDI output endpoint backend driven strictly on the
/// control worker thread.
pub trait OutputBackend: Send + 'static {
    type Endpoint: Send;

    /// Called once on the worker thread with a notification callback that
    /// backends may invoke on asynchronous OS setup/endpoint changes.
    fn install_setup_notifier(&mut self, _notify: Arc<dyn Fn() + Send + Sync>) {}

    fn discover(&mut self) -> Result<Vec<OutputPort>, String>;

    fn connect(&mut self, port: &OutputPort) -> Result<Self::Endpoint, String>;

    fn is_present(&mut self, endpoint: &Self::Endpoint) -> bool;

    fn send(
        &mut self,
        endpoint: &mut Self::Endpoint,
        timestamp_ns: u64,
        message: EncodedMidiMessage,
    ) -> Result<(), OutputSendError>;

    /// Sends a contiguous burst of timestamped MIDI messages to `endpoint`.
    ///
    /// Backends that support native packet lists (such as CoreMIDI) override
    /// this to coalesce the burst into a single reusable `PacketBuffer` send.
    /// Returns the number of leading messages successfully sent on error so
    /// the caller's active-note ledger observes only delivered messages.
    fn send_batch(
        &mut self,
        endpoint: &mut Self::Endpoint,
        messages: &[(u64, EncodedMidiMessage)],
    ) -> Result<(), (usize, OutputSendError)> {
        for (index, &(timestamp_ns, message)) in messages.iter().enumerate() {
            if let Err(error) = self.send(endpoint, timestamp_ns, message) {
                return Err((index, error));
            }
        }
        Ok(())
    }

    fn close(&mut self, endpoint: Self::Endpoint);
}
