//! Public session, lifecycle, DSP, error, and GUI types for the persistent
//! isolated macOS CLAP supervisor.

use crate::containment_macos::ContainmentError;
use std::{fmt, num::NonZeroU64};

/// Unique generation handle identifying one spawned helper instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionToken {
    pub instance_gen: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    Spawned,
    Initialized,
    Active,
    Processing,
    Faulted,
    Closed,
    Crashed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperErrorCode {
    Protocol,
    Generation,
    Phase,
    InitFailed,
    BusLayout,
    ActivateFailed,
    Validation,
    StateLoadRefused,
    StateSaveFailed,
    ProcessFault,
    TeardownFault,
    GuiUnsupported,
    GuiFailed,
    Unknown(u16),
}

impl HelperErrorCode {
    pub(super) fn from_u16(code: u16) -> Self {
        match code {
            1 => Self::Protocol,
            2 => Self::Generation,
            3 => Self::Phase,
            4 => Self::InitFailed,
            5 => Self::BusLayout,
            6 => Self::ActivateFailed,
            7 => Self::Validation,
            8 => Self::StateLoadRefused,
            9 => Self::StateSaveFailed,
            10 => Self::ProcessFault,
            11 => Self::TeardownFault,
            12 => Self::GuiUnsupported,
            13 => Self::GuiFailed,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistentError {
    UnsupportedPlatform,
    Containment(ContainmentError),
    Receipt(String),
    InvalidTimeout,
    SpawnFailed(String),
    StaleGeneration {
        expected: u64,
        actual: u64,
    },
    InvalidPhase {
        phase: SessionPhase,
        operation: &'static str,
    },
    SessionUnavailable(SessionPhase),
    Validation(String),
    HelperRefused {
        code: HelperErrorCode,
        faulted: bool,
        message: String,
        lifecycle: Vec<String>,
    },
    TimedOut {
        direct_reaped: bool,
        stderr: String,
    },
    Crashed {
        direct_reaped: bool,
        exit_code: Option<i32>,
        stderr: String,
    },
    Protocol(String),
}

impl fmt::Display for PersistentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(
                    f,
                    "persistent macOS CLAP helper is unsupported on this host"
                )
            }
            Self::Containment(e) => write!(f, "containment error: {e}"),
            Self::Receipt(msg) => write!(f, "persistent receipt error: {msg}"),
            Self::InvalidTimeout => {
                write!(f, "command timeout must be positive and <= 30s")
            }
            Self::SpawnFailed(msg) => write!(f, "persistent helper spawn failed: {msg}"),
            Self::StaleGeneration { expected, actual } => {
                write!(
                    f,
                    "stale session token refused (expected gen {expected}, got {actual})"
                )
            }
            Self::InvalidPhase { phase, operation } => {
                write!(f, "operation `{operation}` invalid in phase {phase:?}")
            }
            Self::SessionUnavailable(phase) => {
                write!(
                    f,
                    "persistent session unavailable in terminal phase {phase:?}"
                )
            }
            Self::Validation(msg) => write!(f, "input validation refused: {msg}"),
            Self::HelperRefused {
                code,
                faulted,
                message,
                ..
            } => write!(f, "helper refused ({code:?}, faulted={faulted}): {message}"),
            Self::TimedOut { direct_reaped, .. } => {
                write!(
                    f,
                    "persistent helper command timed out (direct_reaped={direct_reaped})"
                )
            }
            Self::Crashed {
                direct_reaped,
                exit_code,
                ..
            } => write!(
                f,
                "persistent helper crashed/exited (direct_reaped={direct_reaped}, exit_code={exit_code:?})"
            ),
            Self::Protocol(msg) => write!(f, "persistent protocol error: {msg}"),
        }
    }
}

impl std::error::Error for PersistentError {}

#[derive(Clone, Debug, PartialEq)]
pub enum PersistentEvent {
    ParamValue {
        offset: u32,
        param_id: u32,
        value: f64,
    },
    Midi {
        offset: u32,
        port_index: u16,
        data: [u8; 3],
    },
    NoteOn {
        offset: u32,
        port_index: i16,
        channel: i16,
        key: i16,
        note_id: i32,
        velocity: f64,
    },
    NoteOff {
        offset: u32,
        port_index: i16,
        channel: i16,
        key: i16,
        note_id: i32,
        velocity: f64,
    },
}

impl PersistentEvent {
    pub fn offset(&self) -> u32 {
        match *self {
            Self::ParamValue { offset, .. }
            | Self::Midi { offset, .. }
            | Self::NoteOn { offset, .. }
            | Self::NoteOff { offset, .. } => offset,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputParamEvent {
    pub offset: u32,
    pub flags: u32,
    pub param_id: u32,
    pub frame: u64,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamDescriptor {
    pub id: u32,
    pub flags: u32,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginIdentity {
    pub plugin_id: String,
    pub plugin_name: String,
    pub api_version: [u32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortLayout {
    pub plugin_id: String,
    pub audio_in_count: u32,
    pub audio_out_count: u32,
    pub audio_in_channels: u32,
    pub audio_out_channels: u32,
    pub note_in_count: u32,
    pub note_out_count: u32,
    pub note_in_supported_dialects: u32,
    pub note_in_preferred_dialect: u32,
    pub params: Vec<ParamDescriptor>,
    pub latency_known: bool,
    pub latency_frames: u32,
    pub tail_frames: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivateResult {
    pub latency_frames: u32,
    pub tail_frames: u32,
    pub admitted_gain: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct ProcessBlockRequest<'a> {
    pub left: &'a [f32],
    pub right: &'a [f32],
    pub events: &'a [PersistentEvent],
    pub is_drain: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessBlockOutput {
    pub start_frame: u64,
    pub end_frame: u64,
    pub status: u32,
    pub latency_frames: u32,
    pub tail_frames: u32,
    pub max_tail_frames: u32,
    pub drained_frames: u32,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub out_events: Vec<OutputParamEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedState {
    pub frame_clock: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedState {
    pub frame_clock: u64,
    pub admitted_gain: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeardownReceipt {
    pub unloaded_cleanly: bool,
    pub direct_reaped: bool,
    pub exit_code: Option<i32>,
    pub lifecycle: Vec<String>,
    pub callbacks: Vec<String>,
    pub stderr: String,
    pub profile_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentGuiPhase {
    Closed,
    Created,
    Visible,
    Hidden,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentGuiCapabilities {
    pub has_extension: bool,
    pub api_supported: bool,
    pub preferred_api: Option<String>,
    pub preferred_is_floating: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersistentGuiState {
    pub gui_gen: NonZeroU64,
    pub api: String,
    pub width: u32,
    pub height: u32,
    pub can_resize: bool,
    pub scale: f64,
    pub can_resize_horizontally: bool,
    pub can_resize_vertically: bool,
    pub preserve_aspect_ratio: bool,
    pub aspect_ratio_width: u32,
    pub aspect_ratio_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistentGuiDestroyReport {
    pub destroyed_gui_gen: NonZeroU64,
    pub refused_callbacks_after_destroy: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentGuiHostEvent {
    RequestResize {
        gui_gen: NonZeroU64,
        width: u32,
        height: u32,
    },
    RequestShow {
        gui_gen: NonZeroU64,
    },
    RequestHide {
        gui_gen: NonZeroU64,
    },
    Closed {
        gui_gen: NonZeroU64,
        was_destroyed: bool,
    },
    ResizeHintsChanged {
        gui_gen: NonZeroU64,
    },
}
