//! Resident graph publication metadata, policies, receipts, and refusal types.
use super::super::super::*;
use std::time::Instant;

/// Reported preparation origin, not proof of canonical state or source custody.
/// A canonical candidate may be prepared and applied before its edit commits;
/// unknown also covers preparations whose context was subsequently rebased.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentSourceOrigin {
    Unknown,
    CanonicalCandidate,
    DevicePreview,
    TuningPreview,
    ClipMovePreview,
    ClipStretchPreview,
    ClipPlayStartPreview,
    ClipGainPreview,
    ClipSamplePreview,
    ClipVariationPreview,
}

/// Scalar identity for one worker-private ordinary resident graph. Neither preview correlation
/// nor a requested freshness fence grants source custody or acknowledges callback application.
#[derive(Clone, Copy, Debug)]
pub struct ResidentPublicationMetadata {
    /// Producer-reported origin; this is not an admission or source proof.
    pub source_origin: ResidentSourceOrigin,
    pub context: hex_engine::AudioSourceContext,
    /// Identity of a clip-move preview, not proof of callback application.
    pub clip_preview: Option<ClipMovePreviewIdentity>,
    pub device_preview: Option<DevicePreviewIdentity>,
    pub tuning_preview: Option<TuningPreviewIdentity>,
    pub seek_request: Option<u64>,
    pub stopped_restore: bool,
    pub computer_keyboard_request: Option<u64>,
    pub gain_recording_track: Option<hex_project::TrackId>,
    pub requires_preroll: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentFreshRuntimeFence {
    pub output_identity: u64,
    pub active_audio_revision: u64,
    pub route_generation: u64,
    pub admitted_command_ticket: u64,
    /// Last output-fault epoch observed before the seek was prepared.
    pub output_fault_epoch: u64,
    /// Callback-observed priority Stop generation of the captured audio fence.
    pub consumed_stop_generation: u64,
}
/// Nonowning scalar witness for the actual installed graph's audition loop.
/// No PCM, prepared graph, lease or callback runtime is borrowed or transferred.
/// `source_context == None` describes a cold output at audio revision zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentRuntimeLoop {
    pub output_identity: u64,
    pub audio_revision: u64,
    pub source_context: Option<hex_engine::AudioSourceContext>,
    /// Origin reported for this exact submission, not authority to use its source.
    pub source_origin: ResidentSourceOrigin,
    pub section_loop: Option<hex_project::LoopRegion>,
}
/// Read-only, output-bound observation of the one admitted resident graph.
/// This is not a publication receipt, lease, or permission to mutate a graph.
/// `publication_in_flight` is a snapshot of the publication reservation, not
/// an admission guarantee: other owners and subsequent races can still refuse.
/// Applied or refused revisions can be visible before that reservation clears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPublicationReadiness {
    NoOutput,
    Idle {
        output_identity: u64,
        applied_revision: u64,
        publication_in_flight: bool,
    },
    Pending {
        submission: ResidentRuntimeLoop,
        applied_revision: u64,
        publication_in_flight: bool,
    },
    Applied {
        submission: ResidentRuntimeLoop,
        publication_in_flight: bool,
    },
    Refused {
        submission: ResidentRuntimeLoop,
        applied_revision: u64,
        publication_in_flight: bool,
    },
}

