//! CLAP bus layout descriptors, note dialects, lifecycle phases, and session error contracts
//! (`#2528`).
use super::{
    CLAP_MAX_AUDIO_PORTS, CLAP_MAX_CHANNELS_PER_PORT, CLAP_MAX_NOTE_PORTS, ClapThreadRole,
};
use std::collections::BTreeSet;
use std::fmt;

/// Supported CLAP note port dialects. Unsupported dialects are explicitly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClapNoteDialect {
    Clap,
    Midi,
    MidiMpe,
    Midi2,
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
