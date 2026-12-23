//! Dedicated CLAP startup on control. Reserve the exact source before spawn.
//! The bank is unlocked across every child RPC. Work holds exclusive custody
//! until the worker is parked or the failed constructor has finished cleanup.
use super::*;
use crate::{
    plugin_effects::{ClapEffect, Hosting},
    prepared::NativeControlError,
};
use hex_plugin_host::clap::InstalledClapSource;

impl Custody {
    /// Called only after graph return, with exclusive work custody and no bank lock.
    pub(super) fn renew_clap(
        owner: Option<Owner>,
        binding: Binding,
    ) -> Result<Box<ClapEffect>, String> {
        let Some(Owner::Clap(effect)) = owner else {
            return Err("missing clap owner".into());
        };
        let identity = effect.identity();
        let mut installed = effect.worker.into_effect()?;
        installed.renew_on_control(binding)?;
        ClapEffect::new(identity, installed).map(Box::new)
    }

    pub(super) fn prepare_clap_source(
        &self,
        identity: ProcessorInstanceIdentity,
        graph: u64,
        source: InstalledClapSource<'_>,
        rate: u32,
        quantum: u16,
        restore: Option<crate::plugin_effects::ClapRestore<'_>>,
    ) -> Result<(Binding, NativeDeviceState), NativeControlError> {
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let required = Hosting::source_data_reservation().map_err(NativeControlError::failed)?;
        let (index, binding) = {
            let mut bank = lock(&self.bank);
            if !self.enabled() || bank.closing || graph == 0 {
                return Err(NativeControlError::failed("clap source closed or invalid"));
            }
            let sources = &mut bank.sources;
            if sources.limits.is_none_or(|limits| {
                limits.max_retained_data_bytes < required.max_retained_data_bytes
                    || limits.max_construction_peak_data_bytes
                        < required.max_construction_peak_data_bytes
            }) {
                return Err(NativeControlError::failed(
                    "insufficient clap source reservation",
                ));
            }
            let index = sources
                .slots
                .iter()
                .position(|s| s.phase == Phase::Vacant)
                .ok_or_else(|| NativeControlError::failed("native preparation cells are full"))?;
            if work
                .sources
                .cells
                .get(index)
                .is_none_or(|c| c.owner.is_some() || c.pending)
            {
                return Err(NativeControlError::failed("clap source occupied"));
            }
            let binding = Binding {
                root: bank.root,
                instance: identity.device_id(),
                graph,
                epoch: bank.sources.next_epoch,
            };
            bank.sources.next_epoch = binding
                .epoch
                .checked_add(1)
                .ok_or_else(|| NativeControlError::failed("native preparation epoch exhausted"))?;
            let slot = &mut bank.sources.slots[index];
            slot.binding = Some(binding);
            slot.identity = Some(identity);
            slot.phase = Phase::Reserved;
            slot.starting = true;
            (index, binding)
        };
        let result = source
            .prepare_with_capture(binding, rate, quantum, restore)
            .and_then(|effect| ClapEffect::new(identity, effect))
            .map(Box::new);
        let mut bank = lock(&self.bank);
        let closing = bank.closing;
        let slot = &mut bank.sources.slots[index];
        slot.starting = false;
        let effect = match result {
            Ok(effect) => effect,
            Err(error) => {
                *slot = Slot::vacant();
                return Err(NativeControlError::failed(error));
            }
        };
        let state = effect.state().clone();
        slot.processor = Some(effect.prepared());
        slot.phase = Phase::Accepted;
        work.sources.cells[index].owner = Some(Owner::Clap(effect));
        if closing || slot.retiring {
            slot.retiring = true;
            slot.auto_reap = true;
            return Err(NativeControlError::failed(
                "clap output closed during preparation",
            ));
        }
        Ok((binding, state))
    }
}

impl CandidateRoot {
    pub(crate) fn prepare_clap_source(
        &self,
        identity: ProcessorInstanceIdentity,
        graph: u64,
        source: InstalledClapSource<'_>,
        rate: u32,
        quantum: u16,
        restore: Option<crate::plugin_effects::ClapRestore<'_>>,
    ) -> Result<(Binding, NativeDeviceState), NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .prepare_clap_source(identity, graph, source, rate, quantum, restore);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }
}
