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
use render::{ShiftedForeign, remapped_linear_position, with_part_offset, with_shifted_observer};
pub(crate) use types::StoredForeignContinuation;
pub use types::{
    BrowserAuditionTiming, HostedInstrumentMove, HostedMoveRequest, HostedTrackEffectMove,
    HostedTrackEffectReorder, NoteChase, PlaybackAction, PlaybackActionError,
    PlaybackActionRejection, PlaybackCommand, PlaybackHandoffError, PlaybackHandoffRejection,
    SessionCapability, SessionCapabilityStatus, StreamQuantumProjectionError,
};

/// Playback graph, with the legacy finite renderer kept as the compatibility path.
pub struct Playback {
    metronome: Option<Box<Metronome>>,
    tuning_audition: Option<Box<crate::tuning_audition::Runtime>>,
    project: Arc<Project>,
    prepared_revision: Option<Arc<PreparedRevision>>,
    // Control-minted publication identity; no callback owner or allocation.
    pub(crate) resident_pcm_publication: Option<std::num::NonZeroU64>,
    session_runtime: Option<Box<SessionPlayback>>,
    linear_runtime: Option<Box<RendererRuntime>>,
    session_unavailable: Option<crate::SessionPlaybackError>,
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
