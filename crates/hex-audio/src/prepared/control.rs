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

/// Typed classification for control-side native source/effect operations that
/// may encounter transient contention on Root's `Work` or `Bank` locks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeControlError {
    /// Root's control preparation (`Work`) lock is temporarily held.
    PreparationBusy,
    /// Root's effect selection (`Bank`) lock is temporarily held.
    SelectionBusy,
    /// Root's native source (`Bank`) lock is temporarily held.
    SourceBusy,
    /// Non-retryable failure reason.
    Failed(String),
}

impl NativeControlError {
    /// Returns true for transient lock contention that callers may retry after
    /// polling control reclamation within a bounded deadline.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::PreparationBusy | Self::SelectionBusy | Self::SourceBusy
        )
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

impl std::fmt::Display for NativeControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PreparationBusy => f.write_str("native preparation is busy"),
            Self::SelectionBusy => f.write_str("native effect selection is busy"),
            Self::SourceBusy => f.write_str("native source is busy"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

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
    pub sample_recording: crate::sample_recording::Control,
    pub rolling_recorder: crate::rolling_recorder::Control,
    pub input_monitor: input_monitor::Control,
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
}
