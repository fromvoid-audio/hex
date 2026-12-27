//! Control-side publication, transport command queueing, and storage quotes.

mod commands;
mod configuration;
mod fences;
mod publish_admitted;
mod publish_enqueue;
mod reclaim_and_custody;

pub(crate) use configuration::{
    worker_boundary_storage_quote, worker_publication_queue_storage_quote,
};
pub(super) use fences::capture_runtime_fence;

pub(in crate::prepared) struct AdmittedPublishOptions<'a> {
    pub(in crate::prepared) policy: PublicationPolicy,
    pub(in crate::prepared) control_context_generation: u64,
    pub(in crate::prepared) source_context: Option<hex_engine::AudioSourceContext>,
    pub(in crate::prepared) admission: Option<FencedAdmission<'a>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) native_continuation:
        Option<hex_plugin_host::transport::ParameterInputSource>,
}

pub(in crate::prepared) struct UnaccountedPublishOptions<'a> {
    pub(in crate::prepared) admitted: AdmittedPublishOptions<'a>,
    pub(in crate::prepared) explicit_control_context: bool,
    pub(in crate::prepared) forwarded_pcm: bool,
}

use super::*;

/// Classification of a refused ordinary graph publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishErrorKind {
    /// An original native source was unavailable during reference admission.
    /// The reason for its unavailability is not implied by this classification.
    NativeSourceUnavailable,
    /// Root's control preparation (`Work`) lock is temporarily held; callers
    /// may reclaim, poll, and retry the exact candidate within a bounded deadline.
    GraphPreparationBusy,
    /// Any other publication refusal; consult the diagnostic reason.
    Other,
}

/// Typed classification for control-side native source, candidate, effect,
/// and worker mailbox operations that may encounter transient contention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeControlError {
    /// Root's control preparation (`Work`) lock is temporarily held.
    PreparationBusy,
    /// Root's effect selection (`Bank`) lock is temporarily held.
    SelectionBusy,
    /// Root's native source (`Bank`) lock is temporarily held.
    SourceBusy,
    /// Root's candidate preparation (`Work`) lock is temporarily held.
    CandidatePreparationBusy,
    /// The native worker controller mailbox lock is temporarily held.
    ControllerMailboxBusy,
    /// The native worker parameter mailbox lock or input slot is temporarily busy.
    ParameterMailboxBusy,
    /// The native worker capture mailbox lock is temporarily held.
    CaptureMailboxBusy,
    /// The native endpoint publication ring is temporarily full.
    EndpointPublicationBusy,
    /// The native epoch publication ring is temporarily full.
    EpochPublicationBusy,
    /// The native worker edit observation mailbox is temporarily held.
    EditObservationBusy,
    /// The native worker parameter observation mailbox is temporarily held.
    ParameterObservationBusy,
    /// A prior stopped control operation on the worker is still in flight.
    StoppedControlBusy,
    /// A capture or parameter change is already in flight while admitting a guarded editor write.
    GuardedEditorWriteBusy,
    /// All native source preparation cells are currently occupied.
    PreparationCellsFull,
    /// A controller query is already pending on the native worker mailbox.
    ControllerQueryPending,
    /// The native capture output is closing.
    CaptureOutputClosing,
    /// A sequenced capture was superseded by a newer input or graph cut.
    SequencedCaptureSuperseded,
    /// An editor parameter gesture remains active on the retiring source.
    EditorGestureActive,
    /// The unaccepted native source is not currently in the retiring state.
    UnacceptedSourceNotRetiring,
    /// The unaccepted native source is still referenced by a live owner.
    UnacceptedSourceReferenced,
    /// The native source is not currently retiring.
    SourceNotRetiring,
    /// The capture target source is not active.
    CaptureSourceNotActive,
    /// Capture requires original active effect custody.
    CaptureRequiresOriginalActiveEffect,
    /// A playback publication is already pending on the control path.
    PublicationPending,
    /// The candidate publication queue is currently full.
    CandidatePublicationQueueFull,
    /// Source construction has not been sealed yet.
    SourceConstructionNotSealed,
    /// Native source construction has not been sealed yet.
    NativeSourceConstructionNotSealed,
    /// The native parameter output is closing.
    ParameterOutputClosing,
    /// The native parameter hold output differs or is closing.
    ParameterHoldOutputClosing,
    /// The stopped native parameter source differs from the expected binding.
    StoppedParameterSourceDiffers,
    /// The native parameter source is no longer live.
    ParameterSourceNotLive,
    /// The native capture custody path is closing.
    CaptureClosing,
    /// The native capture source is closing.
    CaptureSourceClosing,
    /// The native source binding differs from the active/expected binding.
    SourceDiffers,
    /// Native epoch renewal requires pending parameter input to reach a terminal state.
    EpochRequiresParameterInputTerminal,
    /// Native epoch renewal requires the original graph and endpoint to return first.
    EpochRequiresOriginalGraphReturn,
    /// The native epoch output is closing.
    EpochOutputClosing,
    /// The native reactivation output is closing.
    ReactivationOutputClosing,
    /// The native edit source is no longer live.
    EditSourceNotLive,
    /// The native stopped edit worker failed before delivering its receipt.
    StoppedEditWorkerFailed,
    /// Reading stopped native edits failed.
    StoppedEditReadFailed,
    /// The stopped native edit source differs from the expected binding.
    StoppedEditSourceDiffers,
    /// The stopped native edit owner is missing.
    StoppedEditOwnerMissing,
    /// No stopped native edit read was previously admitted.
    StoppedEditReadNotAdmitted,
    /// The requested edit observation mode differs from the admitted read.
    EditObservationModeDiffers,
    /// The edit result custody state differs from the admitted read.
    EditResultCustodyDiffers,
    /// The native edit mailbox lock is poisoned or failed.
    EditMailboxFailed,
    /// Non-retryable failure reason. Uses `Cow<'static, str>` so static control
    /// refusals preserve zero heap allocation on allocation-probed paths.
    Failed(std::borrow::Cow<'static, str>),
}

