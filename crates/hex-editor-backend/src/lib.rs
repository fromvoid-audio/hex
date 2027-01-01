//! # Purpose
//! Narrow GPUI-free desktop-to-editor contract for asynchronous native audio
//! ownership, readiness observations, and publication receipts.
//!
//! # Dependencies
//! Uses `hex-audio` for borrowed prepared-output control/status handles and
//! open errors, `hex-engine` for audio-source context and resource-free
//! playback observations, `hex-session` for service/publication metadata, and
//! `hex-lattice-contract` for foreign processor bindings.
//!
//! # Does not own
//! Does not own GPUI views, native audio devices, audio threads, session
//! workers, or project editing state. Events carried here never transfer
//! publication, source, or stream ownership into UI code.

pub use hex_audio::plugin_worker::EditorShortcut;
use hex_audio::prepared::{Client, Status};
use hex_engine::AudioSourceContext;
use hex_session::{DocumentAudioMode, SourcePlanReservation, service::Service};
use std::sync::{Arc, mpsc::Receiver};

/// Non-owning command/status access for one published native output.
pub struct EditorAudio {
    pub control: Client,
    pub sample_rate: u32,
    pub label: String,
    pub spectrum_error: Option<String>,
    pub mode: DocumentAudioMode,
}

impl EditorAudio {
    /// Borrow status only while this client still owns its endpoint.
    pub fn status(&self) -> Option<&Status> {
        self.control.status()
    }
}

/// Backend pieces composed by the desktop and consumed by the canonical editor.
pub struct EditorBackend {
    pub service: Service,
    pub audio_events: Receiver<EditorAudioEvent>,
    pub source_reservation: SourcePlanReservation,
}

/// Bounded status of an outgoing plugin source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginEditorRetirementIssue {
    NeedsDisposition,
    Failure(&'static str),
    TailLatencyPending,
}

/// Control-side observation of an SDK editor gesture, independent of the
/// coalesced last-touch indicator. A release can arrive without a value.
pub struct PluginEditorInput {
    pub source: hex_audio::prepared::AppliedAudioSource,
    pub binding: hex_lattice_contract::ForeignProcessorBinding,
    pub query: hex_session::service::PluginParameterQuery,
    pub row: hex_session::service::PluginParameterRow,
    pub clock: hex_session::automation_pass::AutomationPassClock,
    pub sequence: u64,
    pub value: Option<hex_session::device_gesture::PluginParameterValue>,
    pub released: bool,
}

