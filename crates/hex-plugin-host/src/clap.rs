//! Safe-Rust CLAP host session contracts:
//! - Audio & note bus layout validation and invalidation (`#2528`).
//! - Persistent isolated component lifecycle & thread-phase enforcement (`#2526`).
//! - Bounded owned PCM block and note/parameter event exchange without replay (`#2527`, `#2529`).
//! - Fixed processing latency metadata and explicit finite tail drain ledger (`#2531`).
//! - Safe-Rust native editor window lifecycle & generation-fenced GUI callbacks (`#2534`).
//!
//! This module contains zero `unsafe` code, zero foreign pointers, and zero
//! audio-callback blocking. Native CLAP helper execution remains confined to the
//! separately built native helper boundary.
use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU64;

pub const CLAP_MAX_AUDIO_PORTS: usize = 8;
pub const CLAP_MAX_NOTE_PORTS: usize = 4;
pub const CLAP_MAX_CHANNELS_PER_PORT: u32 = 2;
pub const CLAP_MAX_BLOCK_FRAMES: usize = 1024;
pub const CLAP_MAX_INPUT_EVENTS: usize = 256;
pub const CLAP_MAX_OUTPUT_EVENTS: usize = 128;
pub const CLAP_MAX_TAIL_FRAMES: u32 = 48_000 * 10;
pub const CLAP_MAX_LATENCY_FRAMES: u32 = 48_000;
pub const CLAP_GUI_MIN_SCALE: f64 = 0.5;
pub const CLAP_GUI_MAX_SCALE: f64 = 4.0;
pub const CLAP_GUI_MIN_DIMENSION: u32 = 64;
pub const CLAP_GUI_MAX_DIMENSION: u32 = 8192;

/// Supported CLAP note port dialects. Unsupported dialects are explicitly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClapNoteDialect {
    Clap,
    Midi,
    MidiMpe,
    Midi2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapThreadRole {
    MainThread,
    AudioThread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapLifecyclePhase {
    Created,
    Configured,
    Activated,
    Processing,
    Deactivated,
    Destroyed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapSessionError {
    WrongPhase {
        expected: &'static str,
        actual: ClapLifecyclePhase,
    },
    WrongThread {
        expected: ClapThreadRole,
        actual: ClapThreadRole,
    },
    LayoutInvalidated,
    DuplicatePortId(u32),
    MissingMainAudioPort,
    MultipleMainAudioPorts,
    UnsupportedChannelCount(u32),
    UnsupportedSidechain,
    UnsupportedDialect(ClapNoteDialect),
    CapacityExceeded,
    InvalidSampleRate,
    InvalidBlockFrames,
    NonFinitePcm,
    NonMonotonicEventOffset,
    EventOffsetOutOfBounds,
    InvalidEventValue,
    SequenceReplay,
    ClockMismatch,
    LatencyDriftWhileActive,
    LatencyExceedsLimit,
    TailExceedsLimit,
    DrainNotZeroOrHasEvents,
    DrainOrderViolation,
    DrainCeilingExceeded,
    FlushOverlapsProcessing,
    RestartRequired,
}

impl fmt::Display for ClapSessionError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{self:?}")
    }
}

impl std::error::Error for ClapSessionError {}

/// One validated CLAP audio port descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapAudioPort {
    pub id: u32,
    pub channels: u32,
    pub is_main: bool,
}

/// One validated CLAP note port descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapNotePort {
    pub id: u32,
    pub preferred_dialect: ClapNoteDialect,
    pub supported_dialects: u8,
}

impl ClapNotePort {
    pub const DIALECT_CLAP: u8 = 1 << 0;
    pub const DIALECT_MIDI: u8 = 1 << 1;
    pub const DIALECT_MIDI_MPE: u8 = 1 << 2;
    pub const DIALECT_MIDI2: u8 = 1 << 3;

    pub const fn dialect_bit(dialect: ClapNoteDialect) -> u8 {
        match dialect {
            ClapNoteDialect::Clap => Self::DIALECT_CLAP,
            ClapNoteDialect::Midi => Self::DIALECT_MIDI,
            ClapNoteDialect::MidiMpe => Self::DIALECT_MIDI_MPE,
            ClapNoteDialect::Midi2 => Self::DIALECT_MIDI2,
        }
    }
}

/// Admitted audio/note port configuration negotiated prior to activation (`#2528`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClapBusLayout {
    pub audio_inputs: Vec<ClapAudioPort>,
    pub audio_outputs: Vec<ClapAudioPort>,
    pub note_inputs: Vec<ClapNotePort>,
    pub note_outputs: Vec<ClapNotePort>,
    pub allow_sidechain: bool,
    pub allowed_note_dialects: u8,
}

impl ClapBusLayout {
    pub fn validate(&self) -> Result<(), ClapSessionError> {
        if self.audio_inputs.len() > CLAP_MAX_AUDIO_PORTS
            || self.audio_outputs.len() > CLAP_MAX_AUDIO_PORTS
            || self.note_inputs.len() > CLAP_MAX_NOTE_PORTS
            || self.note_outputs.len() > CLAP_MAX_NOTE_PORTS
        {
            return Err(ClapSessionError::CapacityExceeded);
        }
        Self::validate_audio_direction(&self.audio_inputs, self.allow_sidechain, false)?;
        Self::validate_audio_direction(&self.audio_outputs, self.allow_sidechain, true)?;
        Self::validate_note_direction(&self.note_inputs, self.allowed_note_dialects)?;
        Self::validate_note_direction(&self.note_outputs, self.allowed_note_dialects)?;
        Ok(())
    }

    fn validate_audio_direction(
        ports: &[ClapAudioPort],
        allow_sidechain: bool,
        require_main: bool,
    ) -> Result<(), ClapSessionError> {
        let mut ids = BTreeSet::new();
        let mut main_count = 0usize;
        for port in ports {
            if !ids.insert(port.id) {
                return Err(ClapSessionError::DuplicatePortId(port.id));
            }
            if port.channels == 0 || port.channels > CLAP_MAX_CHANNELS_PER_PORT {
                return Err(ClapSessionError::UnsupportedChannelCount(port.channels));
            }
            if port.is_main {
                main_count += 1;
            } else if !allow_sidechain {
                return Err(ClapSessionError::UnsupportedSidechain);
            }
        }
        if main_count > 1 {
            return Err(ClapSessionError::MultipleMainAudioPorts);
        }
        if require_main && main_count == 0 {
            return Err(ClapSessionError::MissingMainAudioPort);
        }
        Ok(())
    }

    fn validate_note_direction(
        ports: &[ClapNotePort],
        allowed_dialects: u8,
    ) -> Result<(), ClapSessionError> {
        let mut ids = BTreeSet::new();
        for port in ports {
            if !ids.insert(port.id) {
                return Err(ClapSessionError::DuplicatePortId(port.id));
            }
            let preferred_bit = ClapNotePort::dialect_bit(port.preferred_dialect);
            if (port.supported_dialects & preferred_bit) == 0
                || (allowed_dialects & preferred_bit) == 0
            {
                return Err(ClapSessionError::UnsupportedDialect(port.preferred_dialect));
            }
            if (port.supported_dialects & !allowed_dialects) != 0 {
                let unsupported = [
                    ClapNoteDialect::Clap,
                    ClapNoteDialect::Midi,
                    ClapNoteDialect::MidiMpe,
                    ClapNoteDialect::Midi2,
                ]
                .into_iter()
                .find(|&d| {
                    let bit = ClapNotePort::dialect_bit(d);
                    (port.supported_dialects & bit) != 0 && (allowed_dialects & bit) == 0
                })
                .unwrap_or(port.preferred_dialect);
                return Err(ClapSessionError::UnsupportedDialect(unsupported));
            }
        }
        Ok(())
    }