/// One callback-observed source and transport witness under the arrangement gate.
#[derive(Clone, Copy, Debug)]
pub struct ArrangementEditPosition {
    pub frame: u64,
    pub playing: bool,
    pub section_loop: Option<hex_project::LoopRegion>,
}
impl ArrangementEditPosition {
    /// Validate control-side scalar observations. This grants no fence or resource custody.
    pub fn from_frames(
        frame: u64,
        playing: bool,
        section_loop: Option<(u64, u64)>,
    ) -> Result<Self, String> {
        let section_loop = section_loop
            .map(|(start, end)| {
                hex_project::LoopRegion::new(start, end, true).map_err(|e| e.to_string())
            })
            .transpose()?;
        Ok(Self {
            frame,
            playing,
            section_loop,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub enum ResidentPublicationPolicy {
    /// Offline inheritance or an output without a transient audition loop.
    InheritRuntime,
    /// Preserve this exact applied graph's loop through ordinary inheritance.
    /// The native owner revalidates it before admission/enqueue; it grants no custody.
    InheritRuntimeAt(ResidentRuntimeLoop),
    /// Install a staged device candidate against the exact current graph.
    /// This policy requires a cancellable callback receipt and live output.
    DeviceInsert {
        predecessor: ResidentRuntimeLoop,
        hosted: bool,
        /// A stopped-only edit must retain this original settled Stop interval.
        stopped_fence: Option<ResidentFreshRuntimeFence>,
        /// Exact seamless refusal whose interruption the user approved.
        confirmation: Option<ResidentGraphSubmission>,
        /// This attempt expires at the callback, even if preparation queued in time.
        preparation_deadline: Instant,
    },
    /// The sink owns the shared arrangement gate through exact callback installation.
    /// A playing witness inherits the actual boundary runtime; a stopped witness
    /// installs its prepared musical cursor.
    ArrangementEdit,
    /// Existing explicit fresh installation used after priority Stop restoration.
    InstallFreshRuntime,
    /// Only the same-context fresh-output plugin continuation may replace its
    /// admitted unpublished graph after actual native/endpoint readiness.
    RestorePluginState,
    /// New/Open only: admit the exact successor before canonical replacement.
    /// Matching rates may retain the graph for the existing deferred reopen.
    /// A rate mismatch requires a fresh output and graph installation before adoption.
    ReplaceDocument {
        requires_plugin_profile: bool,
    },
    FreshIfUnchanged(ResidentFreshRuntimeFence),
    QuantizedSeekWhenReady {
        fence: ResidentFreshRuntimeFence,
        quantization: hex_engine::LaunchQuantization,
    },
}
/// Successful worker acceptance is either an actual queue submission or explicit offline custody.
/// Only the callback's exact output/revision observation establishes application.
#[derive(Clone, Copy, Debug)]
pub enum ResidentPublicationAcceptance {
    Submitted {
        output_identity: u64,
        audio_revision: u64,
    },
    OfflineRetained,
}
/// A control-side receipt for one exact prepared graph submission. It does not
/// acknowledge callback application, retain a graph, or grant a source fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentGraphSubmission {
    pub output_identity: u64,
    pub audio_revision: u64,
    pub context: hex_engine::AudioSourceContext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceInsertAudioState {
    Pending,
    Applying,
    Installed,
    Cancelled,
    Expired,
    Refused(hex_engine::PlaybackHandoffRejection),
    OutputClosed,
}

/// The worker retains this exact receipt after enqueue. Cancellation is
/// nonblocking, and the terminal remains readable across output replacement.
/// The receipt owns the admission deadline even while the worker is busy.
pub trait DeviceInsertAudioReceipt: Send + std::fmt::Debug {
    fn submission(&self) -> ResidentGraphSubmission;
    fn state(&self) -> DeviceInsertAudioState;
    fn cancel(&self) -> bool;
}
/// Bind a control preparation to the client's observed resident graph and
/// stopped transport. The output callback checks these facts again at activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PausedInputMonitorRequest {
    pub source: ResidentGraphSubmission,
    pub transport_epoch: u64,
    pub track: hex_project::TrackId,
}
/// Exact resident graph and reservation inputs for one automatic note-monitor
/// poll. Only the output worker can observe or advance the installed pause.
pub struct PausedNoteGraph<'a> {
    pub source: ResidentGraphSubmission,
    pub revision: &'a Arc<PreparedRevision>,
    pub resources: &'a hex_engine::native_device_resources::PreparedDeviceResources,
    pub cancellation: &'a super::super::super::RequestCancellation,
}
impl ResidentGraphSubmission {
    pub(in crate::service) fn matches_runtime_loop(self, submission: ResidentRuntimeLoop) -> bool {
        submission.output_identity == self.output_identity
            && submission.audio_revision == self.audio_revision
            && submission.source_context == Some(self.context)
    }

    /// Compare with the callback's correlated publication observation. A pending
    /// successor is not a stable source for a stopped edit. The caller must still
    /// establish and hold the exact fence before using this as a predecessor.
    pub fn matches_applied(self, readiness: ResidentPublicationReadiness) -> bool {
        matches!(readiness, ResidentPublicationReadiness::Applied {
            submission, publication_in_flight: false
        } if self.matches_runtime_loop(submission))
    }

    /// Whether the callback settled without ever reaching this submission.
    /// Audio revisions of one output only increase.
    pub(in crate::service) fn was_refused(self, readiness: ResidentPublicationReadiness) -> bool {
        matches!(readiness, ResidentPublicationReadiness::Refused {
            submission,
            applied_revision,
            publication_in_flight: false,
        } if submission.output_identity == self.output_identity
            && applied_revision < self.audio_revision)
    }

    /// Compare with the sink's latest publication observation to see whether
    /// `self` is installed (including after a later candidate was refused) or
    /// still in flight awaiting installation. The sink must still verify exact
    /// stopped installation and hold the fence before pruning foreign history.
    pub fn matches_stopped_history_predecessor(
        self,
        readiness: ResidentPublicationReadiness,
    ) -> bool {
        match readiness {
            ResidentPublicationReadiness::Applied { submission, .. }
            | ResidentPublicationReadiness::Pending { submission, .. } => {
                self.matches_runtime_loop(submission)
            }
            ResidentPublicationReadiness::Refused {
                submission:
                    ResidentRuntimeLoop {
                        output_identity, ..
                    },
                applied_revision,
                ..
            } => output_identity == self.output_identity && applied_revision == self.audio_revision,
            ResidentPublicationReadiness::NoOutput | ResidentPublicationReadiness::Idle { .. } => {
                false
            }
        }
    }
}

/// Borrow the compiled clock associated with the exact outgoing graph.
/// The sink observes its running transport before selecting a cut.
#[derive(Clone, Copy)]
pub struct ResidentTempoEdit<'a> {
    pub source: ResidentGraphSubmission,
    pub previous: &'a Arc<PreparedRevision>,
    /// Exact missed publication whose predecessor fence must still hold.
    pub retry_of: Option<ResidentGraphSubmission>,
}

/// A missed cut may be retried on the original running source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentTempoEditOutcome {
    Confirmed,
    MissedCut,
}

