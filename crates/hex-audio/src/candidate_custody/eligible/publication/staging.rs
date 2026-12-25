//! `Custody` publication configuration, sealing, preflight, and staging commit.
use super::*;

impl super::Custody {
    pub(in crate::candidate_custody) fn actual_control_backing_bytes(&self) -> Option<usize> {
        let bank = lock(&self.bank);
        if !self.enabled() || bank.closing {
            return None;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if bank.sources.occupied() {
            // Preserve the ordinary metadata query without a Work dependency
            // while native cells are vacant. Occupied cells need their actual
            // owners; acquire Work before reacquiring the ordinary barrier.
            drop(bank);
            let work = self.work.try_lock().ok()?;
            let bank = lock(&self.bank);
            if bank.closing {
                return None;
            }
            return bank
                .metadata_bytes
                .checked_add(bank.sources.actual_data_bytes(&work.sources)?);
        }
        Some(bank.metadata_bytes)
    }
    #[cfg(test)]
    pub(in crate::candidate_custody) fn test_publication_status(&self) -> String {
        let bank = self.bank.try_lock().ok();
        let work = self.work.try_lock().ok();
        format!(
            "slots={:?} prep={:?} exec={:?} anchors={:?}",
            bank.as_ref().map(|b| b
                .publication
                .slots
                .iter()
                .map(|s| (
                    s.phase,
                    s.preparation_metadata_pending,
                    s.anchors.is_some(),
                    s.returned.is_some(),
                    s.ready.is_some()
                ))
                .collect::<Vec<_>>()),
            work.as_ref().map(|w| w
                .publication
                .preparations
                .iter()
                .map(|p| p.as_ref().map(|p| p.test_summary()))
                .collect::<Vec<_>>()),
            work.as_ref().map(|w| w
                .publication
                .executions
                .iter()
                .map(|e| e.as_ref().map(|e| (
                    e.pending,
                    e.failed,
                    e.proof_recorded,
                    e.proof.is_some(),
                    e.disposed.is_some(),
                    e.inputs.is_some()
                )))
                .collect::<Vec<_>>()),
            work.as_ref().map(|w| w
                .publication
                .anchors
                .iter()
                .map(|a| a
                    .as_ref()
                    .map(|a| (a.original_runtime_disposed(), a.all_origins_closed())))
                .collect::<Vec<_>>())
        )
    }
    pub(in crate::candidate_custody) fn configure_publications(
        &self,
        root: u64,
        reservation: AudioCandidatePublicationReservation,
        base_bytes: usize,
    ) -> Result<(), &'static str> {
        if self.enabled() {
            return Err("constructor custody already configured");
        }
        let (publication, execution) = Bank::prepare(reservation, base_bytes)?;
        let metadata_bytes = base_bytes
            .checked_add(publication.metadata_bytes)
            .ok_or("constructor Root metadata overflow")?;
        if metadata_bytes > reservation.max_retained_data_bytes
            || metadata_bytes > reservation.max_construction_peak_data_bytes
        {
            return Err("constructor Root metadata reservation exceeded");
        }
        let mut bank = lock(&self.bank);
        let Ok(mut work) = self.work.try_lock() else {
            return Err("constructor cleanup is busy");
        };
        if bank.root != 0 || bank.closing {
            return Err("constructor Root is not vacant");
        }
        bank.root = root;
        bank.reservation = AudioCandidateDomainReservation {
            max_retained_data_bytes: reservation.max_retained_data_bytes,
            max_construction_peak_data_bytes: reservation.max_construction_peak_data_bytes,
        };
        bank.metadata_bytes = metadata_bytes;
        bank.publication = publication;
        work.publication = execution;
        self.enabled.store(true, Ordering::Release);
        Ok(())
    }
    /// Actual exhaustive constructor visitation happens outside the ordinary
    /// publication/terminal barrier. Only this same private stage path uses the
    /// resulting summary; public informational summaries supply no authority.
    pub(in crate::candidate_custody) fn seal_for_stage(
        &self,
        owner: &mut AudioCandidateOwner,
        domain_capacity: usize,
    ) -> Result<AudioCandidateConstructorSummary, &'static str> {
        let (reservation, external_runtime_bytes) = {
            let bank = lock(&self.bank);
            let reservation = bank
                .publication
                .reservation
                .ok_or("constructor publication is not reserved")?;
            // Actual Vec capacity, including allocator spare capacity. Choose
            // the greatest vacant workspace before sealing; subsequent stage
            // validates the selected slot against that conservative amount.
            let workspace = bank
                .publication
                .slots
                .iter()
                .filter(|slot| slot.phase == Phase::Vacant)
                .try_fold(0usize, |bytes, slot| {
                    Some(
                        bytes.max(
                            slot.streaming
                                .as_ref()
                                .map_or(Some(0), |w| w.backing_bytes())?,
                        ),
                    )
                })
                .ok_or("constructor runtime workspace overflow")?;
            let external = domain_capacity
                .checked_mul(std::mem::size_of::<AudioCandidateDomainToken>())
                .and_then(|bytes| bytes.checked_add(std::mem::size_of::<State>()))
                .and_then(|bytes| bytes.checked_add(workspace))
                .ok_or("constructor mutable runtime storage overflow")?;
            (reservation, external)
        };
        owner
            .seal_constructor_with_runtime_storage_on_control(
                reservation.ledger(),
                external_runtime_bytes,
            )
            .map_err(|_| "constructor DATA or resource closure refused")
    }
    /// Caller holds the same short publication/terminal bank barrier and a real
    /// queue chunk reservation. Every reported refusal precedes the split.
    pub(in crate::candidate_custody) fn stage_sealed(
        &self,
        root: &CandidateRoot,
        owner: AudioCandidateOwner,
        domains: Vec<AudioCandidateDomainToken>,
        header: Header,
        summary: AudioCandidateConstructorSummary,
    ) -> Result<(Queued, AudioCandidateTicket), AudioCandidateEligibleStageRefusal> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let work = match self.work.try_lock() {
            Ok(work) => work,
            Err(_) => {
                return Err(AudioCandidateEligibleStageRefusal {
                    reason: "native source preparation is busy",
                    owner,
                    domains,
                });
            }
        };
        let plan = match self.preflight_stage(StagePreflight {
            root,
            owner: &owner,
            domains: &domains,
            header,
            summary,
            preparation: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            source_work: &work.sources,
        }) {
            Ok(plan) => plan,
            Err(reason) => {
                return Err(AudioCandidateEligibleStageRefusal {
                    reason,
                    owner,
                    domains,
                });
            }
        };
        let state = Self::publication_state(plan.stamp, &domains, header);
        let (runtime, anchors) = match owner.split_constructor_on_control() {
            Ok(parts) => parts,
            Err(refusal) => {
                return Err(AudioCandidateEligibleStageRefusal {
                    reason: "constructor split refused",
                    owner: refusal.owner,
                    domains,
                });
            }
        };
        Ok(self.commit_stage(
            root,
            StageCommit {
                runtime,
                anchors,
                domains,
                header,
                summary,
                plan,
                state,
            },
        ))
    }
    pub(super) fn preflight_stage(
        &self,
        request: StagePreflight<'_>,
    ) -> Result<StagePlan, &'static str> {
        let StagePreflight {
            root,
            owner,
            domains,
            header,
            summary,
            preparation,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            source_work,
        } = request;
        let Header {
            revision: _,
            context_generation,
            policy: _,
        } = header;
        let reservation = lock(&self.bank)
            .publication
            .reservation
            .ok_or("constructor publication is not reserved")?;
        let bank = lock(&self.bank);
        if bank.closing || bank.root != root.root_id() || domains.len() > 2 {
            return Err("constructor Root is closing or differs");
        }
        let reserved_slot = if let Some(token) = preparation {
            let slot = bank
                .publication
                .slots
                .get(token.slot)
                .filter(|s| {
                    s.incarnation == token.incarnation
                        && s.phase == Phase::Reserved
                        && !s.preparation_retiring
                        && s.preparation_reservation.is_some()
                })
                .ok_or("candidate preparation token differs")?;
            if token.root != bank.root || !bank.publication.archives[slot.archive] {
                return Err("candidate preparation archive differs");
            }
            Some(token.slot)
        } else {
            None
        };
        for (index, token) in domains.iter().enumerate() {
            if token.root != bank.root
                || domains[..index].contains(token)
                || bank.domains.get(token.slot).is_none_or(|slot| {
                    !slot.matches(*token)
                        || slot.phase != Phase::Accepted
                        || slot.retiring
                        || slot.owner.is_none()
                        || if reserved_slot.is_some() {
                            slot.uses == 0
                        } else {
                            slot.uses.checked_add(1).is_none()
                        }
                })
            {
                return Err("constructor domain association is unavailable");
            }
        }
        if bank.publication.stream_extents.is_some()
            && (owner
                .source_context()
                .is_none_or(|context| context.project_generation != context_generation)
                || domains
                    .iter()
                    .any(|token| !bank.domains[token.slot].loan_outstanding))
        {
            return Err(
                "streamed constructor requires captured context and reserved actual page loans",
            );
        }
        let mut used = [false; 2];
        for source in owner.streamed_sources() {
            // Both publication classes route callback demand by typed key.
            // Exact membership elsewhere cannot authorize ambiguous facts in
            // another retained domain selected for this same graph.
            if domains.iter().any(|token| {
                bank.domains[token.slot]
                    .owner
                    .as_ref()
                    .is_some_and(|domain| {
                        domain.covers_resource_key(source.key().into())
                            && !domain.covers_source(source)
                    })
            }) {
                return Err("constructor stream source key has conflicting domain facts");
            }
            let Some(index) = domains.iter().position(|token| {
                bank.domains[token.slot]
                    .owner
                    .as_ref()
                    .is_some_and(|domain| domain.covers_source(source))
            }) else {
                return Err("actual catalog lease does not cover source");
            };
            used[index] = true;
        }
        // A sticky Verified generation also admits its source-free successors
        // through one genuine sealed N2 pair. This is physical endpoint custody,
        // not a fabricated source lease; unrelated extra pairs still refuse.
        let source_free_verified = bank.publication.stream_extents.is_some()
            && owner.streamed_sources().next().is_none()
            && domains.len() == 1;
        if !source_free_verified && used[..domains.len()].iter().any(|used| !used) {
            return Err("unused constructor domain association");
        }
        if bank.publication.stream_extents.is_some() && domains.is_empty() {
            return Err("verified constructor requires an actual source domain");
        }
        let metadata = domains
            .capacity()
            .checked_mul(std::mem::size_of::<AudioCandidateDomainToken>())
            .and_then(|n| n.checked_add(std::mem::size_of::<State>()))
            .ok_or("constructor publication metadata overflow")?;
        let retained = summary
            .data
            .retained_bytes
            .checked_add(summary.reserved_split_bytes)
            .and_then(|n| n.checked_add(metadata))
            .ok_or("constructor retained DATA overflow")?;
        let peak = summary
            .data
            .construction_peak_bytes
            .checked_add(summary.reserved_split_bytes)
            .and_then(|n| n.checked_add(metadata))
            .ok_or("constructor construction DATA overflow")?;
        let mut retained_total = bank
            .domains
            .iter()
            .try_fold(bank.accounted_base(false)?, |n, d| n.checked_add(d.data))
            .ok_or("constructor domain DATA overflow")?;
        let mut peak_total = bank
            .domains
            .iter()
            .try_fold(bank.accounted_base(true)?, |n, d| n.checked_add(d.peak))
            .ok_or("constructor domain construction overflow")?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let native_refs = bank.sources.graph_references(owner, source_work)?;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        // Original closed native graph/history allocations are already sealed
        // by the constructor ledger on every supported layout. Only external
        // foreign nodes need the platform endpoint/source witness; native
        // Return/Main routing alone cannot manufacture such an obligation.
        if owner
            .foreign_nodes_on_control()
            .map_err(|_| "foreign constructor query refused")?
            .next()
            .is_some()
        {
            return Err("effect graph source and runtime witness is not sealed");
        }
        let resources = resources::for_candidate(
            &bank,
            summary,
            reserved_slot,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            source_work,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_refs,
        )?;
        let mut members = summary.member_rows;
        let mut transfers = summary.transfer_rows;
        for (index, slot) in bank.publication.slots.iter().enumerate() {
            if Some(index) == reserved_slot {
                continue;
            }
            retained_total = retained_total
                .checked_add(slot.retained)
                .ok_or("constructor retained DATA overflow")?;
            peak_total = peak_total
                .checked_add(slot.peak)
                .ok_or("constructor construction DATA overflow")?;
            if let Some(pending) = slot.preparation_reservation {
                members = members
                    .checked_add(pending.member_rows)
                    .ok_or("constructor pending member reservation overflow")?;
                transfers = transfers
                    .checked_add(pending.transfer_rows)
                    .ok_or("constructor pending transfer reservation overflow")?;
            }
            if let Some(summary) = slot.summary {
                members = members
                    .checked_add(summary.member_rows)
                    .ok_or("constructor member reservation overflow")?;
                transfers = transfers
                    .checked_add(summary.transfer_rows)
                    .ok_or("constructor transfer reservation overflow")?;
            }
        }
        if retained_total
            .checked_add(retained)
            .is_none_or(|n| n > reservation.max_retained_data_bytes)
            || peak_total
                .checked_add(peak)
                .is_none_or(|n| n > reservation.max_construction_peak_data_bytes)
        {
            return Err("constructor caller DATA reservation exceeded");
        }
        if members > reservation.member_rows {
            return Err("constructor member rows exceeded");
        }
        if transfers > reservation.transfer_rows {
            return Err("constructor transfer rows exceeded");
        }
        let index = if let Some(index) = reserved_slot {
            index
        } else {
            bank.publication
                .slots
                .iter()
                .position(|slot| slot.phase == Phase::Vacant)
                .ok_or("constructor runtime cells are full")?
        };
        if let Some(pending) = bank.publication.slots[index].preparation_reservation
            && (summary.member_rows > pending.member_rows
                || summary.transfer_rows > pending.transfer_rows
                || summary.shared_resource_handles > pending.handle_rows
                || retained > bank.publication.slots[index].retained
                || peak > bank.publication.slots[index].peak)
        {
            return Err("candidate exceeded its construction reservation");
        }
        let runtime_storage = bank.publication.slots[index]
            .streaming
            .as_ref()
            .map_or(Some(0), |workspace| workspace.backing_bytes())
            .and_then(|bytes| bytes.checked_add(metadata))
            .ok_or("constructor mutable runtime storage overflow")?;
        if runtime_storage > summary.external_runtime_bytes {
            return Err("constructor mutable runtime reservation changed");
        }
        let (archive, incarnation) = if reserved_slot.is_some() {
            (
                bank.publication.slots[index].archive,
                bank.publication.slots[index].incarnation,
            )
        } else {
            (
                bank.publication
                    .archives
                    .iter()
                    .position(|occupied| !occupied)
                    .ok_or("constructor archive cells are full")?,
                bank.publication.slots[index]
                    .incarnation
                    .checked_add(1)
                    .ok_or("constructor runtime incarnation exhausted")?,
            )
        };
        Ok(StagePlan {
            prepared: reserved_slot.is_some(),
            stamp: Stamp {
                root: bank.root,
                slot: index,
                incarnation,
                owner: owner.identity(),
            },
            archive,
            retained,
            peak,
            resources,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_refs,
        })
    }
    pub(super) fn publication_state(
        stamp: Stamp,
        domains: &[AudioCandidateDomainToken],
        header: Header,
    ) -> Box<State> {
        let Header {
            revision,
            context_generation,
            policy,
        } = header;
        // Allocate the exact wrapper before consuming the original constructor.
        Box::new(State {
            stamp,
            revision,
            context_generation,
            policy,
            runtime: None,
            retired_runtime: None,
            claims: None,
            spare_successor: None,
            covering_successor: None,
            manifest: None,
            domain_refs: std::array::from_fn(|index| domains.get(index).copied()),
            streaming: None,
            receipt: None,
        })
    }
    pub(super) fn commit_stage(
        &self,
        root: &CandidateRoot,
        commit: StageCommit,
    ) -> (Queued, AudioCandidateTicket) {
        let StageCommit {
            runtime,
            anchors,
            domains,
            header,
            summary,
            plan,
            mut state,
        } = commit;
        let Header {
            revision,
            context_generation,
            policy,
        } = header;
        let StagePlan {
            prepared,
            stamp,
            archive,
            retained,
            peak,
            resources,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_refs,
        } = plan;
        let matched = anchors
            .constructor_claims(&runtime)
            .is_some_and(|proof| proof.summary() == Some(summary));
        let mut bank = lock(&self.bank);
        // The outer terminal barrier and sole Control writer preserve every
        // checked vacancy. No validation/refusal, user destructor or allocation
        // remains between securing the two actual halves and queue acceptance.
        if !prepared {
            for token in &domains {
                bank.domains[token.slot].uses += 1;
            }
        }
        bank.publication.archives[archive] = true;
        let slot = &mut bank.publication.slots[stamp.slot];
        slot.incarnation = stamp.incarnation;
        slot.identity = Some(stamp.owner);
        slot.archive = archive;
        slot.domain_refs = std::array::from_fn(|index| domains.get(index).copied());
        slot.domains = domains;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            slot.native_refs = native_refs;
        }
        state.streaming = slot.streaming.take();
        slot.summary = Some(summary);
        slot.context_generation = context_generation;
        slot.policy = Some(policy);
        slot.retained = retained;
        slot.peak = peak;
        slot.anchors = Some(anchors);
        slot.phase = Phase::Accepted;
        slot.preparation_reservation = None;
        slot.preparation_metadata_pending = prepared;
        slot.life
            .incarnation
            .store(stamp.incarnation, Ordering::Relaxed);
        slot.life.revision.store(revision, Ordering::Relaxed);
        slot.life.cancellation.store(0, Ordering::Relaxed);
        // A missing actual both-half proof cannot gain installation authority.
        // It still enters accepted persistent custody and the actual callback
        // rejection/normal disposal path, never a fake original-owner refusal.
        if matched
            && self.claims_open()
            && let Some(resources) = resources
        {
            state.claims = Some(Claims {
                root: root.clone(),
                life: Arc::clone(&slot.life),
                stamp,
                successor_dependency: false,
                resources,
            });
            state.spare_successor = Some(Claims {
                root: root.clone(),
                life: Arc::clone(&slot.life),
                stamp,
                successor_dependency: false,
                resources,
            });
        }
        let mut runtime = runtime;
        let _ = runtime.set_device_metering(true);
        state.runtime = Some(runtime);
        slot.life.live.store(true, Ordering::Release);
        (
            Queued {
                state,
                insert_cut: None,
                mute_fade_restarts: 0,
            },
            AudioCandidateTicket { stamp },
        )
    }
}
