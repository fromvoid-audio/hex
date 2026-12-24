//! Desktop composition on the existing Session worker. UI receives a Client,
//! never an output, source pair, bank, preparation owner or joining request.
use crate::{
    audio_policy::{AudioPolicy, max_resident_frames},
    native_sources::DomainSources,
};
use hex_audio::{AudioCandidatePreparationToken, AudioCandidateTicket, WorkerPreparedOutput};
use hex_editor_backend::{EditorAudio, EditorAudioEvent, EditorBackend, EditorPublicationState};
use hex_engine::AudioSourceContext;
use hex_session::{
    DocumentAudioMode,
    service::{CanonicalAudioSourceSnapshot, Service, WorkerAudioSink},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Acquire},
    mpsc::{self, SyncSender},
};

mod document_output;
mod event_coalescer;
mod output_lifecycle;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) mod plugins;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use plugins::plugin_control_record_bytes;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
#[path = "plugins_unavailable.rs"]
pub(crate) mod plugins;
mod resident;
mod resident_files;
mod route_follow;
mod sampler;
mod section_edit;
mod sink_lifecycle;
mod sink_plugins;
mod sink_resident;
#[cfg(all(test, feature = "allocation-probe"))]
mod test_hooks;
mod verified_clip_move;
mod verified_gain;
mod verified_graph_edit;
mod verified_streaming;
mod worker_sink;
use event_coalescer::EventCoalescer;
use output_lifecycle::{
    OutputLifecycle, STARTUP_OPEN_DEADLINE, STARTUP_OPEN_TIMEOUT, lifecycle_failure_error,
    rate_checked,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use sink_plugins::StoppedForeignHistory;
#[cfg(all(test, feature = "allocation-probe"))]
pub(crate) mod tests;
#[cfg(all(test, feature = "allocation-probe"))]
use crate::audio_policy::RUNTIME_CELLS;
#[cfg(all(test, feature = "allocation-probe"))]
use hex_audio::AudioCandidateDomainToken;
#[cfg(all(test, feature = "allocation-probe"))]
use hex_session::AudioSourceBinding;
#[cfg(all(test, feature = "allocation-probe"))]
use test_hooks::{TestHooks, VerifiedPageHold};
use verified_gain::VerifiedKey;
pub(crate) use verified_streaming::Submitted;
use verified_streaming::{Domain, VerifiedStreamingHost};

pub(crate) struct NativeAudioSink {
    audio_diagnostics: hex_audio::audio_diagnostics::AudioDiagnosticsFlags,
    diagnostics_log: Option<hex_diagnostics::DiagnosticsHandle>,
    pub(crate) plugins: plugins::Plugins,
    request_cancellation: Option<hex_session::service::RequestCancellation>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    stopped_foreign_history: Option<StoppedForeignHistory>,
    pub(crate) policy: Result<AudioPolicy, String>,
    resident: resident::Resident,
    // Selected before initialization; applies to every resident graph, including an empty project.
    // Production resident publication stays on the canonical worker; VerifiedStreaming
    // continues to use its separate verified constructor/driver.
    worker_owned_resident_graphs: bool,
    pub(crate) events: EventCoalescer,
    pub(crate) lifecycle: OutputLifecycle,
    pub(crate) verified: VerifiedStreamingHost,
    pub(crate) desired: Option<Arc<CanonicalAudioSourceSnapshot>>,
    output: Option<WorkerPreparedOutput>,
    last_context: Option<AudioSourceContext>,
    blocked: Option<AudioSourceContext>,
    sampler: Option<sampler::Sampler>,
    sampler_parameter: Option<sampler::EditPending>,
    section_edit: Option<section_edit::Pending>,
    /// Stopped edit taken with no output: no callback renders or moves the
    /// cursor, so control state is the position witness (#3917).
    offline_section_edit: Option<hex_session::service::ArrangementEditPosition>,
    ordinary_pcm_frames: u64,
    sampler_budget_wait: Option<hex_session::service::NativeSamplerRetryFacts>,
    output_hold: hex_session::service::NativeSamplerReservationHold,
    retired_sampler_hold: hex_session::service::NativeSamplerReservationHold,
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) hooks: TestHooks,
}

impl NativeAudioSink {
    pub(crate) fn new(events: SyncSender<EditorAudioEvent>) -> Self {
        Self {
            audio_diagnostics: Default::default(),
            diagnostics_log: None,
            plugins: plugins::Plugins::default(),
            request_cancellation: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            stopped_foreign_history: None,
            policy: AudioPolicy::new(),
            resident: resident::Resident::default(),
            worker_owned_resident_graphs: true,
            events: EventCoalescer::new(events),
            lifecycle: OutputLifecycle::new(),
            verified: VerifiedStreamingHost::default(),
            desired: None,
            output: None,
            last_context: None,
            blocked: None,
            sampler: None,
            sampler_parameter: None,
            section_edit: None,
            offline_section_edit: None,
            ordinary_pcm_frames: 0,
            sampler_budget_wait: None,
            output_hold: Default::default(),
            retired_sampler_hold: Default::default(),
            #[cfg(all(test, feature = "allocation-probe"))]
            hooks: TestHooks::default(),
        }
    }
}

/// Startup failure produced while initializing the native audio backend.
#[derive(Debug, PartialEq, Eq)]
pub enum BackendStartupError {
    /// Static audio/source reservations were refused.
    AudioPolicy(String),
    /// The untitled recovery location could not be resolved.
    RecoveryLocation(String),
    /// The canonical session service could not be constructed.
    Session(String),
}

/// Builds the editor backend, tagging each fallible step with its startup stage.
pub fn backend(
    flags: hex_audio::audio_diagnostics::AudioDiagnosticsFlags,
    log: Option<hex_diagnostics::DiagnosticsHandle>,
) -> Result<EditorBackend, BackendStartupError> {
    let source_reservation = AudioPolicy::source_reservation();
    let resident_native = AudioPolicy::new()
        .map_err(BackendStartupError::AudioPolicy)?
        .resident_native;
    let (events, audio_events) = mpsc::sync_channel(4);
    // This instance's own untitled slot, held for the service's lifetime so a
    // concurrently running hex never checkpoints into it (Pulse #3948).
    let recovery = hex_session::service::claim_untitled_recovery_slot()
        .map_err(BackendStartupError::RecoveryLocation)?;
    let mut sink = NativeAudioSink::new(events);
    sink.audio_diagnostics = flags;
    sink.diagnostics_log = log.clone();
    sink.plugins.set_diagnostics(log);
    let service = Service::with_audio_sink_and_claimed_recovery(
        32,
        max_resident_frames(),
        recovery,
        Box::new(sink),
        resident_native,
    )
    .map_err(|e| BackendStartupError::Session(e.to_string()))?;
    Ok(EditorBackend {
        service,
        audio_events,
        source_reservation,
    })
}
