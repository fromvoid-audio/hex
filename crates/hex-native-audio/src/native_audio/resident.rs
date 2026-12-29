//! Ordinary graph custody stays on the canonical worker. Original-bank leases are inventoried
//! directly; legacy clip capacity and existing runtime buffers use separate conservative bounds.
//! A retired book survives endpoint relinquishment until a fresh exclusive native lease opens.
use super::*;
use crate::audio_policy::RUNTIME_CELLS;
use hex_engine::{
    native_device_resources::{
        DeviceResourceAdmission, DeviceResourcePublication, PreparedDeviceResources,
    },
    playback::Playback,
};
use hex_session::service::{
    DeviceInsertAudioReceipt, DeviceInsertAudioState, ResidentGraphSubmission,
    ResidentPublicationAcceptance, ResidentPublicationMetadata, ResidentPublicationPolicy,
    ResidentPublicationReadiness, ResidentPublicationRefusal, ResidentRuntimeLoop,
    ResidentTempoEdit, ResidentTempoEditOutcome,
};

#[derive(Debug)]
pub(super) struct InsertReceipt {
    submission: ResidentGraphSubmission,
    receipt: hex_audio::prepared::CancellablePublicationReceipt,
}
impl InsertReceipt {
    pub(super) fn new(
        submission: ResidentGraphSubmission,
        receipt: hex_audio::prepared::CancellablePublicationReceipt,
    ) -> Self {
        Self {
            submission,
            receipt,
        }
    }
}

impl DeviceInsertAudioReceipt for InsertReceipt {
    fn submission(&self) -> ResidentGraphSubmission {
        self.submission
    }

    fn state(&self) -> DeviceInsertAudioState {
        use hex_audio::prepared::PublicationReceiptState as Receipt;
        match self.receipt.state() {
            Receipt::Pending => DeviceInsertAudioState::Pending,
            Receipt::Applying => DeviceInsertAudioState::Applying,
            Receipt::Installed => DeviceInsertAudioState::Installed,
            Receipt::Cancelled => DeviceInsertAudioState::Cancelled,
            Receipt::Expired => DeviceInsertAudioState::Expired,
            Receipt::Refused(reason) => DeviceInsertAudioState::Refused(reason),
            Receipt::OutputClosed => DeviceInsertAudioState::OutputClosed,
        }
    }

    fn cancel(&self) -> bool {
        self.receipt.cancel() == hex_audio::prepared::FreshRuntimeCancellationResult::Cancelled
    }
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::time::Instant;

pub(super) struct Pending {
    playback: Playback,
    file_sources: Option<hex_session::service::ResidentFileSet>,
    resources: Option<PreparedDeviceResources>,
    observation: Arc<hex_engine::PreparedPlaybackObservation>,
    metadata: ResidentPublicationMetadata,
    policy: ResidentPublicationPolicy,
}

#[derive(Default)]
pub(super) struct Resident {
    pub(super) pending: Option<Pending>,
    pub(super) current_submission: Option<ResidentRuntimeLoop>,
    pub(super) active_live_preview: Option<(
        hex_session::device_gesture::GestureKey,
        hex_audio::live_parameter_preview::Target,
    )>,
    pub(super) capture_target: Option<hex_engine::NativeParameterInputTarget>,
    pub(super) applied_loop: Option<ResidentRuntimeLoop>,
    pub(super) retired: Option<DeviceResourcePublication>,
    pub(super) paused_monitor: Option<hex_engine::PausedMonitorStorageHold>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) pending_paused_notes: Option<PendingPausedNotes>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    last_paused_notes: Option<(hex_audio::prepared::AppliedAudioSource, u64)>,
    observations: [Option<Arc<hex_engine::PreparedPlaybackObservation>>; RUNTIME_CELLS],
    // Nonowning identity beside each retained observation. Match the callback's
    // actual source, never the newest queued publication, before using Off.
    powered_off_sources: [Option<(
        hex_audio::prepared::AppliedAudioSource,
        hex_audio::prepared::NativeProcessorIdentity,
    )>; RUNTIME_CELLS],
    // Only one exact applied Off fact survives after its projection is unshared.
    // It owns no graph, configuration, meter, source, worker or native receipt.
    active_powered_off: Option<(
        hex_audio::prepared::AppliedAudioSource,
        hex_audio::prepared::NativeProcessorIdentity,
    )>,
    /// Latest exact running Main Power Off and its pass's consumed Stop generation.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) running_powered_off: Option<(hex_audio::prepared::AppliedAudioSource, u64)>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) struct PendingPausedNotes {
    scope: (hex_audio::prepared::AppliedAudioSource, u64),
    deadline: Instant,
    pub(super) effects: Option<plugins::PausedEffects>,
}