    pub fn main_output_channels(&self) -> u32 {
        self.audio_outputs
            .iter()
            .find(|p| p.is_main)
            .map_or(0, |p| p.channels)
    }

    pub fn main_input_channels(&self) -> u32 {
        self.audio_inputs
            .iter()
            .find(|p| p.is_main)
            .map_or(0, |p| p.channels)
    }
}

/// Separate accounting of plugin processing delay vs IPC bridge vs hardware latency (`#2531`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClapLatencyMetadata {
    pub plugin_processing_samples: u32,
    pub bridge_buffering_samples: Option<u32>,
    pub hardware_latency_samples: Option<u32>,
    pub max_tail_frames: u32,
}

impl ClapLatencyMetadata {
    pub fn validate(self) -> Result<Self, ClapSessionError> {
        if self.plugin_processing_samples > CLAP_MAX_LATENCY_FRAMES {
            return Err(ClapSessionError::LatencyExceedsLimit);
        }
        if self.max_tail_frames > CLAP_MAX_TAIL_FRAMES {
            return Err(ClapSessionError::TailExceedsLimit);
        }
        Ok(self)
    }
}

/// Explicit bounded drain suffix ledger (`#2531`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapDrainLedger {
    max_tail_frames: u32,
    drained_frames: u32,
    draining: bool,
}

impl ClapDrainLedger {
    pub const fn new(max_tail_frames: u32) -> Self {
        Self {
            max_tail_frames,
            drained_frames: 0,
            draining: false,
        }
    }

    pub const fn remaining_tail_frames(&self) -> u32 {
        self.max_tail_frames.saturating_sub(self.drained_frames)
    }

    pub fn record_block(&mut self, drain: bool, frames: u32) -> Result<(), ClapSessionError> {
        if self.draining && !drain {
            return Err(ClapSessionError::DrainOrderViolation);
        }
        if drain {
            self.draining = true;
            let next = self
                .drained_frames
                .checked_add(frames)
                .ok_or(ClapSessionError::DrainCeilingExceeded)?;
            if next > self.max_tail_frames {
                return Err(ClapSessionError::DrainCeilingExceeded);
            }
            self.drained_frames = next;
        } else {
            self.drained_frames = 0;
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        self.drained_frames = 0;
        self.draining = false;
    }
}

/// Bounded owned input events routed to one CLAP block (`#2529`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClapInputEvent {
    NoteOn {
        sample_offset: u32,
        port_index: u16,
        channel: u8,
        key: u8,
        note_id: i32,
        velocity: f64,
    },
    NoteOff {
        sample_offset: u32,
        port_index: u16,
        channel: u8,
        key: u8,
        note_id: i32,
        velocity: f64,
    },
    ParamValue {
        sample_offset: u32,
        param_id: u32,
        value: f64,
    },
    MidiCc7 {
        sample_offset: u32,
        port_index: u16,
        channel: u8,
        value: u8,
    },
}

impl ClapInputEvent {
    pub const fn sample_offset(&self) -> u32 {
        match *self {
            Self::NoteOn { sample_offset, .. }
            | Self::NoteOff { sample_offset, .. }
            | Self::ParamValue { sample_offset, .. }
            | Self::MidiCc7 { sample_offset, .. } => sample_offset,
        }
    }

    fn validate(&self, frames: usize, note_input_ports: usize) -> Result<(), ClapSessionError> {
        if (self.sample_offset() as usize) >= frames {
            return Err(ClapSessionError::EventOffsetOutOfBounds);
        }
        match *self {
            Self::NoteOn {
                port_index,
                channel,
                key,
                velocity,
                ..
            }
            | Self::NoteOff {
                port_index,
                channel,
                key,
                velocity,
                ..
            } => {
                if usize::from(port_index) >= note_input_ports
                    || channel > 15
                    || key > 127
                    || !velocity.is_finite()
                    || !(0.0..=1.0).contains(&velocity)
                {
                    return Err(ClapSessionError::InvalidEventValue);
                }
            }
            Self::ParamValue { value, .. } => {
                if !value.is_finite() {
                    return Err(ClapSessionError::InvalidEventValue);
                }
            }
            Self::MidiCc7 {
                port_index,
                channel,
                value,
                ..
            } => {
                if usize::from(port_index) >= note_input_ports || channel > 15 || value > 127 {
                    return Err(ClapSessionError::InvalidEventValue);
                }
            }
        }
        Ok(())
    }
}

/// Synchronously copied output event returned from a CLAP block (no cookie retention).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClapOutputEvent {
    ParamAck {
        sample_offset: u32,
        param_id: u32,
        value: f64,
    },
    NoteOut {
        sample_offset: u32,
        port_index: u16,
        channel: u8,
        key: u8,
        note_id: i32,
        is_note_on: bool,
    },
}

/// Owned stereo PCM and output events returned by one committed CLAP block.
#[derive(Clone, Debug, PartialEq)]
pub struct ClapBlockOutput {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub events: Vec<ClapOutputEvent>,
}

/// Owned bounded stereo PCM block exchanged across the isolated session boundary (`#2527`).
#[derive(Clone, Debug, PartialEq)]
pub struct ClapPcmBlock {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub events: Vec<ClapInputEvent>,
    pub drain: bool,
}

impl ClapPcmBlock {
    pub fn validate(
        &self,
        max_frames: usize,
        note_input_ports: usize,
    ) -> Result<usize, ClapSessionError> {
        let frames = self.left.len();
        if frames == 0
            || frames > max_frames
            || frames > CLAP_MAX_BLOCK_FRAMES
            || self.right.len() != frames
        {
            return Err(ClapSessionError::InvalidBlockFrames);
        }
        if self.left.iter().chain(&self.right).any(|s| !s.is_finite()) {
            return Err(ClapSessionError::NonFinitePcm);
        }
        if self.events.len() > CLAP_MAX_INPUT_EVENTS {
            return Err(ClapSessionError::CapacityExceeded);
        }
        if self.drain
            && (!self.events.is_empty() || self.left.iter().chain(&self.right).any(|&s| s != 0.0))
        {
            return Err(ClapSessionError::DrainNotZeroOrHasEvents);
        }
        let mut prior = None;
        for event in &self.events {
            event.validate(frames, note_input_ports)?;
            let offset = event.sample_offset();
            if prior.is_some_and(|prev| prev > offset) {
                return Err(ClapSessionError::NonMonotonicEventOffset);
            }
            prior = Some(offset);
        }
        Ok(frames)
    }
}

/// Persistent isolated CLAP component lifecycle & transactional block-exchange controller
/// (`#2526`, `#2527`, `#2528`, `#2529`, `#2531`).
#[derive(Clone, Debug)]
pub struct ClapComponentSession {
    phase: ClapLifecyclePhase,
    sample_rate: u32,
    max_block_frames: usize,
    layout: Option<ClapBusLayout>,
    layout_valid: bool,
    restart_pending: bool,
    latency: ClapLatencyMetadata,
    drain_ledger: ClapDrainLedger,
    next_sequence: u64,
    next_frame: u64,
}

