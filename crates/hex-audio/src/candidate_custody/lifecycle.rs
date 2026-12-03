//! Return ingestion, abandonment draining, control-side cleanup advancement,
//! UI recovery, lifecycle scheduling, and custody reporting on [`CandidateRoot`].

use super::*;

impl CandidateRoot {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn abandon_native_endpoint_returns(
        &self,
        receiver: Option<rtrb::Consumer<NativeEndpointEnvelope>>,
        held: Option<NativeEndpointEnvelope>,
    ) {
        if receiver.is_some() || held.is_some() {
            let mut native_returns = lock(&self.0.native_returns);
            *native_returns = Some(AbandonedNativeEndpointReturns { receiver, held });
        }
    }

    pub(crate) fn abandon_control(
        &self,
        receiver: Option<rtrb::Consumer<crate::prepared::ReturnedPublication>>,
        held: Option<crate::prepared::ReturnedPublication>,
    ) {
        // Sole non-Clone Control moves this endpoint exactly once. No earlier
        // receiver installation exists, so no owner-bearing value is overwritten.
        let mut returns = lock(&self.0.returns);
        if let Some(receiver) = receiver {
            *returns = Some(AbandonedReturns {
                receiver,
                held,
                pending: false,
                first_panic: None,
            });
        }
        drop(returns);
        // Native source cancellation may perform control-side descriptor I/O;
        // it must not run under the ordinary return/terminal lock.
        self.0.eligible.close();
        self.0.abandoned.store(true, Ordering::Release);
        crate::lifecycle::request_candidate_cleanup(self);
    }

