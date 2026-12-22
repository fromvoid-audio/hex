//! One pre-publication phase in the already reserved runtime cells. The worker
//! borrows rooted construction storage; the adapter retains only this token.
use super::*;
mod adoption;
mod lifecycle;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCandidatePreparationToken {
    pub(super) root: u64,
    pub(super) slot: usize,
    pub(super) incarnation: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct AudioCandidatePreparationReservation {
    pub source_capacity: usize,
    pub storage: hex_engine::AudioStorageReservation,
    pub member_rows: usize,
    pub transfer_rows: usize,
    pub handle_rows: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCandidatePreparationProgress {
    Collecting,
    Ready,
    Retiring,
    Refused(&'static str),
}
pub struct AudioCandidatePreparationRefusal {
    pub reason: &'static str,
    pub domains: Vec<AudioCandidateDomainToken>,
}
pub(super) struct PreparationExecution {
    token: AudioCandidatePreparationToken,
    cell: Option<hex_engine::AudioCandidatePreparation>,
    domains: Vec<AudioCandidateDomainToken>,
    pending: bool,
    failed: bool,
    refusal: Option<&'static str>,
}
impl Custody {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::candidate_custody) fn with_native_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
        bindings: &[hex_lattice_contract::ForeignProcessorBinding],
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<AudioCandidatePreparationProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut guard = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::CandidatePreparationBusy)?;
        let work = &mut *guard;
        let bank = self
            .bank
            .try_lock()
            .map_err(|_| NativeControlError::SelectionBusy)?;
        if !self.enabled() || bank.closing || bank.root != token.root {
            return Err(NativeControlError::failed(
                "native effect selection is closing or differs",
            ));
        }
        let definition = bank
            .sources
            .definition(&work.sources, bindings)
            .map_err(|_| NativeControlError::failed("native effect source selection refused"))?;
        drop(bank);
        definition
            .with_candidate_effects(|effects| {
                Ok(
                    self.with_runtime_preparation_locked(&mut work.publication, token, |cell| {
                        prepare(cell, effects)
                    }),
                )
            })
            .map_err(|_| NativeControlError::failed("native effect registry refused"))?
    }
}