impl NativeControlError {
    /// Returns true for transient contention that callers may retry after
    /// polling control reclamation within a bounded deadline.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::PreparationBusy
                | Self::SelectionBusy
                | Self::SourceBusy
                | Self::CandidatePreparationBusy
                | Self::ControllerMailboxBusy
                | Self::ParameterMailboxBusy
                | Self::CaptureMailboxBusy
                | Self::EndpointPublicationBusy
                | Self::EpochPublicationBusy
                | Self::EditObservationBusy
                | Self::ParameterObservationBusy
                | Self::StoppedControlBusy
                | Self::GuardedEditorWriteBusy
        )
    }

    /// Returns true when the target native source/output has closed or changed binding.
    pub fn is_source_gone(&self) -> bool {
        matches!(
            self,
            Self::ParameterOutputClosing
                | Self::ParameterHoldOutputClosing
                | Self::StoppedParameterSourceDiffers
                | Self::ParameterSourceNotLive
                | Self::CaptureClosing
                | Self::CaptureSourceClosing
                | Self::SourceDiffers
        )
    }

    /// Returns true when a verified-streaming candidate publication refusal is retryable
    /// after draining pending publication or source construction state.
    pub fn is_publication_retryable(&self) -> bool {
        matches!(
            self,
            Self::PublicationPending
                | Self::CandidatePublicationQueueFull
                | Self::SourceConstructionNotSealed
                | Self::NativeSourceConstructionNotSealed
        )
    }

    /// Returns true when an editor-close control operation should defer and retry.
    pub fn is_editor_close_deferrable(&self) -> bool {
        matches!(
            self,
            Self::PreparationBusy
                | Self::SourceBusy
                | Self::ControllerMailboxBusy
                | Self::ControllerQueryPending
                | Self::CaptureSourceNotActive
                | Self::CaptureRequiresOriginalActiveEffect
        )
    }

    /// Returns true when a retiring-editor control operation should defer and retry.
    pub fn is_retiring_editor_deferrable(&self) -> bool {
        matches!(
            self,
            Self::PreparationBusy
                | Self::EditObservationBusy
                | Self::ControllerMailboxBusy
                | Self::StoppedControlBusy
                | Self::UnacceptedSourceNotRetiring
                | Self::UnacceptedSourceReferenced
                | Self::SourceNotRetiring
                | Self::ControllerQueryPending
                | Self::EditorGestureActive
        )
    }

    /// Returns true when a stopped epoch-renewal attempt should defer and retry
    /// on a subsequent control turn without degrading the plugin source.
    pub fn is_epoch_retryable(&self) -> bool {
        matches!(
            self,
            Self::PreparationBusy
                | Self::ParameterMailboxBusy
                | Self::EpochRequiresParameterInputTerminal
                | Self::EpochRequiresOriginalGraphReturn
        )
    }

    /// Returns true when a stopped/admitted edit read failed terminally and
    /// its pending edit-recovery marker must be cleared.
    pub fn is_stopped_edit_failure(&self) -> bool {
        matches!(
            self,
            Self::StoppedEditWorkerFailed
                | Self::StoppedEditReadFailed
                | Self::StoppedEditSourceDiffers
                | Self::StoppedEditOwnerMissing
                | Self::StoppedEditReadNotAdmitted
                | Self::EditObservationModeDiffers
                | Self::EditResultCustodyDiffers
                | Self::EditMailboxFailed
        )
    }

    pub fn failed(message: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        let message = message.into();
        match message.as_ref() {
            "native preparation cells are full" => Self::PreparationCellsFull,
            "native controller query is already pending" => Self::ControllerQueryPending,
            "native capture output is closing" => Self::CaptureOutputClosing,
            "native sequenced capture was superseded" => Self::SequencedCaptureSuperseded,
            "native editor gesture remains active" => Self::EditorGestureActive,
            "native unaccepted source is not retiring" => Self::UnacceptedSourceNotRetiring,
            "native unaccepted source is still referenced" => Self::UnacceptedSourceReferenced,
            "native source is not retiring" => Self::SourceNotRetiring,
            "native capture source is not active" => Self::CaptureSourceNotActive,
            "native capture requires original active effect custody" => {
                Self::CaptureRequiresOriginalActiveEffect
            }
            "playback publication already pending" => Self::PublicationPending,
            "candidate publication queue is full" => Self::CandidatePublicationQueueFull,
            "source construction is not sealed" => Self::SourceConstructionNotSealed,
            "native source construction is not sealed" => Self::NativeSourceConstructionNotSealed,
            "native parameter output is closing" => Self::ParameterOutputClosing,
            "native parameter hold output differs or is closing" => {
                Self::ParameterHoldOutputClosing
            }
            "native stopped parameter source differs" => Self::StoppedParameterSourceDiffers,
            "native parameter source is not live" => Self::ParameterSourceNotLive,
            "native capture is closing" => Self::CaptureClosing,
            "native capture source is closing" => Self::CaptureSourceClosing,
            "native source differs" => Self::SourceDiffers,
            "native epoch requires parameter input terminal" => {
                Self::EpochRequiresParameterInputTerminal
            }
            "native epoch requires original graph and endpoint return" => {
                Self::EpochRequiresOriginalGraphReturn
            }
            "native epoch output is closing" => Self::EpochOutputClosing,
            "native reactivation output is closing" => Self::ReactivationOutputClosing,
            "native edit source is not live" => Self::EditSourceNotLive,
            "native stopped edit worker failed" => Self::StoppedEditWorkerFailed,
            "native stopped edit read failed" => Self::StoppedEditReadFailed,
            "native stopped edit source differs" => Self::StoppedEditSourceDiffers,
            "native stopped edit owner missing" => Self::StoppedEditOwnerMissing,
            "native stopped edit read was not admitted" => Self::StoppedEditReadNotAdmitted,
            "native edit observation mode differs" => Self::EditObservationModeDiffers,
            "native edit result custody differs" => Self::EditResultCustodyDiffers,
            "native edit mailbox failed" => Self::EditMailboxFailed,
            _ => Self::Failed(message),
        }
    }
}

