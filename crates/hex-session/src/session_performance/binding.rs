//! Frozen canonical/delivery binding and error types for a Session performance
//! capture.

use crate::Session;
use hex_engine::{AppliedSessionRouteTarget, AppliedSessionRouteTransition};
use hex_project::{
    AssetId, BeatTime, ClipId, LoopRegion, MidiSourceIdentity, SessionAudioLoop, TempoMap, TrackId,
};
use std::collections::BTreeMap;

/// Callback-delivered Session route transition stamped with its owning audio
/// output, installed revision, control generation, and transport epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveredRouteTransition {
    pub output_identity: u64,
    pub audio_revision: u64,
    pub control_generation: u64,
    pub transport_epoch: u64,
    pub transition: AppliedSessionRouteTransition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPerformanceError {
    InvalidBinding(&'static str),
    StaleObservation,
    Overflow,
    Cancelled,
    NotFinished,
    AlreadyFinished,
    TimingDiscontinuity,
    StaleProject,
    UnsupportedSource(&'static str),
}

impl std::fmt::Display for SessionPerformanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBinding(msg) => write!(f, "invalid session performance binding: {msg}"),
            Self::StaleObservation => {
                write!(
                    f,
                    "delivered route transition does not match active output/revision"
                )
            }
            Self::Overflow => write!(f, "session performance route observation buffer overflowed"),
            Self::Cancelled => write!(f, "session performance capture was cancelled"),
            Self::NotFinished => write!(f, "session performance capture has not finished"),
            Self::AlreadyFinished => write!(f, "session performance capture is already finished"),
            Self::TimingDiscontinuity => {
                write!(
                    f,
                    "session performance encountered a seek or non-monotonic clock"
                )
            }
            Self::StaleProject => {
                write!(
                    f,
                    "canonical project changed before session performance commit"
                )
            }
            Self::UnsupportedSource(msg) => write!(f, "unsupported session clip source: {msg}"),
        }
    }
}

impl std::error::Error for SessionPerformanceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FrozenSessionSource {
    Midi {
        track: TrackId,
        source_identity: MidiSourceIdentity,
        active: bool,
        playback_offset: BeatTime,
    },
    Audio {
        track: TrackId,
        asset: AssetId,
        source_start: u64,
        source_end: u64,
        loop_range: Option<SessionAudioLoop>,
        active: bool,
    },
}

/// Frozen canonical and audio-delivery scope for one finite Session
/// performance capture.
#[derive(Clone, Debug)]
pub struct SessionPerformanceBinding {
    pub(super) output_identity: u64,
    pub(super) audio_revision: u64,
    pub(super) control_generation: u64,
    pub(super) transport_epoch: u64,
    history_revision: u64,
    sample_rate: u32,
    pub(super) tempo: TempoMap,
    pub(super) loop_region: Option<LoopRegion>,
    pub(super) tracks: Vec<TrackId>,
    pub(super) start_frame: u64,
    pub(super) initial_routes: BTreeMap<TrackId, AppliedSessionRouteTarget>,
    frozen_sources: BTreeMap<ClipId, FrozenSessionSource>,
}

/// Frozen output, audio-revision, control-generation, and transport-epoch
/// envelope for one captured Session performance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPerformanceEnvelope {
    pub output_identity: u64,
    pub audio_revision: u64,
    pub control_generation: u64,
    pub transport_epoch: u64,
}

