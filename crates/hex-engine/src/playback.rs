//! Audio-owned playback of an immutable prepared project revision.
//! Construction and destruction belong outside the callback.
use crate::{
    Frame, Invalid, MediaPages, PreparedRevision, Project, RendererRuntime, SessionPlayback,
};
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
    HostedTrackEffectReorder, NoteChase, PlaybackAction, PlaybackActionError,
    PlaybackActionRejection, PlaybackCommand, PlaybackHandoffError, PlaybackHandoffRejection,
    SessionCapability, SessionCapabilityStatus, StreamQuantumProjectionError,
};

/// Exclusive playback engine owner for [`Playback`].
///
/// Prepared revisions run on [`Self::Session`] (`SessionPlayback`).
/// [`Self::LegacyLinear`] isolates the legacy/offline Arrangement-only
/// [`RendererRuntime`] compatibility fallback so dual-active runtime states
/// are unrepresentable at compile time.
enum PlaybackRuntime {
    Session(Box<SessionPlayback>),
    LegacyLinear {
        runtime: Option<Box<RendererRuntime>>,
        session_unavailable: Option<crate::SessionPlaybackError>,
    },
}

impl PlaybackRuntime {
    #[inline]
    fn session(&self) -> Option<&SessionPlayback> {
        match self {
            Self::Session(runtime) => Some(runtime),
            Self::LegacyLinear { .. } => None,
        }
    }

    #[inline]
    fn session_mut(&mut self) -> Option<&mut SessionPlayback> {
        match self {
            Self::Session(runtime) => Some(runtime),
            Self::LegacyLinear { .. } => None,
        }
    }

    #[inline]
    fn legacy_linear(&self) -> Option<&RendererRuntime> {
        match self {
            Self::Session(_) => None,
            Self::LegacyLinear { runtime, .. } => runtime.as_deref(),
        }
    }

    #[inline]
    fn legacy_linear_mut(&mut self) -> Option<&mut RendererRuntime> {
        match self {
            Self::Session(_) => None,
            Self::LegacyLinear { runtime, .. } => runtime.as_deref_mut(),
        }
    }

    #[inline]
    fn session_unavailable(&self) -> Option<crate::SessionPlaybackError> {
        match self {
            Self::Session(_) => None,
            Self::LegacyLinear {
                session_unavailable,
                ..
            } => *session_unavailable,
        }
    }
}

/// Playback graph, with the isolated legacy finite renderer kept only as the
/// offline/compatibility fallback inside [`PlaybackRuntime::LegacyLinear`].
pub struct Playback {
    metronome: Option<Box<Metronome>>,
    tuning_audition: Option<Box<crate::tuning_audition::Runtime>>,
    project: Arc<Project>,
    prepared_revision: Option<Arc<PreparedRevision>>,
    // Control-minted publication identity; no callback owner or allocation.
    pub(crate) resident_pcm_publication: Option<std::num::NonZeroU64>,
    runtime: PlaybackRuntime,
    position: u64,
    performance_frame: u64,
    performance_clock_exhausted: bool,
    // Boxed so publication results carrying a `Playback` stay small.
    transport_fade: Box<transport_fade::TransportFade>,
    playing: bool,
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