impl std::fmt::Display for NativeControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PreparationBusy => f.write_str("native preparation is busy"),
            Self::SelectionBusy => f.write_str("native effect selection is busy"),
            Self::SourceBusy => f.write_str("native source is busy"),
            Self::CandidatePreparationBusy => f.write_str("candidate preparation is busy"),
            Self::ControllerMailboxBusy => f.write_str("native controller mailbox is busy"),
            Self::ParameterMailboxBusy => f.write_str("native parameter mailbox is busy"),
            Self::CaptureMailboxBusy => f.write_str("native capture mailbox is busy"),
            Self::EndpointPublicationBusy => f.write_str("native endpoint publication is busy"),
            Self::EpochPublicationBusy => f.write_str("native epoch publication is busy"),
            Self::EditObservationBusy => f.write_str("native edit observation is busy"),
            Self::ParameterObservationBusy => f.write_str("native parameter observation is busy"),
            Self::StoppedControlBusy => f.write_str("native stopped control operation is busy"),
            Self::GuardedEditorWriteBusy => f.write_str("native guarded editor write is busy"),
            Self::PreparationCellsFull => f.write_str("native preparation cells are full"),
            Self::ControllerQueryPending => {
                f.write_str("native controller query is already pending")
            }
            Self::CaptureOutputClosing => f.write_str("native capture output is closing"),
            Self::SequencedCaptureSuperseded => {
                f.write_str("native sequenced capture was superseded")
            }
            Self::EditorGestureActive => f.write_str("native editor gesture remains active"),
            Self::UnacceptedSourceNotRetiring => {
                f.write_str("native unaccepted source is not retiring")
            }
            Self::UnacceptedSourceReferenced => {
                f.write_str("native unaccepted source is still referenced")
            }
            Self::SourceNotRetiring => f.write_str("native source is not retiring"),
            Self::CaptureSourceNotActive => f.write_str("native capture source is not active"),
            Self::CaptureRequiresOriginalActiveEffect => {
                f.write_str("native capture requires original active effect custody")
            }
            Self::PublicationPending => f.write_str("playback publication already pending"),
            Self::CandidatePublicationQueueFull => {
                f.write_str("candidate publication queue is full")
            }
            Self::SourceConstructionNotSealed => f.write_str("source construction is not sealed"),
            Self::NativeSourceConstructionNotSealed => {
                f.write_str("native source construction is not sealed")
            }
            Self::ParameterOutputClosing => f.write_str("native parameter output is closing"),
            Self::ParameterHoldOutputClosing => {
                f.write_str("native parameter hold output differs or is closing")
            }
            Self::StoppedParameterSourceDiffers => {
                f.write_str("native stopped parameter source differs")
            }
            Self::ParameterSourceNotLive => f.write_str("native parameter source is not live"),
            Self::CaptureClosing => f.write_str("native capture is closing"),
            Self::CaptureSourceClosing => f.write_str("native capture source is closing"),
            Self::SourceDiffers => f.write_str("native source differs"),
            Self::EpochRequiresParameterInputTerminal => {
                f.write_str("native epoch requires parameter input terminal")
            }
            Self::EpochRequiresOriginalGraphReturn => {
                f.write_str("native epoch requires original graph and endpoint return")
            }
            Self::EpochOutputClosing => f.write_str("native epoch output is closing"),
            Self::ReactivationOutputClosing => f.write_str("native reactivation output is closing"),
            Self::EditSourceNotLive => f.write_str("native edit source is not live"),
            Self::StoppedEditWorkerFailed => f.write_str("native stopped edit worker failed"),
            Self::StoppedEditReadFailed => f.write_str("native stopped edit read failed"),
            Self::StoppedEditSourceDiffers => f.write_str("native stopped edit source differs"),
            Self::StoppedEditOwnerMissing => f.write_str("native stopped edit owner missing"),
            Self::StoppedEditReadNotAdmitted => {
                f.write_str("native stopped edit read was not admitted")
            }
            Self::EditObservationModeDiffers => f.write_str("native edit observation mode differs"),
            Self::EditResultCustodyDiffers => f.write_str("native edit result custody differs"),
            Self::EditMailboxFailed => f.write_str("native edit mailbox failed"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for NativeControlError {}

/// Failed publication retains the candidate so the caller can retry or dispose
/// of it off the callback. Revisions advance only after successful publication.
pub struct PublishError {
    pub kind: PublishErrorKind,
    pub reason: &'static str,
    pub playback: Box<Playback>,
}

/// A failed full control-union admission retains the same unpublished graph, independently of
/// a queue/resource refusal. Neither outcome changes canonical history or acknowledges playback.
pub enum AdmittedPublishError<E> {
    Admission { reason: E, playback: Box<Playback> },
    Publication(PublishError),
}

impl<E: std::fmt::Debug> std::fmt::Debug for AdmittedPublishError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admission { reason, .. } => f.debug_tuple("Admission").field(reason).finish(),
            Self::Publication(error) => std::fmt::Debug::fmt(error, f),
        }
    }
}

