//! Headless, bounded mixed-route playback over one prepared revision.
//!
//! Each track has one Arrangement, Session or Silence owner. Arrangement position and the
//! monotonic performance clock are distinct frame domains; route transitions use canonical
//! prepared musical timing. An exhausted Session one-shot keeps its route until an explicit
//! change. Compatible handoffs inherit actual runtime history; cut voices retain their original
//! sampler, suffix/mix and bounded tail owner. Tail banks are preallocated, and ownership moves
//! only after complete preflight; retired runtime/context destruction belongs on control. The
//! private loaded-sampler constructor retains its narrower transport/source class and must not be
//! treated as ordinary mixed-instrument publication.
use crate::prepared_tempo::{
    AnchoredSessionTempoView, PreparedPeriodicSessionTempo, SessionBaseTimingView,
    SessionClockAnchor, SessionTimingView,
};
use crate::{
    Frame, PreparedRevision,
    midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
    midi_template::{
        MidiOccurrenceSuppression, MidiReleaseVoice, MidiSpanBuffer, SessionMidiOrigin,
    },
    mutable_instrument::{
        MutableInstrumentTail, MutableInstrumentTrackRuntime, MutableOnsetBuffer,
    },
};
use hex_project::{BeatTime, ClipId, MAX_TRACKS, NoteId, SceneId, TrackId};
use std::{fmt, num::NonZeroU64, sync::Arc};

mod audition;
mod candidate_inspection;
mod construction;
mod error;
mod handoff_api;
pub use error::SessionPlaybackError;
mod browser_audition;
mod candidate_storage;
mod device_move;
mod device_reorder;
mod foreign_arrangement;
mod hosted_instrument_move;
mod hosted_track_effect_move;
mod instrument_move;
mod instrument_removal;
mod main_pass_delay;
mod midi_capture;
mod mutable_checkpoint;
mod render_work;
pub mod route_transitions;
#[cfg(test)]
mod scene_follow_tests;
mod track_fader;
mod track_route;
mod transport_loop_admission;
pub use mutable_checkpoint::{
    MAX_MUTABLE_RUNTIME_CHECKPOINT_STORE_BYTES, MAX_MUTABLE_RUNTIME_CHECKPOINTS,
    MutableRuntimeCheckpointError, MutableRuntimeCheckpointStore,
};

pub use crate::launch_quantization::LaunchQuantization;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPlaybackCommand {
    Play,
    Pause,
    Stop,
    /// Absolute first-pass cursor. At/after the loop end, retain the canonical
    /// linear tempo/source law instead of normalizing backwards into the loop.
    Seek(u64),
    /// Launch with the default initial-gate admission (NoteChase::On).
    LaunchClip {
        clip: ClipId,
        quantization: LaunchQuantization,
    },
    /// Capture an initial-gate choice for this launch, including queued cuts.
    /// Genuine boundary onsets and later source repeats remain eligible.
    LaunchClipWithNoteChase {
        clip: ClipId,
        quantization: LaunchQuantization,
        note_chase: crate::NoteChase,
    },
    /// Immediately cue an already active Session MIDI source without seeking
    /// either transport clock or changing the saved source/play-start markers.
    CueMidiClip {
        track: TrackId,
        clip: ClipId,
        source_beat: BeatTime,
        expected_route_generation: u64,
    },
    /// Launch every cell with the default initial-gate admission.
    LaunchScene {
        scene: SceneId,
        quantization: LaunchQuantization,
    },
    /// One captured choice applies to the scene's MIDI route incarnations;
    /// audio cells retain their existing transport and fade behavior.
    LaunchSceneWithNoteChase {
        scene: SceneId,
        quantization: LaunchQuantization,
        note_chase: crate::NoteChase,
    },
    StopTrack {
        track: TrackId,
        quantization: LaunchQuantization,
    },
    StopAllClips {
        quantization: LaunchQuantization,
    },
    BackToArrangement {
        quantization: LaunchQuantization,
    },
    CancelPending {
        track: Option<TrackId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPlaybackOwner {
    Arrangement,
    Session { clip: ClipId },
    Silence,
}

/// The target selected by a pending Session transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRouteTarget {
    Arrangement,
    Session { clip: ClipId },
    Silence,
}

/// The Session Arrangement loop law and its current iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrangementLoopState {
    pub pass: u64,
    /// Active half-open Arrangement frame interval, when looping applies.
    pub active_region: Option<(u64, u64)>,
}

/// One stable-track route as displayed at a Session route snapshot cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionRouteStatus {
    pub track: TrackId,
    pub owner: SessionPlaybackOwner,
    /// Present only for a Session MIDI owner; both coordinates remain global/cued as typed.
    pub active_origin: Option<SessionMidiOrigin>,
    /// Present only for a Session audio owner: the performance frame at which
    /// its source elapsed time is zero (a launch or legacy seed, not a cursor).
    pub audio_launch_frame: Option<u64>,
    pub pending: Option<SessionPendingRouteStatus>,
}

