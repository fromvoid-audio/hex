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
                crate::prepared::ReturnedPublication::Eligible(value) => {
                    if let Err(value) = self.ingest_eligible(value) {
                        returns.held = Some(crate::prepared::ReturnedPublication::Eligible(value));
                        return false;
                    }
                }
                crate::prepared::ReturnedPublication::Ordinary(mut value) => {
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
        self.ingest_eligible(returned.0.into_returned())
            .map_err(|value| FinalActiveReturn(EligibleFinalReturn::from_returned(value)))
    }

    /// Called only by the existing lifecycle executor (and owning-module tests).
    pub(crate) fn advance_on_control(&self) {
        self.0
            .eligible
            .advance_publications_on_control(self, self.0.abandoned.load(Ordering::Acquire));
        self.0
            .eligible
            .advance_on_control(self.0.abandoned.load(Ordering::Acquire));
        let _ = self.drain_abandoned_on_control();
    }

    /// UI poll: only moves the already READY bank/receipt. No cleanup, owner
    /// metadata destruction, provider call, join, or blocking execution lock.
    pub(crate) fn recover(&self, ticket: &AudioCandidateTicket) -> Option<AudioCandidateRecovery> {
        let ready = self.0.eligible.recover_publication(ticket)?;
        crate::lifecycle::request_candidate_cleanup(self);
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
        self.0.eligible.complete()
    }

    /// Producer serialization with retirement announcement. The send executes
    /// synchronously under this short lock; no cleanup can queue after Retire.
    pub(crate) fn needs_cleanup_request(&self) -> bool {
        let bank = lock(&self.0.bank);
        !bank.retiring && !bank.scheduled && self.has_work()
    }

    pub(crate) fn schedule(&self, enqueue: impl FnOnce(Self) -> bool) {
        let mut bank = lock(&self.0.bank);
        if bank.retiring || bank.scheduled || !self.has_work() {
            return;
        }
        bank.scheduled = true;
        if !enqueue(self.clone()) {
            bank.scheduled = false;
        }
    }

    fn has_work(&self) -> bool {
        self.0
            .eligible
            .has_work(self.0.abandoned.load(Ordering::Acquire))
    }

    /// Lifecycle-only observation after advancement; pending takes are not
    /// failures. Existing custody retains every failed owner and unwind payload.
    pub(crate) fn cleanup_failed(&self) -> bool {
        if self.0.eligible.cleanup_failed() {
            return true;
        }
        lock(&self.0.returns)
            .as_ref()
            .is_some_and(|r| r.first_panic.is_some())
    }

    /// Idle decision and flag clearing share the ingest/scheduling lock.
    pub(crate) fn job_idle(&self) -> bool {
        let mut bank = lock(&self.0.bank);
        if self.has_work() {
            return false;
        }
        bank.scheduled = false;
        drop(bank);
        self.0.control_wake.notify();
        true
    }

    pub(crate) fn announce_retirement(&self) {
        lock(&self.0.bank).retiring = true;
        self.0.control_wake.notify();
    }

    pub(crate) fn adopt_retirement_job(&self) {
        lock(&self.0.bank).scheduled = false;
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
        let bank = lock(&self.0.bank);
        format!(
            "root={} scheduled={} retiring={} eligible={}",
            bank.root,
            bank.scheduled,
            bank.retiring,
            self.0.eligible.test_publication_status()
        )
    }

    pub(crate) fn report(&self) -> AudioCandidateCustodyReport {
        AudioCandidateCustodyReport {
            occupied_slots: self.0.eligible.occupied_publications().unwrap_or(0),
            metadata_bytes: None,
            runtime_and_shared_overhead_unknown: true,
        }
    }
}