impl std::fmt::Debug for PublishError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PublishError")
            .field("kind", &self.kind)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Legacy unsplit control. Native worker composition consumes this exactly once
/// before delivering its nonowning client. Resident callers retain these APIs.
pub struct Control {
    pub(super) diagnostics: audio_diagnostics::TraceReader,
    pub(super) action_admission: Option<action_outcomes::Admission>,
    pub sample_preview: crate::sample_preview::Control,
    pub(super) scene_metronome: scene_metronome::Control,
    pub reference_player: crate::reference_player::Control,
    pub sample_recording: crate::sample_recording::Control,
    pub rolling_recorder: crate::rolling_recorder::Control,
    pub input_monitor: input_monitor::Control,
    pub(super) taps: TapSender,
    pub(super) commands: Producer<QueuedCommand>,
    pub spectrum_target: spectrum_target::SpectrumTargetControl,
    pub processor_audition: processor_audition::ProcessorAuditionTargetControl,
    pub gain_recording: crate::gain_recording::Control,
    pub native_parameter_input: crate::native_parameter_input::Control,
    pub midi_recording: crate::midi_recording::Control,
    pub(super) route_transitions: route_transitions::RouteTransitionControl,
    pub(super) command_ticket: u64,
    pub(super) publication: PublicationControl,
}

