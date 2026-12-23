//! `Custody` retiring-edit reservation, polling, receipt acknowledgement, and shutdown drain.
use super::*;

impl Drain {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            ordinal: 0,
            delivery: None,
            accepted_latency: None,
            retained: Vec::new(),
        }
    }
}

// A reservation can outlive the controller when stopped renewal consumes
// the original worker and returns only a failure owner for disposal.
fn refused_renewal(slot: &Slot, cell: &Execution) -> bool {
    slot.phase == Phase::Cleaning
        && slot.retiring
        && slot.processor.is_none()
        && !slot.endpoint_loaned
        && slot.endpoint_return.is_none()
        && cell.constructor_refused
        && matches!(
            cell.owner,
            Some(Owner::Refused(_) | Owner::WorkerRefused(_))
        )
}

impl Custody {
    pub(in super::super) fn reserve_retiring_edits(
        &self,
        binding: Binding,
    ) -> Result<usize, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut bank = lock(&self.bank);
        if !self.enabled() || bank.closing {
            return Err(NativeControlError::failed("native capture is closing"));
        }
        let index = bank
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let slot = &mut bank.sources.slots[index];
        if slot.phase != Phase::Accepted
            || slot.retiring
            || slot.starting
            || slot.processor.is_none()
        {
            return Err(NativeControlError::failed(
                "native retiring edit reservation differs",
            ));
        }
        if slot.retiring_edit_reserved {
            return Err(NativeControlError::failed(
                "native retiring edits already reserved",
            ));
        }
        slot.retiring_edit_reserved = true;
        self.retiring_edit_alive[index].store(true, Ordering::Release);
        Ok(index)
    }

    pub(in super::super) fn claim_retiring_edits(
        &self,
        binding: Binding,
        recovery: Option<bool>,
    ) -> Result<(), crate::prepared::NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| crate::prepared::NativeControlError::PreparationBusy)?;
        self.claim_retiring_edits_with_work(&mut work.sources, binding, recovery)
    }

    fn claim_retiring_edits_with_work(
        &self,
        work: &mut Work,
        binding: Binding,
        recovery: Option<bool>,
    ) -> Result<(), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let bank = lock(&self.bank);
        let index = bank
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let slot = &bank.sources.slots[index];
        let cell = &mut work.cells[index];
        if slot.starting || cell.pending {
            return Err(NativeControlError::PreparationBusy);
        }
        if !slot.retiring_edit_reserved
            || !self.retiring_edit_alive[index].load(Ordering::Acquire)
            || cell.first_panic.is_some()
            || cell.cleanup_error.is_some()
            || cell.disposal.is_some()
            || cell.retiring_edits.is_some()
        {
            return Err(NativeControlError::failed(
                "native retiring edit claim differs",
            ));
        }
        // No live controller remains to seal. Only an unclaimed reservation
        // without an admitted read can start resolved. An existing drain must
        // keep its original pages and outstanding receipt.
        if recovery.is_none()
            && refused_renewal(slot, cell)
            && !bank.publication.references_native_source(index)
        {
            cell.retiring_edits = Some(Drain::new(Stage::Resolved));
            return Ok(());
        }
        if slot.phase != Phase::Accepted || cell.cause().is_some() {
            return Err(NativeControlError::failed(
                "native retiring edit claim differs",
            ));
        }
        let mode = match cell.owner.as_ref() {
            Some(Owner::Effect(owner))
                if owner.binding() == binding
                    && slot.identity == Some(owner.identity())
                    && slot.processor == Some(owner.prepared())
                    && !slot.endpoint_loaned
                    && slot.endpoint_return.is_none() =>
            {
                owner.edit_read_mode()?
            }
            Some(Owner::Loaned(owner))
                if owner.binding() == binding
                    && slot.identity == Some(owner.identity())
                    && slot.processor == Some(owner.prepared())
                    && slot.endpoint_loaned
                    && slot.endpoint_return.is_some() =>
            {
                owner.edit_read_mode()?
            }
            _ => {
                return Err(NativeControlError::failed(
                    "native retiring edit owner differs",
                ));
            }
        };
        let stage = match (mode, recovery) {
            (None, None) => Stage::Live(None),
            (Some(actual), Some(expected)) if actual == expected => Stage::Live(Some(actual)),
            _ => {
                return Err(NativeControlError::EditObservationModeDiffers);
            }
        };
        cell.retiring_edits = Some(Drain::new(stage));
        Ok(())
    }

    pub(in super::super) fn poll_retiring_edits(
        &self,
        binding: Binding,
    ) -> Result<Progress, crate::prepared::NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| crate::prepared::NativeControlError::PreparationBusy)?;
        self.poll_retiring_edits_with_work(&mut work.sources, binding)
    }

    fn poll_retiring_edits_with_work(
        &self,
        work: &mut Work,
        binding: Binding,
    ) -> Result<Progress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let (index, quiescent) = {
            let bank = lock(&self.bank);
            let index = bank
                .sources
                .index(binding)
                .ok_or_else(|| NativeControlError::failed("native source differs"))?;
            let slot = &bank.sources.slots[index];
            let cell = &work.cells[index];
            if slot.retiring_edit_reserved
                && self.retiring_edit_alive[index].load(Ordering::Acquire)
                && let Some((ordinal, batch)) = cell
                    .retiring_edits
                    .as_ref()
                    .and_then(|drain| drain.delivery)
            {
                return Ok(Progress::Batch(
                    Receipt { binding, ordinal },
                    Box::new(batch),
                ));
            }
            if slot.starting || cell.pending {
                return Err(NativeControlError::PreparationBusy);
            }
            if !slot.retiring_edit_reserved
                || !self.retiring_edit_alive[index].load(Ordering::Acquire)
                || cell.first_panic.is_some()
                || cell.cleanup_error.is_some()
                || cell.disposal.is_some()
            {
                return Err(NativeControlError::failed(
                    "native retiring edit custody differs",
                ));
            }
            let quiescent = slot.retiring
                && !(slot.endpoint_loaned
                    || slot.endpoint_return.is_some()
                    || bank.publication.references_native_source(index));
            if quiescent
                && refused_renewal(slot, cell)
                && cell
                    .retiring_edits
                    .as_ref()
                    .is_some_and(|drain| matches!(drain.stage, Stage::Resolved))
            {
                drop(bank);
                return Ok(self.finish_retiring_edits(work, index));
            }
            if slot.phase != Phase::Accepted || cell.cause().is_some() {
                return Err(NativeControlError::failed(
                    "native retiring edit custody differs",
                ));
            }
            match cell.owner.as_ref() {
                Some(Owner::Effect(owner))
                    if owner.binding() == binding
                        && slot.identity == Some(owner.identity())
                        && slot.processor == Some(owner.prepared())
                        && !slot.endpoint_loaned
                        && slot.endpoint_return.is_none()
                        && owner.constructor_storage_on_control().is_some() => {}
                Some(Owner::Loaned(owner))
                    if owner.binding() == binding
                        && slot.identity == Some(owner.identity())
                        && slot.processor == Some(owner.prepared())
                        && slot.endpoint_loaned
                        && slot.endpoint_return.is_some()
                        && owner.constructor_storage_on_control().is_some() => {}
                _ => {
                    return Err(NativeControlError::failed(
                        "native retiring edit owner differs",
                    ));
                }
            }
            (index, quiescent)
        };
        let cell = &mut work.cells[index];
        let drain = cell
            .retiring_edits
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native retiring edit claim missing"))?;
        if let Stage::Live(pending) = &mut drain.stage {
            if quiescent {
                let Some(Owner::Effect(owner)) = cell.owner.as_ref() else {
                    return Err(NativeControlError::failed(
                        "native retiring edit owner differs",
                    ));
                };
                owner.revoke_retiring_edits();
                drain.stage = pending.map_or(Stage::Seal(None), Stage::Prior);
                return Ok(Progress::Pending);
            }
            // A live tail can still request latency compensation changes.
            // Observe them on this same reader rather than silently hiding one.
            let mode = pending.unwrap_or(true);
            let result = match cell.owner.as_mut() {
                Some(Owner::Effect(owner)) if owner.transport_is_live_on_control() => {
                    if mode {
                        owner.poll_recovery_edits(false)
                    } else {
                        owner.poll_parameter_edits().map(|result| {
                            result.map(|edits| RecoveryEdits {
                                edits,
                                pending_latency_restart: None,
                            })
                        })
                    }
                }
                Some(Owner::Loaned(owner)) if owner.transport_is_live_on_control() => {
                    if mode {
                        owner.poll_recovery_edits(false)
                    } else {
                        owner.poll_parameter_edits().map(|result| {
                            result.map(|edits| RecoveryEdits {
                                edits,
                                pending_latency_restart: None,
                            })
                        })
                    }
                }
                Some(Owner::Effect(_) | Owner::Loaned(_)) => return Ok(Progress::Pending),
                _ => {
                    return Err(NativeControlError::failed(
                        "native retiring edit owner differs",
                    ));
                }
            };
            return match result {
                Ok(None) => {
                    *pending = Some(mode);
                    Ok(Progress::Pending)
                }
                Ok(Some(batch)) => {
                    *pending = None;
                    // ACK transfers the restart obligation; it does not
                    // reactivate the still-audible source. The helper keeps
                    // reporting the same ordinal until actual reactivation.
                    let latency_delivered = batch.pending_latency_restart.is_none_or(|ordinal| {
                        drain
                            .accepted_latency
                            .is_some_and(|accepted| accepted >= ordinal)
                    });
                    if batch.edits.as_slice().is_empty() && latency_delivered {
                        return Ok(Progress::Pending);
                    }
                    let ordinal = drain.ordinal.checked_add(1).ok_or_else(|| {
                        NativeControlError::failed(
                            "native retiring edit receipt sequence exhausted",
                        )
                    })?;
                    drain.ordinal = ordinal;
                    drain.delivery = Some((ordinal, batch));
                    Ok(Progress::Batch(
                        Receipt { binding, ordinal },
                        Box::new(batch),
                    ))
                }
                Err(NativeControlError::EditSourceNotLive) => Ok(Progress::Pending),
                Err(reason) => Err(reason),
            };
        }
        let owner = match cell.owner.as_mut() {
            Some(Owner::Effect(owner)) if quiescent => owner,
            Some(Owner::Effect(_) | Owner::Loaned(_)) => return Ok(Progress::Pending),
            _ => {
                return Err(NativeControlError::failed(
                    "native retiring edit owner differs",
                ));
            }
        };
        let result = match &mut drain.stage {
            Stage::Live(_) => {
                return Err(NativeControlError::failed(
                    "native retiring edit stage differs",
                ));
            }
            Stage::Prior(recovery) => match owner.poll_stopped_edits(*recovery)? {
                StoppedEditProgress::Pending => return Ok(Progress::Pending),
                StoppedEditProgress::Completed(batch) => {
                    drain.stage = Stage::Seal(None);
                    Some(*batch)
                }
            },
            Stage::Close(query) => {
                if query.is_none() {
                    *query = Some(owner.begin_controller_query(ControllerRequest::CloseEditor)?);
                    return Ok(Progress::Pending);
                }
                match owner.poll_controller_query(query.as_ref().ok_or_else(|| {
                    NativeControlError::failed("native editor close token missing")
                })?)? {
                    NativeWorkerControllerProgress::Pending => return Ok(Progress::Pending),
                    NativeWorkerControllerProgress::Editor(PluginEditorState::Closed) => {
                        drain.stage = Stage::Drain;
                        return Ok(Progress::Pending);
                    }
                    _ => {
                        return Err(NativeControlError::failed(
                            "native retiring editor close failed",
                        ));
                    }
                }
            }
            // Keep an open editor available while the producer reports an
            // active gesture; closing it first could prevent the real End.
            Stage::Seal(query) => {
                if query.is_none() {
                    *query =
                        Some(owner.begin_controller_query(ControllerRequest::SealEditorEdits)?);
                    return Ok(Progress::Pending);
                }
                match owner.poll_controller_query(query.as_ref().ok_or_else(|| {
                    NativeControlError::failed("native editor seal token missing")
                })?)? {
                    NativeWorkerControllerProgress::Pending => return Ok(Progress::Pending),
                    NativeWorkerControllerProgress::EditorSeal(EditorSealState::Sealed) => {
                        drain.stage = Stage::Close(None);
                        return Ok(Progress::Pending);
                    }
                    NativeWorkerControllerProgress::EditorSeal(EditorSealState::NotSealed) => {
                        *query = None;
                        return Err(NativeControlError::failed(
                            "native editor gesture remains active",
                        ));
                    }
                    _ => {
                        return Err(NativeControlError::failed(
                            "native retiring editor seal failed",
                        ));
                    }
                }
            }
            Stage::Disposition => {
                return Ok(Progress::Disposition(Receipt {
                    binding,
                    ordinal: drain.ordinal,
                }));
            }
            Stage::Resolved => return Ok(self.finish_retiring_edits(work, index)),
            Stage::Drain => {
                let batch = owner.poll_sealed_edits()?;
                let latency_delivered = batch.pending_latency_restart.is_none_or(|ordinal| {
                    drain
                        .accepted_latency
                        .is_some_and(|accepted| accepted >= ordinal)
                });
                if batch.edits.pending == 0
                    && batch.edits.as_slice().is_empty()
                    && latency_delivered
                {
                    if !drain.retained.is_empty() {
                        drain.ordinal = drain.ordinal.checked_add(1).ok_or_else(|| {
                            NativeControlError::failed(
                                "native retiring edit receipt sequence exhausted",
                            )
                        })?;
                        drain.stage = Stage::Disposition;
                        return Ok(Progress::Disposition(Receipt {
                            binding,
                            ordinal: drain.ordinal,
                        }));
                    }
                    return Ok(self.finish_retiring_edits(work, index));
                }
                Some(batch)
            }
        };
        if let Some(batch) = result {
            let ordinal = drain.ordinal.checked_add(1).ok_or_else(|| {
                NativeControlError::failed("native retiring edit receipt sequence exhausted")
            })?;
            drain.ordinal = ordinal;
            drain.delivery = Some((ordinal, batch));
            return Ok(Progress::Batch(
                Receipt { binding, ordinal },
                Box::new(batch),
            ));
        }
        Ok(Progress::Pending)
    }

    fn finish_retiring_edits(&self, work: &mut Work, index: usize) -> Progress {
        lock(&self.bank).sources.slots[index].retiring_edit_reserved = false;
        self.retiring_edit_alive[index].store(false, Ordering::Release);
        work.cells[index].retiring_edits = None;
        Progress::Complete
    }

    /// Retain an admitted page before allowing the source to deliver another.
    pub(super) fn retain_retiring_edit_page(
        &self,
        binding: Binding,
        receipt: Receipt,
    ) -> Result<(), crate::prepared::NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| crate::prepared::NativeControlError::PreparationBusy)?;
        self.consume_retiring_edit_receipt(&mut work.sources, binding, receipt, true)
    }

    pub(super) fn retained_retiring_edit_sequence(
        &self,
        binding: Binding,
        receipt: Receipt,
    ) -> Result<Vec<ParameterEdit>, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        // Work keeps the source cell pinned while copying the retained pages.
        let index = lock(&self.bank)
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let drain = work.sources.cells[index]
            .retiring_edits
            .as_ref()
            .ok_or_else(|| NativeControlError::failed("native retiring edit claim missing"))?;
        if receipt.binding != binding
            || receipt.ordinal != drain.ordinal
            || !matches!(drain.stage, Stage::Disposition)
        {
            return Err(NativeControlError::failed(
                "native retiring edit disposition differs",
            ));
        }
        let mut sequence = Vec::new();
        sequence
            .try_reserve_exact(drain.retained.len())
            .map_err(|_| NativeControlError::failed("native retiring edit allocation failed"))?;
        sequence.extend_from_slice(&drain.retained);
        Ok(sequence)
    }

    pub(in super::super) fn acknowledge_retiring_edits(
        &self,
        binding: Binding,
        receipt: Receipt,
    ) -> Result<(), crate::prepared::NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| crate::prepared::NativeControlError::PreparationBusy)?;
        self.acknowledge_retiring_edits_with_work(&mut work.sources, binding, receipt)
    }

    fn acknowledge_retiring_edits_with_work(
        &self,
        work: &mut Work,
        binding: Binding,
        receipt: Receipt,
    ) -> Result<(), crate::prepared::NativeControlError> {
        self.consume_retiring_edit_receipt(work, binding, receipt, false)
    }

    fn consume_retiring_edit_receipt(
        &self,
        work: &mut Work,
        binding: Binding,
        receipt: Receipt,
        retain: bool,
    ) -> Result<(), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let index = lock(&self.bank)
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let drain = work.cells[index]
            .retiring_edits
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native retiring edit claim missing"))?;
        if receipt.binding != binding {
            return Err(NativeControlError::failed(
                "native retiring edit receipt differs",
            ));
        }
        if matches!(drain.stage, Stage::Disposition) {
            if retain || receipt.ordinal != drain.ordinal {
                return Err(NativeControlError::failed(
                    "native retiring edit disposition differs",
                ));
            }
            drain.retained.clear();
            drain.stage = Stage::Resolved;
            return Ok(());
        }
        let Some((_, batch)) = drain
            .delivery
            .filter(|(ordinal, _)| *ordinal == receipt.ordinal)
        else {
            return Err(NativeControlError::failed(
                "native retiring edit receipt differs",
            ));
        };
        if retain {
            let edits = batch.edits.as_slice();
            if drain.retained.len() + edits.len() > crate::MAX_RETAINED_EDITOR_EDITS {
                return Err(NativeControlError::failed(
                    "native retiring edit sequence is full",
                ));
            }
            if !edits.is_empty() && drain.retained.capacity() == 0 {
                drain
                    .retained
                    .try_reserve_exact(crate::MAX_RETAINED_EDITOR_EDITS)
                    .map_err(|_| {
                        NativeControlError::failed("native retiring edit allocation failed")
                    })?;
            }
            drain.retained.extend_from_slice(edits);
        }
        if let Some((_, batch)) = drain.delivery.take()
            && let Some(ordinal) = batch.pending_latency_restart
        {
            drain.accepted_latency = Some(
                drain
                    .accepted_latency
                    .map_or(ordinal, |old| old.max(ordinal)),
            );
        }
        Ok(())
    }

    /// Step a transferred reader only after the original callback and graph
    /// release it. Pending keeps the same stage and tokens in the same cell.
    /// No callback or destructor waits for this control-side pump.
    pub(in super::super) fn advance_retiring_edits_on_shutdown(
        &self,
        work: &mut Work,
        index: usize,
    ) {
        use crate::prepared::NativeControlError;
        let (binding, mut handoff) = {
            let mut bank = lock(&self.bank);
            let slot = &bank.sources.slots[index];
            if !slot.retiring
                || slot.endpoint_loaned
                || slot.endpoint_return.is_some()
                || bank.publication.references_native_source(index)
                || slot.starting
                || work.cells[index].pending
                || slot.phase == Phase::Failed
            {
                return;
            }
            let Some(binding) = slot.binding else {
                return;
            };
            let Some(handoff) = bank.sources.slots[index].retiring_edit_shutdown.take() else {
                return;
            };
            (binding, handoff)
        };

        // Admission-changing terminals cannot be superseded after revocation.
        // Consume the exact desktop token before the retiring reader can issue
        // Seal; even an already completed Release still occupies that mailbox.
        let controller = match handoff.controller.as_ref() {
            Some(query) => match work.cells[index].owner.as_mut() {
                Some(Owner::Effect(owner)) => {
                    owner
                        .poll_controller_query(query)
                        .and_then(|reply| match reply {
                            NativeWorkerControllerProgress::Pending => Ok(false),
                            NativeWorkerControllerProgress::EditorAdmission(_) => Ok(true),
                            _ => Err(NativeControlError::failed(
                                "native shutdown admission terminal differs",
                            )),
                        })
                }
                _ => Ok(false),
            },
            None => Ok(true),
        };
        if matches!(controller, Ok(false)) {
            lock(&self.bank).sources.slots[index].retiring_edit_shutdown = Some(handoff);
            return;
        }
        let next = controller.and_then(|_| {
            handoff.controller = None;
            match handoff.step {
                ShutdownHandoff::Unaccepted => {
                    let mut bank = lock(&self.bank);
                    let slot = &mut bank.sources.slots[index];
                    slot.retiring_edit_reserved = false;
                    self.retiring_edit_alive[index].store(false, Ordering::Release);
                    Ok(None)
                }
                ShutdownHandoff::Claim(recovery) => self
                    .claim_retiring_edits_with_work(work, binding, recovery)
                    .map(|()| Some(ShutdownHandoff::Drain(None))),
                ShutdownHandoff::Drain(Some(receipt)) => self
                    .acknowledge_retiring_edits_with_work(work, binding, receipt)
                    .map(|()| Some(ShutdownHandoff::Drain(None))),
                ShutdownHandoff::Drain(None) => {
                    match self.poll_retiring_edits_with_work(work, binding) {
                        Ok(Progress::Pending) => Ok(Some(handoff.step)),
                        Ok(Progress::Complete) => Ok(None),
                        Ok(Progress::Batch(receipt, _)) => {
                            // Move the page to the existing retained sequence so
                            // the quiescent worker can return the rest. Latency
                            // restarts have no remaining PCM to compensate here.
                            self.consume_retiring_edit_receipt(work, binding, receipt, true)
                                .map(|()| Some(ShutdownHandoff::Drain(None)))
                        }
                        Ok(Progress::Disposition(_)) => Err(NativeControlError::failed(
                            "vst3 editor receipts need project disposition after shutdown",
                        )),
                        Err(reason) => Err(reason),
                    }
                }
            }
        });

        match next {
            Ok(state) => {
                lock(&self.bank).sources.slots[index].retiring_edit_shutdown = state.map(|step| {
                    handoff.step = step;
                    handoff
                });
            }
            Err(
                NativeControlError::PreparationBusy
                | NativeControlError::ControllerMailboxBusy
                | NativeControlError::EditObservationBusy,
            ) => lock(&self.bank).sources.slots[index].retiring_edit_shutdown = Some(handoff),
            Err(reason) => {
                lock(&self.bank).sources.slots[index].retiring_edit_shutdown = Some(handoff);
                let cell = &mut work.cells[index];
                cell.cleanup_error = Some(hex_plugin_host::Error::Source(reason.to_string()));
                self.fail_native_source(index);
            }
        }
    }
}
