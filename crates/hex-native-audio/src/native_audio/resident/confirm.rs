use super::*;

impl NativeAudioSink {
    pub(in super::super) fn reap_resident_control_owners(&mut self) {
        let actual = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .and_then(|control| {
                // Reclaim callback-retired graphs first so their observations
                // can drop to strong_count == 1 before capacity checks run.
                control.reclaim();
                control.status.recording_source()
            });
        self.resident.retain_applied_off(actual);
        self.resident.reap_control_owners();
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in super::super) fn applied_powered_off_main(
        &mut self,
        context: AudioSourceContext,
    ) -> Option<u64> {
        self.applied_powered_off(context)
            .filter(|identity| identity.owner() == hex_engine::ProcessorChainOwner::Main)
            .map(hex_audio::prepared::NativeProcessorIdentity::device_id)
    }

    pub(in super::super) fn applied_powered_off(
        &mut self,
        context: AudioSourceContext,
    ) -> Option<hex_audio::prepared::NativeProcessorIdentity> {
        let actual = self
            .output
            .as_mut()?
            .publication
            .control()?
            .status
            .recording_source()?;
        if actual.context != context {
            return None;
        }
        self.resident.retain_applied_off(Some(actual));
        self.resident.powered_off(actual)
    }

    pub(in super::super) fn offer_resident_device_insert_consent(
        &mut self,
        submission: ResidentGraphSubmission,
    ) -> Option<std::time::Instant> {
        let control = self.output.as_mut()?.publication.control()?;
        resident_insert_consent(control, submission).map(|consent| consent.expires_at())
    }

    pub(in super::super) fn retain_device_insert_receipt(
        &mut self,
        submission: ResidentGraphSubmission,
    ) -> Option<Box<dyn DeviceInsertAudioReceipt>> {
        let receipt = self
            .output
            .as_mut()?
            .publication
            .control()?
            .fresh_runtime_receipt(submission.audio_revision)?;
        (receipt.output_identity() == submission.output_identity
            && receipt.context() == Some(submission.context))
        .then(|| {
            Box::new(InsertReceipt {
                submission,
                receipt,
            }) as Box<_>
        })
    }