/// The unique worker-side publication/return endpoint; never a UI command client.
pub struct PublicationControl {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) paused_notes: input_monitor::Control,
    pub live_parameter_preview: crate::live_parameter_preview::Control,
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pub(super) foreign_parameter_delivery: Option<crate::foreign_parameter_delivery::Control>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) foreign_editor_delivery: Option<crate::foreign_parameter_delivery::editor::Control>,
    pub(super) plugin_callback_quantum: Option<u16>,
    pub(super) output_transport_reaper: Option<crate::plugin_worker::Reaper>,
    pub(super) publications: Producer<QueuedPublication>,
    pub(super) retired: Option<Consumer<ReturnedPublication>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) native_endpoint_loans: Producer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) native_endpoint_returns:
        Option<Consumer<crate::candidate_custody::NativeEndpointEnvelope>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) held_native_return: Option<crate::candidate_custody::NativeEndpointEnvelope>,
    pub(super) candidate_root: crate::candidate_custody::CandidateRoot,
    pub(super) native_custody: bool,
    pub(super) held_control_return: Option<ReturnedPublication>,
    pub status: Arc<Status>,
    pub(super) rate: u32,
    pub(super) revision: u64,
    pub(super) command_storage_bytes: usize,
    pub(super) legacy_pcm_frames: u64,
    pub(super) device_resources:
        Option<hex_engine::native_device_resources::DeviceResourcePublication>,
    pub(super) resident_forwarding: Option<Arc<resident_forwarding::ResidentForwarding>>,
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(super) endpoint_probe: Option<crate::native_callback_owner::DropProbe>,
    pub(super) latest_fresh_runtime_cancellation: Option<CancellablePublicationReceipt>,
}

impl PublicationControl {
    /// True when this output's callback supports zero-swap in-place live
    /// parameter preview (i.e. ordinary resident callback without an external
    /// plugin output transport).
    pub fn supports_live_parameter_preview(&self) -> bool {
        self.output_transport_reaper.is_none()
    }

