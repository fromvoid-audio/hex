//! Bounded, source-owned editor receipt drain during native source retirement.
use super::*;
mod custody;
use crate::plugin_worker::{
    NativeWorkerControllerProgress, NativeWorkerControllerQuery, StoppedEditProgress,
};
use hex_plugin_host::protocol::{
    ControllerRequest, EditorSealState, ParameterEdit, PluginEditorState, RecoveryEdits,
};

pub(super) enum Stage {
    Live(Option<bool>),
    Prior(bool),
    Close(Option<NativeWorkerControllerQuery>),
    Seal(Option<NativeWorkerControllerQuery>),
    Drain,
    Disposition,
    Resolved,
}

#[derive(Clone, Copy)]
pub(super) enum ShutdownHandoff {
    Unaccepted,
    Claim(Option<bool>),
    Drain(Option<Receipt>),
}

pub(super) struct Shutdown {
    step: ShutdownHandoff,
    controller: Option<NativeWorkerControllerQuery>,
}

pub(super) struct Drain {
    pub(super) stage: Stage,
    ordinal: u64,
    delivery: Option<(u64, RecoveryEdits)>,
    accepted_latency: Option<std::num::NonZeroU64>,
    retained: Vec<ParameterEdit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    binding: Binding,
    ordinal: u64,
}

pub enum Progress {
    Pending,
    Batch(Receipt, Box<RecoveryEdits>),
    Disposition(Receipt),
    Complete,
}

/// Unique control-side reservation of the original worker through receipt ACK.
/// Dropping it after retirement starts records failed custody; it never claims
/// that pending receipts were delivered. Do not drop this owner on a callback.
pub struct RetiringEditLease {
    root: crate::candidate_custody::CandidateRoot,
    binding: Binding,
    index: usize,
    claimed: bool,
    complete: bool,
    shutdown: Option<Shutdown>,
}

