//! Bounded, transient real-time audio-callback live MIDI & keyboard audition
//! voice runtime and lock-free atomic input ring.
//!
//! Physical QWERTY-key-to-MIDI mapping and UI shortcuts live in `hex-ui`; this
//! module owns only the callback-safe voice pool, capture recording handoff,
//! and atomic input snapshots consumed by [`crate::SessionPlayback`].
//! Preparation and destruction are control work.
use crate::mutable_instrument::MutableInstrumentTrackRuntime;
use crate::{Frame, Invalid};
use hex_lattice::{
    NativeInstrumentEvent, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    PreparedAnalyticNote, PreparedSharedAnalyticContext, PreparedSharedAnalyticNote,
};
use hex_project::TrackId;
use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Release},
    },
};

pub const COMPUTER_KEY_COUNT: usize = 17;
pub const COMPUTER_KEY_VELOCITIES: [u8; 7] = [20, 40, 60, 80, 100, 120, 127];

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
const VOICES: usize = 64;
const COMPUTER_NOTES: usize = 128 * COMPUTER_KEY_VELOCITIES.len();
const NOTES: usize = 128 * 127;
/// Existing selected-keyboard runtime ceiling, including its bounded mutable pair/context.
/// Control consumers reserve this before attachment and still validate actual graph storage.
pub const MAX_COMPUTER_KEYBOARD_STORAGE_BYTES: usize = 3 * 1024 * 1024;

mod activation;
mod capture;
mod live_notes;
mod live_runtime;
pub(crate) mod ordered_keys;
mod source_input;
pub(crate) use live_notes::LiveNoteBatch;
pub use live_notes::{LiveNoteActivation, LiveNoteEvent, LiveNoteInput, LiveNotePublishError};
pub use ordered_keys::MidiKeyActivation;
/// Full exact-velocity hardware banks are prepared only for opted-in roots.
pub const MAX_LIVE_KEYBOARD_STORAGE_BYTES: usize = 9 * 1024 * 1024;
pub(crate) mod note_audition;
pub use activation::KeyboardActivationClock;
use note_audition::{AuditionGate, AuditionRequest};
pub use note_audition::{MAX_NOTE_AUDITION_GATE_FRAMES, MAX_NOTE_AUDITION_NOTES};

mod input;
mod prepare;
mod preservation;
mod render;
pub use input::ComputerKeyboardInput;
pub(crate) use input::{KeyboardInput, NoteSnapshot};

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // One bounded selected-bank allocation; no per-note owners in the callback.
enum Sampler {
    Inline(PreparedAnalyticNote),
    Shared(PreparedSharedAnalyticNote),
}
// Keep the ordinary/CURRENT physical support map compact. Only an explicitly
// admitted hardware root owns the larger exact-velocity table on control.
#[allow(clippy::large_enum_variant)]
enum SupportedNotes {
    Computer([bool; COMPUTER_NOTES]),
    Live(Box<[bool; NOTES]>),
}
impl std::ops::Deref for SupportedNotes {
    type Target = [bool];
    fn deref(&self) -> &[bool] {
        match self {
            Self::Computer(values) => values,
            Self::Live(values) => values.as_slice(),
        }
    }
}
impl std::ops::DerefMut for SupportedNotes {
    fn deref_mut(&mut self) -> &mut [bool] {
        match self {
            Self::Computer(values) => values,
            Self::Live(values) => values.as_mut_slice(),
        }
    }
}
impl SupportedNotes {
    fn extra_storage_bytes(&self) -> usize {
        if matches!(self, Self::Live(_)) {
            NOTES
        } else {
            0
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum VoiceSource {
    Physical,
    Audition,
    Hardware { channel: u8, pitch: u8 },
}
#[derive(Clone, Copy)]
struct Voice {
    source: VoiceSource,
    inline_override: Option<PreparedAnalyticNote>,
    key: usize,
    token: u64,
    sampler: usize,
    age: u64,
    gate: Option<u64>,
    id: u64,
    // Input-local proof only; source custody must be checked before replay.
    muted_source_onset: bool,
    // Hardware voice held past NoteOff while CC64 Sustain Pedal is down.
    sustained: bool,
}

pub(crate) enum KeyboardClock<'a> {
    Playing {
        timing: &'a dyn crate::MidiTiming,
        start: u64,
    },
    Monitor {
        beat: u64,
        elapsed: u64,
        micro_bpm: u32,
        sample_rate: u32,
    },
}
impl hex_lattice::NativeInstrumentClock for KeyboardClock<'_> {
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        match *self {
            Self::Playing { timing, start } => {
                timing.tempo_micro_bpm_at_frame(start.checked_add(offset as u64)?)
            }
            Self::Monitor { micro_bpm, .. } => Some(micro_bpm),
        }
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        match *self {
            Self::Playing { start, .. } => start.checked_add(u64::try_from(offset).ok()?),
            Self::Monitor { .. } => None,
        }
    }
    fn transport_is_running(&self) -> Option<bool> {
        Some(matches!(self, Self::Playing { .. }))
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        match *self {
            Self::Playing { timing, start } => timing
                .frame_to_beat(start.checked_add(offset as u64)?)
                .ok()
                .map(|beat| beat.raw()),
            Self::Monitor {
                beat,
                elapsed,
                micro_bpm,
                sample_rate,
            } => {
                let frames = elapsed.checked_add(offset as u64)?;
                let delta = u128::from(frames)
                    .checked_mul(u128::from(micro_bpm))?
                    .checked_mul(1_u128 << 32)?
                    / (u128::from(sample_rate) * 60_000_000);
                beat.checked_add(u64::try_from(delta).ok()?)
            }
        }
    }
}