    /// Park (`idle == true`) or resume (`idle == false`) registered stream
    /// domain workers on quiescent/stopped transport transitions.
    pub fn set_stream_domains_idle(&self, idle: bool) {
        self.candidate_root.set_stream_domains_idle(idle);
    }

    /// Capture the current control-side progress sequence before polling.
    pub fn control_wake_snapshot(&self) -> u64 {
        self.candidate_root.control_wake_snapshot()
    }

    /// Wake control-side waiters observing progress on this output's root.
    pub fn notify_control_progress(&self) {
        self.candidate_root.notify_control_progress();
    }

    /// Wait on the control-side condvar up to `timeout` for progress after
    /// `seen`, waking immediately on control notifications rather than sleeping.
    pub fn wait_control_progress_since(&self, seen: u64, timeout: std::time::Duration) {
        self.candidate_root
            .wait_control_progress_since(seen, timeout);
    }

    /// Reclaim retired resources, poll resident publication, and wait on the
    /// control-side condvar up to `timeout` if no progress was signalled.
    pub fn wait_control_progress(&mut self, timeout: std::time::Duration) {
        let seen = self.control_wake_snapshot();
        self.reclaim();
        self.poll_resident_publication();
        self.wait_control_progress_since(seen, timeout);
    }
}

impl std::ops::Deref for Control {
    type Target = PublicationControl;
    fn deref(&self) -> &Self::Target {
        &self.publication
    }
}

impl std::ops::DerefMut for Control {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.publication
    }
}

/// Final worker-input disposition, distinct from host delivery. Cancellation
/// must replace an already copied host chunk with silence, never dispatch it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputTransportDelivery {
    Accepted,
    Cancelled,
    Refused,
}

