//! Candidate preparation execution, current-sampler adoption preflight, and explicit cleanup
//! for `AudioCandidatePreparation`.

use super::super::*;
use super::AudioCandidatePreparation;
use hex_project::Project;

impl AudioCandidatePreparation {
    /// Low-level exact Project/context bridge. Session snapshots call this with
    /// their paired canonical Project and counters; numbers grant no custody.
    pub fn prepare_on_control(
        &mut self,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
    ) -> Result<(), AudioStorageError> {
        self.prepare_with_sampler(project, source_generation, context, None, None, None)
    }

    /// Explicit closed native CURRENT construction from already copied original
    /// PCM. Generic audio-only preparation still refuses resourceful graphs.
    pub fn prepare_current_sampler_on_control(
        &mut self,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        hash_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(), AudioStorageError> {
        self.prepare_with_sampler(
            project,
            source_generation,
            context,
            Some((hash_frames, cancel)),
            None,
            None,
        )
    }

    /// Closed effect metadata preparation. Definitions are borrowed only for
    /// scalar foreign facts; source/worker/endpoint custody remains with audio.
    /// The optional original sampler work uses the same current source bank.
    pub fn prepare_with_effect_registry_on_control(
        &mut self,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
    ) -> Result<(), AudioStorageError> {
        self.prepare_with_sampler(
            project,
            source_generation,
            context,
            sampler,
            Some(effects),
            None,
        )
    }

    /// Prepare one transient native input through the same original-bank custody.
    /// No authored points, provider owner or publication authority are fabricated.
    pub fn prepare_with_effect_registry_and_native_parameter_input_on_control(
        &mut self,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
        input: crate::device_automation::NativeParameterInputTarget,
    ) -> Result<(), AudioStorageError> {
        self.prepare_with_sampler(
            project,
            source_generation,
            context,
            sampler,
            Some(effects),
            Some(input),
        )
    }

    fn prepare_with_sampler(
        &mut self,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
        effects: Option<&hex_lattice::NativeDeviceRegistry<'_>>,
        native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    ) -> Result<(), AudioStorageError> {
        if native_input.is_some() && effects.is_none() {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        if self.failed
            || self.cleaning
            || self.complete
            || self.owner.is_some()
            || self.resident_draft.capacity() != 0
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.bank.is_none() && self.token.is_none() {
            OwnedAudioInputs::try_new_with_derived_in_place(
                &mut self.sources,
                self.reservation,
                &mut self.bank,
            )?;
        }
        let custody = self
            .custody
            .as_mut()
            .ok_or(AudioStorageError::SourceMismatch)?;
        if self.token.is_none() {
            self.token = Some(
                if let Some(effects) = effects {
                    if native_input.is_some() {
                        custody.begin_effect_revision_with_input_in_place_on_control(
                            project,
                            source_generation,
                            context,
                            &mut self.bank,
                            crate::audio_preparation::EffectRevisionResources {
                                sampler,
                                effects,
                                native_input,
                            },
                        )
                    } else {
                        custody.begin_effect_revision_in_place_on_control(
                            project,
                            source_generation,
                            context,
                            &mut self.bank,
                            sampler,
                            effects,
                        )
                    }
                } else {
                    match sampler {
                        Some((work, cancel)) => custody.begin_current_sampler_in_place_on_control(
                            project,
                            source_generation,
                            context,
                            &mut self.bank,
                            work,
                            cancel,
                        ),
                        None => custody.begin_prepared_revision_in_place_on_control(
                            project,
                            source_generation,
                            context,
                            &mut self.bank,
                        ),
                    }
                }
                .map_err(|refused| refused.reason)?,
            );
        }
        let draft = self
            .draft
            .as_mut()
            .ok_or(AudioStorageError::SourceMismatch)?;
        draft.prepare_on_control(
            custody,
            self.token
                .as_ref()
                .ok_or(AudioStorageError::SourceMismatch)?,
        )?;
        draft.finish_on_control(&mut self.custody, &mut self.token, &mut self.owner)
    }

    /// Scalar test observation of the actual rooted collection backing; never
    /// an owner, source accessor or publication capability.
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_source_collection_identity(&self) -> (usize, usize) {
        (self.sources.as_ptr() as usize, self.sources.capacity())
    }

    /// Correlation only, never an owner/source or native admission capability.
    pub fn current_sampler_context(&self) -> Option<crate::AudioSourceContext> {
        let owner = self.owner.as_ref()?;
        owner.inner.runtime.as_ref()?.sampler_sources.as_ref()?;
        owner.source_context()
    }

    /// Actual resident PCM backing in this completed native constructor. This
    /// scalar observes capacity and grants no ownership or retirement authority.
    pub fn current_sampler_pcm_capacity_frames(&self) -> Result<u64, AudioStorageError> {
        self.owner
            .as_ref()
            .ok_or(AudioStorageError::SourceMismatch)?
            .inner
            .custody
            .native_sampler_pcm_capacity_frames()
    }

    pub fn resident_pcm_capacity_frames(&self) -> Result<u64, AudioStorageError> {
        self.owner
            .as_ref()
            .ok_or(AudioStorageError::SourceMismatch)?
            .inner
            .custody
            .resident_pcm_capacity_frames()
    }

    /// Validate an intact, never-published resident CURRENT constructor before
    /// a destination native Root takes the opaque cell. Refusal retains it.
    pub fn preflight_current_sampler_adoption_on_control(
        &mut self,
        context: crate::AudioSourceContext,
        sample_rate: u32,
        source_capacity: usize,
        ledger: crate::AudioStorageLedgerReservation,
        external_runtime_bytes: usize,
    ) -> Result<super::super::AudioCandidateConstructorSummary, AudioStorageError> {
        if self.failed
            || self.cleaning
            || self.complete
            || self.owner_runtime_done
            || self.first_panic.is_some()
            || self.failed_incomplete()
            || self.bank.is_some()
            || self.custody.is_some()
            || self.token.is_some()
            || self.sources.capacity() != 0
            || self.resident_draft.capacity() != 0
            || self.draft.as_ref().is_none_or(|d| !d.transferred_empty())
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        let owner = self
            .owner
            .as_mut()
            .ok_or(AudioStorageError::SourceMismatch)?;
        if owner
            .inner
            .custody
            .native_sampler_source_capacity()
            .is_none_or(|n| n > source_capacity)
            || owner.source_context() != Some(context)
            || owner.sample_rate() != sample_rate
            || owner.phase() != AudioCandidateDisposalPhase::Owned
            || owner.streamed_sources().next().is_some()
            || owner
                .inner
                .runtime
                .as_ref()
                .is_none_or(|r| r.sampler_sources.is_none())
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        owner.seal_constructor_with_runtime_storage_on_control(ledger, external_runtime_bytes)
    }

    pub(in crate::audio_candidate) fn take_preflighted_owner(
        &mut self,
    ) -> Option<AudioCandidateOwner> {
        self.owner.take()
    }

    pub fn owner_on_control(&mut self) -> Option<&mut AudioCandidateOwner> {
        self.owner.as_mut()
    }

    pub fn failed_incomplete(&self) -> bool {
        self.failed
            || self
                .draft
                .as_ref()
                .is_some_and(AudioCandidateDraft::failed_incomplete)
            || self
                .custody
                .as_ref()
                .is_some_and(|c| c.phase() == AudioPreparationPhase::FailedIncomplete)
            || self
                .owner
                .as_ref()
                .is_some_and(|o| o.phase() == AudioCandidateDisposalPhase::FailedIncomplete)
    }

    /// Explicit cleanup of unpublished work; no NeverInstalled/Returned receipt
    /// exists because this owner has not crossed a publication queue boundary.
    /// Includes the emptied draft/custody wrappers and original source backing.
    pub fn cleanup_on_control(&mut self) -> Result<(), AudioStorageError> {
        if self.complete {
            return Ok(());
        }
        if self.failed_incomplete() || self.cleaning {
            return Err(AudioStorageError::UnknownStorage);
        }
        self.cleaning = true;
        match catch_unwind(AssertUnwindSafe(|| {
            if let Some(owner) = self.owner.as_mut() {
                if !self.owner_runtime_done {
                    owner.dispose_on_control()?;
                    self.owner_runtime_done = true;
                }
                owner.dispose_original_inputs_on_control()?;
            }
            drop(self.owner.take());
            if let Some(draft) = self.draft.as_mut() {
                draft.dispose_on_control()?;
            }
            drop(self.draft.take());
            if let Some(custody) = self.custody.as_mut() {
                custody.close_on_control();
                custody.cleanup_on_control();
                if custody.phase() == AudioPreparationPhase::FailedIncomplete {
                    return Err(AudioStorageError::UnknownStorage);
                }
                if let Some(token) = self.token.as_ref() {
                    if self.bank.is_some() {
                        return Err(AudioStorageError::SourceMismatch);
                    }
                    self.bank = Some(
                        custody
                            .recover_on_control(token)
                            .ok_or(AudioStorageError::SourceMismatch)?,
                    );
                } else if custody.phase() != AudioPreparationPhase::Vacant {
                    return Err(AudioStorageError::SourceMismatch);
                }
            }
            drop(self.custody.take());
            self.token = None;
            drop(self.bank.take());
            drop(std::mem::take(&mut self.sources));
            drop(std::mem::take(&mut self.resident_draft));
            Ok(())
        })) {
            Ok(Ok(())) => {
                self.cleaning = false;
                self.complete = true;
                Ok(())
            }
            Ok(Err(reason)) => {
                self.failed = true;
                Err(reason)
            }
            Err(payload) => {
                self.first_panic = Some(payload);
                self.failed = true;
                Err(AudioStorageError::UnknownStorage)
            }
        }
    }
}
