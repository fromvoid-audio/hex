//! Cohesive inline sub-structs owned by [`SessionPlayback`].
//!
//! Grouping detached tails, transaction-rollback scratch mirrors, transport
//! clocks, and committed route state preserves exact inline memory layout and
//! zero-allocation callback guarantees while replacing 49 flat fields on
//! `SessionPlayback` with four named domain owners.

use super::{
    ArrangementJumpCrossfade, CurrentPendingCut, MidiOccurrenceSuppression, MutableInstrumentTail,
    MutableOnsetBuffer, PausedTrackMonitor, PendingSceneFollow, PendingSharedChase,
    PendingSharedLive, PreparedPeriodicSessionTempo, ReleaseEntry, SESSION_TAIL_GROUP_CAPACITY,
    SessionClockAnchor, StoppedInputHistory, TrackRoute, analytic_import, browser_audition,
    device_removal, gain_recording, handoff, meter_capture, multi_output, native_parameter_input,
    processor_midi, render_work, route_transitions, track_fader,
};
use crate::Frame;
use hex_project::{BeatTime, MAX_TRACKS, TrackId};
use std::num::NonZeroU64;
use std::sync::Arc;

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
    pub(super) pending_scene_follow: Option<PendingSceneFollow>,
    pub(super) recall: super::scene_recall::SceneRecallState,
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
    /// Counts the times playback went back to the start. Varies random follows.
    pub(super) run: u64,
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
    pub(super) recall: super::scene_recall::SceneRecallState,
    pub(super) pending_shared_live: Option<PendingSharedLive>,
    pub(super) source_voice_envelopes: [u16; MAX_TRACKS],
    pub(super) releases: Vec<ReleaseEntry>,
    pub(super) release_capacity: usize,
    pub(super) release_order: u64,
    pub(super) suppressions: Vec<MidiOccurrenceSuppression>,
    pub(super) generation: u64,
}

/// Live expression, computer-keyboard runtime, paused source monitor, and
/// constructor-owned current-sampler keyboard bank.
pub(crate) struct LiveInputState {
    pub(crate) live_expression: Option<Arc<crate::live_expression::LiveExpressionInput>>,
    pub(crate) computer_keyboard:
        Option<Box<crate::live_keyboard_runtime::ComputerKeyboardRuntime>>,
    pub(crate) paused_source_monitor: Option<Box<PausedTrackMonitor>>,
    pub(crate) defer_paused_source_monitor: bool,
    pub(crate) current_sampler_keyboard_epoch: u64,
    pub(crate) current_sampler_keyboard_revoked: u64,
    // Nontransferable constructor-owned pairs; no UI input/source owners.
    pub(crate) current_sampler_keyboards:
        Vec<Box<crate::live_keyboard_runtime::ComputerKeyboardRuntime>>,
}

/// Output capture identity/epoch and live gain/mixer recording state.
pub(super) struct CaptureGainState {
    pub(super) capture_runtime: u64,
    pub(super) capture_epoch: u64,
    pub(super) gain_recording_override: Option<f32>,
    pub(super) live_gain: gain_recording::LiveGain,
    pub(super) mixer_recording: gain_recording::LiveMixerState,
}

/// Live native parameter gesture state and inline transient staging.
pub(super) struct NativeInputState {
    // Optional control allocation; the callback mutates Copy contents only.
    pub(super) native_parameter_state: Option<Box<native_parameter_input::State>>,
    pub(super) live_native_input: native_parameter_input::InlineTransient,
}

/// Device metering enablement, per-block render-work sampler, and meter cells.
pub(super) struct TelemetryState {
    pub(super) device_metering: bool,
    pub(super) render_work: render_work::Sampler,
    pub(super) meter_cells: Vec<meter_capture::Cell>,
}

/// Analytic continuation slots, shared context leases, mutable onset/event
/// staging, and harmonic/analytic import planning.
pub(super) struct AnalyticContinuationState {
    pub(super) mutable_onsets: MutableOnsetBuffer,
    pub(super) mutable_events: Vec<hex_lattice::NativeInstrumentEvent>,
    pub(super) retained_contexts: Vec<Option<Arc<crate::shared_analytic::SharedContextOwner>>>,
    pub(super) context_lease_plan: Vec<crate::shared_analytic::ContextLeasePlan>,
    // Fixed MAX_TRACKS slots, allocated on control and indexed by immutable
    // revision context. Actual capacities are charged in preroll accounting.
    pub(super) analytic_continuations: Vec<Option<hex_lattice::analytic::AnalyticContinuation>>,
    pub(super) analytic_import: analytic_import::ImportPlan,
}

/// Live handoff policy flags, scratch buffer, transient section audition loop,
/// stopped-input monitor history, and hosted-move/continuation metadata.
pub(crate) struct HandoffPolicyState {
    // Preallocated on control to keep live callback handoff planning/commit off
    // CoreAudio's 512 KB IOThread stack without allocating during publication.
    pub(super) handoff_scratch: Option<Box<handoff::HandoffScratch>>,
    /// Graph-local section audition; expires when the source graph is replaced.
    pub(crate) transient_loop: Option<hex_project::LoopRegion>,
    pub(crate) recording_loop_source: Option<crate::playback::RecordingLoopSource>,
    pub(crate) recording_effect_insert: bool,
    // Pause/live activation admits source/FX draining. That intent survives
    // handoffs, input removal and later Pause even after receiver removal;
    // Stop/seek/preroll reset it. A stopped seek keeps authored history frozen
    // until Play or live activation. False therefore permits Main-tail-only
    // draining without ticking a fresh replacement processor's input clock.
    pub(super) monitor_source_releases: bool,
    // A user pause keeps the original downstream processors live through
    // restart. A private note monitor would replace them with fresh effects.
    pub(super) ringing_effects: bool,
    // Present only for the independently prepared PCM monitor. A validated
    // rendered block keeps its private processor and delay history live.
    pub(super) stopped_input: Option<StoppedInputHistory>,
    pub(super) linear_arrangement_export: bool,
    pub(super) current_sampler_console: bool,
    pub(super) candidate_admission_open: bool,
    pub(crate) restart_diagnostic: Option<crate::playback::PlaybackRestart>,
    pub(crate) require_continuous_insert: bool,
    pub(crate) hosted_move: Option<crate::playback::HostedMoveRequest>,
    pub(crate) foreign_continuation: Option<Box<crate::playback::StoredForeignContinuation>>,
    // Control-side request that the live handoff restart at the cursor rather
    // than carry voices or detached tails the candidate already represents.
    pub(super) live_restart: bool,
}

/// Active native device removal, main-pass delay alignment, and return fades.
pub(super) struct DeviceTransitionState {
    pub(super) native_removal: Option<device_removal::PendingNativeRemoval>,
    pub(super) main_pass_delay: Option<hex_lattice::MainPassDelay>,
    pub(super) return_fade: Option<device_removal::ReturnFade>,
    pub(super) jump_crossfade: Option<ArrangementJumpCrossfade>,
}

/// Auxiliary callback routers, browser audition, and stream miss-fade state.
pub(super) struct AuxRoutingState {
    pub(super) processor_midi_router: Option<Box<processor_midi::ProcessorMidiState>>,
    pub(super) multi_output_router: Option<Box<multi_output::MultiOutputState>>,
    pub(super) browser_audition: browser_audition::BrowserAudition,
    /// Per-voice streamed page-miss fades, lent to the page view for each
    /// render; see `crate::stream_miss_fade` for ownership and resets.
    pub(super) stream_miss_fades: crate::StreamMissFades,
}