impl ClapComponentSession {
    pub fn create(thread: ClapThreadRole) -> Result<Self, ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        Ok(Self {
            phase: ClapLifecyclePhase::Created,
            sample_rate: 0,
            max_block_frames: 0,
            layout: None,
            layout_valid: false,
            restart_pending: false,
            latency: ClapLatencyMetadata::default(),
            drain_ledger: ClapDrainLedger::new(0),
            next_sequence: 1,
            next_frame: 0,
        })
    }

    pub const fn phase(&self) -> ClapLifecyclePhase {
        self.phase
    }

    pub const fn latency(&self) -> ClapLatencyMetadata {
        self.latency
    }

    pub const fn remaining_tail_frames(&self) -> u32 {
        self.drain_ledger.remaining_tail_frames()
    }

    pub const fn next_frame(&self) -> u64 {
        self.next_frame
    }

    /// Negotiate bus layout, sample rate, max block size, and fixed latency/tail
    /// on the main thread while inactive.
    pub fn configure(
        &mut self,
        thread: ClapThreadRole,
        sample_rate: u32,
        max_block_frames: usize,
        layout: ClapBusLayout,
        latency: ClapLatencyMetadata,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if !matches!(
            self.phase,
            ClapLifecyclePhase::Created
                | ClapLifecyclePhase::Configured
                | ClapLifecyclePhase::Deactivated
        ) {
            return Err(ClapSessionError::WrongPhase {
                expected: "Created | Configured | Deactivated",
                actual: self.phase,
            });
        }
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(ClapSessionError::InvalidSampleRate);
        }
        if max_block_frames == 0 || max_block_frames > CLAP_MAX_BLOCK_FRAMES {
            return Err(ClapSessionError::InvalidBlockFrames);
        }
        layout.validate()?;
        let latency = latency.validate()?;
        self.sample_rate = sample_rate;
        self.max_block_frames = max_block_frames;
        self.layout = Some(layout);
        self.layout_valid = true;
        self.restart_pending = false;
        self.latency = latency;
        self.drain_ledger = ClapDrainLedger::new(latency.max_tail_frames);
        self.phase = ClapLifecyclePhase::Configured;
        Ok(())
    }

    /// Capability rescan or plugin restart request invalidates the admitted layout
    /// rather than silently hot-switching it.
    pub fn notify_capability_change(
        &mut self,
        thread: ClapThreadRole,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        self.layout_valid = false;
        self.restart_pending = true;
        Ok(())
    }

    /// Active latency changes are explicitly refused rather than mutating delay history in-place.
    pub fn notify_latency_changed(
        &mut self,
        thread: ClapThreadRole,
        new_plugin_samples: u32,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if matches!(
            self.phase,
            ClapLifecyclePhase::Activated | ClapLifecyclePhase::Processing
        ) {
            self.restart_pending = true;
            return Err(ClapSessionError::LatencyDriftWhileActive);
        }
        let mut next = self.latency;
        next.plugin_processing_samples = new_plugin_samples;
        self.latency = next.validate()?;
        Ok(())
    }

    pub fn activate(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Configured {
            return Err(ClapSessionError::WrongPhase {
                expected: "Configured",
                actual: self.phase,
            });
        }
        if !self.layout_valid || self.restart_pending {
            return Err(ClapSessionError::LayoutInvalidated);
        }
        self.phase = ClapLifecyclePhase::Activated;
        Ok(())
    }

    pub fn start_processing(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        if self.restart_pending || !self.layout_valid {
            return Err(ClapSessionError::RestartRequired);
        }
        self.phase = ClapLifecyclePhase::Processing;
        Ok(())
    }

    /// Main-thread parameter flush is legal only while active and NOT processing.
    pub fn flush_parameters(&self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase == ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::FlushOverlapsProcessing);
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        Ok(())
    }

    /// Execute one bounded owned PCM/event block transaction. Any validation,
    /// clock/sequence fence, or processor error rolls back the entire transaction
    /// without advancing `next_sequence`, `next_frame`, or the drain ledger.
    pub fn process_block<F>(
        &mut self,
        thread: ClapThreadRole,
        sequence: u64,
        start_frame: u64,
        block: &ClapPcmBlock,
        processor: F,
    ) -> Result<ClapBlockOutput, ClapSessionError>
    where
        F: FnOnce(
            &ClapPcmBlock,
            &mut [f32],
            &mut [f32],
            &mut Vec<ClapOutputEvent>,
        ) -> Result<(), ClapSessionError>,
    {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::WrongPhase {
                expected: "Processing",
                actual: self.phase,
            });
        }
        if self.restart_pending || !self.layout_valid {
            return Err(ClapSessionError::RestartRequired);
        }
        if sequence != self.next_sequence {
            return Err(ClapSessionError::SequenceReplay);
        }
        if start_frame != self.next_frame {
            return Err(ClapSessionError::ClockMismatch);
        }
        let note_input_ports = self.layout.as_ref().map_or(0, |l| l.note_inputs.len());
        let frames = block.validate(self.max_block_frames, note_input_ports)?;

        let mut speculative_ledger = self.drain_ledger;
        speculative_ledger.record_block(block.drain, frames as u32)?;

        let mut out_left = vec![0.0f32; frames];
        let mut out_right = vec![0.0f32; frames];
        let mut out_events = Vec::new();
        processor(block, &mut out_left, &mut out_right, &mut out_events)?;

        if out_left.iter().chain(&out_right).any(|s| !s.is_finite()) {
            return Err(ClapSessionError::NonFinitePcm);
        }
        if out_events.len() > CLAP_MAX_OUTPUT_EVENTS {
            return Err(ClapSessionError::CapacityExceeded);
        }
        let mut prior_out = None;
        for event in &out_events {
            let offset = match *event {
                ClapOutputEvent::ParamAck {
                    sample_offset,
                    value,
                    ..
                } => {
                    if !value.is_finite() {
                        return Err(ClapSessionError::InvalidEventValue);
                    }
                    sample_offset
                }
                ClapOutputEvent::NoteOut { sample_offset, .. } => sample_offset,
            };
            if (offset as usize) >= frames {
                return Err(ClapSessionError::EventOffsetOutOfBounds);
            }
            if prior_out.is_some_and(|prev| prev > offset) {
                return Err(ClapSessionError::NonMonotonicEventOffset);
            }
            prior_out = Some(offset);
        }

        // Whole-transaction commit only after every output check succeeds.
        self.drain_ledger = speculative_ledger;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(ClapSessionError::CapacityExceeded)?;
        self.next_frame = self
            .next_frame
            .checked_add(frames as u64)
            .ok_or(ClapSessionError::ClockMismatch)?;
        Ok(ClapBlockOutput {
            left: out_left,
            right: out_right,
            events: out_events,
        })
    }

    pub fn stop_processing(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::WrongPhase {
                expected: "Processing",
                actual: self.phase,
            });
        }
        self.phase = ClapLifecyclePhase::Activated;
        Ok(())
    }

    pub fn deactivate(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        self.drain_ledger.reset();
        self.phase = ClapLifecyclePhase::Deactivated;
        Ok(())
    }

    pub fn destroy(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if matches!(
            self.phase,
            ClapLifecyclePhase::Activated | ClapLifecyclePhase::Processing
        ) {
            return Err(ClapSessionError::WrongPhase {
                expected: "Created | Configured | Deactivated",
                actual: self.phase,
            });
        }
        self.layout = None;
        self.layout_valid = false;
        self.phase = ClapLifecyclePhase::Destroyed;
        Ok(())
    }
}