impl SessionPerformanceBinding {
    /// Freeze the current canonical project revision, affected track IDs,
    /// initial route owners, and referenced Session clip sources.
    pub fn capture(
        session: &Session,
        envelope: SessionPerformanceEnvelope,
        tracks: &[TrackId],
        start_frame: u64,
        initial_routes: &[(TrackId, AppliedSessionRouteTarget)],
    ) -> Result<Self, SessionPerformanceError> {
        let SessionPerformanceEnvelope {
            output_identity,
            audio_revision,
            control_generation,
            transport_epoch,
        } = envelope;
        if output_identity == 0 || audio_revision == 0 || transport_epoch == 0 {
            return Err(SessionPerformanceError::InvalidBinding(
                "output identity, audio revision, and transport epoch must be nonzero",
            ));
        }
        if tracks.is_empty() {
            return Err(SessionPerformanceError::InvalidBinding(
                "at least one track is required",
            ));
        }
        let project = session.project();
        let loop_region = project.loop_region().filter(|region| region.enabled());
        if let Some(region) = loop_region
            && start_frame >= region.end()
        {
            return Err(SessionPerformanceError::InvalidBinding(
                "start frame is past enabled loop end",
            ));
        }

        let mut canonical_tracks = Vec::with_capacity(tracks.len());
        for &track in tracks {
            if project.track(track).is_none() {
                return Err(SessionPerformanceError::InvalidBinding(
                    "affected track no longer exists",
                ));
            }
            if canonical_tracks.contains(&track) {
                return Err(SessionPerformanceError::InvalidBinding(
                    "duplicate track id in binding",
                ));
            }
            canonical_tracks.push(track);
        }

        let mut initial = BTreeMap::new();
        for &track in &canonical_tracks {
            initial.insert(track, AppliedSessionRouteTarget::Arrangement);
        }
        for &(track, owner) in initial_routes {
            if let Some(slot) = initial.get_mut(&track) {
                *slot = owner;
            }
        }

        let mut frozen_sources = BTreeMap::new();
        for cell in project.session_cells() {
            if !canonical_tracks.contains(&cell.track()) {
                continue;
            }
            match cell.content() {
                hex_project::SessionCellContent::Stop => {}
                hex_project::SessionCellContent::Midi(clip) => {
                    frozen_sources.insert(
                        clip.id(),
                        FrozenSessionSource::Midi {
                            track: cell.track(),
                            source_identity: clip.source_identity(),
                            active: clip.active(),
                            playback_offset: clip.playback_offset(),
                        },
                    );
                }
                hex_project::SessionCellContent::Audio(clip) => {
                    if project.asset(clip.asset()).is_none() {
                        return Err(SessionPerformanceError::UnsupportedSource(
                            "session audio clip asset is missing",
                        ));
                    }
                    if project.asset_offline(clip.asset()) {
                        return Err(SessionPerformanceError::UnsupportedSource(
                            "session audio clip asset is offline",
                        ));
                    }
                    frozen_sources.insert(
                        clip.id(),
                        FrozenSessionSource::Audio {
                            track: cell.track(),
                            asset: clip.asset(),
                            source_start: clip.source_start(),
                            source_end: clip.source_end(),
                            loop_range: clip.loop_range(),
                            active: clip.active(),
                        },
                    );
                }
            }
        }

        Ok(Self {
            output_identity,
            audio_revision,
            control_generation,
            transport_epoch,
            history_revision: session.history_revision(),
            sample_rate: project.sample_rate(),
            tempo: project.tempo_map().clone(),
            loop_region,
            tracks: canonical_tracks,
            start_frame,
            initial_routes: initial,
            frozen_sources,
        })
    }

    pub fn history_revision(&self) -> u64 {
        self.history_revision
    }

    pub fn start_frame(&self) -> u64 {
        self.start_frame
    }

    pub fn tracks(&self) -> &[TrackId] {
        &self.tracks
    }

    pub(super) fn validate_against(
        &self,
        session: &Session,
    ) -> Result<(), SessionPerformanceError> {
        if session.history_revision() != self.history_revision {
            return Err(SessionPerformanceError::StaleProject);
        }
        let project = session.project();
        if project.sample_rate() != self.sample_rate
            || project.tempo_map() != &self.tempo
            || project.loop_region().filter(|r| r.enabled()) != self.loop_region
        {
            return Err(SessionPerformanceError::StaleProject);
        }
        for &track in &self.tracks {
            if project.track(track).is_none() {
                return Err(SessionPerformanceError::StaleProject);
            }
        }
        for (&clip_id, frozen) in &self.frozen_sources {
            match frozen {
                FrozenSessionSource::Midi {
                    track,
                    source_identity,
                    active,
                    playback_offset,
                } => {
                    let Some(clip) = project.session_midi_clip(clip_id) else {
                        return Err(SessionPerformanceError::StaleProject);
                    };
                    let owner_matches = project.session_cells().iter().any(|c| {
                        c.track() == *track
                            && matches!(
                                c.content(),
                                hex_project::SessionCellContent::Midi(m) if m.id() == clip_id
                            )
                    });
                    if !owner_matches
                        || clip.source_identity() != *source_identity
                        || clip.active() != *active
                        || clip.playback_offset() != *playback_offset
                    {
                        return Err(SessionPerformanceError::StaleProject);
                    }
                }
                FrozenSessionSource::Audio {
                    track,
                    asset,
                    source_start,
                    source_end,
                    loop_range,
                    active,
                } => {
                    let Some(clip) = project.session_audio_clip(clip_id) else {
                        return Err(SessionPerformanceError::StaleProject);
                    };
                    let owner_matches = project.session_cells().iter().any(|c| {
                        c.track() == *track
                            && matches!(
                                c.content(),
                                hex_project::SessionCellContent::Audio(a) if a.id() == clip_id
                            )
                    });
                    let asset_online =
                        project.asset(*asset).is_some() && !project.asset_offline(*asset);
                    if !owner_matches
                        || !asset_online
                        || clip.asset() != *asset
                        || clip.source_start() != *source_start
                        || clip.source_end() != *source_end
                        || clip.loop_range() != *loop_range
                        || clip.active() != *active
                    {
                        return Err(SessionPerformanceError::StaleProject);
                    }
                }
            }
        }
        Ok(())
    }
}
