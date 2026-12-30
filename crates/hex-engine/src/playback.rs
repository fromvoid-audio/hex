//! Audio-owned playback of an immutable prepared project revision.
//! Construction and destruction belong outside the callback.
use crate::{Frame, Invalid, MediaPages, PreparedRevision, Project, SessionPlayback};
use std::sync::Arc;

mod candidate_storage;
mod constructors;
mod control_inspection;
#[cfg(test)]
mod idle_transition_tests;
mod live_input;
#[cfg(test)]
mod live_track_audio_tests;
mod metronome;
mod runtime_controls;
pub(crate) mod transport_fade;
pub use transport_fade::TransportFadeCompletion;
pub(crate) use transport_fade::fade_frames;
mod timed_transport;
mod transport_actions;
mod tuning_audition;
use metronome::Metronome;
pub use metronome::{
    METRONOME_BLOCK_FRAMES, MetronomeLoop, MetronomePattern, MetronomeSettings, MetronomeSound,
};
pub use timed_transport::{
    MAX_TIMED_TRANSPORT_COMMANDS, TimedTransportCommand, TimedTransportError,
};

mod handoff;
mod render;
mod types;
pub(crate) use render::LiveAudioRenderInputs;
use render::{ShiftedForeign, remapped_linear_position, with_part_offset, with_shifted_observer};
pub(crate) use types::StoredForeignContinuation;
pub use types::{
    BrowserAuditionTiming, HostedInstrumentMove, HostedMoveRequest, HostedTrackEffectMove,
    HostedTrackEffectReorder, LivePaste, LivePasteReceipt, LivePasteTarget, LivePasteWindow,
    NoteChase, PlaybackAction, PlaybackActionError, PlaybackActionRejection, PlaybackCommand,
    PlaybackHandoffError, PlaybackHandoffRejection, PlaybackStartFade, SessionCapability,
    SessionCapabilityStatus, StreamQuantumProjectionError,
};

/// Exclusive playback engine owner for [`Playback`].
///
/// All active playback runs on [`Self::Session`] (`SessionPlayback`).
/// [`Self::Unavailable`] retains the explicit [`crate::SessionPlaybackError`]
/// when a revision cannot construct a [`SessionPlayback`] runtime so dual-active
/// or silent fallback runtime states are unrepresentable at compile time.
enum PlaybackRuntime {
    Session(Box<SessionPlayback>),
    Unavailable(crate::SessionPlaybackError),
}

impl PlaybackRuntime {
    #[inline]
    fn session(&self) -> Option<&SessionPlayback> {
        match self {
            Self::Session(runtime) => Some(runtime),
            Self::Unavailable(_) => None,
        }
    }

    #[inline]
    fn session_mut(&mut self) -> Option<&mut SessionPlayback> {
        match self {
            Self::Session(runtime) => Some(runtime),
            Self::Unavailable(_) => None,
        }
    }
}

/// Diagnostic for an actual running reset at graph installation. A fallback
/// carries the continuity refusal that triggered the second admission attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackRestart {
    pub fallback: Option<crate::SessionPlaybackError>,
    pub copied_compensation: bool,
}

/// Playback graph executing exclusively through [`PlaybackRuntime::Session`],
/// with explicit refusal via [`PlaybackRuntime::Unavailable`] when runtime
/// admission fails.
pub struct Playback {
    metronome: Option<Box<Metronome>>,
    tuning_audition: Option<Box<crate::tuning_audition::Runtime>>,
    project: Arc<Project>,
    prepared_revision: Option<Arc<PreparedRevision>>,
    // Control-minted publication identity; no callback owner or allocation.
    pub(crate) resident_pcm_publication: Option<std::num::NonZeroU64>,
    keyboard_selection: bool,
    runtime: PlaybackRuntime,
    position: u64,
    performance_frame: u64,
    performance_clock_exhausted: bool,
    // Boxed so publication results carrying a `Playback` stay small.
    transport_fade: Box<transport_fade::TransportFade>,
    playing: bool,
}

/// Exact preceding output named by the worker for a continuous recording edit.
/// The output still has to verify its own installed graph and transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecordingEditSource {
    pub output_identity: u64,
    pub audio_revision: u64,
    pub context: crate::AudioSourceContext,
}

pub type RecordingLoopSource = RecordingEditSource;

#[derive(Clone, Copy)]
pub(crate) enum RecordingEdit {
    Loop(RecordingEditSource),
    Mix(RecordingEditSource),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_new_starts_stopped_at_origin() {
        let project = Project::new(48_000, Vec::new()).unwrap();
        let playback = Playback::new(project);
        assert!(!playback.playing());
        assert_eq!(playback.position(), 0);
        assert_eq!(playback.sample_rate(), 48_000);
    }
}