/// Platform GUI APIs defined by the CLAP GUI extension (`#2534`).
/// Only `Cocoa` is supported for the macOS arm64 profile; other APIs are explicitly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClapGuiApi {
    Cocoa,
    Win32,
    X11,
    Wayland,
}

impl ClapGuiApi {
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Cocoa)
    }

    pub const fn clap_api_id(self) -> &'static str {
        match self {
            Self::Cocoa => "cocoa",
            Self::Win32 => "win32",
            Self::X11 => "x11",
            Self::Wayland => "wayland",
        }
    }
}

/// State machine phases for one hosted CLAP native editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiPhase {
    Closed,
    Created,
    Visible,
    Hidden,
    Destroyed,
    Failed,
}

/// Explicit host or system trigger that tears down an active CLAP GUI view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiTeardownReason {
    UserClose,
    ParentDetached,
    HostWindowClosed,
    TrackOrDeviceRemoved,
    ProjectReplaced,
    ProcessExit,
    HelperCrash,
}

/// Opaque non-zero host parent handle token bound to an embedded CLAP GUI view (`#2534`).
/// No foreign or OS window pointer ever crosses the safe-Rust supervisor boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClapParentHandleToken(NonZeroU64);

impl ClapParentHandleToken {
    pub fn new(raw: u64) -> Result<Self, ClapGuiError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(ClapGuiError::InvalidParentHandle)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Monotonic generation token identifying one live CLAP GUI instance (`#2534`).
/// Callbacks carrying a stale or post-destroy generation are strictly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClapGuiGeneration(NonZeroU64);

impl ClapGuiGeneration {
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Bounded pixel dimensions for a hosted CLAP editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapGuiSize {
    pub width: u32,
    pub height: u32,
}

impl ClapGuiSize {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub fn validate(self) -> Result<Self, ClapGuiError> {
        if !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&self.width)
            || !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&self.height)
        {
            return Err(ClapGuiError::InvalidSize {
                width: self.width,
                height: self.height,
            });
        }
        Ok(self)
    }
}

/// Validate a bounded finite GUI scale factor (`0.5..=4.0`).
pub fn validate_gui_scale(scale: f64) -> Result<f64, ClapGuiError> {
    if !scale.is_finite() || !(CLAP_GUI_MIN_SCALE..=CLAP_GUI_MAX_SCALE).contains(&scale) {
        return Err(ClapGuiError::InvalidScale);
    }
    Ok(scale)
}

/// Negotiated CLAP GUI extension configuration for one embedded editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClapGuiConfig {
    pub api: ClapGuiApi,
    pub is_floating: bool,
    pub can_resize: bool,
    pub initial_size: ClapGuiSize,
    pub scale_factor: f64,
}

impl ClapGuiConfig {
    pub fn validate(&self) -> Result<(), ClapGuiError> {
        if !self.api.is_supported() {
            return Err(ClapGuiError::UnsupportedApi(self.api));
        }
        if self.is_floating {
            return Err(ClapGuiError::FloatingUnsupported);
        }
        self.initial_size.validate()?;
        validate_gui_scale(self.scale_factor)?;
        Ok(())
    }
}

/// Callback initiated by the hosted CLAP GUI toward the supervisor (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiHostCallback {
    RequestResize(ClapGuiSize),
    RequestShow,
    RequestHide,
    Closed { was_destroyed: bool },
    ResizeHintsChanged,
}

/// Effect committed by the supervisor in response to a validated plugin GUI callback (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiCallbackEffect {
    Resized(ClapGuiSize),
    Shown,
    Hidden,
    CloseRequested,
    Destroyed,
    ResizeHintsUpdated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiError {
    WrongThread {
        expected: ClapThreadRole,
        actual: ClapThreadRole,
    },
    WrongPhase {
        expected: &'static str,
        actual: ClapGuiPhase,
    },
    UnsupportedApi(ClapGuiApi),
    FloatingUnsupported,
    InvalidScale,
    InvalidSize {
        width: u32,
        height: u32,
    },
    NotResizable,
    InvalidParentHandle,
    MissingParentHandle,
    ParentAlreadyBound,
    CallbackAfterDestroy,
    StaleGeneration {
        expected: ClapGuiGeneration,
        actual: ClapGuiGeneration,
    },
    RestartRequired,
    GenerationExhausted,
}

impl fmt::Display for ClapGuiError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{self:?}")
    }
}

impl std::error::Error for ClapGuiError {}

/// Safe-Rust CLAP native editor window lifecycle controller (`#2534`).
///
/// Enforces main-thread-only access, supported platform GUI API and embedded-view
/// bounds, opaque parent handle binding, explicit host teardown triggers, restart
/// recovery after helper crashes, and generation-fenced refusal of post-destroy
/// or stale callbacks without exposing any raw OS or foreign pointers.
#[derive(Clone, Debug)]
pub struct ClapGuiWindowSession {
    phase: ClapGuiPhase,
    next_generation: u64,
    active_generation: Option<ClapGuiGeneration>,
    api: Option<ClapGuiApi>,
    can_resize: bool,
    size: Option<ClapGuiSize>,
    scale_factor: Option<f64>,
    parent: Option<ClapParentHandleToken>,
    focused: bool,
    close_requested: bool,
    last_teardown: Option<ClapGuiTeardownReason>,
}

impl ClapGuiWindowSession {
    pub fn new(thread: ClapThreadRole) -> Result<Self, ClapGuiError> {
        Self::require_main_thread(thread)?;
        Ok(Self {
            phase: ClapGuiPhase::Closed,
            next_generation: 1,
            active_generation: None,
            api: None,
            can_resize: false,
            size: None,
            scale_factor: None,
            parent: None,
            focused: false,
            close_requested: false,
            last_teardown: None,
        })
    }

    pub const fn phase(&self) -> ClapGuiPhase {
        self.phase
    }

    pub const fn active_generation(&self) -> Option<ClapGuiGeneration> {
        self.active_generation
    }

    pub const fn api(&self) -> Option<ClapGuiApi> {
        self.api
    }

    pub const fn can_resize(&self) -> bool {
        self.can_resize
    }

    pub const fn size(&self) -> Option<ClapGuiSize> {
        self.size
    }

    pub const fn scale_factor(&self) -> Option<f64> {
        self.scale_factor
    }

    pub const fn parent_handle(&self) -> Option<ClapParentHandleToken> {
        self.parent
    }

    pub const fn is_focused(&self) -> bool {
        self.focused
    }

    pub const fn close_requested(&self) -> bool {
        self.close_requested
    }

    pub const fn last_teardown(&self) -> Option<ClapGuiTeardownReason> {
        self.last_teardown
    }

    fn require_main_thread(thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapGuiError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        Ok(())
    }

