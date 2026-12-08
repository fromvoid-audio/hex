//! Candidate staging, device insert, tempo cut, native epoch, and cancellation on `PublicationControl`.
use crate::prepared::*;

impl PublicationControl {
    /// Recheck both canonical counters for the limited CURRENT path before the
    /// ordinary destination seal/stage. No generation or editor relabel occurs.
    pub fn stage_current_sampler_preparation(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        expected: hex_engine::AudioSourceContext,
    ) -> Result<crate::AudioCandidateTicket, NativeControlError> {
        self.candidate_root
            .check_current_sampler_preparation_context(token, expected)?;
        self.stage_audio_candidate_preparation(token, expected.project_generation)
    }
    /// Queue this exact rooted, completed preparation without returning an owner
    /// to the adapter or releasing/reacquiring its reserved runtime/archive cell.
    /// Busy/refusal retains all construction custody under the same token.
    pub fn stage_audio_candidate_preparation(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        context_generation: u64,
    ) -> Result<crate::AudioCandidateTicket, NativeControlError> {
        self.stage_audio_candidate_preparation_inner(token, context_generation, None, None, |_| {})
    }

    /// Stage a device edit prepared from the exact canonical project revision
    /// on this verified output. Installation is acknowledged after the real
    /// constructor graph and its stream protection move on callback.
    /// Bind the exact receipt on control before the callback can claim it.
    /// The apply decision must also fit the originating preparation deadline,
    /// even if the callback first sees the candidate after that deadline.
    pub fn stage_verified_device_insert(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        context: hex_engine::AudioSourceContext,
        predecessor: AppliedAudioSource,
        approval: Option<DeviceInsertConsent>,
        preparation_deadline: Instant,
        bind_receipt: impl FnOnce(&CancellablePublicationReceipt),
    ) -> Result<(crate::AudioCandidateTicket, CancellablePublicationReceipt), NativeControlError>
    {
        if Instant::now() >= preparation_deadline {
            return Err(NativeControlError::failed(
                "verified graph edit preparation timed out",
            ));
        }
        let stale = "device insert requires the exact installed verified source";
        if !self.status.verified_streaming_mode.load(Acquire)
            || self.status.applied_audio_source() != Some(predecessor)
            || self.status.recording_source() != Some(predecessor)
            || predecessor.output_identity != self.candidate_root.root_id()
            || context.project_generation != predecessor.context.project_generation
            || context.editor_revision <= predecessor.context.editor_revision
            || self.output_transport_reaper.is_some()
        {
            return Err(NativeControlError::failed(stale));
        }
        if approval.is_some_and(|offer| {
            offer.predecessor() != predecessor
                || offer.candidate_context() != context
                || !self.device_insert_consent_is_current(&offer)
        }) {
            return Err(NativeControlError::failed(
                "device insert confirmation is stale",
            ));
        }
        let fence = capture_runtime_fence(&self.status)
            .filter(|fence| fence.expected_active_revision == predecessor.audio_revision)
            .ok_or_else(|| NativeControlError::failed(stale))?;
        if approval.is_some_and(|offer| !offer.matches_fence(fence)) {
            return Err(NativeControlError::failed(
                "device insert confirmation is stale",
            ));
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| NativeControlError::failed("playback revision exhausted"))?;
        let receipt = CancellablePublicationReceipt::new(
            predecessor.output_identity,
            Some(context),
            revision,
            publication_receipt::ReceiptBasis::DeviceInsert(DeviceInsertBasis::new(
                predecessor,
                fence,
                &self.status,
                approval,
                Some(preparation_deadline),
            )),
            fence.route_state_generation,
        );
        let ticket = self.stage_audio_candidate_preparation_inner(
            token,
            context.project_generation,
            None,
            Some(&receipt),
            bind_receipt,
        )?;
        self.latest_fresh_runtime_cancellation = Some(receipt.clone());
        Ok((ticket, receipt))
    }
    /// Schedule a cut for this exact constructor preparation on the running
    /// verified graph. The callback retains the predecessor until the cut
    /// and acknowledges only a completed ownership and page-role transfer.
    pub fn stage_verified_tempo_cut(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        context: hex_engine::AudioSourceContext,
        predecessor: AppliedAudioSource,
        expected_fence: FreshRuntimeFence,
        cut_performance_frame: u64,
    ) -> Result<(crate::AudioCandidateTicket, CancellablePublicationReceipt), NativeControlError>
    {
        let stale = "tempo cut requires the exact running verified source";
        if !self.status.verified_streaming_mode.load(Acquire)
            || self.status.applied_audio_source() != Some(predecessor)
            || self.status.recording_source() != Some(predecessor)
            || predecessor.output_identity != self.candidate_root.root_id()
            || context.project_generation != predecessor.context.project_generation
            || context.editor_revision <= predecessor.context.editor_revision
            || self.output_transport_reaper.is_some()
        {
            return Err(NativeControlError::failed(stale));
        }
        let (observation, fence) = self
            .capture_running_transport_fence()
            .filter(|(observation, fence)| {
                *fence == expected_fence
                    && observation.audio_revision == predecessor.audio_revision
                    && observation.control_generation == predecessor.context.project_generation
                    && observation.performance_frame < cut_performance_frame
            })
            .ok_or_else(|| NativeControlError::failed(stale))?;
        let anchor =
            self.candidate_root
                .prepare_tempo_cut(token, observation, cut_performance_frame)?;
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| NativeControlError::failed("playback revision exhausted"))?;
        let receipt = CancellablePublicationReceipt::new(
            predecessor.output_identity,
            Some(context),
            revision,
            publication_receipt::ReceiptBasis::TempoCut(FencedTempoCut {
                anchor,
                fence,
                output_identity: predecessor.output_identity,
                control_generation: observation.control_generation,
                performance_frame: cut_performance_frame,
            }),
            fence.route_state_generation,
        );
        let ticket = self.stage_audio_candidate_preparation_inner(
            token,
            context.project_generation,
            None,
            Some(&receipt),
            |_| {},
        )?;
        self.latest_fresh_runtime_cancellation = Some(receipt.clone());
        Ok((ticket, receipt))
    }

    /// Publish the successor of this exact native Stop gate. Root validates the
    /// prepared owner's unchanged canonical context under its original custody.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn stage_native_epoch_preparation(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        fence: StoppedEditFence,
    ) -> Result<crate::AudioCandidateTicket, NativeControlError> {
        let context = self
            .status
            .sampler_edit
            .native_epoch_context(fence)
            .filter(|_| self.stopped_edit_fence_state(fence) == StoppedEditFenceState::Ready)
            .ok_or_else(|| NativeControlError::failed("native epoch fence is not ready"))?;
        if self.status.applied_audio_source().is_some() {
            return Err(NativeControlError::failed(
                "native epoch old runtime has not returned",
            ));
        }
        self.stage_audio_candidate_preparation_inner(
            token,
            context.project_generation,
            Some(context),
            None,
            |_| {},
        )
    }
    fn stage_audio_candidate_preparation_inner(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        context_generation: u64,
        expected_context: Option<hex_engine::AudioSourceContext>,
        receipt: Option<&CancellablePublicationReceipt>,
        bind_receipt: impl FnOnce(&CancellablePublicationReceipt),
    ) -> Result<crate::AudioCandidateTicket, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "candidate native custody unavailable",
            ));
        }
        if self.status.ordinary_owner_active.load(Acquire) {
            return Err(NativeControlError::failed(
                "verified publication ended after ordinary handoff",
            ));
        }
        if self.status.sampler_edit.native_epoch_active() && expected_context.is_none() {
            return Err(NativeControlError::failed(
                "native epoch publication requires its exact ready fence",
            ));
        }
        if self.revision == u64::MAX {
            return Err(NativeControlError::failed("playback revision exhausted"));
        }
        let reserved = if expected_context.is_some() {
            self.status
                .publication_pending
                .reserve_native_epoch_publication()
        } else {
            self.status.publication_pending.reserve_publication()
        };
        if !reserved {
            return Err(NativeControlError::failed(
                "playback publication already pending",
            ));
        }
        let Ok(chunk) = self.publications.write_chunk_uninit(1) else {
            self.status.publication_pending.store(false, Release);
            return Err(NativeControlError::failed(
                "candidate publication queue is full",
            ));
        };
        let revision = self.revision + 1;
        let header = (
            revision,
            context_generation,
            PublicationPolicy::InheritRuntime,
        );
        match self.candidate_root.stage_runtime_preparation(
            token,
            self.rate,
            header,
            expected_context.or_else(|| receipt.and_then(CancellablePublicationReceipt::context)),
            |mut queued| {
                if let Some(receipt) = receipt {
                    queued.bind_receipt(PublicationReceiptOwner(receipt.clone()));
                    bind_receipt(receipt);
                }
                chunk.fill_from_iter(std::iter::once(QueuedPublication::Eligible(queued)));
            },
        ) {
            Ok(ticket) => {
                self.candidate_root.set_stream_domains_idle(false);
                self.revision = revision;
                self.status.submitted_revision.store(revision, Release);
                Ok(ticket)
            }
            Err(reason) => {
                self.status.publication_pending.store(false, Release);
                Err(reason)
            }
        }
    }
    pub fn cancel_audio_candidate_preparation(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
    ) -> bool {
        self.candidate_root.cancel_runtime_preparation(token)
    }
    /// Cancel this exact retained slot/incarnation before its callback apply
    /// decision. No owning handle or per-call allocation escapes the Root.
    pub fn cancel_audio_candidate(
        &self,
        ticket: &crate::AudioCandidateTicket,
    ) -> crate::AudioCandidateCancellationResult {
        self.candidate_root.cancel_eligible(ticket)
    }
    /// Queue acceptance is distinct from installation and its applied ACK.
    /// Every synchronous refusal returns the original owner and domain Vec;
    /// after acceptance the Root retains anchors through physical disposal and
    /// original-bank report consumption, including abandoned Control custody.
    pub fn stage_eligible_audio_candidate(
        &mut self,
        mut owner: hex_engine::AudioCandidateOwner,
        domains: Vec<crate::AudioCandidateDomainToken>,
        policy: PublicationPolicy,
        context_generation: u64,
    ) -> Result<crate::AudioCandidateTicket, crate::AudioCandidateEligibleStageRefusal> {
        let reason = if !self.native_custody || self.status.closing.load(Acquire) {
            Some("candidate native custody unavailable")
        } else if self.status.ordinary_owner_active.load(Acquire) {
            Some("verified publication ended after ordinary handoff")
        } else if self.status.sampler_edit.native_epoch_active() {
            Some("native epoch publication requires its exact ready fence")
        } else if owner.sample_rate() != self.rate
            || owner.phase() != hex_engine::AudioCandidateDisposalPhase::Owned
        {
            Some("candidate constructor rate or phase differs")
        } else if policy != PublicationPolicy::InheritRuntime {
            Some("constructor fresh-runtime policy is not supported")
        } else if self.status.publication_pending.recording_active() {
            Some("finish recording before replacing playback")
        } else if self.revision == u64::MAX {
            Some("playback revision exhausted")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(crate::AudioCandidateEligibleStageRefusal {
                reason,
                owner,
                domains,
            });
        }
        let summary = match self
            .candidate_root
            .seal_publication(&mut owner, domains.capacity())
        {
            Ok(summary) => summary,
            Err(reason) => {
                return Err(crate::AudioCandidateEligibleStageRefusal {
                    reason,
                    owner,
                    domains,
                });
            }
        };
        if !self.status.publication_pending.reserve_publication() {
            return Err(crate::AudioCandidateEligibleStageRefusal {
                reason: "playback publication already pending",
                owner,
                domains,
            });
        }
        let Ok(chunk) = self.publications.write_chunk_uninit(1) else {
            self.status.publication_pending.store(false, Release);
            return Err(crate::AudioCandidateEligibleStageRefusal {
                reason: "candidate publication queue is full",
                owner,
                domains,
            });
        };
        let revision = self.revision + 1;
        // The actual ring slot is already reserved; fill is nonfallible. Root
        // holds the same terminal barrier through split and this final move.
        match self.candidate_root.stage_eligible(
            owner,
            domains,
            (revision, context_generation, policy),
            summary,
            |queued| {
                chunk.fill_from_iter(std::iter::once(QueuedPublication::Eligible(queued)));
            },
        ) {
            Ok(ticket) => {
                self.candidate_root.set_stream_domains_idle(false);
                self.revision = revision;
                self.status.submitted_revision.store(revision, Release);
                Ok(ticket)
            }
            Err(refused) => {
                self.status.publication_pending.store(false, Release);
                Err(refused)
            }
        }
    }
}
