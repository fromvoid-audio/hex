//! Eligible-domain, runtime-preparation, publication, and ordinary-stream
//! coordination on [`CandidateRoot`].

use super::*;

impl CandidateRoot {
    pub(crate) fn configure_domains(
        &self,
        reservation: AudioCandidateDomainReservation,
    ) -> Result<(), &'static str> {
        let bank = lock(&self.0.bank);
        if bank.closing || bank.retiring || bank.slots.iter().any(|s| s.phase != Phase::Vacant) {
            return Err("constructor Root is not vacant");
        }
        let bytes = bank
            .slots
            .capacity()
            .checked_mul(std::mem::size_of::<Slot>())
            .and_then(|n| n.checked_add(std::mem::size_of::<Inner>()))
            .and_then(|n| n.checked_add(eligible::pages::signal_data_bytes()?))
            .ok_or("constructor Root metadata overflow")?;
        self.0
            .eligible
            .configure(self.root_id(), reservation, bytes)
    }

    pub(crate) fn record_native_boundary(
        &self,
        boundary: crate::native_callback_owner::NativeCandidateBoundary,
    ) {
        self.0.eligible.record_native_boundary(boundary);
    }

    pub(crate) fn anchor_native_spectrum(
        &self,
        identity: Option<crate::spectrum_worker::NativeSpectrumIdentity>,
    ) {
        self.0.eligible.anchor_native_spectrum(identity);
    }

    pub(crate) fn anchor_native_boundary(
        &self,
        terminals: &crate::native_callback_owner::NativeTerminals,
    ) {
        self.0
            .eligible
            .anchor_native_boundary(self.root_id(), terminals);
    }

    pub(crate) fn native_boundary_bytes(&self) -> Option<usize> {
        self.0.eligible.native_boundary_bytes(self.root_id())
    }

    pub(crate) fn configure_publications(
        &self,
        reservation: AudioCandidatePublicationReservation,
        queue_bytes: usize,
    ) -> Result<(), &'static str> {
        let bank = lock(&self.0.bank);
        if bank.closing || bank.retiring || bank.slots.iter().any(|s| s.phase != Phase::Vacant) {
            return Err("constructor Root is not vacant");
        }
        let bytes = bank
            .slots
            .capacity()
            .checked_mul(std::mem::size_of::<Slot>())
            .and_then(|n| n.checked_add(std::mem::size_of::<Inner>()))
            .and_then(|n| n.checked_add(eligible::pages::signal_data_bytes()?))
            .and_then(|n| n.checked_add(queue_bytes))
            .ok_or("constructor Root metadata overflow")?;
        self.0
            .eligible
            .configure_publications(self.root_id(), reservation, bytes)
    }

    pub(crate) fn configure_streaming(&self, limit: usize) -> Result<(), &'static str> {
        self.0.eligible.configure_streaming(limit)
    }

    pub(crate) fn eligible_claims_open(&self) -> bool {
        self.0.eligible.claims_open()
    }

    pub(crate) fn reserve_runtime_preparation(
        &self,
        reservation: AudioCandidatePreparationReservation,
        domains: Vec<AudioCandidateDomainToken>,
    ) -> Result<AudioCandidatePreparationToken, AudioCandidatePreparationRefusal> {
        {
            let bank = lock(&self.0.bank);
            if bank.closing || bank.retiring {
                return Err(AudioCandidatePreparationRefusal {
                    reason: "candidate Root is closing",
                    domains,
                });
            }
        }
        let result = self
            .0
            .eligible
            .reserve_runtime_preparation(reservation, domains);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn reserve_runtime_adoption(
        &self,
        reservation: AudioCandidatePreparationReservation,
    ) -> Result<AudioCandidatePreparationToken, AudioCandidatePreparationRefusal> {
        let bank = lock(&self.0.bank);
        if bank.closing || bank.retiring {
            return Err(AudioCandidatePreparationRefusal {
                reason: "candidate Root is closing",
                domains: Vec::new(),
            });
        }
        drop(bank);
        let result = self.0.eligible.reserve_runtime_adoption(reservation);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn check_current_sampler_preparation_context(
        &self,
        token: AudioCandidatePreparationToken,
        expected: hex_engine::AudioSourceContext,
    ) -> Result<(), &'static str> {
        self.0
            .eligible
            .check_current_sampler_preparation_context(token, expected)
    }

    pub(crate) fn adopt_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
        context: hex_engine::AudioSourceContext,
        rate: u32,
        cell: &mut Option<hex_engine::AudioCandidatePreparation>,
    ) -> Result<(), &'static str> {
        let result = self
            .0
            .eligible
            .adopt_runtime_preparation(self, token, context, rate, cell);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn bind_runtime_preparation_domains(
        &self,
        token: AudioCandidatePreparationToken,
        domains: Vec<AudioCandidateDomainToken>,
    ) -> Result<(), AudioCandidatePreparationRefusal> {
        let result = self
            .0
            .eligible
            .bind_runtime_preparation_domains(token, domains);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn with_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<AudioCandidatePreparationProgress, &'static str> {
        let result = self.0.eligible.with_runtime_preparation(token, prepare);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn prepare_tempo_cut(
        &self,
        token: AudioCandidatePreparationToken,
        observation: crate::prepared::TransportObservation,
        cut: u64,
    ) -> Result<hex_engine::session_playback::PreparedTempoAnchor, &'static str> {
        self.0.eligible.prepare_tempo_cut(token, observation, cut)
    }

    pub(crate) fn stage_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
        rate: u32,
        header: (u64, u64, crate::prepared::PublicationPolicy),
        expected_context: Option<hex_engine::AudioSourceContext>,
        enqueue: impl FnOnce(QueuedEligibleCandidate),
    ) -> Result<AudioCandidateTicket, &'static str> {
        let result = self.0.eligible.stage_runtime_preparation(
            self,
            token,
            eligible::publication::Header {
                revision: header.0,
                context_generation: header.1,
                policy: header.2,
            },
            rate,
            expected_context,
            enqueue,
        );
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn cancel_runtime_preparation(&self, token: AudioCandidatePreparationToken) -> bool {
        let result = self.0.eligible.cancel_runtime_preparation(token);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn seal_publication(
        &self,
        owner: &mut AudioCandidateOwner,
        domain_capacity: usize,
    ) -> Result<hex_engine::AudioCandidateConstructorSummary, &'static str> {
        self.0.eligible.seal_for_stage(owner, domain_capacity)
    }

    /// The caller already holds an actual ring write chunk. The same short
    /// terminal barrier prevents a successful late push after terminal draining.
    pub(crate) fn stage_eligible(
        &self,
        owner: AudioCandidateOwner,
        domains: Vec<AudioCandidateDomainToken>,
        header: (u64, u64, crate::prepared::PublicationPolicy),
        summary: hex_engine::AudioCandidateConstructorSummary,
        enqueue: impl FnOnce(QueuedEligibleCandidate),
    ) -> Result<AudioCandidateTicket, AudioCandidateEligibleStageRefusal> {
        let bank = lock(&self.0.bank);
        if bank.closing || bank.retiring {
            return Err(AudioCandidateEligibleStageRefusal {
                reason: "constructor Root is closing",
                owner,
                domains,
            });
        }
        let (revision, context_generation, policy) = header;
        let (queued, ticket) = self.0.eligible.stage_sealed(
            self,
            owner,
            domains,
            eligible::publication::Header {
                revision,
                context_generation,
                policy,
            },
            summary,
        )?;
        enqueue(queued);
        Ok(ticket)
    }

    pub(crate) fn cancel_eligible(
        &self,
        ticket: &AudioCandidateTicket,
    ) -> AudioCandidateCancellationResult {
        self.0.eligible.cancel_publication(ticket)
    }

    pub(crate) fn ingest_eligible(
        &self,
        returned: ReturnedEligibleCandidate,
    ) -> Result<(), ReturnedEligibleCandidate> {
        self.0.eligible.ingest_publication(self, returned)
    }

    pub(crate) fn domains_configured(&self) -> bool {
        self.0.eligible.enabled()
    }

    pub(crate) fn register_domain(
        &self,
        domain: CandidateDomain,
    ) -> Result<AudioCandidateDomainToken, Box<AudioCandidateDomainRefusal>> {
        let result = self.0.eligible.register_domain(domain);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn register_domain_pages(
        &self,
        domain: CandidateDomain,
        reservation: hex_stream::StreamReadinessReservation,
        enqueue: impl FnOnce(DomainEnvelope),
    ) -> Result<AudioCandidateDomainToken, Box<AudioCandidateDomainRefusal>> {
        // Same barrier as runtime staging: terminal drain cannot pass the final
        // accepted queue publication. Seal allocates outside the eligible bank.
        {
            let bank = lock(&self.0.bank);
            if bank.closing || bank.retiring {
                return Err(Box::new(AudioCandidateDomainRefusal {
                    reason: "candidate terminal custody closing",
                    domain,
                }));
            }
        }
        let (token, pages) = self.0.eligible.register_pages(domain, reservation)?;
        let bank = lock(&self.0.bank);
        if let Some(pages) = pages {
            if bank.closing || bank.retiring {
                // Sealing succeeded after closure. This is accepted cleanup,
                // never an original-pair refusal or a late callback publication.
                // The just-created exact envelope has a vacant persistent cell.
                self.0.eligible.retain_closed_pages(pages);
            } else {
                enqueue(pages);
            }
        }
        drop(bank);
        crate::lifecycle::request_candidate_cleanup(self);
        Ok(token)
    }

    pub(crate) fn begin_domain_preparation(
        &self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        readiness: hex_stream::StreamReadinessReservation,
    ) -> Result<AudioCandidateDomainToken, AudioCandidateDomainStartError> {
        self.begin_domain_preparation_inner(
            config,
            definitions,
            None,
            readiness,
            #[cfg(feature = "stream-test-support")]
            None,
        )
    }

    #[cfg(feature = "stream-test-support")]
    pub(crate) fn begin_domain_preparation_with_gate(
        &self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        readiness: hex_stream::StreamReadinessReservation,
        gate: hex_stream::test_support::PageGate,
    ) -> Result<AudioCandidateDomainToken, AudioCandidateDomainStartError> {
        self.begin_domain_preparation_inner(config, definitions, None, readiness, Some(gate))
    }

    pub(crate) fn begin_granular_domain_preparation(
        &self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        granular: hex_stream::GranularWorkerBank,
        readiness: hex_stream::StreamReadinessReservation,
    ) -> Result<AudioCandidateDomainToken, AudioCandidateDomainStartError> {
        self.begin_domain_preparation_inner(
            config,
            definitions,
            Some(granular),
            readiness,
            #[cfg(feature = "stream-test-support")]
            None,
        )
    }

    fn begin_domain_preparation_inner(
        &self,
        config: hex_stream::StreamConfig,
        definitions: Vec<hex_stream::SourceDefinition>,
        granular: Option<hex_stream::GranularWorkerBank>,
        readiness: hex_stream::StreamReadinessReservation,
        #[cfg(feature = "stream-test-support")] gate: Option<hex_stream::test_support::PageGate>,
    ) -> Result<AudioCandidateDomainToken, AudioCandidateDomainStartError> {
        {
            let bank = lock(&self.0.bank);
            if bank.closing || bank.retiring {
                return Err(AudioCandidateDomainStartError::Busy(
                    "candidate terminal custody closing",
                ));
            }
        }
        let result = if let Some(granular) = granular {
            self.0
                .eligible
                .begin_granular_preparation(config, definitions, granular, readiness)
        } else {
            #[cfg(feature = "stream-test-support")]
            let raw_result = match gate {
                Some(gate) => self.0.eligible.begin_preparation_with_gate(
                    config,
                    definitions,
                    readiness,
                    gate,
                ),
                None => self
                    .0
                    .eligible
                    .begin_preparation(config, definitions, readiness),
            };
            #[cfg(not(feature = "stream-test-support"))]
            let raw_result = self
                .0
                .eligible
                .begin_preparation(config, definitions, readiness);
            raw_result
        };
        // The eligible bank itself retains successful late construction. Its
        // Starting cell was already occupied when terminal closure could win.
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn poll_domain_preparation(
        &self,
        token: AudioCandidateDomainToken,
        enqueue: impl FnOnce(DomainEnvelope),
    ) -> Result<AudioCandidateDomainPreparationProgress, &'static str> {
        let (progress, pages) = self.0.eligible.poll_preparation(token)?;
        let bank = lock(&self.0.bank);
        if let Some(pages) = pages {
            if bank.closing || bank.retiring {
                self.0.eligible.retain_closed_pages(pages);
            } else {
                enqueue(pages);
            }
        }
        drop(bank);
        crate::lifecycle::request_candidate_cleanup(self);
        Ok(progress)
    }

    pub(crate) fn ingest_pages(&self, pages: DomainEnvelope) -> Result<(), DomainEnvelope> {
        self.0.eligible.ingest_pages(pages)
    }

    pub(crate) fn domain_endpoint_installed(&self, token: AudioCandidateDomainToken) -> bool {
        self.0.eligible.endpoint_installed(token)
    }

    pub(crate) fn domain_has_no_graph_users(&self, token: AudioCandidateDomainToken) -> bool {
        self.0.eligible.domain_has_no_graph_users(token)
    }

    pub(crate) fn catalog_checks(&self, token: AudioCandidateDomainToken) -> u64 {
        self.0.eligible.catalog_checks(token)
    }

    pub(crate) fn domain_is_sealed(&self, token: AudioCandidateDomainToken) -> bool {
        self.0.eligible.domain_is_sealed(token)
    }

    pub(crate) fn domain_covers_source(
        &self,
        token: AudioCandidateDomainToken,
        source: &hex_engine::StreamedSourceMetadata,
    ) -> bool {
        self.0.eligible.domain_covers_source(token, source)
    }

    pub(crate) fn retire_domain(&self, token: AudioCandidateDomainToken) -> bool {
        let result = self.0.eligible.retire_domain(token);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn recover_domain(
        &self,
        token: AudioCandidateDomainToken,
    ) -> Option<hex_stream::PagePoolReport> {
        self.0.eligible.recover_domain(token)
    }

    pub(crate) fn domain_usage(&self) -> Option<AudioCandidateDomainUsage> {
        self.0.eligible.usage()
    }

    pub(crate) fn configure_ordinary_streams(
        &self,
        reservation: AudioCandidateDomainReservation,
        extents: usize,
        metadata_bytes: usize,
    ) -> Result<(), &'static str> {
        let ordinary = eligible::OrdinaryReservation {
            extents,
            metadata_bytes,
        }
        .validate_requested()?;
        self.configure_domains(reservation)?;
        self.0.eligible.configure_ordinary_streams(ordinary)
    }

    pub(crate) fn ordinary_streams_configured(&self) -> bool {
        self.0.eligible.ordinary_streams_configured()
    }

    pub(crate) fn configure_combined_ordinary_streams(
        &self,
        extents: usize,
        metadata_bytes: usize,
    ) -> Result<(), &'static str> {
        self.0
            .eligible
            .configure_combined_ordinary_streams(eligible::OrdinaryReservation {
                extents,
                metadata_bytes,
            })
    }

    pub(crate) fn prepare_ordinary_streams(
        &self,
        playback: &hex_engine::playback::Playback,
        revision: u64,
        context: hex_engine::AudioSourceContext,
    ) -> Result<Box<OrdinaryStreams>, &'static str> {
        self.0
            .eligible
            .prepare_ordinary_streams(playback, revision, context)
    }

    pub(crate) fn release_ordinary_streams(&self, streams: Box<OrdinaryStreams>) {
        self.0.eligible.release_ordinary_streams(streams);
    }
}