    fn require_live(&self) -> Result<(), ClapGuiError> {
        if !matches!(
            self.phase,
            ClapGuiPhase::Created | ClapGuiPhase::Visible | ClapGuiPhase::Hidden
        ) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Visible | Hidden",
                actual: self.phase,
            });
        }
        Ok(())
    }

    fn clear_live_instance(&mut self, next_phase: ClapGuiPhase, reason: ClapGuiTeardownReason) {
        self.active_generation = None;
        self.api = None;
        self.can_resize = false;
        self.size = None;
        self.scale_factor = None;
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.last_teardown = Some(reason);
        self.phase = next_phase;
    }

    /// Create a new embedded editor instance and issue a fresh monotonic generation token.
    pub fn create(
        &mut self,
        thread: ClapThreadRole,
        config: ClapGuiConfig,
    ) -> Result<ClapGuiGeneration, ClapGuiError> {
        Self::require_main_thread(thread)?;
        if self.phase == ClapGuiPhase::Failed {
            return Err(ClapGuiError::RestartRequired);
        }
        if !matches!(self.phase, ClapGuiPhase::Closed | ClapGuiPhase::Destroyed) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Closed | Destroyed",
                actual: self.phase,
            });
        }
        config.validate()?;
        let generation = NonZeroU64::new(self.next_generation)
            .map(ClapGuiGeneration)
            .ok_or(ClapGuiError::GenerationExhausted)?;
        let next_gen = self
            .next_generation
            .checked_add(1)
            .ok_or(ClapGuiError::GenerationExhausted)?;

        self.next_generation = next_gen;
        self.active_generation = Some(generation);
        self.api = Some(config.api);
        self.can_resize = config.can_resize;
        self.size = Some(config.initial_size);
        self.scale_factor = Some(config.scale_factor);
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.last_teardown = None;
        self.phase = ClapGuiPhase::Created;
        Ok(generation)
    }

    /// Bind an opaque non-zero parent window handle token while created or hidden.
    pub fn set_parent(
        &mut self,
        thread: ClapThreadRole,
        parent: ClapParentHandleToken,
    ) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Created | ClapGuiPhase::Hidden) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Hidden",
                actual: self.phase,
            });
        }
        if self.parent.is_some() {
            return Err(ClapGuiError::ParentAlreadyBound);
        }
        self.parent = Some(parent);
        Ok(())
    }

    /// Detach the host parent window handle; hides and blurs the view if currently visible.
    pub fn detach_parent(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        if self.parent.is_none() {
            return Err(ClapGuiError::MissingParentHandle);
        }
        self.parent = None;
        if self.phase == ClapGuiPhase::Visible {
            self.focused = false;
            self.phase = ClapGuiPhase::Hidden;
        }
        Ok(())
    }

    /// Show the embedded editor view after a valid parent handle has been bound.
    pub fn show(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Created | ClapGuiPhase::Hidden) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Hidden",
                actual: self.phase,
            });
        }
        if self.parent.is_none() {
            return Err(ClapGuiError::MissingParentHandle);
        }
        self.close_requested = false;
        self.phase = ClapGuiPhase::Visible;
        Ok(())
    }

    /// Hide a visible editor view and release keyboard focus.
    pub fn hide(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if self.phase != ClapGuiPhase::Visible {
            return Err(ClapGuiError::WrongPhase {
                expected: "Visible",
                actual: self.phase,
            });
        }
        self.focused = false;
        self.phase = ClapGuiPhase::Hidden;
        Ok(())
    }

    /// Update editor focus; acquiring focus is legal only while visible.
    pub fn set_focus(&mut self, thread: ClapThreadRole, focused: bool) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if focused {
            if self.phase != ClapGuiPhase::Visible {
                return Err(ClapGuiError::WrongPhase {
                    expected: "Visible",
                    actual: self.phase,
                });
            }
        } else {
            self.require_live()?;
        }
        self.focused = focused;
        Ok(())
    }

    /// Update display scale factor on a live editor view within `0.5..=4.0`.
    pub fn set_scale(&mut self, thread: ClapThreadRole, scale: f64) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        let scale = validate_gui_scale(scale)?;
        self.scale_factor = Some(scale);
        Ok(())
    }

    /// Validate a proposed host resize against `can_resize` and dimension bounds.
    pub fn adjust_size(
        &self,
        thread: ClapThreadRole,
        proposed: ClapGuiSize,
    ) -> Result<ClapGuiSize, ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        if !self.can_resize {
            return Err(ClapGuiError::NotResizable);
        }
        proposed.validate()
    }

    /// Commit a validated host resize on a live resizable editor view.
    pub fn set_size(
        &mut self,
        thread: ClapThreadRole,
        size: ClapGuiSize,
    ) -> Result<(), ClapGuiError> {
        let validated = self.adjust_size(thread, size)?;
        self.size = Some(validated);
        Ok(())
    }

    /// Explicitly destroy a live editor view and invalidate its generation token.
    pub fn destroy(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        self.clear_live_instance(ClapGuiPhase::Destroyed, ClapGuiTeardownReason::UserClose);
        Ok(())
    }

    /// Handle a host lifecycle teardown trigger (window close, parent detach, track/device
    /// removal, project replacement, process exit, or helper crash).
    pub fn teardown(
        &mut self,
        thread: ClapThreadRole,
        reason: ClapGuiTeardownReason,
    ) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if reason == ClapGuiTeardownReason::HelperCrash {
            self.clear_live_instance(ClapGuiPhase::Failed, ClapGuiTeardownReason::HelperCrash);
            return Ok(());
        }
        if self.phase == ClapGuiPhase::Failed {
            return Err(ClapGuiError::RestartRequired);
        }
        if matches!(
            self.phase,
            ClapGuiPhase::Created | ClapGuiPhase::Visible | ClapGuiPhase::Hidden
        ) {
            self.clear_live_instance(ClapGuiPhase::Destroyed, reason);
        } else {
            self.last_teardown = Some(reason);
        }
        Ok(())
    }

    /// Transition into `Failed` when the isolated plugin helper crashes or disconnects.
    pub fn notify_helper_crash(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        self.teardown(thread, ClapGuiTeardownReason::HelperCrash)
    }

    /// Explicitly reset a crashed or destroyed session back to `Closed` while preserving the
    /// monotonic generation counter so any reopened editor receives a strictly fresh token.
    pub fn recover_restart(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Failed | ClapGuiPhase::Destroyed) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Failed | Destroyed",
                actual: self.phase,
            });
        }
        self.active_generation = None;
        self.api = None;
        self.can_resize = false;
        self.size = None;
        self.scale_factor = None;
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.phase = ClapGuiPhase::Closed;
        Ok(())
    }

    /// Admit a main-thread plugin-to-host GUI callback, strictly refusing callbacks after
    /// destroy/failure or carrying a stale generation token.
    pub fn handle_plugin_callback(
        &mut self,
        thread: ClapThreadRole,
        generation: ClapGuiGeneration,
        callback: ClapGuiHostCallback,
    ) -> Result<ClapGuiCallbackEffect, ClapGuiError> {
        Self::require_main_thread(thread)?;
        let Some(expected) = self.active_generation else {
            return Err(ClapGuiError::CallbackAfterDestroy);
        };
        if expected != generation {
            return Err(ClapGuiError::StaleGeneration {
                expected,
                actual: generation,
            });
        }
        match callback {
            ClapGuiHostCallback::RequestResize(size) => {
                if !self.can_resize {
                    return Err(ClapGuiError::NotResizable);
                }
                let validated = size.validate()?;
                self.size = Some(validated);
                Ok(ClapGuiCallbackEffect::Resized(validated))
            }
            ClapGuiHostCallback::RequestShow => {
                if self.parent.is_none() {
                    return Err(ClapGuiError::MissingParentHandle);
                }
                self.close_requested = false;
                self.phase = ClapGuiPhase::Visible;
                Ok(ClapGuiCallbackEffect::Shown)
            }
            ClapGuiHostCallback::RequestHide => {
                self.focused = false;
                if self.phase == ClapGuiPhase::Visible {
                    self.phase = ClapGuiPhase::Hidden;
                }
                Ok(ClapGuiCallbackEffect::Hidden)
            }
            ClapGuiHostCallback::Closed { was_destroyed } => {
                if was_destroyed {
                    self.clear_live_instance(
                        ClapGuiPhase::Destroyed,
                        ClapGuiTeardownReason::UserClose,
                    );
                    Ok(ClapGuiCallbackEffect::Destroyed)
                } else {
                    self.close_requested = true;
                    self.focused = false;
                    if self.phase == ClapGuiPhase::Visible {
                        self.phase = ClapGuiPhase::Hidden;
                    }
                    Ok(ClapGuiCallbackEffect::CloseRequested)
                }
            }
            ClapGuiHostCallback::ResizeHintsChanged => {
                Ok(ClapGuiCallbackEffect::ResizeHintsUpdated)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo_effect_layout() -> ClapBusLayout {
        ClapBusLayout {
            audio_inputs: vec![ClapAudioPort {
                id: 1,
                channels: 2,
                is_main: true,
            }],
            audio_outputs: vec![ClapAudioPort {
                id: 1,
                channels: 2,
                is_main: true,
            }],
            note_inputs: vec![ClapNotePort {
                id: 10,
                preferred_dialect: ClapNoteDialect::Clap,
                supported_dialects: ClapNotePort::DIALECT_CLAP | ClapNotePort::DIALECT_MIDI,
            }],
            note_outputs: Vec::new(),
            allow_sidechain: false,
            allowed_note_dialects: ClapNotePort::DIALECT_CLAP | ClapNotePort::DIALECT_MIDI,
        }
    }

    #[test]
    fn bus_layout_validation_accepts_mono_stereo_and_refuses_malformed_ports_and_dialects() {
        let valid = stereo_effect_layout();
        assert!(valid.validate().is_ok());
        assert_eq!(valid.main_input_channels(), 2);
        assert_eq!(valid.main_output_channels(), 2);

        // Duplicate port ID refused.
        let mut dup = valid.clone();
        dup.audio_outputs.push(ClapAudioPort {
            id: 1,
            channels: 2,
            is_main: false,
        });
        assert_eq!(dup.validate(), Err(ClapSessionError::DuplicatePortId(1)));

        // Unsupported sidechain refused when disallowed.
        let mut sc = valid.clone();
        sc.audio_inputs.push(ClapAudioPort {
            id: 2,
            channels: 2,
            is_main: false,
        });
        assert_eq!(sc.validate(), Err(ClapSessionError::UnsupportedSidechain));

        // Unsupported channel width refused.
        let mut surround = valid.clone();
        surround.audio_outputs[0].channels = 6;
        assert_eq!(
            surround.validate(),
            Err(ClapSessionError::UnsupportedChannelCount(6))
        );

        // Unsupported dialect refused.
        let mut bad_dialect = valid.clone();
        bad_dialect.note_inputs[0].supported_dialects |= ClapNotePort::DIALECT_MIDI2;
        assert_eq!(
            bad_dialect.validate(),
            Err(ClapSessionError::UnsupportedDialect(ClapNoteDialect::Midi2))
        );
    }

    #[test]
    fn component_lifecycle_enforces_threads_phases_flush_and_invalidation() {
        assert_eq!(
            ClapComponentSession::create(ClapThreadRole::AudioThread).unwrap_err(),
            ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: ClapThreadRole::AudioThread
            }
        );
        let mut session = ClapComponentSession::create(ClapThreadRole::MainThread).unwrap();
        let latency = ClapLatencyMetadata {
            plugin_processing_samples: 16,
            bridge_buffering_samples: Some(256),
            hardware_latency_samples: None,
            max_tail_frames: 32,
        };
        session
            .configure(
                ClapThreadRole::MainThread,
                48_000,
                128,
                stereo_effect_layout(),
                latency,
            )
            .unwrap();
        session.activate(ClapThreadRole::MainThread).unwrap();
        // Flush allowed while Activated on MainThread.
        session
            .flush_parameters(ClapThreadRole::MainThread)
            .unwrap();
        session
            .start_processing(ClapThreadRole::AudioThread)
            .unwrap();
        // Flush refused while Processing.
        assert_eq!(
            session.flush_parameters(ClapThreadRole::MainThread),
            Err(ClapSessionError::FlushOverlapsProcessing)
        );
        // Active latency drift refused and flags restart required.
        assert_eq!(
            session.notify_latency_changed(ClapThreadRole::MainThread, 32),
            Err(ClapSessionError::LatencyDriftWhileActive)
        );
        session
            .stop_processing(ClapThreadRole::AudioThread)
            .unwrap();
        // Cannot destroy while still Activated.
        assert!(session.destroy(ClapThreadRole::MainThread).is_err());
        session.deactivate(ClapThreadRole::MainThread).unwrap();
        session.destroy(ClapThreadRole::MainThread).unwrap();
        assert_eq!(session.phase(), ClapLifecyclePhase::Destroyed);
    }

    #[test]
    fn block_exchange_enforces_replay_fence_rollback_and_finite_drain_ledger() {
        let mut session = ClapComponentSession::create(ClapThreadRole::MainThread).unwrap();
        let latency = ClapLatencyMetadata {
            plugin_processing_samples: 16,
            bridge_buffering_samples: Some(128),
            hardware_latency_samples: None,
            max_tail_frames: 8,
        };
        session
            .configure(
                ClapThreadRole::MainThread,
                48_000,
                64,
                stereo_effect_layout(),
                latency,
            )
            .unwrap();
        session.activate(ClapThreadRole::MainThread).unwrap();
        session
            .start_processing(ClapThreadRole::AudioThread)
            .unwrap();

        let block = ClapPcmBlock {
            left: vec![0.25, 0.5, 0.75, 1.0],
            right: vec![-0.25, -0.5, -0.75, -1.0],
            events: vec![
                ClapInputEvent::MidiCc7 {
                    sample_offset: 1,
                    port_index: 0,
                    channel: 0,
                    value: 64,
                },
                ClapInputEvent::ParamValue {
                    sample_offset: 1,
                    param_id: 7,
                    value: 0.5,
                },
            ],
            drain: false,
        };

        // Late processor failure rolls back entire transaction (sequence & frame stay at 1 / 0).
        let err = session
            .process_block(ClapThreadRole::AudioThread, 1, 0, &block, |_, l, _, _| {
                l[0] = f32::NAN;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err, ClapSessionError::NonFinitePcm);
        assert_eq!(session.next_frame(), 0);

        // Valid block commits cleanly.
        let out = session
            .process_block(ClapThreadRole::AudioThread, 1, 0, &block, |b, l, r, out| {
                for i in 0..b.left.len() {
                    l[i] = b.left[i] * 0.5;
                    r[i] = b.right[i] * 0.5;
                }
                out.push(ClapOutputEvent::ParamAck {
                    sample_offset: 1,
                    param_id: 7,
                    value: 0.5,
                });
                Ok(())
            })
            .unwrap();
        assert_eq!(out.left, vec![0.125, 0.25, 0.375, 0.5]);
        assert_eq!(out.right, vec![-0.125, -0.25, -0.375, -0.5]);
        assert_eq!(out.events.len(), 1);
        assert_eq!(session.next_frame(), 4);

        // Replaying sequence 1 is refused.
        assert_eq!(
            session
                .process_block(ClapThreadRole::AudioThread, 1, 4, &block, |_, _, _, _| Ok(
                    ()
                ))
                .unwrap_err(),
            ClapSessionError::SequenceReplay
        );

        // Explicit zero-PCM drain suffix tracks remaining tail and refuses non-zero or excess drain.
        let drain_block = ClapPcmBlock {
            left: vec![0.0; 6],
            right: vec![0.0; 6],
            events: Vec::new(),
            drain: true,
        };
        session
            .process_block(
                ClapThreadRole::AudioThread,
                2,
                4,
                &drain_block,
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(session.remaining_tail_frames(), 2);

        // Returning to non-drain after drain started is refused.
        assert_eq!(
            session
                .process_block(ClapThreadRole::AudioThread, 3, 10, &block, |_, _, _, _| Ok(
                    ()
                ))
                .unwrap_err(),
            ClapSessionError::DrainOrderViolation
        );
        // Exceeding max_tail_frames (6 + 3 > 8) is refused.
        let over_drain = ClapPcmBlock {
            left: vec![0.0; 3],
            right: vec![0.0; 3],
            events: Vec::new(),
            drain: true,
        };
        assert_eq!(
            session
                .process_block(
                    ClapThreadRole::AudioThread,
                    3,
                    10,
                    &over_drain,
                    |_, _, _, _| Ok(())
                )
                .unwrap_err(),
            ClapSessionError::DrainCeilingExceeded
        );
    }

    fn cocoa_gui_config(can_resize: bool) -> ClapGuiConfig {
        ClapGuiConfig {
            api: ClapGuiApi::Cocoa,
            is_floating: false,
            can_resize,
            initial_size: ClapGuiSize::new(640, 480),
            scale_factor: 2.0,
        }
    }

    #[test]
    fn gui_lifecycle_enforces_main_thread_parent_binding_focus_and_transitions() {
        assert_eq!(
            ClapGuiWindowSession::new(ClapThreadRole::AudioThread).unwrap_err(),
            ClapGuiError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: ClapThreadRole::AudioThread,
            }
        );

        let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Closed);
        assert_eq!(gui.active_generation(), None);

        // Zero parent handle token is refused; non-zero succeeds.
        assert_eq!(
            ClapParentHandleToken::new(0),
            Err(ClapGuiError::InvalidParentHandle)
        );
        let parent = ClapParentHandleToken::new(0x1001).unwrap();
        assert_eq!(parent.get(), 0x1001);

        // AudioThread calls are refused across all lifecycle operations.
        assert_eq!(
            gui.create(ClapThreadRole::AudioThread, cocoa_gui_config(true)),
            Err(ClapGuiError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: ClapThreadRole::AudioThread,
            })
        );

        let gen1 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        assert_eq!(gen1.get(), 1);
        assert_eq!(gui.phase(), ClapGuiPhase::Created);
        assert_eq!(gui.api(), Some(ClapGuiApi::Cocoa));
        assert_eq!(gui.size(), Some(ClapGuiSize::new(640, 480)));
        assert_eq!(gui.scale_factor(), Some(2.0));

        // Showing without a bound parent handle is refused.
        assert_eq!(
            gui.show(ClapThreadRole::MainThread),
            Err(ClapGuiError::MissingParentHandle)
        );
        // Acquiring focus before visible is refused.
        assert_eq!(
            gui.set_focus(ClapThreadRole::MainThread, true),
            Err(ClapGuiError::WrongPhase {
                expected: "Visible",
                actual: ClapGuiPhase::Created,
            })
        );

        // Bind parent; duplicate bind without detach is refused.
        gui.set_parent(ClapThreadRole::MainThread, parent).unwrap();
        assert_eq!(gui.parent_handle(), Some(parent));
        assert_eq!(
            gui.set_parent(
                ClapThreadRole::MainThread,
                ClapParentHandleToken::new(0x2002).unwrap(),
            ),
            Err(ClapGuiError::ParentAlreadyBound)
        );

        // Show, focus, resize, rescale, hide, re-show, detach, destroy.
        gui.show(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Visible);
        assert_eq!(
            gui.set_focus(ClapThreadRole::AudioThread, true),
            Err(ClapGuiError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: ClapThreadRole::AudioThread,
            })
        );
        gui.set_focus(ClapThreadRole::MainThread, true).unwrap();
        assert!(gui.is_focused());

        gui.set_scale(ClapThreadRole::MainThread, 1.5).unwrap();
        assert_eq!(gui.scale_factor(), Some(1.5));
        gui.set_size(ClapThreadRole::MainThread, ClapGuiSize::new(1024, 768))
            .unwrap();
        assert_eq!(gui.size(), Some(ClapGuiSize::new(1024, 768)));

        // Hiding clears focus.
        gui.hide(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Hidden);
        assert!(!gui.is_focused());
        // Double hide is refused.
        assert_eq!(
            gui.hide(ClapThreadRole::MainThread),
            Err(ClapGuiError::WrongPhase {
                expected: "Visible",
                actual: ClapGuiPhase::Hidden,
            })
        );

        // Detaching parent while visible hides, clears focus, and blocks re-show until re-parented.
        gui.show(ClapThreadRole::MainThread).unwrap();
        gui.set_focus(ClapThreadRole::MainThread, true).unwrap();
        gui.detach_parent(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Hidden);
        assert!(!gui.is_focused());
        assert_eq!(gui.parent_handle(), None);
        assert_eq!(
            gui.show(ClapThreadRole::MainThread),
            Err(ClapGuiError::MissingParentHandle)
        );

        gui.destroy(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
        assert_eq!(gui.active_generation(), None);
        assert_eq!(gui.last_teardown(), Some(ClapGuiTeardownReason::UserClose));
        // Double destroy is refused.
        assert_eq!(
            gui.destroy(ClapThreadRole::MainThread),
            Err(ClapGuiError::WrongPhase {
                expected: "Created | Visible | Hidden",
                actual: ClapGuiPhase::Destroyed,
            })
        );
    }

    #[test]
    fn gui_validation_refuses_unsupported_api_floating_invalid_scale_size_and_non_resizable() {
        let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();

        // Unsupported platform APIs refused.
        for api in [ClapGuiApi::Win32, ClapGuiApi::X11, ClapGuiApi::Wayland] {
            assert!(!api.is_supported());
            let mut cfg = cocoa_gui_config(true);
            cfg.api = api;
            assert_eq!(
                gui.create(ClapThreadRole::MainThread, cfg),
                Err(ClapGuiError::UnsupportedApi(api))
            );
        }
        assert!(ClapGuiApi::Cocoa.is_supported());
        assert_eq!(ClapGuiApi::Cocoa.clap_api_id(), "cocoa");

        // Floating window refused.
        let mut floating = cocoa_gui_config(true);
        floating.is_floating = true;
        assert_eq!(
            gui.create(ClapThreadRole::MainThread, floating),
            Err(ClapGuiError::FloatingUnsupported)
        );

        // Invalid scale factors refused.
        for bad_scale in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -1.0,
            0.49,
            4.01,
        ] {
            let mut cfg = cocoa_gui_config(true);
            cfg.scale_factor = bad_scale;
            assert_eq!(
                gui.create(ClapThreadRole::MainThread, cfg),
                Err(ClapGuiError::InvalidScale)
            );
        }

        // Invalid pixel dimensions refused.
        for (w, h) in [(0, 480), (63, 480), (640, 63), (8193, 480), (640, 8193)] {
            let mut cfg = cocoa_gui_config(true);
            cfg.initial_size = ClapGuiSize::new(w, h);
            assert_eq!(
                gui.create(ClapThreadRole::MainThread, cfg),
                Err(ClapGuiError::InvalidSize {
                    width: w,
                    height: h,
                })
            );
        }

        // Failed create attempts leave session cleanly Closed without burning generations.
        assert_eq!(gui.phase(), ClapGuiPhase::Closed);

        // Non-resizable session refuses host and plugin resize requests, while accepting valid rescale.
        let generation = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(false))
            .unwrap();
        assert_eq!(generation.get(), 1);
        assert!(!gui.can_resize());
        assert_eq!(
            gui.adjust_size(ClapThreadRole::MainThread, ClapGuiSize::new(800, 600)),
            Err(ClapGuiError::NotResizable)
        );
        assert_eq!(
            gui.set_size(ClapThreadRole::MainThread, ClapGuiSize::new(800, 600)),
            Err(ClapGuiError::NotResizable)
        );
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                generation,
                ClapGuiHostCallback::RequestResize(ClapGuiSize::new(800, 600)),
            ),
            Err(ClapGuiError::NotResizable)
        );
        assert_eq!(
            gui.set_scale(ClapThreadRole::MainThread, f64::NAN),
            Err(ClapGuiError::InvalidScale)
        );
        gui.set_scale(ClapThreadRole::MainThread, CLAP_GUI_MIN_SCALE)
            .unwrap();
        gui.set_scale(ClapThreadRole::MainThread, CLAP_GUI_MAX_SCALE)
            .unwrap();
        assert_eq!(gui.scale_factor(), Some(CLAP_GUI_MAX_SCALE));
    }

    #[test]
    fn gui_handles_repeated_open_close_teardown_triggers_crash_restart_and_callback_fencing() {
        let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();
        let parent_a = ClapParentHandleToken::new(11).unwrap();
        let parent_b = ClapParentHandleToken::new(22).unwrap();

        // Cycle 1: open, plugin resize/hide/show/close-request callbacks, then host window close.
        let gen1 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        gui.set_parent(ClapThreadRole::MainThread, parent_a)
            .unwrap();
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen1,
                ClapGuiHostCallback::RequestShow,
            ),
            Ok(ClapGuiCallbackEffect::Shown)
        );
        assert_eq!(gui.phase(), ClapGuiPhase::Visible);
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen1,
                ClapGuiHostCallback::RequestResize(ClapGuiSize::new(900, 700)),
            ),
            Ok(ClapGuiCallbackEffect::Resized(ClapGuiSize::new(900, 700)))
        );
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen1,
                ClapGuiHostCallback::Closed {
                    was_destroyed: false,
                },
            ),
            Ok(ClapGuiCallbackEffect::CloseRequested)
        );
        assert!(gui.close_requested());
        assert_eq!(gui.phase(), ClapGuiPhase::Hidden);

        gui.teardown(
            ClapThreadRole::MainThread,
            ClapGuiTeardownReason::HostWindowClosed,
        )
        .unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
        assert_eq!(
            gui.last_teardown(),
            Some(ClapGuiTeardownReason::HostWindowClosed)
        );

        // Callback after destroy is strictly refused.
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen1,
                ClapGuiHostCallback::ResizeHintsChanged,
            ),
            Err(ClapGuiError::CallbackAfterDestroy)
        );

        // Cycle 2: reopen directly from Destroyed -> fresh generation 2; stale gen1 callback refused.
        let gen2 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        assert_eq!(gen2.get(), 2);
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen1,
                ClapGuiHostCallback::RequestResize(ClapGuiSize::new(700, 500)),
            ),
            Err(ClapGuiError::StaleGeneration {
                expected: gen2,
                actual: gen1,
            })
        );

        // Track/device removal and project replace teardown paths.
        gui.set_parent(ClapThreadRole::MainThread, parent_b)
            .unwrap();
        gui.show(ClapThreadRole::MainThread).unwrap();
        gui.teardown(
            ClapThreadRole::MainThread,
            ClapGuiTeardownReason::TrackOrDeviceRemoved,
        )
        .unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
        assert_eq!(
            gui.last_teardown(),
            Some(ClapGuiTeardownReason::TrackOrDeviceRemoved)
        );

        let gen3 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        assert_eq!(gen3.get(), 3);
        gui.teardown(
            ClapThreadRole::MainThread,
            ClapGuiTeardownReason::ProjectReplaced,
        )
        .unwrap();
        assert_eq!(
            gui.last_teardown(),
            Some(ClapGuiTeardownReason::ProjectReplaced)
        );

        // Cycle 4: helper crash -> Failed; create refused until explicit recover_restart;
        // stale callbacks refused both during Failed and after restart recovery.
        let gen4 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        assert_eq!(gen4.get(), 4);
        gui.set_parent(ClapThreadRole::MainThread, parent_a)
            .unwrap();
        gui.show(ClapThreadRole::MainThread).unwrap();
        gui.set_focus(ClapThreadRole::MainThread, true).unwrap();

        gui.notify_helper_crash(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Failed);
        assert!(!gui.is_focused());
        assert_eq!(gui.parent_handle(), None);
        assert_eq!(gui.active_generation(), None);
        assert_eq!(
            gui.last_teardown(),
            Some(ClapGuiTeardownReason::HelperCrash)
        );
        assert_eq!(
            gui.create(ClapThreadRole::MainThread, cocoa_gui_config(true)),
            Err(ClapGuiError::RestartRequired)
        );
        assert_eq!(
            gui.teardown(
                ClapThreadRole::MainThread,
                ClapGuiTeardownReason::ProcessExit,
            ),
            Err(ClapGuiError::RestartRequired)
        );
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen4,
                ClapGuiHostCallback::RequestHide,
            ),
            Err(ClapGuiError::CallbackAfterDestroy)
        );

        // Explicit restart recovery returns to Closed and issues generation 5 on reopen.
        gui.recover_restart(ClapThreadRole::MainThread).unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Closed);
        let gen5 = gui
            .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
            .unwrap();
        assert_eq!(gen5.get(), 5);
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen4,
                ClapGuiHostCallback::ResizeHintsChanged,
            ),
            Err(ClapGuiError::StaleGeneration {
                expected: gen5,
                actual: gen4,
            })
        );
        // Plugin-initiated destroyed close transitions directly to Destroyed.
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen5,
                ClapGuiHostCallback::Closed {
                    was_destroyed: true,
                },
            ),
            Ok(ClapGuiCallbackEffect::Destroyed)
        );
        assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
        assert_eq!(
            gui.handle_plugin_callback(
                ClapThreadRole::MainThread,
                gen5,
                ClapGuiHostCallback::RequestShow,
            ),
            Err(ClapGuiError::CallbackAfterDestroy)
        );

        // Idempotent process-exit teardown on already Destroyed session stays clean.
        gui.teardown(
            ClapThreadRole::MainThread,
            ClapGuiTeardownReason::ProcessExit,
        )
        .unwrap();
        assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
        assert_eq!(
            gui.last_teardown(),
            Some(ClapGuiTeardownReason::ProcessExit)
        );
    }
}
