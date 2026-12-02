//! Admitted worker publication, verified-to-ordinary handoff, and device-insert receipt binding.

use super::super::*;
use super::{AdmittedPublishError, PublicationControl, PublishError, PublishErrorKind};

impl PublicationControl {
    /// Admit the actual current/prospective resource union, then enqueue as the final fallible
    /// prepared-transition step. The caller must reserve canonical commit storage beforehand and
    /// must not report cancellation/rollback after success. Submitted is not callback-applied.
    #[allow(clippy::result_large_err)] // Refusals return the actual graph inline without allocating on failure.
    pub fn publish_with_admission_on_control<E>(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        control_context_generation: u64,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        self.publish_admitted_with_source(
            playback,
            policy,
            control_context_generation,
            None,
            None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
            admit,
        )
    }

    /// Tag the actual admitted ordinary graph with its captured canonical source.
    /// Existing generation-only methods remain unknown to MIDI recording.
    #[allow(clippy::result_large_err)] // Refusals return the actual graph inline without allocating on failure.
    pub fn publish_with_admission_and_source_on_control<E>(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        source_context: hex_engine::AudioSourceContext,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        self.publish_admitted_with_source(
            playback,
            policy,
            source_context.project_generation,
            Some(source_context),
            None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
            admit,
        )
    }

    /// True when this output is combined-configured and still in verified
    /// constructor ownership, so the first ordinary graph must transition via
    /// `publish_ordinary_handoff_from_verified_on_control`.
    pub fn needs_ordinary_handoff_from_verified(&self) -> bool {
        self.status.constructor_mode.load(Acquire)
            && !self.status.ordinary_owner_active.load(Acquire)
            && self.candidate_root.ordinary_streams_configured()
            && self.device_resources.is_some()
    }

    /// Admit and submit a one-way continuous handoff from verified constructor
    /// ownership to ordinary worker-owned resource publication on a
    /// combined-configured output. Preserves the active verified graph and
    /// output while preparing and on refusal; commits ordinary ownership only
    /// when the callback installs this exact graph. After callback install,
    /// verified staging refuses and subsequent ordinary worker publications
    /// reuse this exact output, source root, and resource book.
    #[allow(clippy::result_large_err)] // Refusals return the actual graph inline without allocating on failure.
    pub fn publish_ordinary_handoff_from_verified_on_control<E>(
        &mut self,
        playback: Playback,
        expected_output_identity: u64,
        expected_predecessor: Option<AppliedAudioSource>,
        source_context: hex_engine::AudioSourceContext,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        let refusal = if !self.status.constructor_mode.load(Acquire)
            || !self.candidate_root.ordinary_streams_configured()
            || self.device_resources.is_none()
        {
            Some("ordinary handoff requires a combined-configured output")
        } else if self.status.ordinary_owner_active.load(Acquire) {
            Some("ordinary owner handoff already completed")
        } else if expected_output_identity != self.candidate_root.root_id() {
            Some("ordinary handoff output identity mismatch")
        } else {
            match expected_predecessor {
                Some(predecessor)
                    if predecessor.output_identity != expected_output_identity
                        || self.status.applied_audio_source() != Some(predecessor) =>
                {
                    Some("ordinary handoff predecessor source changed")
                }
                None if self.status.applied_audio_source().is_some()
                    || self.status.applied_revision.load(Acquire) != 0 =>
                {
                    Some("ordinary handoff requires its exact active verified source")
                }
                _ => None,
            }
        };
        if let Some(reason) = refusal {
            return Err(AdmittedPublishError::Publication(PublishError {
                kind: PublishErrorKind::Other,
                reason,
                playback,
            }));
        }
        self.publish_admitted_with_source(
            playback,
            PublicationPolicy::HandoffFromVerified {
                predecessor: expected_predecessor,
            },
            source_context.project_generation,
            Some(source_context),
            None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
            admit,
        )
    }

    /// Bind a device insert's exact receipt after preparation and before the
    /// graph becomes visible to the callback. The attempt deadline also bounds
    /// the callback's apply decision.
    #[allow(clippy::result_large_err)] // Refusals return the actual graph inline without allocating on failure.
    pub fn publish_device_insert_with_receipt_on_control<E>(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        source_context: hex_engine::AudioSourceContext,
        preparation_deadline: Instant,
        mut bind_receipt: impl FnMut(&CancellablePublicationReceipt),
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        if !matches!(policy, PublicationPolicy::DeviceInsert { .. }) {
            return Err(AdmittedPublishError::Publication(PublishError {
                kind: PublishErrorKind::Other,
                reason: "receipt binding requires a device insert",
                playback,
            }));
        }
        self.publish_admitted_with_source(
            playback,
            policy,
            source_context.project_generation,
            Some(source_context),
            Some(FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                bind: &mut bind_receipt,
                approved: None,
                preparation_deadline,
            })),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
            admit,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::result_large_err)] // One accounted publication with optional native/receipt inputs; refusals return the graph inline.
    pub(in crate::prepared) fn publish_admitted_with_source<E>(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        control_context_generation: u64,
        source_context: Option<hex_engine::AudioSourceContext>,
        admission: Option<FencedAdmission<'_>>,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] native_continuation: Option<
            hex_plugin_host::transport::ParameterInputSource,
        >,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        let Some(mut resources) = self.device_resources.take() else {
            return Err(AdmittedPublishError::Publication(PublishError {
                kind: PublishErrorKind::Other,
                reason: "ordinary worker publication is not configured",
                playback,
            }));
        };
        let legacy_pcm = playback
            .resident_pcm_capacity_frames()
            .and_then(|frames| self.legacy_pcm_frames.checked_add(frames));
        let result = if legacy_pcm.is_some() {
            resources.publish_admitted_on_control(playback, |playback, view| {
                if let Err(reason) = admit(view) {
                    return Err(AdmittedPublishError::Admission { reason, playback });
                }
                self.publish_unaccounted_with_native_continuation(
                    playback,
                    policy,
                    control_context_generation,
                    true,
                    false,
                    source_context,
                    admission,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    native_continuation,
                )
                .map_err(AdmittedPublishError::Publication)
            }).map_err(|error| match error {
                hex_engine::native_device_resources::DeviceResourcePublishError::Resources { playback, .. } =>
                    AdmittedPublishError::Publication(PublishError { kind: PublishErrorKind::Other, reason: "device resource publication storage reservation exceeded", playback }),
                hex_engine::native_device_resources::DeviceResourcePublishError::Publication(error) => error,
            })
        } else {
            Err(AdmittedPublishError::Publication(PublishError {
                kind: PublishErrorKind::Other,
                reason: "resident pcm obligation unavailable or overflowing",
                playback,
            }))
        };
        self.device_resources = Some(resources);
        result
    }
}