impl Drop for PublicationControl {
    fn drop(&mut self) {
        // The exact worker guard retains its endpoints independently of
        // callback terminal order. Join/final disposal stay on control.
        if let Some(reaper) = self.output_transport_reaper.as_mut() {
            self.status.closing.store(true, Release);
            let _ = reaper.join_on_control();
        }
        if self.status.split_endpoints.load(Acquire) {
            self.request_shutdown();
        }
        if !self.native_custody {
            return;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.candidate_root.abandon_native_endpoint_returns(
            self.native_endpoint_returns.take(),
            self.held_native_return.take(),
        );
        self.candidate_root
            .abandon_control(self.retired.take(), self.held_control_return.take());
        #[cfg(all(test, feature = "allocation-probe"))]
        drop(self.endpoint_probe.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_storage_quotes_and_identity_are_bounded() {
        assert!(worker_boundary_storage_quote().is_some());
        assert!(worker_publication_queue_storage_quote().is_some());
        let (control, _callback) = channel(48_000).unwrap();
        assert!(control.output_identity().is_some());
        assert_eq!(control.publications.buffer().capacity(), 1);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            assert_eq!(
                control.native_endpoint_loans.buffer().capacity(),
                NATIVE_ENDPOINT_QUEUE_CAPACITY
            );
            assert_eq!(
                control
                    .native_endpoint_returns
                    .as_ref()
                    .unwrap()
                    .buffer()
                    .capacity(),
                NATIVE_ENDPOINT_QUEUE_CAPACITY
            );
        }
    }

    #[test]
    fn native_control_error_classifies_all_busy_variants_and_terminal_failures() {
        let busy_cases = [
            (
                NativeControlError::PreparationBusy,
                "native preparation is busy",
            ),
            (
                NativeControlError::SelectionBusy,
                "native effect selection is busy",
            ),
            (NativeControlError::SourceBusy, "native source is busy"),
            (
                NativeControlError::CandidatePreparationBusy,
                "candidate preparation is busy",
            ),
            (
                NativeControlError::ControllerMailboxBusy,
                "native controller mailbox is busy",
            ),
            (
                NativeControlError::ParameterMailboxBusy,
                "native parameter mailbox is busy",
            ),
            (
                NativeControlError::CaptureMailboxBusy,
                "native capture mailbox is busy",
            ),
            (
                NativeControlError::EndpointPublicationBusy,
                "native endpoint publication is busy",
            ),
            (
                NativeControlError::EpochPublicationBusy,
                "native epoch publication is busy",
            ),
            (
                NativeControlError::EditObservationBusy,
                "native edit observation is busy",
            ),
            (
                NativeControlError::ParameterObservationBusy,
                "native parameter observation is busy",
            ),
            (
                NativeControlError::StoppedControlBusy,
                "native stopped control operation is busy",
            ),
            (
                NativeControlError::GuardedEditorWriteBusy,
                "native guarded editor write is busy",
            ),
        ];
        for (error, expected_display) in busy_cases {
            assert!(error.is_busy(), "expected busy for {error:?}");
            assert_eq!(error.to_string(), expected_display);
            let as_std_error: &dyn std::error::Error = &error;
            assert_eq!(as_std_error.to_string(), expected_display);
        }
        let terminal = NativeControlError::failed("native source differs");
        assert_eq!(terminal, NativeControlError::SourceDiffers);
        assert!(!terminal.is_busy());
        assert!(terminal.is_source_gone());
        assert_eq!(terminal.to_string(), "native source differs");
        assert!(NativeControlError::ControllerQueryPending.is_editor_close_deferrable());
        assert!(NativeControlError::EditorGestureActive.is_retiring_editor_deferrable());
        assert!(NativeControlError::CandidatePublicationQueueFull.is_publication_retryable());
        assert_eq!(
            NativeControlError::failed("native preparation cells are full"),
            NativeControlError::PreparationCellsFull
        );
        // Terminal `Failed` never classifies as busy even if its message text mentions "busy".
        assert!(!NativeControlError::failed("native preparation is busy").is_busy());

        // Epoch renewal, reactivation, and stopped-edit control errors map to typed variants.
        let typed_cases = [
            (
                NativeControlError::EpochRequiresParameterInputTerminal,
                "native epoch requires parameter input terminal",
                true,
                false,
            ),
            (
                NativeControlError::EpochRequiresOriginalGraphReturn,
                "native epoch requires original graph and endpoint return",
                true,
                false,
            ),
            (
                NativeControlError::EpochOutputClosing,
                "native epoch output is closing",
                false,
                false,
            ),
            (
                NativeControlError::ReactivationOutputClosing,
                "native reactivation output is closing",
                false,
                false,
            ),
            (
                NativeControlError::EditSourceNotLive,
                "native edit source is not live",
                false,
                false,
            ),
            (
                NativeControlError::StoppedEditWorkerFailed,
                "native stopped edit worker failed",
                false,
                true,
            ),
            (
                NativeControlError::StoppedEditReadFailed,
                "native stopped edit read failed",
                false,
                true,
            ),
            (
                NativeControlError::StoppedEditSourceDiffers,
                "native stopped edit source differs",
                false,
                true,
            ),
            (
                NativeControlError::StoppedEditOwnerMissing,
                "native stopped edit owner missing",
                false,
                true,
            ),
            (
                NativeControlError::StoppedEditReadNotAdmitted,
                "native stopped edit read was not admitted",
                false,
                true,
            ),
            (
                NativeControlError::EditObservationModeDiffers,
                "native edit observation mode differs",
                false,
                true,
            ),
            (
                NativeControlError::EditResultCustodyDiffers,
                "native edit result custody differs",
                false,
                true,
            ),
            (
                NativeControlError::EditMailboxFailed,
                "native edit mailbox failed",
                false,
                true,
            ),
        ];
        for (variant, text, epoch_retryable, stopped_edit_failure) in typed_cases {
            assert_eq!(NativeControlError::failed(text), variant);
            assert_eq!(variant.to_string(), text);
            assert_eq!(variant.is_epoch_retryable(), epoch_retryable);
            assert_eq!(variant.is_stopped_edit_failure(), stopped_edit_failure);
        }
        assert!(NativeControlError::PreparationBusy.is_epoch_retryable());
        assert!(NativeControlError::ParameterMailboxBusy.is_epoch_retryable());
    }
}