/// Readiness and publication observations delivered to the UI.
pub enum EditorAudioEvent {
    /// None signals overflow of the bounded controller observation queue.
    PluginEditorInput(Option<Box<PluginEditorInput>>),
    /// Close only the named old UI endpoint for a preflighted fresh-output
    /// handoff. This is neither native drain proof nor a project edit.
    RelinquishClient {
        old_output_identity: u64,
        target: AudioSourceContext,
    },
    Opened {
        project_generation: u64,
        restart_request: Option<u64>,
        audio: EditorAudio,
    },
    /// No output opened. A `RateMismatch` error is a recoverable paused
    /// state; the UI names both rates and offers retry.
    Unavailable {
        project_generation: u64,
        restart_request: Option<u64>,
        error: hex_audio::OutputOpenError,
    },
    Publication {
        context: AudioSourceContext,
        output_identity: u64,
        state: EditorPublicationState,
    },
    /// Project replacement kept this output for `project_generation`. The UI
    /// keeps the endpoint it held across the replacement when its identity
    /// matches; otherwise it requests a fresh output.
    OutputRebound {
        project_generation: u64,
        output_identity: u64,
    },
    /// Project replacement retires this output for `project_generation`. The
    /// UI closes the endpoint it held across the replacement so the worker can
    /// open a fresh output; the next `Opened`/`Unavailable` follows.
    OutputReleased {
        project_generation: u64,
        old_output_identity: u64,
    },
    /// The default output device or its nominal rate changed after this
    /// output opened. The UI moves to the new route through the same
    /// recovery as restart audio. Sent at most once per output.
    OutputRouteChanged { output_identity: u64 },
    /// The worker closed this output after audio stopped confirming an edit.
    /// The client is dead; restart audio to release it and open another.
    OutputLost { output_identity: u64 },
    /// A pending SDK restart on this exact ordinary installed graph.
    NativeLatencyRestart {
        source: hex_audio::prepared::AppliedAudioSource,
    },
    /// A Hex shortcut from the focused native VST3 editor.
    PluginEditorShortcut {
        project_generation: u64,
        shortcut: EditorShortcut,
    },
    /// Current logical VST3 editor windows on this output and document.
    PluginEditorWindows {
        project_generation: u64,
        output_identity: u64,
        devices: Vec<u64>,
    },
    /// An outgoing editor source needs attention while it is retained.
    PluginEditorRetirementIssue {
        project_generation: u64,
        device: u64,
        issue: PluginEditorRetirementIssue,
    },
    /// Latest native editor touch observed on an exact retained source. This
    /// carries an optional SDK-confirmed Perform value for immediate display.
    /// Controller pages still own metadata and edit authority.
    /// The desktop coalesces per device under UI backpressure, never native
    /// gesture receipts or their processing order.
    PluginParameterTouched {
        source: hex_audio::prepared::AppliedAudioSource,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        device: u64,
        parameter: u32,
        sequence: u64,
        value: Option<hex_session::device_gesture::PluginParameterValue>,
    },
    /// The complete set of vst3 device ids for this document on this output whose endpoint
    /// faulted and now passes audio through (#3977, #13237). Sent when the set or any
    /// failure reason changes; an empty set clears every degraded marker.
    DegradedPlugins {
        project_generation: u64,
        output_identity: u64,
        devices: Vec<u64>,
        reasons: Vec<(u64, String)>,
    },
}

/// UI-safe summary of a worker-owned publication attempt.
#[derive(Debug)]
pub enum EditorPublicationState {
    Preparing,
    Busy,
    Submitted {
        audio_revision: u64,
    },
    /// Verified-source preview correlation, distinct from canonical or resident
    /// publication. Actual application still requires output/revision callback status.
    VerifiedPreviewSubmitted {
        audio_revision: u64,
        identity: hex_session::service::DevicePreviewIdentity,
    },
    /// A temporary gain audition with unchanged Arrangement geometry.
    VerifiedArrangementGainSubmitted {
        audio_revision: u64,
    },
    /// The running canonical source remains usable after a preview refusal.
    VerifiedArrangementGainRefused(String),
    /// A temporary play-start audition with unchanged Arrangement gate.
    VerifiedArrangementPlayStartSubmitted {
        audio_revision: u64,
    },
    /// The running canonical source remains usable after a play-start preview refusal.
    VerifiedArrangementPlayStartRefused(String),
    /// Verified-source held clip-move audition correlation, distinct from canonical
    /// publication. Actual application still requires output/revision callback status.
    VerifiedClipMoveSubmitted {
        audio_revision: u64,
        identity: hex_session::service::ClipMovePreviewIdentity,
    },
    /// The running canonical source remains usable after a clip-move preview refusal.
    VerifiedClipMoveRefused(String),
    /// Exact submission correlation and bounded resource-free observation endpoints. Application
    /// still needs the output/revision callback ACK; no graph or native resource owner crosses.
    ResidentSubmitted {
        audio_revision: u64,
        metadata: Box<hex_session::service::ResidentPublicationMetadata>,
        observation: Arc<hex_engine::PreparedPlaybackObservation>,
    },
    Refused(String),
    Fault(String),
}

#[cfg(test)]
mod tests {
    use super::{EditorPublicationState, PluginEditorRetirementIssue};
    use std::mem::size_of;

    #[test]
    fn publication_state_remains_compact_without_large_variant_suppression() {
        assert!(size_of::<EditorPublicationState>() <= 128);
        assert_eq!(
            PluginEditorRetirementIssue::NeedsDisposition,
            PluginEditorRetirementIssue::NeedsDisposition
        );
    }
}