#[cfg(all(
    test,
    feature = "allocation-probe",
    target_os = "macos",
    target_arch = "aarch64"
))]
impl PendingPausedNotes {
    pub(super) fn test_stub(source: hex_audio::prepared::AppliedAudioSource) -> Self {
        Self {
            scope: (source, 1),
            deadline: Instant::now() + std::time::Duration::from_secs(1),
            effects: None,
        }
    }
}
impl Resident {
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn powered_off_main(
        &self,
        actual: hex_audio::prepared::AppliedAudioSource,
    ) -> Option<u64> {
        self.powered_off(actual)
            .filter(|identity| identity.owner() == hex_engine::ProcessorChainOwner::Main)
            .map(hex_audio::prepared::NativeProcessorIdentity::device_id)
    }

    pub(super) fn powered_off(
        &self,
        actual: hex_audio::prepared::AppliedAudioSource,
    ) -> Option<hex_audio::prepared::NativeProcessorIdentity> {
        self.powered_off_sources
            .iter()
            .flatten()
            .chain(self.active_powered_off.iter())
            .find_map(|(source, device)| (*source == actual).then_some(*device))
    }
    fn retain_applied_off(&mut self, actual: Option<hex_audio::prepared::AppliedAudioSource>) {
        if let Some(source) = actual {
            self.active_powered_off = self.powered_off(source).map(|device| (source, device));
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if self
                .running_powered_off
                .is_some_and(|(old, _)| old != source)
            {
                self.running_powered_off = None;
            }
        }
    }