/// Quantized target waiting to take ownership of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPendingRouteStatus {
    pub target: SessionRouteTarget,
    pub performance_frame: u64,
    pub beat: BeatTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteTarget {
    Arrangement,
    Session(ClipId),
    Silence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteOwner {
    Arrangement,
    Session {
        clip: ClipId,
        origin: SessionMidiOrigin,
        note_chase: crate::NoteChase,
    },
    SessionAudio {
        clip: ClipId,
        launch_frame: u64,
    },
    Silence,
}

impl RouteOwner {
    /// Initial-window admission belongs to this route incarnation, never to
    /// mutable preferences or the source origin. Other owners have no such cut.
    fn note_chase(self) -> crate::NoteChase {
        match self {
            Self::Session { note_chase, .. } => note_chase,
            _ => crate::NoteChase::On,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CurrentRouteReservation {
    incarnation: u64,
    survivors: usize,
    note_offs: usize,
    incoming_voices: usize,
    incoming_onsets: usize,
}
#[derive(Clone, Copy, Debug)]
struct CurrentPendingCut {
    current_sampler_cut: bool,
    owner: RouteOwner,
    incarnation: u64,
    frame: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingRoute {
    note_chase: crate::NoteChase,
    frame: u64,
    beat: BeatTime,
    target: RouteTarget,
    scene: Option<hex_project::SceneId>,
    current_reservation: Option<CurrentRouteReservation>,
}

/// Bounded inline next-scene follow trigger scheduled on the performance clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingSceneFollow {
    pub(super) source_scene: SceneId,
    pub(super) next_scene: SceneId,
    pub(super) trigger_frame: u64,
    pub(super) trigger_beat: BeatTime,
    pub(super) note_chase: crate::NoteChase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackRoute {
    id: TrackId,
    owner: RouteOwner,
    pending: Option<PendingRoute>,
    current_incarnation: u64,
    current_first_frame: bool,
    /// Authored occurrence already replaced by a browser audition in this pass.
    retired_browser_start: Option<u64>,
    /// Outgoing Session audio clip still fading; see `audio_release`.
    audio_release: Option<audio_release::AudioRouteRelease>,
}

#[derive(Clone, Copy)]
struct TransitionMoment {
    midi_fanout: [u64; MAX_TRACKS.div_ceil(64)],
    target_frame: u64,
    target_beat: BeatTime,
    immediate: bool,
    source_frame: u64,
    performance_frame: u64,
}

/// Actual source/output custody recorded at analytic release birth. TrackId on
/// ReleaseEntry remains the contributor/note identity. A current source may
/// reroute its summed releases through a new receiver; detached releases retain
/// the captured receiver suffix group and never infer origin from track binding.
#[derive(Clone, Copy, Debug)]
struct ReleaseSourceOrigin {
    source: hex_project::SourceId,
    receiver: TrackId,
    follows_current_configuration: bool,
}
impl ReleaseSourceOrigin {
    fn capture(revision: &PreparedRevision, contributor: usize) -> Option<Self> {
        let routing = revision.source_routing();
        Some(Self {
            source: routing.source(contributor)?,
            receiver: revision
                .arrangement()
                .tracks()
                .get(routing.receiver_index(contributor)?)?
                .canonical_track_id()?,
            follows_current_configuration: true,
        })
    }
}

/// The timeline which created a retained MIDI voice. This remains fixed even
/// when its track is later routed to the other view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReleaseTimeline {
    Arrangement,
    Session,
}

#[derive(Clone, Copy, Debug)]
struct ReleaseEntry {
    source_origin: Option<ReleaseSourceOrigin>,
    timeline: ReleaseTimeline,
    // Only paused monitoring advances this offset. Keeping it on Play avoids
    // rebasing an old onset into an unrepresentable negative musical frame.
    monitor_offset: u64,
    location: ReleaseLocation,
    track_id: TrackId,
    order: u64,
    mix: crate::PreparedTrackMix,
    continuation: Option<SessionContinuation>,
    inline_tuning_owned: bool,
    clip_gain: f64,
    voice: MidiReleaseVoice,
}

impl ReleaseEntry {
    fn end_frame(&self) -> u64 {
        self.voice.end_frame().saturating_sub(self.monitor_offset)
    }
    fn sample_frame(&self, musical: u64) -> Result<u64, SessionPlaybackError> {
        musical
            .checked_add(self.monitor_offset)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContinuationKey {
    clip: ClipId,
    note: NoteId,
    iteration: u64,
}

#[derive(Clone, Copy, Debug)]
struct SessionContinuation {
    key: ContinuationKey,
    onset_beat: BeatTime,
    gate_end_beat: BeatTime,
    pitch: u8,
    channel: u8,
    velocity: u8,
}

/// Shared conservative owning-location count for fresh closed constructors.
/// Playback contributes five outer locations and Session three singleton roots.
pub(crate) fn candidate_group_reservation(
    tracks: usize,
    returns: usize,
) -> Result<usize, crate::AudioStorageError> {
    tracks
        .checked_mul(2)
        .and_then(|n| n.checked_add(returns))
        .and_then(|n| n.checked_add(SESSION_TAIL_GROUP_CAPACITY.checked_mul(2)?))
        .and_then(|n| n.checked_add(return_effect_tails::RETURN_EFFECT_TAIL_CAPACITY))
        .and_then(|n| n.checked_add(crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS))
        .and_then(|n| n.checked_add(8))
        .ok_or(crate::AudioStorageError::Overflow)
}

const SESSION_RELEASE_CAPACITY: usize = MAX_TRACKS * MAX_SIMULTANEOUS_VOICES_PER_TRACK;
const SESSION_TAIL_GROUP_CAPACITY: usize = hex_lattice::MAX_STATEFUL_PROCESSORS;
const MAX_RETAINED_SUFFIX_ENTRIES: usize = 4_096;

/// Control-owned source conversion ceiling, separate from general WAV export.
pub const MAX_FINITE_BOUNCE_FRAMES: u64 = hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderConstruction {
    Interactive,
    /// The resident keeps every instrument runtime and lends its source
    /// slots for a paused render. This constructor owns downstream DSP only.
    BorrowedPauseSources,
    LinearExport,
    LinearForeignExport,
    FiniteBounce,
    FiniteForeignBounce,
}
/// Finite serial-effect drain admission horizon. Ten minutes admits useful
/// chains of long-decay rooms without weakening processor-count or byte bounds.
/// It is a reclamation deadline, not additional per-block work or a transport
/// delay; quiescence permits earlier release and Stop clears retained histories.
pub(crate) const MAX_FINITE_EFFECT_TAIL_SECONDS: u64 = 600;

/// Bounded result for targets canceled because their stable track or clip was
/// removed by the candidate revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionHandoffReport {
    cancelled_pending: [Option<TrackId>; MAX_TRACKS],
    cancelled_pending_len: usize,
    running_audio_restart: bool,
}

impl SessionHandoffReport {
    pub fn cancelled_pending_tracks(&self) -> &[Option<TrackId>] {
        &self.cancelled_pending[..self.cancelled_pending_len]
    }

    /// Whether this plan resets or relocates audio while the predecessor plays.
    /// A preview observes one predecessor and does not authorize a later commit.
    pub fn running_audio_restart(&self) -> bool {
        self.running_audio_restart
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static CURRENT_SAMPLER_RUNTIME_TEST_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES) };
}

/// Independent, headless mixed Arrangement/Session render kernel.
///
/// Routes and release storage are allocated at construction. Rendering uses
/// copied route state and commits clocks/routes/releases only after the entire
/// requested block succeeds. The existing native `Playback` remains unchanged.
#[derive(Clone, Copy)]
struct PendingSharedChase {
    signature: crate::mutable_instrument::MutableOccurrenceSignature,
    frame: u64,
}
#[derive(Clone, Copy)]
struct PendingSharedLive {
    input: crate::mutable_instrument::LiveInputId,
    token: u64,
    frame: u64,
}

pub(in crate::session_playback) struct RouteBlockScratch {
    pub(in crate::session_playback) audio: [Frame; 256],
    pub(in crate::session_playback) generator: [Frame; 256],
    pub(in crate::session_playback) key: [Frame; 256],
    pub(in crate::session_playback) send: [Frame; 256],
}

impl RouteBlockScratch {
    #[inline]
    pub(in crate::session_playback) fn zeroed() -> Self {
        Self {
            audio: [[0.0; 2]; 256],
            generator: [[0.0; 2]; 256],
            key: [[0.0; 2]; 256],
            send: [[0.0; 2]; 256],
        }
    }
}

/// Preallocated per-block render scratch owned by [`SessionPlayback`] and
/// moved out during `render_playing`, eliminating ~37 KiB of per-block stack
/// zeroing with zero callback allocations.
pub(in crate::session_playback) struct RenderScratch {
    pub(in crate::session_playback) stamps: [Option<crate::compensation::TransportStamp>; 256],
    pub(in crate::session_playback) aligned_main: [Frame; 256],
    pub(in crate::session_playback) arr_beats: [BeatTime; 256],
    pub(in crate::session_playback) perf_beats: [BeatTime; 256],
    pub(in crate::session_playback) route: RouteBlockScratch,
}

impl RenderScratch {
    pub(in crate::session_playback) fn zeroed() -> Self {
        Self {
            stamps: [None; 256],
            aligned_main: [[0.0; 2]; 256],
            arr_beats: [BeatTime::ZERO; 256],
            perf_beats: [BeatTime::ZERO; 256],
            route: RouteBlockScratch::zeroed(),
        }
    }
}

pub struct SessionPlayback {
    pub(crate) live_expression: Option<Arc<crate::live_expression::LiveExpressionInput>>,
    pub(crate) computer_keyboard: Option<Box<crate::computer_keyboard::ComputerKeyboardRuntime>>,
    pub(crate) paused_source_monitor: Option<Box<PausedTrackMonitor>>,
    pub(crate) defer_paused_source_monitor: bool,
    pub(crate) current_sampler_keyboard_epoch: u64,
    pub(crate) current_sampler_keyboard_revoked: u64,
    // Nontransferable constructor-owned pairs; no UI input/source owners.
    pub(crate) current_sampler_keyboards:
        Vec<Box<crate::computer_keyboard::ComputerKeyboardRuntime>>,
    capture_runtime: u64,
    capture_epoch: u64,
    /// Frame-coordinate identity for this retained Arrangement render history.
    authored_clock_epoch: NonZeroU64,
    gain_recording_override: Option<f32>,
    live_gain: gain_recording::LiveGain,
    live_gain_scratch: gain_recording::LiveGain,
    mixer_recording: gain_recording::LiveMixerState,
    mixer_recording_scratch: gain_recording::LiveMixerState,
    // Optional control allocation; the callback mutates Copy contents only.
    native_parameter_state: Option<Box<native_parameter_input::State>>,
    live_native_input: native_parameter_input::InlineTransient,
    compensation: Option<crate::signal_graph::SignalRuntime>,
    device_metering: bool,
    render_work: render_work::Sampler,
    revision: Arc<PreparedRevision>,
    /// Graph-local section audition; expires when the source graph is replaced.
    pub(crate) transient_loop: Option<hex_project::LoopRegion>,
    browser_audition: browser_audition::BrowserAudition,
    pub(crate) midi_admission: Option<crate::session_inventory::PreparedSessionMidiAdmission>,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    anchor: Option<SessionClockAnchor>,
    /// Reset-and-chase frontier, retained until a successful nonempty render.
    interactive_start_frame: Option<u64>,
    /// One interactive start's inclusive Arrangement onset floor. Only the
    /// first loop pass uses it; later authored loop occurrences remain eligible.
    interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    // One exact muted-onset chase, retained until a successful render.
    pending_shared_chase: Option<PendingSharedChase>,
    /// Bounded inline next-scene follow action scheduled on the performance clock.
    pending_scene_follow: Option<PendingSceneFollow>,
    pending_shared_live: Option<PendingSharedLive>,
    historical_floor: Option<BeatTime>,
    route_historical_floors: [Option<BeatTime>; MAX_TRACKS],
    source_voice_envelopes: [u16; MAX_TRACKS],
    /// Per-voice streamed page-miss fades, lent to the page view for each
    /// render; see `crate::stream_miss_fade` for ownership and resets.
    stream_miss_fades: crate::StreamMissFades,
    routes: Vec<TrackRoute>,
    route_scratch: Vec<TrackRoute>,
    route_transitions: Box<route_transitions::RouteTransitionLog>,
    track_faders: [track_fader::TrackFader; MAX_TRACKS],
    track_fader_scratch: [track_fader::TrackFader; MAX_TRACKS],
    source_effects: crate::source_effect_stage::SourceEffectStages,
    device_chains: Vec<hex_lattice::NativeRuntimeChain>,
    return_chains: Vec<hex_lattice::NativeRuntimeChain>,
    main_chain: hex_lattice::NativeRuntimeChain,
    return_scratch: Vec<[Frame; 256]>,
    // Constructor-owned, transaction-local resident source windows.
    resident_source_scratch: Vec<[Frame; 256]>,
    /// Preallocated per-block render scratch moved out during `render_playing`
    /// and restored on every return path (zero per-block stack zeroing or
    /// callback allocations).
    render_scratch: Option<Box<RenderScratch>>,
    grouped_tail_scratch: Vec<[Frame; 256]>,
    meter_cells: Vec<meter_capture::Cell>,
    return_effect_tails: ReturnEffectTailBank,
    mutable_instruments: Vec<Option<MutableInstrumentTrackRuntime>>,
    foreign_arrangement: foreign_arrangement::ForeignArrangement,
    mutable_onsets: MutableOnsetBuffer,
    mutable_events: Vec<hex_lattice::NativeInstrumentEvent>,
    current_route_cut_scratch: Vec<Option<CurrentPendingCut>>,
    tail_groups: Vec<Option<hex_lattice::NativeRuntimeChain>>,
    // Immutable original ownership, including effect-only suffixes. Inline
    // slots are charged by size_of::<Self>() in actual and paired preflight.
    tail_track_ids: [Option<TrackId>; SESSION_TAIL_GROUP_CAPACITY],
    // Only tails admitted against the identical compensated group graph may
    // contribute to that graph's current send and feed edges.
    tail_route_sends: [bool; SESSION_TAIL_GROUP_CAPACITY],
    has_tail_route_sends: bool,
    // A pure foreign suffix admitted with an unchanged grouped clock and graph.
    tail_proven_grouped: [bool; SESSION_TAIL_GROUP_CAPACITY],
    tail_mutable_instruments: Vec<Option<MutableInstrumentTail>>,
    // A routed fade owns just the source. The receiver's active path keeps
    // the single processor chain and routes its own sends as usual.
    receiver_power_off_slots: [Option<u16>; MAX_TRACKS],
    tail_mixes: Vec<crate::PreparedTrackMix>,
    tail_suffix_starts: Vec<usize>,
    tail_suffix_matrices: Vec<Option<hex_lattice::StereoMatrix>>,
    tail_output_active: [bool; SESSION_TAIL_GROUP_CAPACITY],
    tail_output_scratch: [bool; SESSION_TAIL_GROUP_CAPACITY],
    // Occupied tail prefix for the current render transaction.
    detached_tail_group_limit: usize,
    releases: Vec<ReleaseEntry>,
    release_scratch: Vec<ReleaseEntry>,
    retained_contexts: Vec<Option<Arc<crate::shared_analytic::SharedContextOwner>>>,
    context_lease_plan: Vec<crate::shared_analytic::ContextLeasePlan>,
    // Fixed MAX_TRACKS slots, allocated on control and indexed by immutable
    // revision context. Actual capacities are charged in preroll accounting.
    analytic_continuations: Vec<Option<hex_lattice::AnalyticContinuation>>,
    analytic_continuation_scratch: Vec<Option<hex_lattice::AnalyticContinuation>>,
    release_capacity: usize,
    release_order: u64,
    release_order_scratch: u64,
    suppressions: Vec<MidiOccurrenceSuppression>,
    suppression_scratch: Vec<MidiOccurrenceSuppression>,
    // Keep the fixed large span payload out of by-value constructor temporaries.
    // Its stable Box is allocated on control and retired with this runtime.
    spans: Box<MidiSpanBuffer>,
    // Preallocated on control to keep live callback handoff planning/commit off
    // CoreAudio's 512 KB IOThread stack without allocating during publication.
    handoff_scratch: Option<Box<handoff::HandoffScratch>>,
    analytic_import: analytic_import::ImportPlan,
    performance_frame: u64,
    arrangement_frame: u64,
    arrangement_loop_pass: u64,
    playing: bool,
    // Pause/live activation admits source/FX draining. That intent survives
    // handoffs, input removal and later Pause even after receiver removal;
    // Stop/seek/preroll reset it. A stopped seek keeps authored history frozen
    // until Play or live activation. False therefore permits Main-tail-only
    // draining without ticking a fresh replacement processor's input clock.
    monitor_source_releases: bool,
    // Present only for the independently prepared PCM monitor. A validated
    // rendered block keeps its private processor and delay history live.
    stopped_input: Option<StoppedInputHistory>,
    linear_arrangement_export: bool,
    current_sampler_console: bool,
    route_state_generation: u64,
    candidate_admission_open: bool,
    pub(crate) require_continuous_insert: bool,
    pub(crate) hosted_move: Option<crate::playback::HostedMoveRequest>,
    pub(crate) foreign_continuation: Option<Box<crate::playback::StoredForeignContinuation>>,
    // Control-side request that the live handoff restart at the cursor rather
    // than carry voices or detached tails the candidate already represents.
    live_restart: bool,
    native_removal: Option<device_removal::PendingNativeRemoval>,
    main_pass_delay: Option<hex_lattice::MainPassDelay>,
    return_fade: Option<device_removal::ReturnFade>,
    return_fade_scratch: Option<device_removal::ReturnFade>,
}

impl fmt::Debug for SessionPlayback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionPlayback")
            .field("track_count", &self.routes.len())
            .field("release_count", &self.releases.len())
            .field("release_capacity", &self.release_capacity)
            .field("performance_frame", &self.performance_frame)
            .field("arrangement_frame", &self.arrangement_frame)
            .field("playing", &self.playing)
            .field("linear_arrangement_export", &self.linear_arrangement_export)
            .field("route_state_generation", &self.route_state_generation)
            .field("candidate_admission_open", &self.candidate_admission_open)
            .finish()
    }
}

fn effective_midi_route(
    revision: &PreparedRevision,
    routes: &[TrackRoute],
    index: usize,
) -> Result<TrackRoute, SessionPlaybackError> {
    let mut route = *routes
        .get(index)
        .ok_or(SessionPlaybackError::UnknownTrack)?;
    let track = revision
        .arrangement()
        .tracks()
        .get(index)
        .ok_or(SessionPlaybackError::UnknownTrack)?;
    if let Some(source) = track.midi_source_index {
        let source = routes
            .get(source)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        route.owner = source.owner;
        route.pending = source.pending;
    }
    Ok(route)
}

impl SessionPlayback {
    /// Pending deterministic next-scene follow trigger `(source_scene, next_scene, trigger_frame)`, if armed.
    pub fn pending_scene_follow(&self) -> Option<(SceneId, SceneId, u64)> {
        self.pending_scene_follow
            .map(|follow| (follow.source_scene, follow.next_scene, follow.trigger_frame))
    }

    /// Admit one bounded native MIDI processor before `track`'s mutable
    /// instrument on control before playback begins or is handed off.
    ///
    /// Construction, limit validation, and output scratch preallocation occur
    /// exclusively here on the control side. Callback rendering transforms the
    /// existing route event batch without a second scheduler or any callback
    /// allocation, lock, I/O, or final drop.
    pub fn install_track_midi_processor_on_control(
        &mut self,
        track: TrackId,
        identity: NonZeroU64,
        prepared: &dyn hex_lattice::PreparedNativeMidiProcessor,
    ) -> Result<(), SessionPlaybackError> {
        if self.playing || self.performance_frame != 0 {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let index = self
            .routes
            .iter()
            .position(|route| route.id == track)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let runtime = self
            .mutable_instruments
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?;
        let stage = runtime.prepare_midi_processor(identity, prepared)?;
        let storage = self
            .accounted_runtime_storage_bytes()
            .and_then(|total| total.checked_sub(runtime.midi_processor_storage_bytes()?))
            .and_then(|total| total.checked_add(stage.storage_bytes()?));
        if storage.is_none_or(|bytes| bytes > MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES) {
            return Err(SessionPlaybackError::MutableInstrumentRuntime);
        }
        // The revision already owns charges for effects and instruments. Add the
        // installed MIDI pairs, substituting the incoming pair at its track.
        let (count, bytes) = self
            .mutable_instruments
            .iter()
            .enumerate()
            .filter(|(slot, _)| *slot != index)
            .filter_map(|(_, runtime)| runtime.as_ref()?.midi_processor_declared_bytes())
            .try_fold(
                (1_usize, stage.declared_pair_bytes()),
                |(count, bytes), pair| Some((count.checked_add(1)?, bytes.checked_add(pair)?)),
            )
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        crate::mutable_instrument::validate_prepared_graph_with_midi_processors(
            self.revision.arrangement(),
            self.revision.session(),
            count,
            bytes,
        )?;
        self.mutable_instruments
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?
            .install_prepared_midi_processor(stage);
        Ok(())
    }

    /// Compute the exact sample-accurate next-scene follow trigger from `launch_beat`
    /// using the prepared meter and tempo clocks (zero heap allocations).
    pub(super) fn plan_scene_follow(
        &self,
        scene: SceneId,
        launch_beat: BeatTime,
        note_chase: crate::NoteChase,
    ) -> Option<PendingSceneFollow> {
        let hex_project::SceneFollowAction::NextScene { after_bars } =
            self.revision.session().scene_follow_action(scene)?
        else {
            return None;
        };
        if after_bars == 0 {
            return None;
        }
        let next_scene = self.revision.session().next_scene_after(scene)?;
        let meter = self.revision.session().meter_map();
        let start_pos = meter.position(launch_beat).ok()?;
        let offset_in_bar = launch_beat
            .raw()
            .saturating_sub(start_pos.bar_start().raw());
        let mut target_bar_start = start_pos.bar_start();
        for _ in 0..after_bars {
            target_bar_start = meter.position(target_bar_start).ok()?.bar_end()?;
        }
        let target_pos = meter.position(target_bar_start).ok()?;
        let target_beat = if offset_in_bar == 0 {
            target_bar_start
        } else {
            let max_end = target_pos
                .bar_end()
                .map_or(u64::MAX, BeatTime::raw)
                .saturating_sub(1);
            BeatTime::from_raw(
                target_bar_start
                    .raw()
                    .saturating_add(offset_in_bar)
                    .min(max_end),
            )
        };
        let trigger_frame =
            crate::MidiTiming::beat_to_frame(&self.timing_view(), target_beat).ok()?;
        Some(PendingSceneFollow {
            source_scene: scene,
            next_scene,
            trigger_frame,
            trigger_beat: target_beat,
            note_chase,
        })
    }

    /// Structural work admitted for the actual runtime's Session MIDI templates.
    /// This is a guard envelope, not a measured physical CPU budget.
    pub fn session_work_envelope(&self) -> crate::SessionWorkEnvelope {
        crate::session_inventory::EffectiveSessionMidi::new(
            self.revision.session(),
            self.midi_admission.as_ref(),
        )
        .work()
    }

    pub(crate) fn periodic_tempo(&self) -> Option<PreparedPeriodicSessionTempo> {
        self.periodic_tempo_at(self.arrangement_frame)
    }

    fn periodic_tempo_at(&self, frame: u64) -> Option<PreparedPeriodicSessionTempo> {
        self.active_loop_region_at(frame).and(self.periodic_tempo)
    }

    pub fn performance_frame(&self) -> u64 {
        self.performance_frame
    }

    /// Configured loop law for capability/admission checks. Rendering and demand
    /// use `active_loop_region` to respect absolute cursors after the loop.
    /// A transient section loop never changes the immutable saved revision.
    pub(crate) fn loop_region(&self) -> Option<hex_project::LoopRegion> {
        if self.linear_arrangement_export {
            None
        } else {
            self.transient_loop
                .or_else(|| self.revision.arrangement().loop_region())
                .filter(|region| region.enabled())
        }
    }

    /// The saved/audition loop participates only while the cursor is before
    /// its end, on every pass. An absolute seek at or after the end begins a
    /// linear pass; a cursor before the start plays into the loop and wraps.
    /// A loop edited behind a cursor that already wrapped likewise lets
    /// playback continue linearly instead of jumping into the new region.
    /// Arrangement audio fades out immediately before a wrap, while the loop
    /// start keeps its authored level. Clip fades and transport action fades
    /// retain their independent contracts.
    /// This query does not change loop settings or introduce transport state.
    pub(crate) fn active_loop_region(&self) -> Option<hex_project::LoopRegion> {
        self.active_loop_region_at(self.arrangement_frame)
    }

    fn active_loop_region_at(&self, frame: u64) -> Option<hex_project::LoopRegion> {
        self.loop_region().filter(|region| frame < region.end())
    }

    /// Exact immutable graph retained by this runtime.
    pub fn prepared_revision(&self) -> &Arc<PreparedRevision> {
        &self.revision
    }

    pub(crate) const fn is_linear_arrangement_export(&self) -> bool {
        self.linear_arrangement_export
    }

    pub fn arrangement_frame(&self) -> u64 {
        self.arrangement_frame
    }

    /// Current pass and active loop law at the Arrangement cursor. The pass
    /// distinguishes loop wraps but can reset on a seek; this is not a fence.
    pub fn arrangement_loop_state(&self) -> ArrangementLoopState {
        ArrangementLoopState {
            pass: self.arrangement_loop_pass,
            active_region: self.active_loop_region().map(|r| (r.start(), r.end())),
        }
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Freeze or restore the clock at a silent publication boundary. Preserve
    /// route, voice and processor history for handoff or resumption.
    pub(crate) fn set_playing_at_device_insert_cut(&mut self, playing: bool) {
        self.playing = playing;
    }

    pub(crate) fn retired_foreign_instrument(
        &self,
    ) -> Option<hex_lattice_contract::ForeignProcessorBinding> {
        self.foreign_arrangement.retired_instrument()
    }

    /// Scalar translation used by the effective performance clock. Observers
    /// must correlate it with this runtime's applied revision and route snapshot.
    pub fn clock_anchor(&self) -> Option<SessionClockAnchor> {
        self.anchor
    }

    /// Opaque change stamp for the displayed route state. It wraps on change;
    /// callers compare for equality and must not use it for musical arithmetic.
    pub fn route_state_generation(&self) -> u64 {
        self.route_state_generation
    }

    /// Number of stable-track route entries in project order.
    pub fn route_count(&self) -> usize {
        self.routes.len()
    }

    /// Drain all committed applied Session route transitions in FIFO order
    /// without allocating. Returns `true` if bounded capacity overflowed since
    /// the prior drain.
    pub fn drain_applied_route_transitions(
        &mut self,
        visit: impl FnMut(route_transitions::AppliedSessionRouteTransition),
    ) -> bool {
        self.route_transitions.drain(visit)
    }

    /// Read one route without allocation. `None` means the index is out of range.
    pub fn route_status(&self, index: usize) -> Option<SessionRouteStatus> {
        let route = self.routes.get(index)?;
        let (owner, active_origin, audio_launch_frame) = match route.owner {
            RouteOwner::Arrangement => (SessionPlaybackOwner::Arrangement, None, None),
            RouteOwner::Session { clip, origin, .. } => {
                (SessionPlaybackOwner::Session { clip }, Some(origin), None)
            }
            RouteOwner::SessionAudio { clip, launch_frame } => (
                SessionPlaybackOwner::Session { clip },
                None,
                Some(launch_frame),
            ),
            RouteOwner::Silence => (SessionPlaybackOwner::Silence, None, None),
        };
        let pending = route.pending.map(|pending| SessionPendingRouteStatus {
            target: match pending.target {
                RouteTarget::Arrangement => SessionRouteTarget::Arrangement,
                RouteTarget::Session(clip) => SessionRouteTarget::Session { clip },
                RouteTarget::Silence => SessionRouteTarget::Silence,
            },
            performance_frame: pending.frame,
            beat: pending.beat,
        });
        Some(SessionRouteStatus {
            track: route.id,
            owner,
            active_origin,
            audio_launch_frame,
            pending,
        })
    }

    pub fn owner(&self, track: TrackId) -> Option<SessionPlaybackOwner> {
        self.routes
            .iter()
            .find(|route| route.id == track)
            .map(|route| match route.owner {
                RouteOwner::Arrangement => SessionPlaybackOwner::Arrangement,
                RouteOwner::Session { clip, .. } => SessionPlaybackOwner::Session { clip },
                RouteOwner::SessionAudio { clip, .. } => SessionPlaybackOwner::Session { clip },
                RouteOwner::Silence => SessionPlaybackOwner::Silence,
            })
    }

    pub(super) fn timing_view(&self) -> SessionTimingView<'_> {
        timing_view_for(self.revision.session(), self.periodic_tempo(), self.anchor)
    }

    fn owner_for_target(
        &self,
        target: RouteTarget,
        beat: BeatTime,
        frame: u64,
        note_chase: crate::NoteChase,
    ) -> Result<RouteOwner, SessionPlaybackError> {
        Ok(match target {
            RouteTarget::Arrangement => RouteOwner::Arrangement,
            RouteTarget::Silence => RouteOwner::Silence,
            RouteTarget::Session(clip) if self.revision.session().audio_clip(clip).is_some() => {
                RouteOwner::SessionAudio {
                    clip,
                    launch_frame: frame,
                }
            }
            RouteTarget::Session(clip)
                if crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip(clip)
                .is_some() =>
            {
                RouteOwner::Session {
                    clip,
                    origin: SessionMidiOrigin::launch(beat),
                    note_chase,
                }
            }
            RouteTarget::Session(_) => return Err(SessionPlaybackError::UnknownClip),
        })
    }
}

pub(super) fn timing_view_for(
    session: &crate::PreparedSessionInventory,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    anchor: Option<SessionClockAnchor>,
) -> SessionTimingView<'_> {
    let base = base_timing_for(session, periodic_tempo);
    anchor.map_or_else(
        || SessionTimingView::from_base(base),
        |anchor| SessionTimingView::Anchored(AnchoredSessionTempoView::new(base, anchor)),
    )
}

pub(super) fn base_timing_for(
    session: &crate::PreparedSessionInventory,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
) -> SessionBaseTimingView<'_> {
    let canonical = session.timing();
    periodic_tempo.map_or(SessionBaseTimingView::Canonical(canonical), |periodic| {
        SessionBaseTimingView::Periodic(periodic.view(canonical))
    })
}

mod audio_release;
mod capture;
mod meter_capture;
mod release_location;
use release_location::ReleaseLocation;
mod analytic_import;
mod clip_gain;
mod commands;
mod current_sampler_routes;
mod device_removal;
pub use device_removal::NativeRemovalProgress;
mod handoff;
pub(crate) use handoff::ClaimedTempoPair;
pub use handoff::PreparedTempoAnchor;
mod harmonic_import;
mod paused_track_monitor;
use paused_track_monitor::StoppedInputHistory;
pub use paused_track_monitor::{
    PausedKeyboardMonitor, PausedMonitorAdmissionError, PausedMonitorForeignBinding,
    PausedMonitorStorageHold, PausedSourceMonitor, PausedTrackMonitor,
};
mod preroll;
mod render;
pub(crate) use render::LiveAudioInputs;
pub use render::LiveTrackAudio;
mod stream_actions;
mod stream_demand;
pub use capture::{
    MAX_OUTPUT_CAPTURE_FRAMES, MAX_OUTPUT_CAPTURES, OutputCapture, OutputCaptureError,
    OutputCaptureId, OutputCapturePlan, ProjectOutputTap, ProjectSignal, ProjectSignalObserver,
};
pub use stream_actions::PreparedStreamAction;
mod return_effect_tails;
pub use preroll::{
    ArrangementPrerollError, MAX_ARRANGEMENT_PREROLL_FRAMES, MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
    PreparedPrerollPages,
};
use return_effect_tails::{ReturnEffectTailBank, ReturnEffectTailPlan};
#[cfg(test)]
mod harmonic_accounting;
#[cfg(test)]
pub(crate) fn test_note_chase_window(oracle: bool) -> hex_project::Project {
    tests::session_note_chase::fixture(oracle)
}

#[cfg(test)]
mod tests;

fn append_release(
    releases: &mut Vec<ReleaseEntry>,
    capacity: usize,
    next_order: &mut u64,
    mut entry: ReleaseEntry,
) -> Result<(), SessionPlaybackError> {
    if releases.len() >= capacity {
        return Err(SessionPlaybackError::ReleaseBankFull);
    }
    let order = *next_order;
    *next_order = next_order
        .checked_add(1)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    entry.order = order;
    releases.push(entry);
    Ok(())
}

mod gain_recording;
pub use gain_recording::MixerRecordingControl;
mod native_parameter_input;
#[cfg(test)]
mod return_feed_tests;

#[cfg(test)]
mod compensation_tests;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod live_track_audio_tests;

#[cfg(test)]
mod routing_tests;

#[cfg(test)]
mod live_expression_tests;

#[cfg(test)]
mod midi_processor_tests;

#[cfg(test)]
mod instrument_rack_tests;

#[cfg(test)]
mod multisample_tests;

#[cfg(test)]
mod wavetable_tests;

#[cfg(test)]
mod drum_rack_tests;
