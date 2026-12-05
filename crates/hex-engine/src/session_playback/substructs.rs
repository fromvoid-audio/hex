//! Cohesive inline sub-structs owned by [`SessionPlayback`].
//!
//! Grouping detached tails, transaction-rollback scratch mirrors, transport
//! clocks, and committed route state preserves exact inline memory layout and
//! zero-allocation callback guarantees while replacing 49 flat fields on
//! `SessionPlayback` with four named domain owners.

use super::{
    CurrentPendingCut, MidiOccurrenceSuppression, MutableInstrumentTail, PendingSceneFollow,
    PendingSharedChase, PendingSharedLive, PreparedPeriodicSessionTempo, ReleaseEntry,
    SESSION_TAIL_GROUP_CAPACITY, SessionClockAnchor, TrackRoute, device_removal, gain_recording,
    route_transitions, track_fader,
};
use crate::Frame;
use hex_project::{BeatTime, MAX_TRACKS, TrackId};
use std::num::NonZeroU64;

/// Retired track/instrument tail chains and per-slot routing metadata drained
/// across live handoffs and device removals.
pub(super) struct DetachedTailBank {
    pub(super) groups: Vec<Option<hex_lattice::NativeRuntimeChain>>,
    // Immutable original ownership, including effect-only suffixes. Inline
    // slots are charged by size_of::<SessionPlayback>() in actual and paired preflight.
    pub(super) track_ids: [Option<TrackId>; SESSION_TAIL_GROUP_CAPACITY],
    // Only tails admitted against the identical compensated group graph may
    // contribute to that graph's current send and feed edges.
    pub(super) route_sends: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) has_route_sends: bool,
    // A pure foreign suffix admitted with an unchanged grouped clock and graph.
    pub(super) proven_grouped: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) mutable_instruments: Vec<Option<MutableInstrumentTail>>,
    // A routed fade owns just the source. The receiver's active path keeps
    // the single processor chain and routes its own sends as usual.
    pub(super) receiver_power_off_slots: [Option<u16>; MAX_TRACKS],
    pub(super) mixes: Vec<crate::PreparedTrackMix>,
    pub(super) suffix_starts: Vec<usize>,
    pub(super) suffix_matrices: Vec<Option<hex_lattice::StereoMatrix>>,
    pub(super) output_active: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) output_scratch: [bool; SESSION_TAIL_GROUP_CAPACITY],
    // Occupied tail prefix for the current render transaction.
    pub(super) group_limit: usize,
}

/// Preallocated transaction-local scratch mirrors mutated during one render
/// block and committed back to canonical state only after the block succeeds.
pub(super) struct TransactionScratch {
    pub(super) live_gain: gain_recording::LiveGain,
    pub(super) mixer_recording: gain_recording::LiveMixerState,
    pub(super) routes: Vec<TrackRoute>,
    pub(super) track_faders: [track_fader::TrackFader; MAX_TRACKS],
    pub(super) returns: Vec<[Frame; 256]>,
    // Constructor-owned, transaction-local resident source windows.
    pub(super) resident_sources: Vec<[Frame; 256]>,
    pub(super) current_route_cut: Vec<Option<CurrentPendingCut>>,
    pub(super) releases: Vec<ReleaseEntry>,
    pub(super) analytic_continuations: Vec<Option<hex_lattice::analytic::AnalyticContinuation>>,
    pub(super) release_order: u64,
    pub(super) suppressions: Vec<MidiOccurrenceSuppression>,
    pub(super) return_fade: Option<device_removal::ReturnFade>,
}

/// Transport cursors, authored clock epoch, tempo anchor, and interactive onset
/// floors governing Arrangement and Session playback timing.
pub(super) struct TransportClocks {
    /// Frame-coordinate identity for this retained Arrangement render history.
    pub(super) authored_epoch: NonZeroU64,
    pub(super) periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    pub(super) anchor: Option<SessionClockAnchor>,
    /// Reset-and-chase frontier, retained until a successful nonempty render.
    pub(super) interactive_start_frame: Option<u64>,
    /// One interactive start's inclusive Arrangement onset floor. Only the
    /// first loop pass uses it; later authored loop occurrences remain eligible.
    pub(super) interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(super) historical_floor: Option<BeatTime>,
    pub(super) route_historical_floors: [Option<BeatTime>; MAX_TRACKS],
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) arrangement_loop_pass: u64,
    pub(super) playing: bool,
}

/// Committed per-track route ownership, faders, pending chase/follow actions,
/// active releases, MIDI suppressions, and route generation counter.
pub(super) struct RouteState {
    pub(super) routes: Vec<TrackRoute>,
    pub(super) transitions: Box<route_transitions::RouteTransitionLog>,
    pub(super) track_faders: [track_fader::TrackFader; MAX_TRACKS],
    // One exact muted-onset chase, retained until a successful render.
    pub(super) pending_shared_chase: Option<PendingSharedChase>,
    /// Bounded inline next-scene follow action scheduled on the performance clock.
    pub(super) pending_scene_follow: Option<PendingSceneFollow>,
    pub(super) pending_shared_live: Option<PendingSharedLive>,
    pub(super) source_voice_envelopes: [u16; MAX_TRACKS],
    pub(super) releases: Vec<ReleaseEntry>,
    pub(super) release_capacity: usize,
    pub(super) release_order: u64,
    pub(super) suppressions: Vec<MidiOccurrenceSuppression>,
    pub(super) generation: u64,
}