    fn drain_abandoned_on_control(&self) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let Ok(mut native_returns) = self.0.native_returns.try_lock() else {
                return false;
            };
            if let Some(returns) = native_returns.as_mut() {
                for _ in 0..=crate::prepared::NATIVE_ENDPOINT_QUEUE_CAPACITY {
                    let endpoint = returns
                        .held
                        .take()
                        .or_else(|| returns.receiver.as_mut().and_then(|r| r.pop().ok()));
                    let Some(endpoint) = endpoint else {
                        break;
                    };
                    if let Err(endpoint) = self.ingest_native_endpoint(endpoint) {
                        returns.held = Some(endpoint);
                        return false;
                    }
                }
            }
        }
        let Ok(mut returns) = self.0.returns.try_lock() else {
            return false;
        };
        let Some(returns) = returns.as_mut() else {
            return true;
        };
        if returns.pending || returns.first_panic.is_some() {
            return false;
        }
        for _ in 0..crate::prepared::RETIRED + 1 {
            let value = returns.held.take().or_else(|| returns.receiver.pop().ok());
            let Some(value) = value else {
                return true;
            };
            match value {
                crate::prepared::ReturnedPublication::Domain(pages) => {
                    if let Err(pages) = self.ingest_pages(pages) {
                        returns.held = Some(crate::prepared::ReturnedPublication::Domain(pages));
                        return false;
                    }
                }
                crate::prepared::ReturnedPublication::Candidate(candidate) => {
                    if let Err(candidate) = self.ingest(candidate) {
                        returns.held =
                            Some(crate::prepared::ReturnedPublication::Candidate(candidate));
                        return false;
                    }
                }
                crate::prepared::ReturnedPublication::Eligible(value) => {
                    if let Err(value) = self.ingest_eligible(value) {
                        returns.held = Some(crate::prepared::ReturnedPublication::Eligible(value));
                        return false;
                    }
                }
                crate::prepared::ReturnedPublication::Legacy(mut value) => {
                    value.release_streams_on_control(self);
                    returns.pending = true;
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
                        returns.first_panic = Some(payload);
                        self.close();
                        return false;
                    }
                    returns.pending = false;
                }
            }
        }
        false
    }

    pub(crate) fn ingest_final(
        &self,
        returned: FinalActiveReturn,
    ) -> Result<(), FinalActiveReturn> {
        match returned {
            FinalActiveReturn::Eligible(value) => self
                .ingest_eligible(value.into_returned())
                .map_err(|value| {
                    FinalActiveReturn::Eligible(EligibleFinalReturn::from_returned(value))
                }),
            FinalActiveReturn::Unclaimed { stamp, owner } => self
                .ingest(ReturnedCandidate {
                    stamp,
                    owner,
                    return_kind: AudioCandidateReturnKind::FinalActive,
                })
                .map_err(|value| FinalActiveReturn::Unclaimed {
                    stamp: value.stamp,
                    owner: value.owner,
                }),
        }
    }

    pub(crate) fn ingest(&self, returned: ReturnedCandidate) -> Result<(), ReturnedCandidate> {
        let mut bank = lock(&self.0.bank);
        let a = returned.stamp;
        if a.root != bank.root {
            return Err(returned);
        }
        let Some(slot) = bank.slots.get_mut(a.slot) else {
            return Err(returned);
        };
        if slot.incarnation != a.incarnation
            || slot.identity != Some(a.owner)
            || returned.owner.identity() != a.owner
            || slot.phase != Phase::Accepted
            || slot.returned.is_some()
            || slot.ready.is_some()
        {
            return Err(returned);
        }
        slot.returned = Some(returned);
        slot.phase = Phase::Returned;
        Ok(())
    }

    /// Called only by the existing lifecycle executor (and owning-module tests).
    /// Persistent Work outlives every control-side destructor/join unwind.
    pub(crate) fn advance_on_control(&self) {
        self.0
            .eligible
            .advance_publications_on_control(self, self.0.abandoned.load(Ordering::Acquire));
        self.0
            .eligible
            .advance_on_control(self.0.abandoned.load(Ordering::Acquire));
        if !self.drain_abandoned_on_control() {
            return;
        }
        let Ok(mut work) = self.0.execution.try_lock() else {
            return;
        };
        #[cfg(test)]
        {
            work.last_thread = Some(std::thread::current().id());
        }
        if work.bank_drop_pending || work.metadata_drop_pending || work.first_panic.is_some() {
            return;
        }
        if work.current.is_none() && work.bank_drop.is_none() {
            let mut bank = lock(&self.0.bank);
            for (index, slot) in bank.slots.iter_mut().enumerate() {
                if self.0.abandoned.load(Ordering::Acquire) && slot.phase == Phase::Complete {
                    let stamp = slot.ready.as_ref().map(|ready| Stamp {
                        root: self.root_id(),
                        slot: index,
                        incarnation: slot.incarnation,
                        owner: ready.disposed.identity(),
                    });
                    if let (Some(stamp), Some(ready)) = (stamp, slot.ready.take()) {
                        work.bank_drop = Some((stamp, ready));
                        slot.phase = Phase::Cleaning;
                    }
                    break;
                }
                if slot.phase == Phase::Returned
                    && slot.catalog.is_some()
                    && slot.returned.is_some()
                {
                    if let (Some(returned), Some(catalog)) =
                        (slot.returned.take(), slot.catalog.take())
                    {
                        work.current = Some(Execution {
                            stamp: returned.stamp,
                            owner: returned.owner,
                            return_kind: returned.return_kind,
                            catalog,
                            disposed: None,
                            inputs: None,
                            failed: false,
                            first_panic: None,
                            #[cfg(test)]
                            _probe: None,
                        });
                        slot.phase = Phase::Cleaning;
                    }
                    break;
                }
            }
        }
        if let Some((stamp, _)) = work.bank_drop.as_ref() {
            let stamp = *stamp;
            work.bank_drop_pending = true;
            match catch_unwind(AssertUnwindSafe(|| drop(work.bank_drop.take()))) {
                Err(payload) => {
                    work.first_panic = Some(payload);
                    self.close();
                    return;
                }
                Ok(()) => work.bank_drop_pending = false,
            }
            let mut bank = lock(&self.0.bank);
            if let Some(slot) = bank.slots.get_mut(stamp.slot)
                && slot.incarnation == stamp.incarnation
                && slot.identity == Some(stamp.owner)
            {
                slot.phase = Phase::Vacant;
                slot.identity = None;
                slot.domain_count = 0;
            }
            return;
        }
        let Some(current) = work.current.as_mut() else {
            return;
        };
        if current.failed {
            self.close();
            return;
        }
        // No ordinary bank lock is held across provider/destructor/join work.
        let result = catch_unwind(AssertUnwindSafe(|| {
            if current.disposed.is_none() {
                current.disposed = Some(current.owner.dispose_on_control().map_err(|_| ())?);
            }
            if !current.catalog.cleanup()? {
                return Ok(false);
            }
            if current.inputs.is_none() {
                current.inputs = current.owner.recover_inputs_on_control();
            }
            current.inputs.as_ref().ok_or(())?;
            Ok(true)
        }));
        let complete = match result {
            Ok(Ok(complete)) => complete,
            Ok(Err(())) => {
                current.failed = true;
                false
            }
            Err(payload) => {
                current.first_panic = Some(payload);
                current.failed = true;
                false
            }
        };
        let stamp = current.stamp;
        {
            let mut bank = lock(&self.0.bank);
            if current.failed {
                bank.closing = true;
            }
            let Some(slot) = bank.slots.get_mut(stamp.slot) else {
                current.failed = true;
                bank.closing = true;
                return;
            };
            if slot.incarnation != stamp.incarnation || slot.identity != Some(stamp.owner) {
                current.failed = true;
                bank.closing = true;
                return;
            }
            if current.failed {
                slot.phase = Phase::Failed;
            }
            if !complete {
                return;
            }
            if slot.ready.is_some() || current.inputs.is_none() || current.disposed.is_none() {
                current.failed = true;
                slot.phase = Phase::Failed;
                bank.closing = true;
                return;
            }
            if let (Some(inputs), Some(disposed)) = (current.inputs.take(), current.disposed.take())
            {
                slot.ready = Some(AudioCandidateRecovery {
                    inputs,
                    disposed,
                    return_kind: current.return_kind,
                });
            }
            // READY remains unpublished until all empty owner/container metadata
            // has normally finished destruction on this same worker.
            slot.phase = Phase::Cleaning;
        }
        work.metadata_drop_pending = true;
        match catch_unwind(AssertUnwindSafe(|| drop(work.current.take()))) {
            Err(payload) => {
                work.first_panic = Some(payload);
                self.close();
                return;
            }
            Ok(()) => work.metadata_drop_pending = false,
        }
        let mut bank = lock(&self.0.bank);
        if let Some(slot) = bank.slots.get_mut(stamp.slot)
            && slot.incarnation == stamp.incarnation
            && slot.identity == Some(stamp.owner)
            && slot.ready.is_some()
        {
            slot.phase = Phase::Complete;
        }
    }

    /// UI poll: only moves the already READY bank/receipt. No cleanup, owner
    /// metadata destruction, provider call, join, or blocking execution lock.
    pub(crate) fn recover(&self, ticket: &AudioCandidateTicket) -> Option<AudioCandidateRecovery> {
        if let Some(ready) = self.0.eligible.recover_publication(ticket) {
            crate::lifecycle::request_candidate_cleanup(self);
            return Some(ready);
        }
        let mut bank = self.0.bank.try_lock().ok()?;
        let a = ticket.stamp;
        if a.root != bank.root {
            return None;
        }
        let slot = bank.slots.get_mut(a.slot)?;
        if slot.incarnation != a.incarnation
            || slot.identity != Some(a.owner)
            || slot.phase != Phase::Complete
        {
            return None;
        }
        let ready = slot.ready.take()?;
        slot.phase = Phase::Vacant;
        slot.identity = None;
        slot.domain_count = 0;
        Some(ready)
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_return_metadata_dropped(&self, ticket: &AudioCandidateTicket) -> bool {
        self.0.eligible.test_return_metadata_dropped(ticket)
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    #[cfg(test)]
    pub(crate) fn test_eligible_complete(&self) -> bool {
        self.0.eligible.complete()
    }

    pub(crate) fn finish_on_control(&self) -> bool {
        self.close();
        self.advance_on_control();
        lock(&self.0.bank)
            .slots
            .iter()
            .all(|s| s.phase == Phase::Vacant)
            && self.0.eligible.complete()
    }

    /// Producer serialization with retirement announcement. The send executes
    /// synchronously under this short lock; no cleanup can queue after Retire.
    pub(crate) fn needs_cleanup_request(&self) -> bool {
        let bank = lock(&self.0.bank);
        !bank.retiring && !bank.scheduled && self.has_work(&bank)
    }

    pub(crate) fn schedule(&self, enqueue: impl FnOnce(Self) -> bool) {
        let mut bank = lock(&self.0.bank);
        if bank.retiring || bank.scheduled || !self.has_work(&bank) {
            return;
        }
        bank.scheduled = true;
        if !enqueue(self.clone()) {
            bank.scheduled = false;
        }
    }

    fn has_work(&self, bank: &Bank) -> bool {
        self.0
            .eligible
            .has_work(self.0.abandoned.load(Ordering::Acquire))
            || bank.slots.iter().any(|slot| {
                matches!(
                    slot.phase,
                    Phase::Returned | Phase::Cleaning | Phase::Failed
                ) || (self.0.abandoned.load(Ordering::Acquire)
                    && matches!(slot.phase, Phase::Accepted | Phase::Complete))
            })
    }

    /// Lifecycle-only observation after advancement; pending takes are not
    /// failures. Existing custody retains every failed owner and unwind payload.
    pub(crate) fn cleanup_failed(&self) -> bool {
        if self.0.eligible.cleanup_failed() {
            return true;
        }
        if lock(&self.0.returns)
            .as_ref()
            .is_some_and(|r| r.first_panic.is_some())
        {
            return true;
        }
        let work = lock(&self.0.execution);
        work.first_panic.is_some() || work.current.as_ref().is_some_and(|c| c.failed)
    }

    /// Idle decision and flag clearing share the ingest/scheduling lock.
    pub(crate) fn job_idle(&self) -> bool {
        let mut bank = lock(&self.0.bank);
        if self.has_work(&bank) {
            return false;
        }
        bank.scheduled = false;
        true
    }

    pub(crate) fn announce_retirement(&self) {
        lock(&self.0.bank).retiring = true;
    }

    pub(crate) fn adopt_retirement_job(&self) {
        lock(&self.0.bank).scheduled = false;
    }

    #[cfg(test)]
    pub(crate) fn cleanup_thread(&self) -> Option<std::thread::ThreadId> {
        self.0
            .execution
            .try_lock()
            .ok()
            .and_then(|work| work.last_thread)
    }

    #[cfg(test)]
    pub(crate) fn cleanup_scheduled(&self) -> bool {
        lock(&self.0.bank).scheduled
    }

    /// Run `f` while holding the eligible domain bank, as a lifecycle cleanup
    /// pass does, so tests can reproduce contended nonblocking observations.
    #[cfg(test)]
    pub(crate) fn with_domain_bank_held<R>(&self, f: impl FnOnce() -> R) -> R {
        self.0.eligible.with_bank_held(f)
    }

    #[cfg(test)]
    pub(crate) fn test_status(&self) -> String {
        let work = self.0.execution.try_lock().ok();
        let bank = lock(&self.0.bank);
        format!(
            "root={} scheduled={} retiring={} slots={:?} work={:?} eligible={}",
            bank.root,
            bank.scheduled,
            bank.retiring,
            bank.slots.iter().map(|s| s.phase).collect::<Vec<_>>(),
            work.as_ref().map(|w| (
                w.current.as_ref().map(|c| (c.failed, c.owner.phase())),
                w.bank_drop_pending,
                w.metadata_drop_pending,
                w.first_panic.is_some()
            )),
            self.0.eligible.test_publication_status()
        )
    }

    pub(crate) fn report(&self) -> AudioCandidateCustodyReport {
        if let Some(occupied_slots) = self.0.eligible.occupied_publications() {
            // This public legacy scalar is never a complete native witness.
            // Exact private DATA/resource custody does not resolve opaque bytes.
            return AudioCandidateCustodyReport {
                occupied_slots,
                metadata_bytes: None,
                runtime_and_shared_overhead_unknown: true,
            };
        }
        let execution = self.0.execution.try_lock().ok();
        let bank = lock(&self.0.bank);
        let mut bytes = bank
            .slots
            .capacity()
            .checked_mul(std::mem::size_of::<Slot>())
            .and_then(|n| n.checked_add(std::mem::size_of::<Inner>()))
            .and_then(|n| n.checked_add(eligible::pages::signal_data_bytes()?));
        for slot in &bank.slots {
            for catalog in slot.catalog.iter() {
                bytes = bytes.and_then(|n| n.checked_add(catalog.metadata_bytes()?));
            }
        }
        if let Some(execution) = execution.as_ref().and_then(|e| e.current.as_ref()) {
            bytes = bytes.and_then(|n| n.checked_add(execution.catalog.metadata_bytes()?));
        } else if execution.is_none() {
            bytes = None;
        }
        AudioCandidateCustodyReport {
            occupied_slots: bank
                .slots
                .iter()
                .filter(|s| s.phase != Phase::Vacant)
                .count(),
            metadata_bytes: bytes,
            runtime_and_shared_overhead_unknown: true,
        }
    }
}
