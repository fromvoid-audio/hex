//! Ableton Live-style retrospective Capture MIDI buffer and musical analysis engine.
//!
//! Continuously retains recent live MIDI events (hardware controllers and computer
//! keyboard) in a bounded control-side ring buffer while recording is off. When the
//! user invokes Capture MIDI:
//! - Isolates the most recent continuous phrase (splitting on idle gaps while stopped),
//!   resolves sustain pedal (CC 64) extensions, closes still-held notes, and preserves
//!   per-note expression and human micro-timing.
//! - If played while transport was **stopped** on an empty project, estimates musical
//!   tempo (`60..=180 BPM` with chord onset clustering and octave folding), snaps the
//!   clip to whole bars at bar 1, sets the Arrangement loop region, and requests
//!   immediate looped playback.
//! - If played while transport was **playing**, aligns notes onto their exact played
//!   Arrangement timeline beats with bar-aligned clip boundaries, merging overlapping
//!   clips when Overdub is enabled or replacing the covered range when Overdub is off.
//! - Supports both Arrangement and Console/Session capture targets.

use hex_project::{BeatTime, Command, NoteExpression, SceneId, TrackId};

mod buffer;
mod overdub;
mod pairing;
mod planner;
mod tempo;
#[cfg(test)]
mod tests;

pub use buffer::CaptureMidiBuffer;
pub use planner::build_capture_midi;
pub use tempo::{estimate_tempo_bpm, project_is_empty};

/// Recheck eligibility on every scan so undo or a device change takes effect.
/// Keep the common first match allocation-free, and resolve a missing target
/// only once even when a whole gesture survives its removal.
pub(crate) fn first_eligible<T: Ord + Copy>(
    targets: impl Iterator<Item = T>,
    mut eligible: impl FnMut(T) -> bool,
) -> Option<T> {
    let mut rejected = std::collections::BTreeSet::new();
    for target in targets {
        if rejected.contains(&target) {
            continue;
        }
        if eligible(target) {
            return Some(target);
        }
        rejected.insert(target);
    }
    None
}

/// Maximum retained raw MIDI events in the retrospective ring buffer.
pub const MAX_CAPTURE_EVENTS: usize = 4_096;

/// Idle gap between consecutive stopped notes that begins a new musical phrase (4 s).
pub const PHRASE_GAP_NS: u64 = 4_000_000_000;

/// Minimum audible note duration when closing a zero-length or held note (30 ms).
const MIN_NOTE_DURATION_NS: u64 = 30_000_000;
const MIN_NOTE_DURATION_SEC: f64 = MIN_NOTE_DURATION_NS as f64 / 1e9;

/// Atomic transport snapshot captured alongside each live MIDI event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureTransportClock {
    pub playing: bool,
    pub arrangement_frame: u64,
    pub sample_rate: u32,
}

/// Live MIDI event payload stored in the retrospective Capture MIDI buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMidiEventKind {
    /// Independent of controller channels. Zero velocity releases the key.
    ComputerKey {
        pitch: u8,
        velocity: u8,
    },
    NoteOn {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        pitch: u8,
    },
    /// Sustain pedal (CC 64): `down == true` for value >= 64.
    Sustain {
        channel: u8,
        down: bool,
    },
    PolyPressure {
        channel: u8,
        pitch: u8,
        value: u8,
    },
    NotePitchBend {
        channel: u8,
        pitch: u8,
        cents: i16,
    },
    NoteTimbre {
        channel: u8,
        pitch: u8,
        value: u8,
    },
    AllNotesOff,
}

/// One timestamped live MIDI event captured on control/ingress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureMidiEvent {
    pub generation: u64,
    pub track: TrackId,
    pub timestamp_ns: u64,
    pub transport: CaptureTransportClock,
    pub kind: CaptureMidiEventKind,
}

/// One paired note extracted from the retrospective buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPhraseNote {
    pub start_ns: u64,
    pub end_ns: u64,
    pub start_frame: u64,
    pub end_frame: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub expression: NoteExpression,
    pub expression_samples: Vec<(u64, NoteExpression)>,
}

/// Paired continuous musical phrase ready for tempo/bar/timeline analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPhrase {
    pub track: TrackId,
    pub was_playing: bool,
    pub sample_rate: u32,
    pub latest_event_ns: u64,
    pub notes: Vec<CapturedPhraseNote>,
}

/// Target mode for a Capture MIDI action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    Arrangement {
        /// Preferred start beat when capturing a stopped phrase into a non-empty project.
        cursor_frame: u64,
        overdub: bool,
    },
    Session {
        scene: SceneId,
    },
}

pub use hex_project::CapturedNoteBatch;

/// Canonical command plan produced by `build_capture_midi()`.
#[derive(Clone, Debug)]
pub enum CaptureMidiPlan {
    Arrangement {
        track: TrackId,
        /// Ordered canonical commands to apply (optional `SetProjectTempo`,
        /// clip placement/merge command, and optional `SetLoopRegion`).
        commands: Vec<Command>,
        detected_tempo_bpm: Option<f64>,
        start_playback: bool,
        note_count: usize,
        bar_count: u64,
    },
    Session {
        track: TrackId,
        scene: SceneId,
        tempo_command: Option<Box<Command>>,
        source_length: BeatTime,
        notes: CapturedNoteBatch,
        detected_tempo_bpm: Option<f64>,
        note_count: usize,
        bar_count: u64,
    },
}