    pub(super) fn has_pending_document(&self, context: AudioSourceContext) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.metadata.context == context)
    }

    pub(super) fn poll_live_parameter_preview(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
    ) {
        use hex_audio::live_parameter_preview::Receipt;
        control.live_parameter_preview.retry_pending();
        let active = &mut self.active_live_preview;
        control.live_parameter_preview.drain_receipts(|receipt| {
            #[cfg(all(test, feature = "allocation-probe"))]
            if let Receipt::Applied { target, .. } = receipt
                && active.is_some_and(|(_, current)| current == target)
            {
                super::tests::resident_preview::APPLIED_LIVE_PREVIEWS
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            if let Receipt::Rejected { target, .. } | Receipt::Cleared { target } = receipt
                && active.is_some_and(|(_, current)| current == target)
            {
                *active = None;
            }
        });
    }

    pub(super) fn set_live_parameter_preview(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        batch: impl Into<hex_audio::live_parameter_preview::Value>,
    ) -> bool {
        use hex_audio::live_parameter_preview::Target;
        if self.pending.is_some() {
            return false;
        }
        self.poll_live_parameter_preview(control);
        if !control.supports_live_parameter_preview() {
            return false;
        }
        let Some(source) = control.status.recording_source() else {
            return false;
        };
        if source.context != context {
            return false;
        }
        if self.current_submission.is_some_and(|sub| {
            sub.audio_revision != source.audio_revision
                || sub.output_identity != source.output_identity
        }) {
            return false;
        }
        let target = Target {
            source,
            gesture_serial: key.token,
        };
        if control.live_parameter_preview.set(target, batch).is_ok() {
            self.active_live_preview = Some((key, target));
            true
        } else {
            false
        }
    }

    pub(super) fn clear_live_parameter_preview(
        &mut self,
        control: Option<&mut hex_audio::prepared::PublicationControl>,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        let Some((active_key, target)) = self.active_live_preview else {
            return false;
        };
        if active_key != key || target.source.context != context {
            return false;
        }
        self.active_live_preview = None;
        if let Some(control) = control {
            let _ = control.live_parameter_preview.clear(target);
        }
        true
    }

    pub(super) fn has_live_parameter_preview(
        &self,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.active_live_preview
            .is_some_and(|(active_key, _)| active_key == key)
    }
    /// Stopped cursor and section loop of the retained offline publication.
    pub(super) fn pending_cursor(&self) -> Option<hex_session::service::ArrangementEditPosition> {
        self.pending
            .as_ref()
            .map(|pending| hex_session::service::ArrangementEditPosition {
                frame: pending.playback.position(),
                playing: false,
                section_loop: pending.playback.section_loop(),
            })
    }
    pub(super) fn discard_obsolete_pending_after_restore(&mut self, context: AudioSourceContext) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.metadata.context == context)
        {
            self.pending = None;
        }
    }
    /// A successfully adopted non-resident document supersedes only unpublished old-generation
    /// custody. Actual callback obligations remain in the active/retired book until teardown.
    pub(super) fn discard_obsolete_pending(&mut self, context: hex_engine::AudioSourceContext) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.metadata.context != context)
        {
            self.pending = None;
        }
    }
    pub(super) fn reap_control_owners(&mut self) {
        if self
            .paused_monitor
            .as_ref()
            .is_some_and(|hold| hold.released_on_control())
        {
            self.paused_monitor = None;
        }
        for (index, row) in self.observations.iter_mut().enumerate() {
            if row
                .as_ref()
                .is_some_and(|view| Arc::strong_count(view) == 1)
            {
                *row = None;
                self.powered_off_sources[index] = None;
            }
        }
    }
    fn retired_admission(&self) -> DeviceResourceAdmission<'_> {
        let retired = self.retired.as_ref().map_or(
            DeviceResourceAdmission::default(),
            DeviceResourcePublication::admission_on_control,
        );
        self.paused_monitor
            .as_ref()
            .map_or(retired, |monitor| retired.with_paused_monitor(monitor))
    }
    fn observation_bytes(&self) -> Option<usize> {
        let inline = std::mem::size_of_val(&self.observations)
            .checked_add(std::mem::size_of_val(&self.powered_off_sources))?
            .checked_add(std::mem::size_of_val(&self.active_powered_off))?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let inline = inline.checked_add(std::mem::size_of_val(&self.running_powered_off))?;
        self.observations
            .iter()
            .flatten()
            .try_fold(inline, |bytes, view| {
                bytes.checked_add(view.retained_bytes_on_control()?)
            })
    }
}
/// Classify observations only when the submission belongs to this exact output.
pub(super) fn classify_publication(
    output_identity: u64,
    applied_revision: u64,
    rejected_revision: Option<u64>,
    publication_in_flight: bool,
    submission: Option<ResidentRuntimeLoop>,
) -> ResidentPublicationReadiness {
    let Some(submission) = submission.filter(|tag| tag.output_identity == output_identity) else {
        return ResidentPublicationReadiness::Idle {
            output_identity,
            applied_revision,
            publication_in_flight,
        };
    };
    if submission.audio_revision == applied_revision {
        ResidentPublicationReadiness::Applied {
            submission,
            publication_in_flight,
        }
    } else if rejected_revision == Some(submission.audio_revision) {
        ResidentPublicationReadiness::Refused {
            submission,
            applied_revision,
            publication_in_flight,
        }
    } else {
        ResidentPublicationReadiness::Pending {
            submission,
            applied_revision,
            publication_in_flight,
        }
    }
}

pub(super) fn resident_insert_consent(
    control: &hex_audio::prepared::PublicationControl,
    submission: ResidentGraphSubmission,
) -> Option<hex_audio::prepared::DeviceInsertConsent> {
    let receipt = control.fresh_runtime_receipt(submission.audio_revision)?;
    if receipt.output_identity() != submission.output_identity
        || receipt.context() != Some(submission.context)
    {
        return None;
    }
    control.offer_resident_device_insert_consent(&receipt)
}

mod confirm;
mod paused_monitor;
mod publish;
pub(in crate::native_audio) use publish::ResidentGraphPublication;
#[cfg(test)]
mod tests;