#[cfg(test)]
impl PreparationExecution {
    pub(super) fn test_summary(&self) -> (bool, bool, Option<&'static str>, bool) {
        (self.pending, self.failed, self.refusal, self.cell.is_some())
    }
}
impl Custody {
    pub(in crate::candidate_custody) fn reserve_runtime_preparation(
        &self,
        reservation: AudioCandidatePreparationReservation,
        domains: Vec<AudioCandidateDomainToken>,
    ) -> Result<AudioCandidatePreparationToken, AudioCandidatePreparationRefusal> {
        self.reserve_runtime_preparation_cell(reservation, domains, true)
    }
    pub(in crate::candidate_custody) fn reserve_runtime_adoption(
        &self,
        reservation: AudioCandidatePreparationReservation,
    ) -> Result<AudioCandidatePreparationToken, AudioCandidatePreparationRefusal> {
        self.reserve_runtime_preparation_cell(reservation, Vec::new(), false)
    }
    fn reserve_runtime_preparation_cell(
        &self,
        reservation: AudioCandidatePreparationReservation,
        domains: Vec<AudioCandidateDomainToken>,
        allocate: bool,
    ) -> Result<AudioCandidatePreparationToken, AudioCandidatePreparationRefusal> {
        let Ok(mut work) = self.work.try_lock() else {
            return Err(AudioCandidatePreparationRefusal {
                reason: "candidate preparation is busy",
                domains,
            });
        };
        let preflight = (|| {
            let mut bank = lock(&self.bank);
            let limits = bank
                .publication
                .reservation
                .ok_or("candidate publication is not reserved")?;
            if bank.closing
                || domains.len() > 2
                || reservation.storage.handle_obligations > reservation.handle_rows
                || reservation.storage.allocation_items > limits.data_rows
                || reservation.handle_rows > limits.handle_rows
                || reservation.storage.max_construction_data_bytes
                    < reservation.storage.max_prepared_data_bytes
                || bank
                    .publication
                    .slots
                    .iter()
                    .any(|s| s.preparation_reservation.is_some())
            {
                return Err("candidate preparation is unavailable");
            }
            let index = bank
                .publication
                .slots
                .iter()
                .position(|s| s.phase == Phase::Vacant)
                .ok_or("candidate runtime cells are full")?;
            let archive = bank
                .publication
                .archives
                .iter()
                .position(|occupied| !occupied)
                .ok_or("candidate archive cells are full")?;
            let incarnation = bank.publication.slots[index]
                .incarnation
                .checked_add(1)
                .ok_or("candidate preparation incarnation exhausted")?;
            if work.publication.preparations[index].is_some() {
                return Err("candidate preparation destination is occupied");
            }
            let mut retained = bank
                .domains
                .iter()
                .try_fold(bank.accounted_base(false)?, |n, d| n.checked_add(d.data))
                .ok_or("candidate preparation DATA overflow")?;
            let mut peak = bank
                .domains
                .iter()
                .try_fold(bank.accounted_base(true)?, |n, d| n.checked_add(d.peak))
                .ok_or("candidate preparation peak overflow")?;
            let mut members = reservation.member_rows;
            let mut transfers = reservation.transfer_rows;
            for slot in &bank.publication.slots {
                retained = retained
                    .checked_add(slot.retained)
                    .ok_or("candidate preparation DATA overflow")?;
                peak = peak
                    .checked_add(slot.peak)
                    .ok_or("candidate preparation peak overflow")?;
                if let Some(summary) = slot.summary {
                    members = members
                        .checked_add(summary.member_rows)
                        .ok_or("candidate member overflow")?;
                    transfers = transfers
                        .checked_add(summary.transfer_rows)
                        .ok_or("candidate transfer overflow")?;
                }
            }
            let metadata = domains
                .capacity()
                .checked_mul(std::mem::size_of::<AudioCandidateDomainToken>())
                .ok_or("candidate domain metadata overflow")?;
            let retained_charge = reservation
                .storage
                .max_prepared_data_bytes
                .checked_add(metadata)
                .ok_or("candidate preparation DATA overflow")?;
            let peak_charge = reservation
                .storage
                .max_construction_data_bytes
                .checked_add(metadata)
                .ok_or("candidate preparation peak overflow")?;
            if retained
                .checked_add(retained_charge)
                .is_none_or(|n| n > limits.max_retained_data_bytes)
                || peak
                    .checked_add(peak_charge)
                    .is_none_or(|n| n > limits.max_construction_peak_data_bytes)
                || members > limits.member_rows
                || transfers > limits.transfer_rows
                || reservation.handle_rows
                    > remaining_handle_reservation(&bank)
                        .ok_or("candidate handle reservation exceeded")?
            {
                return Err("candidate preparation reservation exceeded");
            }
            for (i, token) in domains.iter().enumerate() {
                if token.root != bank.root
                    || domains[..i].contains(token)
                    || bank.domains.get(token.slot).is_none_or(|s| {
                        !s.matches(*token)
                            || s.phase != Phase::Accepted
                            || s.retiring
                            || s.owner.is_none()
                            || s.uses == usize::MAX
                    })
                {
                    return Err("candidate preparation domain is unavailable");
                }
            }
            let token = AudioCandidatePreparationToken {
                root: bank.root,
                slot: index,
                incarnation,
            };
            for domain in &domains {
                bank.domains[domain.slot].uses += 1;
            }
            bank.publication.archives[archive] = true;
            let slot = &mut bank.publication.slots[index];
            slot.incarnation = incarnation;
            slot.archive = archive;
            slot.phase = Phase::Reserved;
            slot.preparation_reservation = Some(reservation);
            slot.preparation_retiring = false;
            slot.retained = retained_charge;
            slot.peak = peak_charge;
            Ok(token)
        })();
        let token = match preflight {
            Ok(token) => token,
            Err(reason) => return Err(AudioCandidatePreparationRefusal { reason, domains }),
        };
        // Dedicated work custody spans construction, never an ordinary bank or
        // terminal lock. This exact destination exists before any allocation.
        work.publication.preparations[token.slot] = Some(PreparationExecution {
            token,
            cell: None,
            domains,
            pending: false,
            failed: false,
            refusal: None,
        });
        let Some(execution) = work.publication.preparations[token.slot].as_mut() else {
            let mut bank = lock(&self.bank);
            bank.publication.slots[token.slot].phase = Phase::Failed;
            self.mark_closing(&mut bank);
            return Ok(token);
        };
        if !allocate {
            return Ok(token);
        }
        execution.pending = true;
        match catch_unwind(AssertUnwindSafe(|| {
            hex_engine::AudioCandidatePreparation::try_new_on_control(
                reservation.source_capacity,
                reservation.storage,
            )
        })) {
            Ok(Ok(cell)) => {
                execution.cell = Some(cell);
                execution.pending = false;
            }
            Ok(Err(_)) => {
                execution.refusal = Some("candidate preparation reservation refused");
                execution.pending = false;
                lock(&self.bank).publication.slots[token.slot].preparation_retiring = true;
            }
            Err(payload) => {
                execution.failed = true;
                work.publication.failed_payloads[token.slot] = Some(payload);
                let mut bank = lock(&self.bank);
                bank.publication.slots[token.slot].phase = Phase::Failed;
                self.mark_closing(&mut bank);
            }
        }
        Ok(token)
    }
    pub(in crate::candidate_custody) fn bind_runtime_preparation_domains(
        &self,
        token: AudioCandidatePreparationToken,
        domains: Vec<AudioCandidateDomainToken>,
    ) -> Result<(), AudioCandidatePreparationRefusal> {
        let Ok(mut work) = self.work.try_lock() else {
            return Err(AudioCandidatePreparationRefusal {
                reason: "candidate preparation is busy",
                domains,
            });
        };
        let Some(execution) = work
            .publication
            .preparations
            .get_mut(token.slot)
            .and_then(Option::as_mut)
            .filter(|e| e.token == token && !e.pending && !e.failed && e.refusal.is_none())
        else {
            return Err(AudioCandidatePreparationRefusal {
                reason: "candidate preparation is incomplete",
                domains,
            });
        };
        let checked = (|| {
            let mut bank = lock(&self.bank);
            let limits = bank
                .publication
                .reservation
                .ok_or("candidate publication is not reserved")?;
            let slot = bank
                .publication
                .slots
                .get(token.slot)
                .filter(|s| {
                    bank.root == token.root
                        && s.incarnation == token.incarnation
                        && s.phase == Phase::Reserved
                        && !s.preparation_retiring
                        && s.preparation_reservation.is_some()
                })
                .ok_or("candidate preparation token differs")?;
            if bank.closing || domains.len() > 2 {
                return Err("candidate preparation is unavailable");
            }
            if execution.domains.capacity() != 0 {
                return Err("candidate preparation domains already bound");
            }
            let metadata = domains
                .capacity()
                .checked_mul(std::mem::size_of::<AudioCandidateDomainToken>())
                .ok_or("candidate domain metadata overflow")?;
            let retained = bank
                .domains
                .iter()
                .try_fold(bank.accounted_base(false)?, |n, d| n.checked_add(d.data))
                .and_then(|n| n.checked_add(bank.publication.retained_bytes()?))
                .and_then(|n| n.checked_add(metadata))
                .ok_or("candidate DATA overflow")?;
            let peak = bank
                .domains
                .iter()
                .try_fold(bank.accounted_base(true)?, |n, d| n.checked_add(d.peak))
                .and_then(|n| n.checked_add(bank.publication.peak_bytes()?))
                .and_then(|n| n.checked_add(metadata))
                .ok_or("candidate peak overflow")?;
            if retained > limits.max_retained_data_bytes
                || peak > limits.max_construction_peak_data_bytes
            {
                return Err("candidate domain metadata reservation exceeded");
            }
            let charge = slot
                .retained
                .checked_add(metadata)
                .ok_or("candidate DATA overflow")?;
            let peak_charge = slot
                .peak
                .checked_add(metadata)
                .ok_or("candidate peak overflow")?;
            for (index, domain) in domains.iter().enumerate() {
                if domain.root != bank.root
                    || domains[..index].contains(domain)
                    || bank.domains.get(domain.slot).is_none_or(|s| {
                        !s.matches(*domain)
                            || s.phase != Phase::Accepted
                            || s.retiring
                            || s.owner.is_none()
                            || s.uses == usize::MAX
                    })
                {
                    return Err("candidate preparation domain is unavailable");
                }
            }
            for domain in &domains {
                bank.domains[domain.slot].uses += 1;
            }
            let slot = &mut bank.publication.slots[token.slot];
            slot.retained = charge;
            slot.peak = peak_charge;
            Ok(())
        })();
        if let Err(reason) = checked {
            return Err(AudioCandidatePreparationRefusal { reason, domains });
        }
        // The same dedicated guard and exact token preserve this destination;
        // only a zero-capacity empty Vec is replaced after counter commitment.
        execution.domains = domains;
        Ok(())
    }
    pub(in crate::candidate_custody) fn with_runtime_preparation(
        &self,
        token: AudioCandidatePreparationToken,
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<AudioCandidatePreparationProgress, crate::prepared::NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| crate::prepared::NativeControlError::CandidatePreparationBusy)?;
        self.with_runtime_preparation_locked(&mut work.publication, token, prepare)
    }
    pub(in crate::candidate_custody::eligible) fn with_runtime_preparation_locked(
        &self,
        work: &mut Work,
        token: AudioCandidatePreparationToken,
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<AudioCandidatePreparationProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let retiring = {
            let bank = lock(&self.bank);
            let slot =
                bank.publication.slots.get(token.slot).ok_or_else(|| {
                    NativeControlError::failed("candidate preparation token differs")
                })?;
            if bank.root != token.root
                || slot.incarnation != token.incarnation
                || slot.phase != Phase::Reserved
                || slot.preparation_reservation.is_none()
            {
                return Err(NativeControlError::failed(
                    "candidate preparation token differs",
                ));
            }
            bank.closing || slot.preparation_retiring
        };
        let execution = work
            .preparations
            .get_mut(token.slot)
            .and_then(Option::as_mut)
            .filter(|p| p.token == token)
            .ok_or_else(|| NativeControlError::failed("candidate preparation storage differs"))?;
        if let Some(reason) = execution.refusal {
            return Ok(AudioCandidatePreparationProgress::Refused(reason));
        }
        if retiring {
            return Ok(AudioCandidatePreparationProgress::Retiring);
        }
        if execution.pending || execution.failed {
            return Ok(AudioCandidatePreparationProgress::Refused(
                "candidate preparation is incomplete",
            ));
        }
        execution.pending = true;
        let result = catch_unwind(AssertUnwindSafe(|| {
            prepare(
                execution
                    .cell
                    .as_mut()
                    .ok_or(hex_engine::AudioStorageError::SourceMismatch)?,
            )
        }));
        match result {
            Ok(Ok(())) => execution.pending = false,
            Ok(Err(_)) => {
                execution.pending = false;
                execution.refusal = Some("candidate preparation refused");
                let mut bank = lock(&self.bank);
                bank.publication.slots[token.slot].preparation_retiring = true;
                if execution
                    .cell
                    .as_ref()
                    .is_some_and(|cell| cell.failed_incomplete())
                {
                    execution.failed = true;
                    bank.publication.slots[token.slot].phase = Phase::Failed;
                    self.mark_closing(&mut bank);
                }
            }
            Err(payload) => {
                execution.failed = true;
                work.failed_payloads[token.slot] = Some(payload);
                let mut bank = lock(&self.bank);
                bank.publication.slots[token.slot].phase = Phase::Failed;
                self.mark_closing(&mut bank);
                return Ok(AudioCandidatePreparationProgress::Refused(
                    "candidate preparation is incomplete",
                ));
            }
        }
        if let Some(reason) = execution.refusal {
            return Ok(AudioCandidatePreparationProgress::Refused(reason));
        }
        let bank = lock(&self.bank);
        if bank.closing || bank.publication.slots[token.slot].preparation_retiring {
            return Ok(AudioCandidatePreparationProgress::Retiring);
        }
        Ok(
            if execution
                .cell
                .as_mut()
                .and_then(|cell| cell.owner_on_control())
                .is_some()
            {
                AudioCandidatePreparationProgress::Ready
            } else {
                AudioCandidatePreparationProgress::Collecting
            },
        )
    }
}

#[cfg(test)]
mod tests;
