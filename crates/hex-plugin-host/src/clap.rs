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

mod block;
mod gui;
mod layout;
mod session;
#[cfg(test)]
mod tests;

pub use block::{
    ClapBlockOutput, ClapDrainLedger, ClapInputEvent, ClapLatencyMetadata, ClapOutputEvent,
    ClapPcmBlock,
};
pub use gui::{
    ClapGuiApi, ClapGuiCallbackEffect, ClapGuiConfig, ClapGuiError, ClapGuiGeneration,
    ClapGuiHostCallback, ClapGuiPhase, ClapGuiSize, ClapGuiTeardownReason, ClapGuiWindowSession,
    ClapParentHandleToken, validate_gui_scale,
};
pub use layout::{
    ClapAudioPort, ClapBusLayout, ClapLifecyclePhase, ClapNoteDialect, ClapNotePort,
    ClapSessionError,
};
pub use session::ClapComponentSession;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapThreadRole {
    MainThread,
    AudioThread,
}
