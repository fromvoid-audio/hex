//! Renew the same actual source only after original graph/endpoint return.
//! The new scalar binding reserves custody, never a native resume or graph ACK.
use super::*;

impl Custody {
    pub(in crate::candidate_custody) fn quiesce_native_source(
        &self,
        previous: Binding,
        graph: u64,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.quiesce_native_source_between(previous, graph, None, || {})
    }

    pub(super) fn quiesce_native_source_between(
        &self,
        previous: Binding,
        graph: u64,
        editor_reservation: Option<usize>,
        after_reservation: impl FnOnce(),
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let (index, binding) = {
            let mut bank = lock(&self.bank);
            if !self.enabled() || bank.closing || graph == 0 || graph < previous.graph {
                return Err(NativeControlError::failed(
                    "native epoch is closing or invalid",
                ));
            }
            let index = bank
                .sources
                .index(previous)
                .ok_or_else(|| NativeControlError::failed("native source differs"))?;
            let slot = &bank.sources.slots[index];
            let cell = &work.sources.cells[index];
            if slot.phase != Phase::Accepted
                || slot.retiring
                || slot.starting
                || slot.endpoint_loaned
                || slot.endpoint_return.is_some()
                || slot.cancellation_requested
                || (slot.cancellation.is_none() && !matches!(cell.owner, Some(Owner::Clap(_))))
                || bank.publication.references_native_source(index)
                || cell.pending
                || cell.first_panic.is_some()
                || cell.cause().is_some()
                || cell.cleanup_error.is_some()
                || cell.disposal.is_some()
            {
                return Err(NativeControlError::EpochRequiresOriginalGraphReturn);
            }
            if let Some(Owner::Clap(effect)) = cell.owner.as_ref() {
                if editor_reservation.is_some()
                    || slot.retiring_edit_reserved
                    || effect.loaned()
                    || effect.binding() != previous
                    || slot.identity != Some(effect.identity())
                    || slot.processor != Some(effect.prepared())
                {
                    return Err(NativeControlError::failed("clap epoch custody differs"));
                }
                let binding = Binding {
                    graph,
                    epoch: bank.sources.next_epoch,
                    ..previous
                };
                if binding.epoch <= previous.epoch {
                    return Err(NativeControlError::failed("clap epoch must advance"));
                }
                bank.sources.next_epoch = binding
                    .epoch
                    .checked_add(1)
                    .ok_or_else(|| NativeControlError::failed("clap epoch exhausted"))?;
                bank.sources.slots[index].starting = true;
                drop(bank);
                let cell = &mut work.sources.cells[index];
                let result = Self::renew_clap(cell.owner.take(), binding);
                let mut bank = lock(&self.bank);
                let closing = bank.closing;
                let slot = &mut bank.sources.slots[index];
                slot.starting = false;
                match result {
                    Ok(renewed) => {
                        slot.processor = Some(renewed.prepared());
                        cell.owner = Some(Owner::Clap(renewed));
                        if closing || slot.retiring {
                            slot.retiring = true;
                            return Err(NativeControlError::EpochOutputClosing);
                        }
                        slot.binding = Some(binding);
                        return Ok(binding);
                    }
                    Err(error) => {
                        *slot = Slot::vacant();
                        return Err(NativeControlError::failed(error));
                    }
                }
            }
            let Some(Owner::Effect(effect)) = cell.owner.as_ref() else {
                return Err(NativeControlError::failed(
                    "native epoch requires original effect custody",
                ));
            };
            if effect.binding() != previous
                || slot.identity != Some(effect.identity())
                || slot.processor != Some(effect.prepared())
                || effect.constructor_storage_on_control().is_none()
            {
                return Err(NativeControlError::failed(
                    "native epoch effect custody differs",
                ));
            }
            if effect.parameter_change_pending()? {
                return Err(NativeControlError::EpochRequiresParameterInputTerminal);
            }
            match editor_reservation {
                None if !slot.retiring_edit_reserved => {}
                Some(lease_index)
                    if lease_index == index
                        && slot.retiring_edit_reserved
                        && slot.retiring_edit_shutdown.is_none()
                        && self.retiring_edit_alive[index].load(Ordering::Acquire)
                        && cell.retiring_edits.is_none() => {}
                _ => {
                    return Err(NativeControlError::failed(
                        "native epoch requires its original editor receipt reservation",
                    ));
                }
            }
            let binding = Binding {
                graph,
                epoch: bank.sources.next_epoch,
                ..previous
            };
            let next =
                bank.sources.next_epoch.checked_add(1).ok_or_else(|| {
                    NativeControlError::failed("native preparation epoch exhausted")
                })?;
            if binding.epoch <= previous.epoch {
                return Err(NativeControlError::failed("native epoch must advance"));
            }
            let slot = &mut bank.sources.slots[index];
            slot.binding = Some(binding);
            slot.starting = true;
            slot.processor = None;
            slot.presentation = None;
            slot.facts = None;
            bank.sources.next_epoch = next;
            (index, binding)
        };
        let cell = &mut work.sources.cells[index];
        cell.pending = true;
        after_reservation();
        let result = catch_unwind(AssertUnwindSafe(|| match cell.owner.take() {
            Some(Owner::Effect(effect)) => match effect.into_quiescent_on_control() {
                Ok((owner, renewal)) => {
                    cell.renewal = Some(renewal);
                    cell.owner = Some(Owner::Quiescent(owner));
                }
                Err(owner) => {
                    cell.constructor_refused = true;
                    cell.owner = Some(Owner::WorkerRefused(owner));
                }
            },
            other => cell.owner = other,
        }));
        if let Err(payload) = result {
            cell.first_panic = Some(payload);
            self.fail_native_source(index);
            return Ok(binding);
        }
        cell.pending = false;
        let facts = match cell.owner.as_ref() {
            Some(Owner::Quiescent(owner)) if owner.retained_storage_on_control().is_some() => {
                Some(owner.facts())
            }
            _ => None,
        };
        if facts.is_none() && matches!(cell.owner, Some(Owner::Quiescent(_))) {
            cell.error = Some(hex_plugin_host::Error::Protocol(
                "native epoch source backing unavailable",
            ));
        }
        let mut bank = lock(&self.bank);
        let closing = bank.closing;
        let slot = &mut bank.sources.slots[index];
        slot.starting = false;
        slot.facts = facts;
        slot.retiring |= closing || facts.is_none();
        if facts.is_none() {
            slot.phase = Phase::Cleaning;
        }
        Ok(binding)
    }
}

impl CandidateRoot {
    pub(crate) fn quiesce_native_source_preparation(
        &self,
        previous: Binding,
        graph: u64,
        editor_reservation: Option<&mut RetiringEditLease>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = if let Some(lease) = editor_reservation {
            let index = lease
                .renewal_index(self, previous)
                .map_err(crate::prepared::NativeControlError::failed)?;
            let next =
                self.0
                    .eligible
                    .quiesce_native_source_between(previous, graph, Some(index), || {});
            if let Ok(binding) = next {
                lease.set_renewed_binding(binding);
            }
            next
        } else {
            self.0.eligible.quiesce_native_source(previous, graph)
        };
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }
}
