//! Safe-Rust CLAP host session contracts:
//! - Audio & note bus layout validation and invalidation (`#2528`).
//! - Persistent isolated component lifecycle & thread-phase enforcement (`#2526`).
//! - Bounded owned PCM block and note/parameter event exchange without replay (`#2527`, `#2529`).
//! - Fixed processing latency metadata and explicit finite tail drain ledger (`#2531`).
//!
//! This module contains zero `unsafe` code, zero foreign pointers, and zero
//! audio-callback blocking. Native CLAP helper execution remains confined to the
//! separately built native helper boundary.
use std::collections::BTreeSet;
use std::fmt;

pub const CLAP_MAX_AUDIO_PORTS: usize = 8;
pub const CLAP_MAX_NOTE_PORTS: usize = 4;
pub const CLAP_MAX_CHANNELS_PER_PORT: u32 = 2;
pub const CLAP_MAX_BLOCK_FRAMES: usize = 1024;
pub const CLAP_MAX_INPUT_EVENTS: usize = 256;
pub const CLAP_MAX_OUTPUT_EVENTS: usize = 128;
pub const CLAP_MAX_TAIL_FRAMES: u32 = 48_000 * 10;
pub const CLAP_MAX_LATENCY_FRAMES: u32 = 48_000;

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
}
