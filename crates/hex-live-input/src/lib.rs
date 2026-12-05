//! # Purpose
//! Bounded, lock-free real-time live MIDI and computer-keyboard input queues,
//! activation clocks, ordered key-capture rings, and note-audition trigger
//! contracts shared between control/UI producers and audio-callback consumers.
//!
//! # Dependencies
//! Uses only the Rust standard library (`std`); no DSP, project, UI, or
//! hardware device-I/O dependency.
//!
//! # Does not own
//! Does not map physical QWERTY keys or UI shortcuts (`hex-ui`), open CoreMIDI
//! ports (`hex-midi`), edit canonical projects (`hex-project`), or synthesize
//! audio voices (`hex-engine`). Preparation and destruction of queue storage
//! happen on control; callback consumers only read/commit lock-free snapshots.

use std::fmt;
use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Release},
    },
};

/// Rejected control-side live-input operation or invalid queue invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

impl fmt::Display for Invalid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for Invalid {}

pub const COMPUTER_KEY_COUNT: usize = 17;
pub const COMPUTER_KEY_VELOCITIES: [u8; 7] = [20, 40, 60, 80, 100, 120, 127];
pub const COMPUTER_NOTES: usize = 128 * COMPUTER_KEY_VELOCITIES.len();
pub const NOTES: usize = 128 * 127;

/// The existing physical-key word law, shared by all scalar input boundaries.
pub fn valid_key_word(word: u64) -> bool {
    word == 0
        || ((1..=128).contains(&(word & 255))
            && word >> 16 != 0
            && COMPUTER_KEY_VELOCITIES.contains(&((word >> 8) as u8)))
}

/// Scalar desired-key snapshot for one output-bound native CURRENT activation.
/// It carries no source, runtime or admission authority.
#[derive(Clone, Copy, Debug)]
pub struct CurrentSamplerKeyboardFrame {
    pub epoch: u64,
    pub track: u64,
    pub device: u64,
    pub words: [u64; COMPUTER_KEY_COUNT],
}

/// Existing selected-keyboard runtime ceiling, including its bounded mutable pair/context.
/// Control consumers reserve this before attachment and still validate actual graph storage.
pub const MAX_COMPUTER_KEYBOARD_STORAGE_BYTES: usize = 3 * 1024 * 1024;

/// Full exact-velocity hardware banks are prepared only for opted-in roots.
pub const MAX_LIVE_KEYBOARD_STORAGE_BYTES: usize = 9 * 1024 * 1024;

pub mod activation;
pub mod input;
pub mod live_notes;
pub mod note_audition;
pub mod ordered_keys;

pub use activation::KeyboardActivationClock;
pub use input::{ComputerKeyboardInput, KeyboardInput, NoteSnapshot};
pub use live_notes::{
    LIVE_NOTE_BATCH_CAPACITY, LIVE_NOTE_INPUT_CAPACITY, LiveNoteActivation, LiveNoteBatch,
    LiveNoteEvent, LiveNoteInput, LiveNotePublishError,
};
pub use note_audition::{
    AuditionGate, AuditionRequest, MAX_NOTE_AUDITION_GATE_FRAMES, MAX_NOTE_AUDITION_NOTES,
};
pub use ordered_keys::{KeyBatch, KeyEvent, MidiKeyActivation, OrderedKeys};
