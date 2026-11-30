//! Pending staged graph-edit polling, confirmation offer, and commit lifecycle.

use super::*;

impl Pending {
    fn insertion_control(&self) -> Option<&PluginEffectControl> {
        self.proposal_control.as_deref().or_else(|| {
            self.plugin
                .as_ref()
                .map(|plugin| plugin.insertion.control.as_ref())
        })
    }

    pub(in crate::service) fn submission(&self) -> Option<ResidentGraphSubmission> {
        match &self.prepared {
            Prepared::Resident(resident) => Some(resident.receipt.0.submission()),
            Prepared::Verified { attempt, .. } => attempt.submission(),
        }
    }

    pub(in crate::service) fn verified_attempt(&self) -> Option<&VerifiedGraphEditAttempt> {
        match &self.prepared {
            Prepared::Verified { attempt, .. } => Some(attempt),
            Prepared::Resident(_) => None,
        }
    }

    pub(in crate::service) fn preparation_error(&self) -> Option<String> {
        let attempt = self.verified_attempt()?;
        match &*attempt.state() {
            VerifiedState::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    pub(in crate::service) fn awaiting_confirmation(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(in crate::service) fn is_live_return_power_off(&self) -> bool {
        matches!(&self.prepared, Prepared::Resident(resident) if resident.live_return_power_off)
    }

    pub(in crate::service) fn cancel_confirmation(&self) {
        if let Some(offer) = self.confirmation.as_ref() {
            offer.cancel();
        }
    }

    pub(in crate::service) fn poll(&self, cancel: bool) -> Option<Progress> {
        let cancel = cancel
            || self
                .insertion_control()
                .is_some_and(PluginEffectControl::is_cancelled);
        if let Some(offer) = self.confirmation.as_ref() {
            if cancel {
                offer.cancel();
                return Some(Progress::Terminal(DeviceInsertAudioState::Cancelled));
            }
            return offer.progress();
        }
        // If the callback already claimed admission, its terminal owns the edit.
        match &self.prepared {
            Prepared::Resident(resident) => resident.receipt.poll(cancel),
            Prepared::Verified { attempt, .. } => attempt.poll(cancel),
        }
    }

    pub(in crate::service) fn offer(
        &mut self,
        sink: &mut dyn WorkerAudioSink,
    ) -> Option<DeviceInsertConfirmation> {
        let operation = self.operation.device()?;
        if self.confirmation.is_some() || self.is_live_return_power_off() {
            return None;
        }
        let submission = self.submission()?;
        let deadline = sink.offer_device_insert_consent(submission)?;
        if self
            .insertion_control()
            .is_some_and(|control| !control.release_refused_insert_receipt(submission))
        {
            return None;
        }
        let offer = DeviceInsertConfirmation::new(submission, deadline, operation);
        self.confirmation = Some(offer.clone());
        Some(offer)
    }

    pub(in crate::service) fn proceed(
        &mut self,
        session: &mut Session,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(), SessionError> {
        let preparation_deadline = device_edit_preparation_deadline();
        let refused = self
            .submission()
            .ok_or(SessionError::Invalid("device insert was not submitted"))?;
        let resident = match &mut self.prepared {
            Prepared::Resident(resident) => resident,
            Prepared::Verified { attempt, .. } => {
                let retry = VerifiedGraphEditAttempt::new(
                    Arc::clone(attempt.source()),
                    attempt.predecessor(),
                    attempt.retiring_gain(),
                    Some(refused),
                    false,
                    attempt.0.hosted_sources,
                    attempt
                        .proposal_control()
                        .cloned()
                        .or_else(|| self.proposal_control.clone()),
                );
                sink.begin_verified_graph_edit(retry.clone())
                    .map_err(SessionError::NativeAudio)?;
                *attempt = retry;
                self.confirmation = None;
                return Ok(());
            }
        };
        let inputs = Inputs {
            device_insert_control: self.proposal_control.as_deref(),
            ..session.resident_seek_inputs(admission, current, None)?
        };
        let metadata = canonical_metadata(&resident.snapshot, refused.context);
        inputs.publish_tagged_with_policy(
            &mut resident.snapshot,
            self.edit.project(),
            sink,
            metadata,
            ResidentPublicationPolicy::DeviceInsert {
                predecessor: resident.predecessor,
                hosted: self.plugin.is_some(),
                stopped_fence: resident.stopped_fence,
                confirmation: Some(refused),
                preparation_deadline,
            },
        )?;
        resident.receipt = Receipt(insert_receipt(&resident.snapshot, sink)?);
        self.confirmation = None;
        Ok(())
    }

    pub(in crate::service) fn commit(
        self,
        session: &mut Session,
        previous: Option<&Snapshot>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>, Option<Snapshot>), SessionError> {
        let created = match self.edit {
            StagedChange::Command(edit) => session.editor.commit_staged_edit(edit)?,
            StagedChange::History(edge) => {
                session.editor.commit_staged_history(edge)?;
                Created::None
            }
        };
        match self.prepared {
            Prepared::Resident(resident) => {
                if let Some(previous) = previous {
                    resident
                        .snapshot
                        .inputs
                        .cancel_retired_from(&previous.inputs);
                }
                Ok((
                    created,
                    Arc::clone(&resident.snapshot.prepared),
                    Some(resident.snapshot),
                ))
            }
            Prepared::Verified {
                editor_revision, ..
            } => Ok((created, editor_revision, None)),
        }
    }
}

pub(super) fn insert_receipt(
    snapshot: &Snapshot,
    sink: &mut dyn WorkerAudioSink,
) -> Result<Box<dyn DeviceInsertAudioReceipt>, SessionError> {
    snapshot
        .submission
        .and_then(|submission| sink.device_insert_receipt(submission))
        .filter(|receipt| Some(receipt.submission()) == snapshot.submission)
        .ok_or(SessionError::Invalid("audio edit receipt unavailable"))
}
