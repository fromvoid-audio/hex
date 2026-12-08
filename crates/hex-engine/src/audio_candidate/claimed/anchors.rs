//! Control-side constructor splitting, anchor matching, tempo-cut planning,
//! and disposal for claimed audio candidates.
use super::*;

impl AudioCandidateOwner {
    /// Prepare a `PausedTrackMonitor` directly against this candidate's sealed
    /// `PreparedRevision` without exposing a detached revision handle.
    pub fn prepare_paused_track_monitor_on_control(
        &self,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        track: hex_project::TrackId,
        max_runtime_bytes: usize,
    ) -> Result<crate::PausedTrackMonitor, crate::SessionPlaybackError> {
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::SessionPlaybackError::InvalidCommand)?;
        let revision = runtime
            .playback
            .prepared_revision()
            .ok_or(crate::SessionPlaybackError::InvalidCommand)?;
        match resources {
            Some(resources) => crate::PausedTrackMonitor::prepare_resident_on_control(
                std::sync::Arc::clone(revision),
                resources,
                track,
                max_runtime_bytes,
            ),
            None => crate::PausedTrackMonitor::prepare_on_control(
                std::sync::Arc::clone(revision),
                track,
                max_runtime_bytes,
            ),
        }
    }

    /// All reported refusals precede owner movement. Box allocation follows the
    /// existing control-side fatal-OOM convention. The host must preflight and
    /// charge this wrapper plus all simultaneous anchor/runtime storage first.
    pub fn split_constructor_on_control(
        self,
    ) -> Result<
        (ClaimedAudioCandidateRuntime, AudioCandidateAnchors),
        Box<AudioCandidateSplitRefusal>,
    > {
        match self.prepare_constructor_split() {
            Ok(state) => Ok(self.commit_constructor_split(state)),
            Err(reason) => Err(Box::new(AudioCandidateSplitRefusal {
                reason,
                owner: self,
            })),
        }
    }
    fn prepare_constructor_split(&self) -> Result<Box<ClaimedState>, AudioStorageError> {
        if self.inner.phase != AudioCandidateDisposalPhase::Owned
            || self.inner.runtime_receipt.is_some()
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        self.inner.validate_groups()?;
        self.inner.validate_fresh_origins()?;
        let state = Box::new(ClaimedState {
            identity: self.identity(),
            source_context: self.source_context(),
            runtime: None,
            groups: Vec::new(),
            journal: Vec::new(),
            phase: ClaimedPhase::Current,
            first_panic: None,
            owned_runtime_bytes: self.inner.constructor_data.map(|s| s.owned_runtime_bytes),
        });
        let _actual_wrapper_bytes = state.wrapper_storage_bytes();
        Ok(state)
    }
    fn commit_constructor_split(
        mut self,
        mut state: Box<ClaimedState>,
    ) -> (ClaimedAudioCandidateRuntime, AudioCandidateAnchors) {
        // Only fixed moves after every check/allocation. The actual Runtime Box
        // and the original outer preparation wrapper both keep their addresses.
        state.runtime = self.inner.runtime.take();
        state.groups = std::mem::take(&mut self.inner.groups);
        state.journal = std::mem::take(&mut self.inner.journal);
        self.inner.phase = AudioCandidateDisposalPhase::Leased;
        (
            ClaimedAudioCandidateRuntime { inner: state },
            AudioCandidateAnchors { owner: self },
        )
    }
}
impl AudioCandidatePreparation {
    /// Final transfer to the native host's already-reserved publication receiver.
    /// Every fallible validation/allocation borrows the rooted owner; an error
    /// leaves it in this cell. The caller must immediately retain BOTH resulting
    /// halves before granting any installation authority.
    pub fn split_for_publication_on_control(
        &mut self,
    ) -> Result<(ClaimedAudioCandidateRuntime, AudioCandidateAnchors), AudioStorageError> {
        let state = self
            .owner_on_control()
            .ok_or(AudioStorageError::SourceMismatch)?
            .prepare_constructor_split()?;
        let owner = self
            .take_preflighted_owner()
            .ok_or(AudioStorageError::SourceMismatch)?;
        Ok(owner.commit_constructor_split(state))
    }
}
impl AudioCandidateAnchors {
    pub fn constructor_claims<'a>(
        &'a self,
        runtime: &'a ClaimedAudioCandidateRuntime,
    ) -> Option<AudioCandidateConstructorClaims<'a>> {
        if !self.matches_current(runtime)
            || self.owner.inner.constructor_data.is_none()
            || runtime.inner.phase != ClaimedPhase::Current
            || !runtime
                .inner
                .runtime
                .as_ref()?
                .playback
                .candidate_constructor_is_fresh()
            || runtime
                .inner
                .groups
                .iter()
                .enumerate()
                .any(|(member, group)| {
                    group.closed
                        || group.origin
                            != group.present.then_some(groups::Origin {
                                runtime: self.identity(),
                                member,
                            })
                })
        {
            return None;
        }
        Some(AudioCandidateConstructorClaims {
            anchors: self,
            runtime,
        })
    }
    pub fn identity(&self) -> AudioCandidateIdentity {
        self.owner.identity()
    }
    pub fn preparation(&self) -> &AudioPreparationCustody {
        self.owner.preparation()
    }
    pub fn matches_current(&self, runtime: &ClaimedAudioCandidateRuntime) -> bool {
        if self.identity() != runtime.identity()
            || self.owner.source_context() != runtime.source_context()
            || self.owner.inner.phase != AudioCandidateDisposalPhase::Leased
        {
            return false;
        }
        let Ok(root) = self
            .owner
            .inner
            .custody
            .candidate_root_view(&self.owner.inner.token)
        else {
            return false;
        };
        runtime
            .inner
            .runtime
            .as_ref()
            .and_then(|r| r.playback.prepared_revision())
            .is_some_and(|r| std::sync::Arc::ptr_eq(r, root))
    }
    /// Prepare a cut from these two actual constructor roots on control.
    /// The plan borrows their allocation identities weakly; the host still
    /// owns graph admission, the live transport fence and all page custody.
    pub fn prepare_tempo_successor_on_control(
        &self,
        successor: &Self,
        arrangement_frame: u64,
        performance_frame: u64,
        loop_state: crate::session_playback::ArrangementLoopState,
        cut_performance_frame: u64,
    ) -> Result<crate::session_playback::PreparedTempoAnchor, crate::SessionPlaybackError> {
        if successor.owner.phase() != AudioCandidateDisposalPhase::Leased {
            return Err(crate::SessionPlaybackError::InvalidCommand);
        }
        self.prepare_tempo_cut_for_owner(
            &successor.owner,
            arrangement_frame,
            performance_frame,
            loop_state,
            cut_performance_frame,
        )
    }

    /// Bind the planned cut before publication splits the successor's owner.
    pub fn prepare_tempo_cut_for_preparation(
        &self,
        successor: &AudioCandidateOwner,
        arrangement_frame: u64,
        performance_frame: u64,
        loop_state: crate::session_playback::ArrangementLoopState,
        cut_performance_frame: u64,
    ) -> Result<crate::session_playback::PreparedTempoAnchor, crate::SessionPlaybackError> {
        if successor.phase() != AudioCandidateDisposalPhase::Owned {
            return Err(crate::SessionPlaybackError::InvalidCommand);
        }
        self.prepare_tempo_cut_for_owner(
            successor,
            arrangement_frame,
            performance_frame,
            loop_state,
            cut_performance_frame,
        )
    }

    fn prepare_tempo_cut_for_owner(
        &self,
        successor: &AudioCandidateOwner,
        arrangement_frame: u64,
        performance_frame: u64,
        loop_state: crate::session_playback::ArrangementLoopState,
        cut_performance_frame: u64,
    ) -> Result<crate::session_playback::PreparedTempoAnchor, crate::SessionPlaybackError> {
        let invalid = crate::SessionPlaybackError::InvalidCommand;
        if self.identity() == successor.identity()
            || self.owner.phase() != AudioCandidateDisposalPhase::Leased
        {
            return Err(invalid);
        }
        let revision = |owner: &AudioCandidateOwner| {
            owner
                .inner
                .custody
                .candidate_root_view(&owner.inner.token)
                .map(std::sync::Arc::clone)
                .map_err(|_| invalid)
        };
        let previous = revision(&self.owner)?;
        let candidate = revision(successor)?;
        if !candidate.can_schedule_ordinary_tempo_edit_from(&previous) {
            return Err(invalid);
        }
        crate::session_playback::PreparedTempoAnchor::prepare_from_running_observation(
            previous,
            candidate,
            arrangement_frame,
            performance_frame,
            loop_state,
            cut_performance_frame,
        )
        .map(|anchor| {
            anchor.bind_claimed_pair(crate::session_playback::ClaimedTempoPair {
                previous: self.identity(),
                candidate: successor.identity(),
            })
        })
    }

    pub fn original_runtime_disposed(&self) -> bool {
        self.owner.inner.archive.original_disposed
    }
    pub fn all_origins_closed(&self) -> bool {
        self.owner.inner.archive.all_closed()
    }
    /// Normal runtime proof must already have been atomically ingested into
    /// every actual origin anchor. No scalar identity can authorize this step.
    pub fn finish_disposal_on_control(
        &mut self,
    ) -> Result<AudioCandidateDisposed, AudioStorageError> {
        if self.owner.inner.phase == AudioCandidateDisposalPhase::Leased
            && self.owner.inner.archive.all_closed()
        {
            self.owner.inner.phase = AudioCandidateDisposalPhase::RootsCleaning;
        }
        self.owner.finish_disposal_on_control()
    }
    pub fn recover_inputs_on_control(&mut self) -> Option<OwnedAudioInputs> {
        self.owner.recover_inputs_on_control()
    }
    pub fn dispose_original_inputs_on_control(&mut self) -> Result<(), AudioStorageError> {
        self.owner.dispose_original_inputs_on_control()
    }
}
