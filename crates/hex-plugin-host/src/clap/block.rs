//! Bounded CLAP PCM block, note/parameter event exchange, latency metadata,
//! and explicit finite tail drain ledger (`#2527`, `#2529`, `#2531`).
use super::{
    CLAP_MAX_BLOCK_FRAMES, CLAP_MAX_INPUT_EVENTS, CLAP_MAX_LATENCY_FRAMES, CLAP_MAX_TAIL_FRAMES,
    ClapSessionError,
};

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