impl RetiringEditLease {
    pub(super) fn renewal_index(
        &self,
        root: &CandidateRoot,
        binding: Binding,
    ) -> Result<usize, &'static str> {
        if self.root.same_root(root)
            && self.binding == binding
            && !self.claimed
            && !self.complete
            && self.shutdown.is_none()
        {
            Ok(self.index)
        } else {
            Err("native epoch editor receipt reservation differs")
        }
    }

    // Only the original Root renewal may install the resulting binding.
    pub(super) fn set_renewed_binding(&mut self, binding: Binding) {
        self.binding = binding;
    }

    /// Request retirement and release an unclaimed, never-accepted source.
    /// The publication owner supplies the never-accepted fact; a busy or
    /// referenced source retains this lease and must be retried on control.
    pub fn cancel_unaccepted(&mut self) -> Result<(), crate::prepared::NativeControlError> {
        if self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edit reservation was already claimed",
            ));
        }
        let _ = self.root.retire_native_source_preparation(self.binding);
        self.release_unaccepted()
    }

    /// Release an unclaimed reservation only for a candidate that the
    /// publication owner knows was never accepted by a project graph. Root
    /// independently requires that no current graph still references it; that
    /// check alone does not prove the candidate was never accepted earlier.
    pub fn release_unaccepted(&mut self) -> Result<(), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        if self.claimed || self.complete {
            return Err(NativeControlError::failed(
                "native retiring edit reservation was already claimed",
            ));
        }
        let custody = &self.root.0.eligible;
        let work = custody
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let mut bank = lock(&custody.bank);
        let index = bank
            .sources
            .index(self.binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        if index != self.index {
            return Err(NativeControlError::failed(
                "native retiring edit reservation differs",
            ));
        }
        if bank.publication.references_native_source(index) {
            return Err(NativeControlError::failed(
                "native unaccepted source is still referenced",
            ));
        }
        let slot = &mut bank.sources.slots[index];
        let cell = &work.sources.cells[index];
        if slot.starting || cell.pending {
            return Err(NativeControlError::PreparationBusy);
        }
        if !slot.retiring {
            return Err(NativeControlError::failed(
                "native unaccepted source is not retiring",
            ));
        }
        if !slot.retiring_edit_reserved
            || !custody.retiring_edit_alive[index].load(Ordering::Acquire)
            || cell.retiring_edits.is_some()
        {
            return Err(NativeControlError::failed(
                "native retiring edit reservation differs",
            ));
        }
        slot.retiring_edit_reserved = false;
        custody.retiring_edit_alive[index].store(false, Ordering::Release);
        self.complete = true;
        drop(bank);
        drop(work);
        crate::lifecycle::request_candidate_cleanup(&self.root);
        Ok(())
    }

    pub(crate) fn reserve(
        root: &crate::candidate_custody::CandidateRoot,
        binding: Binding,
    ) -> Result<Self, crate::prepared::NativeControlError> {
        let index = root.0.eligible.reserve_retiring_edits(binding)?;
        Ok(Self {
            root: root.clone(),
            binding,
            index,
            claimed: false,
            complete: false,
            shutdown: None,
        })
    }
    /// Transfer the exact reader to the existing Root control cleanup pump.
    /// Once quiescent, Root seals the producer and retains every pending page.
    /// A nonempty sealed sequence without Session disposition remains in
    /// custody. The publication owner supplies any exact completed Session
    /// receipt whose ACK still needs to reach Root, and any original pending
    /// admission query. Its terminal must be consumed before sealing edits.
    pub fn handoff_on_shutdown(
        mut self,
        ever_accepted: bool,
        pending_read: Option<bool>,
        accepted_receipt: Option<Receipt>,
        pending_controller: Option<NativeWorkerControllerQuery>,
    ) {
        let step = if self.claimed {
            ShutdownHandoff::Drain(accepted_receipt)
        } else if ever_accepted {
            ShutdownHandoff::Claim(pending_read)
        } else {
            ShutdownHandoff::Unaccepted
        };
        self.shutdown = Some(Shutdown {
            step,
            controller: pending_controller,
        });
    }

    /// Take the sole edit reader before or during retirement. An already
    /// admitted read keeps its mode; a guarded editor detach and already
    /// admitted controller replies can continue on the same worker.
    pub fn claim(
        &mut self,
        recovery: Option<bool>,
    ) -> Result<(), crate::prepared::NativeControlError> {
        if self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edits already claimed",
            ));
        }
        self.root
            .0
            .eligible
            .claim_retiring_edits(self.binding, recovery)?;
        self.claimed = true;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Progress, crate::prepared::NativeControlError> {
        if !self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edits are not claimed",
            ));
        }
        let progress = self.root.0.eligible.poll_retiring_edits(self.binding)?;
        if matches!(progress, Progress::Complete) {
            self.complete = true;
            crate::lifecycle::request_candidate_cleanup(&self.root);
        }
        Ok(progress)
    }
    /// Move an exact delivered page to the original owner's bounded retained
    /// sequence. This permits the next read while project disposition is open.
    pub fn retain_page(&self, receipt: Receipt) -> Result<(), crate::prepared::NativeControlError> {
        if !self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edits are not claimed",
            ));
        }
        self.root
            .0
            .eligible
            .retain_retiring_edit_page(self.binding, receipt)
    }

    /// Copy the sealed sequence without releasing its original ownership.
    pub fn retained_sequence(
        &self,
        receipt: Receipt,
    ) -> Result<Vec<ParameterEdit>, crate::prepared::NativeControlError> {
        if !self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edits are not claimed",
            ));
        }
        self.root
            .0
            .eligible
            .retained_retiring_edit_sequence(self.binding, receipt)
    }

    /// Accept responsibility for every edit and any latency restart in this
    /// exact batch. Repeated latency ordinals remain the caller's obligation;
    /// acknowledgement does not claim the new latency has been applied.
    pub fn acknowledge(&self, receipt: Receipt) -> Result<(), crate::prepared::NativeControlError> {
        if !self.claimed || self.complete {
            return Err(crate::prepared::NativeControlError::failed(
                "native retiring edits are not claimed",
            ));
        }
        self.root
            .0
            .eligible
            .acknowledge_retiring_edits(self.binding, receipt)
    }
}

impl Drop for RetiringEditLease {
    fn drop(&mut self) {
        let custody = &self.root.0.eligible;
        let mut bank = lock(&custody.bank);
        if let Some(index) = bank.sources.index(self.binding)
            && index == self.index
        {
            let slot = &mut bank.sources.slots[index];
            if let Some(handoff) = self.shutdown.take()
                && !self.complete
                && slot.retiring_edit_reserved
            {
                slot.retiring = true;
                slot.retiring_edit_shutdown = Some(handoff);
                drop(bank);
                crate::lifecycle::request_candidate_cleanup(&self.root);
                return;
            }
            if !slot.retiring && !self.claimed {
                slot.retiring_edit_reserved = false;
            } else if !slot.retiring {
                // An admitted reader cannot be silently abandoned just
                // because the graph has not requested retirement yet.
                slot.retiring = true;
            }
            custody.retiring_edit_alive[index].store(false, Ordering::Release);
        }
        drop(bank);
        crate::lifecycle::request_candidate_cleanup(&self.root);
    }
}

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../../../../../tests/native_vst3_sdk/candidate_retiring_edits.rs"]
    mod tests;
}
