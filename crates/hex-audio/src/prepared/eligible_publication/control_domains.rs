//! Candidate domain preparation, configuration, reservation, and adoption on `PublicationControl`.
use crate::prepared::*;

impl PublicationControl {
    /// Scalar submission observation; callback installation/ACK is separate.
    pub fn submitted_revision(&self) -> u64 {
        self.revision
    }
    /// A negative-only fault/closing observation, never admission authority.
    pub fn audio_candidate_claims_available(&self) -> bool {
        self.candidate_root.eligible_claims_open()
    }
    /// Reserve exact-demand rows per retained runtime before accepting any
    /// source domain or graph. Existing resident callers need not opt in.
    pub fn configure_audio_candidate_streaming(
        &mut self,
        extents_per_domain: usize,
    ) -> Result<(), &'static str> {
        if self.status.client_exposed.load(Acquire)
            || !self.native_custody
            || self.revision != 0
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
        {
            return Err("stream demand requires a vacant native channel");
        }
        self.candidate_root
            .configure_streaming(extents_per_domain)?;
        self.status.verified_streaming_mode.store(true, Release);
        Ok(())
    }

    /// Move the one exact page endpoint into this native channel. Queue pressure
    /// refuses before pair construction; successful late closure stays accepted
    /// in Root cleanup custody and never publishes behind terminal extraction.
    pub fn register_audio_candidate_domain_with_readiness(
        &mut self,
        domain: crate::candidate_catalog::CandidateDomain,
        reservation: hex_stream::StreamReadinessReservation,
    ) -> Result<crate::AudioCandidateDomainToken, Box<crate::AudioCandidateDomainRefusal>> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(Box::new(crate::AudioCandidateDomainRefusal {
                reason: "candidate native custody unavailable",
                domain,
            }));
        }
        let Ok(chunk) = self.publications.write_chunk_uninit(1) else {
            return Err(Box::new(crate::AudioCandidateDomainRefusal {
                reason: "candidate publication queue is full",
                domain,
            }));
        };
        self.candidate_root
            .register_domain_pages(domain, reservation, |pages| {
                chunk.fill_from_iter(std::iter::once(QueuedPublication::Domain(pages)));
            })
    }

    /// Reserve an existing N2 cell and its construction allowance before any
    /// source worker starts. Success means accepted custody even if close won;
    /// it does not mean the catalog is verified or pages can be rendered.
    pub fn begin_audio_candidate_domain_preparation(
        &mut self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        readiness: hex_stream::StreamReadinessReservation,
    ) -> Result<crate::AudioCandidateDomainToken, crate::AudioCandidateDomainStartError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(crate::AudioCandidateDomainStartError::Busy(
                "candidate native custody unavailable",
            ));
        }
        self.candidate_root
            .begin_domain_preparation(config, definitions, readiness)
    }
    /// Move an already admitted granular bank into the same N2 reservation,
    /// pending constructor and readiness/publication handoff as raw sources.
    /// The combined quote covers this bank while retained here; its earlier
    /// control preparation and caller custody remain separate obligations.
    pub fn begin_audio_candidate_granular_domain_preparation(
        &mut self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        granular: hex_stream::GranularWorkerBank,
        readiness: hex_stream::StreamReadinessReservation,
    ) -> Result<crate::AudioCandidateDomainToken, crate::AudioCandidateDomainStartError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(crate::AudioCandidateDomainStartError::Busy(
                "candidate native custody unavailable",
            ));
        }
        self.candidate_root.begin_granular_domain_preparation(
            config,
            definitions,
            granular,
            readiness,
        )
    }
    /// Test-only source-worker hold through the same reserved domain custody.
    #[cfg(feature = "stream-test-support")]
    pub fn begin_audio_candidate_domain_preparation_with_gate(
        &mut self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        readiness: hex_stream::StreamReadinessReservation,
        gate: hex_stream::test_support::PageGate,
    ) -> Result<crate::AudioCandidateDomainToken, crate::AudioCandidateDomainStartError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(crate::AudioCandidateDomainStartError::Busy(
                "candidate native custody unavailable",
            ));
        }
        self.candidate_root
            .begin_domain_preparation_with_gate(config, definitions, readiness, gate)
    }
    /// Poll on the publication worker. Reserve the actual queue entry before
    /// sealing; a ready endpoint cannot escape or be dropped on queue refusal.
    pub fn poll_audio_candidate_domain_preparation(
        &mut self,
        token: crate::AudioCandidateDomainToken,
    ) -> Result<crate::AudioCandidateDomainPreparationProgress, &'static str> {
        let chunk = self
            .publications
            .write_chunk_uninit(1)
            .map_err(|_| "candidate publication queue is full")?;
        self.candidate_root.poll_domain_preparation(token, |pages| {
            chunk.fill_from_iter(std::iter::once(QueuedPublication::Domain(pages)));
        })
    }

    /// Control-side progress for this exact pending domain. Never authorizes publication.
    pub fn audio_candidate_catalog_checks(&self, token: crate::AudioCandidateDomainToken) -> u64 {
        self.candidate_root.catalog_checks(token)
    }

    /// Exact accepted, nonretiring sealed catalog association. This remains
    /// meaningful for source-free successors; it is not page readiness.
    pub fn audio_candidate_domain_is_sealed(
        &self,
        token: crate::AudioCandidateDomainToken,
    ) -> bool {
        self.candidate_root.domain_is_sealed(token)
    }
    /// Factual control-side cache eviction hint. This does not retire a domain,
    /// grant source access, or establish callback/page readiness. Reuse and
    /// retirement still validate the actual Root cell and incarnation.
    pub fn audio_candidate_domain_has_no_graph_users(
        &self,
        token: crate::AudioCandidateDomainToken,
    ) -> bool {
        self.candidate_root.domain_has_no_graph_users(token)
    }
    /// Factual delivery receipt for a nonretiring sealed domain's one exact
    /// endpoint. Ready/catalog sealing alone does not establish this receipt.
    /// This is neither page readiness nor publication authority; every render
    /// still requires exact protected extents from the actual retained loan.
    pub fn audio_candidate_domain_endpoint_is_installed(
        &self,
        token: crate::AudioCandidateDomainToken,
    ) -> bool {
        self.candidate_root.domain_endpoint_installed(token)
    }
    /// Borrowed worker-side coverage check against the actual retained sealed
    /// catalog and exact Root slot/incarnation. Neutral file facts alone cannot
    /// make an unrelated or already-retiring token cover a source.
    pub fn audio_candidate_domain_covers_source(
        &self,
        token: crate::AudioCandidateDomainToken,
        source: &hex_engine::StreamedSourceMetadata,
    ) -> bool {
        self.candidate_root.domain_covers_source(token, source)
    }

    /// Reserve the opted-in constructor Root before its first accepted owner.
    /// The existing channel must be vacant; legacy publication stays unchanged
    /// on channels that do not opt in.
    pub fn configure_audio_candidate_publication(
        &mut self,
        reservation: crate::AudioCandidatePublicationReservation,
    ) -> Result<(), &'static str> {
        if !self.native_custody
            || self.revision != 0
            || !self.status.preview_unused()
            || !self.resident_forwarding_virgin()
            || self.status.client_exposed.load(Acquire)
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || self.held_control_return.is_some()
            || self.latest_fresh_runtime_cancellation.is_some()
        {
            return Err("constructor publication requires a vacant native channel");
        }
        let native_bytes = self
            .candidate_root
            .native_boundary_bytes()
            .ok_or("constructor native carriers lack exact retained terminal custody")?;
        let returned = self
            .retired
            .as_ref()
            .ok_or("native return endpoint missing")?;
        // Pinned rtrb allocates exactly capacity elements and a shared RingBuffer
        // payload. Its opaque Arc control blocks remain bounded RESOURCE groups.
        let queue_bytes = [
            self.publications
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<QueuedPublication>())
                .and_then(|n| n.checked_add(std::mem::size_of_val(self.publications.buffer()))),
            returned
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<ReturnedPublication>())
                .and_then(|n| n.checked_add(std::mem::size_of_val(returned.buffer()))),
            Some(self.command_storage_bytes),
        ]
        .into_iter()
        .try_fold(native_bytes, |n, value| n.checked_add(value?))
        .ok_or("constructor queue DATA overflow")?;
        self.candidate_root
            .configure_publications(reservation, queue_bytes)?;
        // Closed constructor claims never adopt the independent owning browser
        // preview lane. The virgin predicate proves shutdown drops no PCM here.
        self.status.constructor_mode.store(true, Release);

        Ok(())
    }
    /// Reserve persistent graph construction in one existing runtime/archive
    /// cell before copying source rows or constructing a bank. The returned
    /// scalar token grants neither publication nor a no-install receipt.
    pub fn reserve_audio_candidate_preparation(
        &mut self,
        reservation: crate::AudioCandidatePreparationReservation,
        domains: Vec<crate::AudioCandidateDomainToken>,
    ) -> Result<crate::AudioCandidatePreparationToken, crate::AudioCandidatePreparationRefusal>
    {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(crate::AudioCandidatePreparationRefusal {
                reason: "candidate native custody unavailable",
                domains,
            });
        }
        self.candidate_root
            .reserve_runtime_preparation(reservation, domains)
    }
    /// Actual configured Root/control backing, independent of its DATA ceiling.
    /// Native sources require the exact accepted unsplit owner inventory; busy,
    /// pending or retiring source inspection returns None. This grants no
    /// callback, native-output or graph publication authority.
    pub fn audio_candidate_control_backing_bytes(&self) -> Option<usize> {
        self.candidate_root.actual_control_backing_bytes()
    }
    /// Reserve an empty destination for an intact preflighted resident CURRENT
    /// cell. No duplicate engine cell/source allocation is constructed.
    pub fn reserve_audio_candidate_adoption(
        &mut self,
        reservation: crate::AudioCandidatePreparationReservation,
    ) -> Result<crate::AudioCandidatePreparationToken, crate::AudioCandidatePreparationRefusal>
    {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(crate::AudioCandidatePreparationRefusal {
                reason: "candidate native custody unavailable",
                domains: Vec::new(),
            });
        }
        self.candidate_root.reserve_runtime_adoption(reservation)
    }
    /// Move only after destination Root/context/rate and actual constructor DATA
    /// have passed. A refusal leaves the caller's original opaque Option intact.
    pub fn adopt_audio_candidate_preparation(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        context: hex_engine::AudioSourceContext,
        cell: &mut Option<hex_engine::AudioCandidatePreparation>,
    ) -> Result<(), NativeControlError> {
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
        self.candidate_root
            .adopt_runtime_preparation(token, context, self.rate, cell)
    }
    /// Bind a newly ready exact domain into the already-reserved graph cell.
    /// This permits reserving graph construction BEFORE starting its source
    /// worker; no second runtime slot or source registration is introduced.
    pub fn bind_audio_candidate_preparation_domains(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        domains: Vec<crate::AudioCandidateDomainToken>,
    ) -> Result<(), crate::AudioCandidatePreparationRefusal> {
        self.candidate_root
            .bind_runtime_preparation_domains(token, domains)
    }
    /// The closure executes on the worker while dedicated construction custody
    /// remains rooted. No ordinary bank/terminal lock spans copies or compilation.
    pub fn prepare_audio_candidate_on_control(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<crate::AudioCandidatePreparationProgress, NativeControlError> {
        self.candidate_root.with_runtime_preparation(token, prepare)
    }
}