    /// Match the exact callback terminal before committing a native edit that
    /// requires confirmation. A timed-out graph cannot later install.
    pub(in super::super) fn confirm_resident_edit_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
        operation: &str,
    ) -> Result<(), String> {
        use hex_session::service::ResidentPublicationAcceptance;
        use std::time::{Duration, Instant};

        let ResidentPublicationAcceptance::Submitted {
            output_identity,
            audio_revision,
        } = acceptance
        else {
            return Ok(());
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let control = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .filter(|control| control.output_identity() == Some(output_identity))
                .ok_or_else(|| format!("{operation} lost its audio output"))?;
            let seen = control.control_wake_snapshot();
            let status = &control.status;
            if status.recording_source().is_some_and(|source| {
                source.output_identity == output_identity
                    && source.audio_revision == audio_revision
                    && source.context == context
            }) {
                return Ok(());
            }
            if let Some((revision, reason)) = status.rejected_revision()
                && revision == audio_revision
            {
                return Err(format!(
                    "{operation} playback refused · {}",
                    reason.message()
                ));
            }
            if status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || Instant::now() >= deadline
            {
                // A queued candidate must not install after the editor refuses
                // its revision. Retire this output before reporting loss.
                self.lose_output();
                return Err(format!(
                    "{operation} lost audio confirmation · restart audio"
                ));
            }
            control.wait_control_progress_since(seen, Duration::from_millis(1));
        }
    }

    pub(in super::super) fn reclaim_missed_source_publication(
        &mut self,
        failed: ResidentGraphSubmission,
    ) -> Option<ResidentRuntimeLoop> {
        use std::time::{Duration, Instant};

        let submitted = self.resident.current_submission?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let control = self.output.as_mut()?.publication.control()?;
            let seen = control.control_wake_snapshot();
            let status = &control.status;
            if control.output_identity() != Some(failed.output_identity)
                || !source_page_miss(failed, submitted, status.rejected_revision())
                || status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || self
                    .request_cancellation
                    .as_ref()
                    .is_some_and(hex_session::service::RequestCancellation::is_cancelled)
                || Instant::now() >= deadline
            {
                return None;
            }
            if !status.publication_in_flight() {
                control.reclaim();
                break;
            }
            // Rejection can precede callback release of the single graph slot.
            control.wait_control_progress_since(seen, Duration::from_millis(1));
        }
        self.current_runtime_loop(failed.context)
            .ok()
            .flatten()
            .filter(|previous| {
                previous.output_identity == failed.output_identity
                    && previous.audio_revision != 0
                    && previous.audio_revision < failed.audio_revision
            })
    }

    /// A pending timeout can cancel future installation. Once the callback
    /// wins admission (`Receipt::Applying`), give it a bounded completion window
    /// (or shorter escape on cancellation/fault) and retire the output if audio
    /// stalls so the `hex-session` worker can never loop forever.
    pub(in super::super) fn confirm_tempo_cut(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<ResidentTempoEditOutcome, String> {
        self.confirm_tempo_cut_with_deadlines(
            context,
            acceptance,
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
        )
    }

    pub(super) fn confirm_tempo_cut_with_deadlines(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
        pending_timeout: std::time::Duration,
        applying_timeout: std::time::Duration,
    ) -> Result<ResidentTempoEditOutcome, String> {
        use std::time::{Duration, Instant};
        let ResidentPublicationAcceptance::Submitted {
            output_identity,
            audio_revision,
        } = acceptance
        else {
            return Ok(ResidentTempoEditOutcome::Confirmed);
        };
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .filter(|control| control.output_identity() == Some(output_identity))
            .ok_or("tempo edit lost its audio output")?;
        let Some(receipt) = control.fresh_runtime_receipt(audio_revision) else {
            // Stopped or out-of-scope scheduling uses ordinary publication.
            return Ok(ResidentTempoEditOutcome::Confirmed);
        };
        if receipt.context() != Some(context) || receipt.output_identity() != output_identity {
            return Err("tempo edit receipt differs from its submission".into());
        }
        self.flush_events();
        let pending_deadline = Instant::now() + pending_timeout;
        let mut applying_deadline: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let cancelled = self
                .request_cancellation
                .as_ref()
                .is_some_and(hex_session::service::RequestCancellation::is_cancelled);
            let output_faulted = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .filter(|control| control.output_identity() == Some(output_identity))
                .is_none_or(|control| {
                    control.status.device_fault.load(Acquire)
                        || control.status.render_fault.load(Acquire)
                });
            let seen = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .map(|control| control.control_wake_snapshot());
            match classify_tempo_cut_receipt(
                receipt.state(),
                now,
                pending_deadline,
                &mut applying_deadline,
                applying_timeout,
                cancelled,
                output_faulted,
            ) {
                TempoCutStep::Confirmed => return Ok(ResidentTempoEditOutcome::Confirmed),
                TempoCutStep::MissedCut => {
                    let control = self
                        .output
                        .as_mut()
                        .and_then(|output| output.publication.control())
                        .filter(|control| control.output_identity() == Some(output_identity))
                        .ok_or("tempo edit lost its audio output")?;
                    // The receipt can be terminal just before the callback
                    // returns the graph and releases the publication slot.
                    if !control.status.publication_in_flight() {
                        control.reclaim();
                        return Ok(ResidentTempoEditOutcome::MissedCut);
                    }
                    if now >= pending_deadline {
                        return Err("missed tempo publication did not release its slot".into());
                    }
                }
                TempoCutStep::CancelPending => {
                    receipt.cancel();
                }
                TempoCutStep::RetireStalled(reason) => {
                    self.lose_output();
                    return Err(reason.into());
                }
                TempoCutStep::Fail(reason) => return Err(reason),
                TempoCutStep::Continue => {}
            }
            if let (Some(seen), Some(control)) = (
                seen,
                self.output
                    .as_mut()
                    .and_then(|output| output.publication.control()),
            ) {
                control.wait_control_progress_since(seen, Duration::from_millis(1));
            }
        }
    }

    pub(in super::super) fn resident_publication_readiness(
        &mut self,
    ) -> ResidentPublicationReadiness {
        let Some((output, applied, rejected)) = self.remember_applied_loop() else {
            return ResidentPublicationReadiness::NoOutput;
        };
        let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        else {
            return ResidentPublicationReadiness::NoOutput;
        };
        let publication_in_flight = control.status.publication_in_flight();
        classify_publication(
            output,
            applied,
            rejected,
            publication_in_flight,
            self.resident.current_submission,
        )
    }

    /// Two fixed scalar tags suffice: publication admission allows one pending
    /// graph. Retain the last applied tag when a successor is cancelled/refused.
    /// Only this worker publishes graphs; transport commands cannot mutate a
    /// graph's constructor-owned transient loop. No callback handoff is added.
    pub(super) fn remember_applied_loop(&mut self) -> Option<(u64, u64, Option<u64>)> {
        let control = self.output.as_mut()?.publication.control()?;
        let output = control.output_identity()?;
        let revision = control.status.applied_revision.load(Acquire);
        let rejected = control
            .status
            .rejected_revision()
            .map(|(revision, _)| revision);
        if let Some(submitted) = self.resident.current_submission
            && submitted.output_identity == output
            && submitted.audio_revision == revision
        {
            self.resident.applied_loop = Some(submitted);
        }
        Some((output, revision, rejected))
    }
    pub(in super::super) fn current_runtime_loop(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<Option<ResidentRuntimeLoop>, String> {
        let (output, revision) = match self.resident_publication_readiness() {
            ResidentPublicationReadiness::NoOutput => return Ok(None),
            ResidentPublicationReadiness::Pending { .. } => {
                return Err("playback publication already pending".into());
            }
            ResidentPublicationReadiness::Idle {
                output_identity,
                applied_revision,
                ..
            }
            | ResidentPublicationReadiness::Refused {
                submission:
                    ResidentRuntimeLoop {
                        output_identity, ..
                    },
                applied_revision,
                ..
            } => (output_identity, applied_revision),
            ResidentPublicationReadiness::Applied { submission, .. } => {
                (submission.output_identity, submission.audio_revision)
            }
        };
        if let Some(source) = self.desired.as_ref().map(|source| source.context())
            && (source.project_generation != context.project_generation
                || source.editor_revision > context.editor_revision)
        {
            return Err("resident runtime source changed".into());
        }
        if revision == 0 {
            return Ok(Some(ResidentRuntimeLoop {
                output_identity: output,
                audio_revision: 0,
                source_context: None,
                source_origin: hex_session::service::ResidentSourceOrigin::Unknown,
                section_loop: None,
            }));
        }
        if let Some(verified) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .filter(|control| control.needs_ordinary_handoff_from_verified())
            .and_then(|control| control.status.applied_audio_source())
            .filter(|applied| {
                applied.output_identity == output
                    && applied.audio_revision == revision
                    && applied.context.project_generation == context.project_generation
                    && applied.context.editor_revision <= context.editor_revision
            })
        {
            return Ok(Some(ResidentRuntimeLoop {
                output_identity: output,
                audio_revision: revision,
                source_context: Some(verified.context),
                source_origin: hex_session::service::ResidentSourceOrigin::Unknown,
                section_loop: None,
            }));
        }
        let applied = self
            .resident
            .applied_loop
            .filter(|tag| {
                tag.output_identity == output
                    && tag.audio_revision == revision
                    && tag.source_context.is_some_and(|source| {
                        source.project_generation == context.project_generation
                            && source.editor_revision <= context.editor_revision
                    })
            })
            .ok_or("resident applied loop is not observed")?;
        Ok(Some(applied))
    }
    pub(in super::super) fn resident_runtime_hold(
        &self,
    ) -> Option<hex_session::service::NativeSamplerReservationHold> {
        let active = self
            .output
            .as_ref()
            .and_then(|output| output.publication.unreturned_resident_graphs_on_control());
        if active.is_none()
            && self.resident.retired.is_none()
            && self.resident.pending.is_none()
            && self.resident.observations.iter().all(Option::is_none)
        {
            return None;
        }
        let bytes = (|| {
            let policy = self.policy.as_ref().ok()?;
            let retired = self
                .resident
                .retired
                .as_ref()
                .map_or(0, |book| book.unreturned_graphs_on_control());
            let owners = active.unwrap_or(0).checked_add(retired)?;
            let per_graph = crate::audio_policy::resident_runtime_bytes()
                .checked_add(policy.ordinary_graph_metadata_bytes)?;
            let books = usize::from(active.is_some())
                .checked_add(usize::from(self.resident.retired.is_some()))?;
            let mut bytes = owners
                .checked_mul(per_graph)?
                .checked_add(books.checked_mul(policy.control_backing_quote)?)?;
            if let Some(pending) = &self.resident.pending {
                bytes = bytes
                    .checked_add(
                        pending
                            .playback
                            .accounted_session_runtime_bytes_on_control()?,
                    )?
                    .checked_add(policy.ordinary_graph_metadata_bytes)?;
            }
            bytes.checked_add(self.resident.observation_bytes()?)
        })()
        .unwrap_or(usize::MAX);
        // Original banks and legacy clip capacities are selected by resident_inventory. These
        // scalars cover existing runtime/immutable graph budgets only, with no source projection.
        Some(hex_session::service::NativeSamplerReservationHold {
            retained_bytes: bytes,
            construction_bytes: bytes,
            frames: 0,
            current_context: None,
        })
    }
    pub(in super::super) fn retain_resident_output(&mut self) -> bool {
        let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        else {
            return false;
        };
        if control.unreturned_resident_graphs_on_control().is_none() {
            return false;
        }
        control.suspend_resident_forwarding_pcm();
        if let Some(book) = control.take_device_resource_publication_on_shutdown() {
            // opened_output clears the prior hold only after its constructor acquires the
            // exclusive lease, before any new publication can create this retirement book.
            self.resident.retired = Some(book);
        }
        self.output_hold = Default::default();
        self.ordinary_pcm_frames = 0;
        self.verified.pcm_frames = 0;
        true
    }
    pub(in super::super) fn resident_inventory(&self) -> [DeviceResourceAdmission<'_>; 3] {
        [
            self.output
                .as_ref()
                .and_then(|output| output.publication.device_resource_admission_on_control())
                .unwrap_or_default(),
            self.resident.retired_admission(),
            self.resident
                .pending
                .as_ref()
                .map_or(DeviceResourceAdmission::default(), |pending| {
                    let view = DeviceResourceAdmission::unpublished_on_control(
                        &pending.playback,
                        pending.resources.as_ref(),
                    );
                    pending
                        .file_sources
                        .as_ref()
                        .map_or(view, |files| files.include_requirements(view))
                }),
        ]
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TempoCutStep {
    Confirmed,
    MissedCut,
    CancelPending,
    RetireStalled(&'static str),
    Fail(String),
    Continue,
}

fn classify_tempo_cut_receipt(
    state: hex_audio::prepared::PublicationReceiptState,
    now: std::time::Instant,
    pending_deadline: std::time::Instant,
    applying_deadline: &mut Option<std::time::Instant>,
    applying_timeout: std::time::Duration,
    cancelled: bool,
    output_faulted: bool,
) -> TempoCutStep {
    use hex_audio::prepared::PublicationReceiptState as Receipt;
    match state {
        Receipt::Installed => TempoCutStep::Confirmed,
        Receipt::Refused(hex_engine::PlaybackHandoffRejection::TempoCutMissed) => {
            TempoCutStep::MissedCut
        }
        Receipt::Refused(reason) => TempoCutStep::Fail(reason.message().into()),
        Receipt::Cancelled | Receipt::Expired => {
            TempoCutStep::Fail("tempo edit cancelled before installation".into())
        }
        Receipt::OutputClosed => TempoCutStep::Fail("tempo edit lost its audio output".into()),
        Receipt::Pending => {
            if now >= pending_deadline || cancelled {
                TempoCutStep::CancelPending
            } else {
                TempoCutStep::Continue
            }
        }
        Receipt::Applying => {
            if output_faulted {
                return TempoCutStep::RetireStalled(
                    "tempo edit lost audio confirmation while applying · restart audio",
                );
            }
            let limit = *applying_deadline.get_or_insert_with(|| now + applying_timeout);
            if now >= limit {
                return TempoCutStep::RetireStalled(
                    "tempo edit stalled while applying · restart audio",
                );
            }
            if cancelled && now >= pending_deadline {
                return TempoCutStep::RetireStalled(
                    "tempo edit cancelled while applying · restart audio",
                );
            }
            TempoCutStep::Continue
        }
    }
}

fn source_page_miss(
    failed: ResidentGraphSubmission,
    submitted: ResidentRuntimeLoop,
    rejected: Option<(u64, hex_engine::PlaybackHandoffRejection)>,
) -> bool {
    submitted.output_identity == failed.output_identity
        && submitted.source_origin == hex_session::service::ResidentSourceOrigin::CanonicalCandidate
        && submitted.audio_revision == failed.audio_revision
        && submitted.source_context == Some(failed.context)
        && rejected
            == Some((
                failed.audio_revision,
                hex_engine::PlaybackHandoffRejection::StreamedPagesNotReady,
            ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_audio::prepared::{
        NativeControlError, PublicationReceiptState as Receipt, PublishErrorKind,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn only_the_current_output_context_and_exact_page_miss_allow_a_source_retry() {
        use hex_engine::PlaybackHandoffRejection::{SessionRuntime, StreamedPagesNotReady};
        let context = AudioSourceContext {
            project_generation: 2,
            editor_revision: 4,
        };
        let failed = ResidentGraphSubmission {
            output_identity: 5,
            audio_revision: 8,
            context,
        };
        let current = ResidentRuntimeLoop {
            output_identity: 5,
            audio_revision: 8,
            source_context: Some(context),
            source_origin: hex_session::service::ResidentSourceOrigin::CanonicalCandidate,
            section_loop: None,
        };
        let miss = Some((8, StreamedPagesNotReady));
        assert!(source_page_miss(failed, current, miss));
        assert!(!source_page_miss(failed, current, None));
        assert!(!source_page_miss(
            failed,
            current,
            Some((8, SessionRuntime))
        ));
        assert!(!source_page_miss(
            failed,
            current,
            Some((7, StreamedPagesNotReady))
        ));
        for stale in [
            ResidentRuntimeLoop {
                output_identity: 6,
                ..current
            },
            ResidentRuntimeLoop {
                audio_revision: 9,
                ..current
            },
            ResidentRuntimeLoop {
                source_origin: hex_session::service::ResidentSourceOrigin::DevicePreview,
                ..current
            },
            ResidentRuntimeLoop {
                source_context: Some(AudioSourceContext {
                    project_generation: 3,
                    ..context
                }),
                ..current
            },
        ] {
            assert!(!source_page_miss(failed, stale, miss));
        }
    }

    #[test]
    fn stalled_applying_receipt_retires_output_at_bounded_deadline() {
        let start = Instant::now();
        let pending_deadline = start + Duration::from_millis(50);
        let applying_timeout = Duration::from_millis(20);
        let mut applying_deadline = None;

        // First observation of Applying arms the bounded deadline and continues.
        assert_eq!(
            classify_tempo_cut_receipt(
                Receipt::Applying,
                start,
                pending_deadline,
                &mut applying_deadline,
                applying_timeout,
                false,
                false,
            ),
            TempoCutStep::Continue
        );
        assert!(applying_deadline.is_some());

        // Reaching applying_timeout retires the stalled output instead of looping forever.
        assert!(matches!(
            classify_tempo_cut_receipt(
                Receipt::Applying,
                start + applying_timeout,
                pending_deadline,
                &mut applying_deadline,
                applying_timeout,
                false,
                false,
            ),
            TempoCutStep::RetireStalled(_)
        ));
    }

    #[test]
    fn applying_receipt_retires_immediately_on_output_fault_or_post_deadline_cancel() {
        let start = Instant::now();
        let pending_deadline = start + Duration::from_millis(10);
        let applying_timeout = Duration::from_secs(2);
        let mut applying_deadline = None;

        assert!(matches!(
            classify_tempo_cut_receipt(
                Receipt::Applying,
                start,
                pending_deadline,
                &mut applying_deadline,
                applying_timeout,
                false,
                true,
            ),
            TempoCutStep::RetireStalled(_)
        ));

        assert!(matches!(
            classify_tempo_cut_receipt(
                Receipt::Applying,
                pending_deadline,
                pending_deadline,
                &mut applying_deadline,
                applying_timeout,
                true,
                false,
            ),
            TempoCutStep::RetireStalled(_)
        ));
    }

    #[test]
    fn typed_busy_errors_classify_retryable_conditions_without_string_matching() {
        assert_eq!(
            PublishErrorKind::GraphPreparationBusy,
            PublishErrorKind::GraphPreparationBusy
        );
        assert_ne!(
            PublishErrorKind::GraphPreparationBusy,
            PublishErrorKind::Other
        );
        for busy in [
            NativeControlError::PreparationBusy,
            NativeControlError::SelectionBusy,
            NativeControlError::SourceBusy,
            NativeControlError::CandidatePreparationBusy,
            NativeControlError::ControllerMailboxBusy,
            NativeControlError::ParameterMailboxBusy,
            NativeControlError::CaptureMailboxBusy,
            NativeControlError::EndpointPublicationBusy,
            NativeControlError::EpochPublicationBusy,
            NativeControlError::EditObservationBusy,
            NativeControlError::ParameterObservationBusy,
            NativeControlError::StoppedControlBusy,
            NativeControlError::GuardedEditorWriteBusy,
        ] {
            assert!(busy.is_busy(), "expected busy for {busy:?}");
        }
        assert!(!NativeControlError::failed("native source differs").is_busy());
        assert!(!NativeControlError::failed("terminal error mentioning busy").is_busy());
    }
}