/// Selected-track pool, owned by its ordinary prepared graph and retired with it.
/// Authored voices and live voices deliberately have independent mutable pools.
/// Control-only, lease-scoped continuation hint. Its private proof is obtained
/// from an engine-prepared playback; it cannot authorize another project family.
pub struct ComputerKeyboardTuningHint {
    family: crate::prepared_revision::TuningContinuationFamily,
    track: TrackId,
    input: Arc<ComputerKeyboardInput>,
    promoted: bool,
}

#[cfg(test)]
thread_local! {
    pub(crate) static CURRENT_SAMPLER_CONSTRUCTION_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
mod current_sampler;

pub(crate) struct ComputerKeyboardRuntime {
    track: TrackId,
    instrument_id: Option<hex_project::DeviceId>,
    expression: Option<crate::live_expression::Snapshot>,
    pub(crate) input: KeyboardInput,
    samplers: Vec<Option<Sampler>>,
    supported: SupportedNotes,
    context: Option<Box<dyn PreparedSharedAnalyticContext>>,
    mutable: Option<NativeInstrumentRuntimePair>,
    source_input: Option<Box<source_input::SourceInputState>>,
    pub(crate) resources: Option<crate::native_device_resources::PreparedDeviceResourceLease>,
    retarget: Option<Box<dyn hex_lattice::PreparedInstrumentHistoryRetarget>>,
    tuning_family: Option<crate::prepared_revision::TuningContinuationFamily>,
    tuning_preservation: bool,
    tuning: hex_lattice::TuningTable,
    release_frames: u64,
    primary: [Option<Voice>; VOICES],
    scratch: [Option<Voice>; VOICES],
    desired: [u64; COMPUTER_KEY_COUNT],
    rejected_desired: [u64; COMPUTER_KEY_COUNT],
    scratch_rejected_desired: [u64; COMPUTER_KEY_COUNT],
    activation_epoch: Option<u64>,
    next_id: u64,
    scratch_next_id: u64,
    age: u64,
    scratch_age: u64,
    audition_gate: AuditionGate,
    scratch_audition_gate: AuditionGate,
    monitor_anchor: Option<(u64, u64, u32)>,
    scratch_monitor_anchor: Option<(u64, u64, u32)>,
    boundary: bool,
    faulted: bool,
    preserve_on_handoff: bool,
    lease_detached: bool,
    live_batch: Option<live_notes::LiveNoteBatch>,
    live_consumed: usize,
    live_activation: Option<LiveNoteActivation>,
    scratch_live_activation: Option<LiveNoteActivation>,
    hardware_sustain: u16,
    scratch_hardware_sustain: u16,
    pub(crate) capture: Option<Box<crate::midi_capture::CaptureStorage>>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "computer_keyboard_clock_admission_tests.rs"]
pub(crate) mod clock_admission_tests;

#[cfg(test)]
#[path = "computer_keyboard/tuning_tests.rs"]
mod tuning_tests;