/// Optional inputs for the ordinary prepared-transition publisher.
#[derive(Default)]
pub struct ResidentPublicationInputs<'a> {
    pub files: Option<ResidentFilePublication<'a>>,
    pub tempo_edit: Option<ResidentTempoEdit<'a>>,
    /// Control-only built-in insertion intent, bound before callback admission.
    pub device_insert_control: Option<&'a super::super::super::PluginEffectControl>,
}

/// Complete borrowed input for [`super::super::WorkerAudioSink::publish_resident`] and
/// [`super::super::WorkerAudioSink::publish_resident_transition`].
pub struct ResidentPublicationRequest<'a> {
    pub playback: Playback,
    pub resources: Option<&'a hex_engine::native_device_resources::PreparedDeviceResources>,
    pub observation: Arc<hex_engine::PreparedPlaybackObservation>,
    pub metadata: ResidentPublicationMetadata,
    pub policy: ResidentPublicationPolicy,
    pub metadata_limit: usize,
    pub inputs: ResidentPublicationInputs<'a>,
}
/// Reason category for a refused resident publication. The unavailable
/// category describes source custody only; it does not imply a deadline fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPublicationFailure {
    NativeSourceUnavailable,
    Other,
}

pub struct ResidentPublicationRefusal {
    pub kind: ResidentPublicationFailure,
    pub playback: Playback,
    pub error: String,
}
impl std::fmt::Debug for ResidentPublicationRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentPublicationRefusal")
            .field("kind", &self.kind)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

pub(in super::super) fn default_publish_resident_refusal(
    playback: Playback,
    error: &'static str,
) -> Box<ResidentPublicationRefusal> {
    Box::new(ResidentPublicationRefusal {
        kind: ResidentPublicationFailure::Other,
        playback,
        error: error.into(),
    })
}
