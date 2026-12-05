//! Tempo-cut preparation, runtime staging, cancellation, and advancement on `Custody`.
use super::*;

impl Custody {
    pub(in crate::candidate_custody) fn prepare_tempo_cut(
        &self,
        token: AudioCandidatePreparationToken,
        observation: crate::prepared::TransportObservation,
        cut: u64,
    ) -> Result<
        hex_engine::session_playback::PreparedTempoAnchor,
        crate::prepared::NativeControlError,
    > {
        use crate::prepared::NativeControlError;
        let loop_state = observation
            .loop_state
            .ok_or_else(|| NativeControlError::failed("tempo cut requires arrangement clock"))?;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::CandidatePreparationBusy)?;
        let bank = lock(&self.bank);
        if bank.closing || bank.root != token.root {
            return Err(NativeControlError::failed(
                "candidate tempo cut output differs",
            ));
        }
        bank.publication
            .slots
            .get(token.slot)
            .filter(|slot| {
                slot.incarnation == token.incarnation
                    && slot.phase == Phase::Reserved
                    && !slot.preparation_retiring
                    && slot.preparation_reservation.is_some()
            })
            .ok_or_else(|| NativeControlError::failed("candidate preparation token differs"))?;
        let work = &mut work.publication;
        let predecessor = bank
            .publication
            .slots
            .iter()
            .find(|slot| {
                slot.phase == Phase::Accepted
                    && slot.life.revision.load(Ordering::Acquire) == observation.audio_revision
                    && slot.context_generation == observation.control_generation
            })
            .and_then(|slot| {
                // Maintenance moves the anchor into its assigned archive
                // while the same runtime is still active on the callback.
                slot.anchors
                    .as_ref()
                    .or_else(|| work.anchors.get(slot.archive)?.as_ref())
                    .filter(|anchors| slot.identity == Some(anchors.identity()))
            })
            .ok_or_else(|| NativeControlError::failed("installed candidate anchors unavailable"))?;
        let successor = work
            .preparations
            .get_mut(token.slot)
            .and_then(Option::as_mut)
            .filter(|e| e.token == token && !e.pending && !e.failed && e.refusal.is_none())
            .and_then(|e| e.cell.as_mut())
            .and_then(|cell| cell.owner_on_control())
            .ok_or_else(|| NativeControlError::failed("candidate preparation is not ready"))?;
        predecessor
            .prepare_tempo_cut_for_preparation(
                successor,
                observation.arrangement_frame,
                observation.performance_frame,
                loop_state,
                cut,
            )
            .map_err(|_| {
                NativeControlError::failed("candidate does not support an exact tempo cut")
            })
    }

    pub(in crate::candidate_custody) fn stage_runtime_preparation(
        &self,
        root: &CandidateRoot,
        token: AudioCandidatePreparationToken,
        header: Header,
        rate: u32,
        expected_context: Option<hex_engine::AudioSourceContext>,
        enqueue: impl FnOnce(Queued),
    ) -> Result<AudioCandidateTicket, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::CandidatePreparationBusy)?;
        let work = &mut *work;
        let (ledger, external) = {
            let bank = lock(&self.bank);
            let slot = bank
                .publication
                .slots
                .get(token.slot)
                .filter(|slot| {
                    bank.root == token.root
                        && slot.incarnation == token.incarnation
                        && slot.phase == Phase::Reserved
                        && !slot.preparation_retiring
                        && slot.preparation_reservation.is_some()
                })
                .ok_or_else(|| NativeControlError::failed("candidate preparation token differs"))?;
            if bank.closing {
                return Err(NativeControlError::failed("candidate Root is closing"));
            }
            let execution = work
                .publication
                .preparations
                .get(token.slot)
                .and_then(Option::as_ref)
                .filter(|e| e.token == token && !e.pending && !e.failed && e.refusal.is_none())
                .ok_or_else(|| NativeControlError::failed("candidate preparation is incomplete"))?;
            let external = execution
                .domains
                .capacity()
                .checked_mul(std::mem::size_of::<AudioCandidateDomainToken>())
                .and_then(|n| n.checked_add(std::mem::size_of::<State>()))
                .and_then(|n| {
                    n.checked_add(
                        slot.streaming
                            .as_ref()
                            .map_or(Some(0), |w| w.backing_bytes())?,
                    )
                })
                .ok_or_else(|| {
                    NativeControlError::failed("candidate mutable runtime storage overflow")
                })?;
            let limits = bank.publication.reservation.ok_or_else(|| {
                NativeControlError::failed("candidate publication is not reserved")
            })?;
            let pending = slot.preparation_reservation.ok_or_else(|| {
                NativeControlError::failed("candidate preparation reservation differs")
            })?;
            if pending.storage.allocation_items > limits.data_rows
                || pending.handle_rows > limits.handle_rows
            {
                return Err(NativeControlError::failed(
                    "candidate ledger reservation exceeded",
                ));
            }
            let mut ledger = limits.ledger();
            if let Some(context) = execution
                .cell
                .as_ref()
                .and_then(|c| c.current_sampler_context())
            {
                if context.project_generation != header.context_generation {
                    return Err(NativeControlError::failed(
                        "current sampler preparation context differs",
                    ));
                }
                ledger.root_rows = 2;
            }
            ledger.data_rows = pending.storage.allocation_items;
            ledger.handle_rows = pending.handle_rows;
            (ledger, external)
        };
        let execution = work.publication.preparations[token.slot]
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("candidate preparation storage differs"))?;
        let summary = match catch_unwind(AssertUnwindSafe(|| {
            let owner = execution
                .cell
                .as_mut()
                .and_then(|c| c.owner_on_control())
                .ok_or("candidate preparation is not ready")?;
            if expected_context.is_some_and(|expected| owner.source_context() != Some(expected)) {
                return Err("candidate preparation source context differs");
            }
            if owner.sample_rate() != rate
                || owner.phase() != hex_engine::AudioCandidateDisposalPhase::Owned
                || header.policy != crate::prepared::PublicationPolicy::InheritRuntime
            {
                return Err("candidate constructor rate or phase differs");
            }
            owner
                .seal_constructor_with_runtime_storage_on_control(ledger, external)
                .map_err(|_| "candidate DATA or resource closure refused")
        })) {
            Ok(result) => result.map_err(NativeControlError::failed)?,
            Err(payload) => {
                execution.failed = true;
                work.publication.failed_payloads[token.slot] = Some(payload);
                let mut bank = lock(&self.bank);
                bank.publication.slots[token.slot].phase = Phase::Failed;
                self.mark_closing(&mut bank);
                return Err(NativeControlError::failed(
                    "candidate preparation is incomplete",
                ));
            }
        };
        let barrier = lock(&root.0.bank);
        if barrier.closing || barrier.retiring {
            return Err(NativeControlError::failed("candidate Root is closing"));
        }
        let owner = execution
            .cell
            .as_mut()
            .and_then(|c| c.owner_on_control())
            .ok_or_else(|| NativeControlError::failed("candidate preparation is not ready"))?;
        let plan = self
            .preflight_stage(StagePreflight {
                root,
                owner,
                domains: &execution.domains,
                header,
                summary,
                preparation: Some(token),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                source_work: &work.sources,
            })
            .map_err(NativeControlError::failed)?;
        let state = Self::publication_state(plan.stamp, &execution.domains, header);
        execution.pending = true;
        // Split itself preflights while borrowed; only fixed moves follow its
        // final take. A scalar refusal leaves the exact owner in this cell.
        let parts = catch_unwind(AssertUnwindSafe(|| {
            execution
                .cell
                .as_mut()
                .ok_or(hex_engine::AudioStorageError::SourceMismatch)?
                .split_for_publication_on_control()
        }));
        let (runtime, anchors) = match parts {
            Ok(Ok(parts)) => parts,
            Ok(Err(_)) => {
                execution.pending = false;
                return Err(NativeControlError::failed(
                    "candidate constructor split refused",
                ));
            }
            Err(payload) => {
                execution.failed = true;
                work.publication.failed_payloads[token.slot] = Some(payload);
                let mut bank = lock(&self.bank);
                bank.publication.slots[token.slot].phase = Phase::Failed;
                self.mark_closing(&mut bank);
                return Err(NativeControlError::failed(
                    "candidate preparation is incomplete",
                ));
            }
        };
        let domains = std::mem::take(&mut execution.domains);
        let (queued, ticket) = self.commit_stage(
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
        );
        enqueue(queued);
        execution.pending = false;
        drop(barrier);
        self.advance_runtime_preparations(&mut work.publication, false);
        Ok(ticket)
    }
    pub(in crate::candidate_custody) fn cancel_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
    ) -> bool {
        let mut bank = lock(&self.bank);
        if bank.root != token.root {
            return false;
        }
        let Some(slot) = bank.publication.slots.get_mut(token.slot).filter(|s| {
            s.incarnation == token.incarnation
                && s.phase == Phase::Reserved
                && s.preparation_reservation.is_some()
        }) else {
            return false;
        };
        slot.preparation_retiring = true;
        true
    }
    pub(in super::super) fn advance_runtime_preparations(&self, work: &mut Work, abandoned: bool) {
        for index in 0..work.preparations.len() {
            let Some(execution) = work.preparations[index].as_mut() else {
                continue;
            };
            if execution.pending || execution.failed || work.failed_payloads[index].is_some() {
                continue;
            }
            let metadata_only = {
                let bank = lock(&self.bank);
                let slot = &bank.publication.slots[index];
                slot.preparation_metadata_pending && slot.preparation_reservation.is_none()
            };
            {
                let mut bank = lock(&self.bank);
                let closing = bank.closing;
                let slot = &mut bank.publication.slots[index];
                if !metadata_only
                    && (slot.phase != Phase::Reserved
                        || (!slot.preparation_retiring
                            && !closing
                            && !abandoned
                            && execution.refusal.is_none()))
                {
                    continue;
                }
                if !metadata_only {
                    slot.phase = Phase::Cleaning;
                }
            }
            execution.pending = true;
            let result = catch_unwind(AssertUnwindSafe(|| {
                if let Some(cell) = execution.cell.as_mut() {
                    cell.cleanup_on_control()?;
                }
                drop(execution.cell.take());
                Ok::<_, hex_engine::AudioStorageError>(())
            }));
            match result {
                Ok(Ok(())) => {}
                result => {
                    execution.failed = true;
                    let mut bank = lock(&self.bank);
                    bank.publication.slots[index].phase = Phase::Failed;
                    self.mark_closing(&mut bank);
                    if let Err(payload) = result {
                        work.failed_payloads[index] = Some(payload);
                    }
                    continue;
                }
            }
            if metadata_only {
                let removed = work.preparations[index].take();
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(removed))) {
                    work.failed_payloads[index] = Some(payload);
                    let mut bank = lock(&self.bank);
                    bank.publication.slots[index].phase = Phase::Failed;
                    self.mark_closing(&mut bank);
                } else {
                    lock(&self.bank).publication.slots[index].preparation_metadata_pending = false;
                }
                continue;
            }
            // Domains are scalar associations; remove uses under the bank, then
            // destroy the actual metadata backing outside it before vacancy.
            {
                let mut bank = lock(&self.bank);
                if execution.domains.iter().any(|token| {
                    bank.domains
                        .get(token.slot)
                        .is_none_or(|d| !d.matches(*token) || d.uses == 0)
                }) {
                    execution.failed = true;
                } else {
                    for token in &execution.domains {
                        bank.domains[token.slot].uses -= 1;
                    }
                }
                if execution.failed {
                    bank.publication.slots[index].phase = Phase::Failed;
                    self.mark_closing(&mut bank);
                    continue;
                }
            }
            let archive = { lock(&self.bank).publication.slots[index].archive };
            let removed = work.preparations[index].take();
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(removed))) {
                work.failed_payloads[index] = Some(payload);
                let mut bank = lock(&self.bank);
                bank.publication.slots[index].phase = Phase::Failed;
                self.mark_closing(&mut bank);
                continue;
            }
            let mut bank = lock(&self.bank);
            bank.publication.archives[archive] = false;
            let slot = &mut bank.publication.slots[index];
            slot.preparation_reservation = None;
            slot.preparation_retiring = false;
            slot.phase = Phase::Vacant;
            slot.retained = 0;
            slot.peak = 0;
        }
    }
}
