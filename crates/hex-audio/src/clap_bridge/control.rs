//! Control-thread live replacement, stale-slot recycling, and off-callback retirement.

use super::callback::{ClapBridgeCallback, ClapBridgeRetiredCallback};
use super::endpoint::{ActiveEndpoint, ActiveEndpointControl};
use super::types::{
    CLAP_BRIDGE_MAX_PENDING_RETIREMENTS, ClapBridgeConfig, ClapBridgeDiagnosticsSnapshot,
    ClapBridgeError, ClapBridgeRequest, ClapBridgeResponse, ClapLatencyReport,
    ClapReplacementError, ClapRetirementReport, ClapWorkerResult,
};
use super::worker::ClapBridgeWorker;
use rtrb::{Consumer, Producer, PushError};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub(super) struct PreparedReplacement {
    generation: u64,
    callback_endpoint: Box<ActiveEndpoint>,
    control_endpoint: ActiveEndpointControl,
    worker: ClapBridgeWorker,
}

pub(super) struct RetiringGeneration {
    initial_generation: u64,
    control_endpoint: ActiveEndpointControl,
    worker: Option<ClapBridgeWorker>,
}

/// Control-owned retirement bundle for one swapped-out generation or a full bridge teardown.
pub struct ClapBridgeRetirement {
    pub(super) generation: u64,
    pub(super) retired_endpoints: Vec<ActiveEndpoint>,
    pub(super) control_endpoints: Vec<ActiveEndpointControl>,
    pub(super) workers: Vec<ClapBridgeWorker>,
}

impl ClapBridgeRetirement {
    /// Generation identifier associated with this retirement bundle.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Join every owned worker thread and reclaim/drop every preallocated slot strictly
    /// on the control thread.
    pub fn join_and_reclaim(mut self) -> ClapRetirementReport {
        let mut reclaimed_slots = 0usize;
        let mut worker_joined = false;

        for mut worker in self.workers.drain(..) {
            let (worker_reclaimed, joined) = worker.join_inner();
            reclaimed_slots += worker_reclaimed;
            worker_joined |= joined;
        }

        for endpoint in self.retired_endpoints.drain(..) {
            reclaimed_slots += endpoint.drain_all_slots_on_control();
        }

        for mut control in self.control_endpoints.drain(..) {
            reclaimed_slots += control.drain_retired_slots_on_control();
        }

        ClapRetirementReport {
            generation: self.generation,
            reclaimed_slots,
            worker_joined,
        }
    }
}

/// Control-plane owner for the CLAP realtime bridge: diagnostics, stale-slot recycling,
/// prepared live replacement / rollback, and off-callback retirement reclamation.
pub struct ClapBridgeControl {
    pub(super) next_generation: u64,
    pub(super) active_control: ActiveEndpointControl,
    pub(super) active_worker: Option<ClapBridgeWorker>,
    pub(super) prepared: Option<PreparedReplacement>,
    pub(super) replacement_out: Producer<Box<ActiveEndpoint>>,
    pub(super) retired_in: Consumer<Box<ActiveEndpoint>>,
    pub(super) retiring: Vec<RetiringGeneration>,
}

impl ClapBridgeControl {
    /// Active configuration validated for the current generation.
    pub fn config(&self) -> ClapBridgeConfig {
        self.active_control.config
    }

    /// Truthful fixed buffering latency report for the active generation.
    pub fn latency_report(&self) -> ClapLatencyReport {
        self.active_control.latency
    }

    /// Current authoritative generation epoch observed on the bridge.
    pub fn active_generation(&self) -> u64 {
        self.active_control
            .shared
            .active_generation
            .load(Ordering::Acquire)
    }

    /// Snapshot lock-free diagnostic counters for the active generation.
    pub fn diagnostics(&self) -> ClapBridgeDiagnosticsSnapshot {
        self.active_control.shared.snapshot()
    }

    /// Attach a manually spawned [`ClapBridgeWorker`] created from [`ClapBridgePair::new`].
    pub fn attach_worker(&mut self, worker: ClapBridgeWorker) {
        self.active_worker = Some(worker);
    }

    /// Count stale-generation slots currently queued in `retire_to_control`.
    pub fn retired_stale_slot_count(&self) -> usize {
        self.active_control.retire_from_callback.slots()
    }

    /// Drain stale-generation slots from `retire_to_control` and return them to the
    /// callback's `recycle_from_control` ring without dropping or reallocating.
    pub fn recycle_retired_slots(&mut self) -> usize {
        let mut recycled = 0;
        while !self.active_control.recycle_to_callback.is_full() {
            let Ok(mut slot) = self.active_control.retire_from_callback.pop() else {
                break;
            };
            slot.response.clear_header();
            match self.active_control.recycle_to_callback.push(slot) {
                Ok(()) => recycled += 1,
                Err(PushError::Full(slot)) => {
                    drop(slot);
                    break;
                }
            }
        }
        recycled
    }

    /// Prepare a replacement generation off-callback without disrupting the active generation.
    ///
    /// If validation or `prepare` fails, no state is published and the active generation
    /// continues uninterrupted with zero leaked threads or slots.
    pub fn prepare_replacement<F, P, E>(
        &mut self,
        config: ClapBridgeConfig,
        prepare: P,
    ) -> Result<ClapLatencyReport, ClapReplacementError<E>>
    where
        P: FnOnce(ClapLatencyReport) -> Result<F, E>,
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        self.prepare_replacement_with_drop_counter(config, None, prepare)
    }

    /// Variant of [`Self::prepare_replacement`] attaching an optional slot drop counter
    /// for off-callback reclamation verification.
    pub fn prepare_replacement_with_drop_counter<F, P, E>(
        &mut self,
        config: ClapBridgeConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
        prepare: P,
    ) -> Result<ClapLatencyReport, ClapReplacementError<E>>
    where
        P: FnOnce(ClapLatencyReport) -> Result<F, E>,
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        if self.prepared.is_some() {
            return Err(ClapReplacementError::Bridge(
                ClapBridgeError::ReplacementAlreadyPrepared,
            ));
        }
        let latency = config.validate().map_err(ClapReplacementError::Bridge)?;
        let processor = prepare(latency).map_err(ClapReplacementError::Prepare)?;

        let generation = self
            .allocate_next_generation()
            .map_err(ClapReplacementError::Bridge)?;
        let (callback_endpoint, worker_endpoint, control_endpoint) =
            ActiveEndpoint::new(config, latency, generation, drop_counter);
        let worker = ClapBridgeWorker::spawn(worker_endpoint, processor)
            .map_err(ClapReplacementError::Bridge)?;

        self.prepared = Some(PreparedReplacement {
            generation,
            callback_endpoint,
            control_endpoint,
            worker,
        });
        Ok(latency)
    }

    /// Roll back a prepared replacement, joining its worker and dropping all its slots
    /// on control while the active generation continues uninterrupted.
    pub fn rollback_replacement(&mut self) -> Result<ClapRetirementReport, ClapBridgeError> {
        let prepared = self
            .prepared
            .take()
            .ok_or(ClapBridgeError::NoReplacementPrepared)?;
        let retirement = ClapBridgeRetirement {
            generation: prepared.generation,
            retired_endpoints: vec![*prepared.callback_endpoint],
            control_endpoints: vec![prepared.control_endpoint],
            workers: vec![prepared.worker],
        };
        Ok(retirement.join_and_reclaim())
    }

    /// Atomically publish the prepared replacement generation to the callback.
    ///
    /// Returns the newly committed generation epoch. Once the callback runs one block and
    /// swaps out the previous generation, call [`Self::take_retired`] and
    /// [`ClapBridgeRetirement::join_and_reclaim`] on control to join the old worker and
    /// reclaim all old slots.
    pub fn commit_replacement(&mut self) -> Result<u64, ClapBridgeError> {
        if self.retiring.len() >= CLAP_BRIDGE_MAX_PENDING_RETIREMENTS
            || self.replacement_out.is_full()
        {
            return Err(ClapBridgeError::RetirementCapacityReached);
        }
        let prepared = self
            .prepared
            .take()
            .ok_or(ClapBridgeError::NoReplacementPrepared)?;

        let new_generation = prepared.generation;
        if let Err(PushError::Full(endpoint)) =
            self.replacement_out.push(prepared.callback_endpoint)
        {
            self.prepared = Some(PreparedReplacement {
                generation: new_generation,
                callback_endpoint: endpoint,
                control_endpoint: prepared.control_endpoint,
                worker: prepared.worker,
            });
            return Err(ClapBridgeError::RetirementCapacityReached);
        }

        let old_control = std::mem::replace(&mut self.active_control, prepared.control_endpoint);
        let old_worker = self.active_worker.replace(prepared.worker);
        self.retiring.push(RetiringGeneration {
            initial_generation: old_control.initial_generation,
            control_endpoint: old_control,
            worker: old_worker,
        });

        Ok(new_generation)
    }

    /// Pop one swapped-out generation returned by the callback for off-callback joining
    /// and reclamation on control.
    pub fn take_retired(&mut self) -> Option<ClapBridgeRetirement> {
        let endpoint = self.retired_in.pop().ok()?;
        let initial_gen = endpoint.initial_generation;
        let idx = self
            .retiring
            .iter()
            .position(|entry| entry.initial_generation == initial_gen);
        let (control_endpoints, workers) = match idx {
            Some(pos) => {
                let entry = self.retiring.remove(pos);
                let workers = entry.worker.into_iter().collect();
                (vec![entry.control_endpoint], workers)
            }
            None => (Vec::new(), Vec::new()),
        };

        Some(ClapBridgeRetirement {
            generation: endpoint.generation,
            retired_endpoints: vec![*endpoint],
            control_endpoints,
            workers,
        })
    }

    /// Combine control with the quiescent [`ClapBridgeRetiredCallback`] for final worker
    /// join and 100% off-callback slot reclamation.
    pub fn into_retirement(
        mut self,
        retired_callback: ClapBridgeRetiredCallback,
    ) -> ClapBridgeRetirement {
        let mut retired_endpoints = Vec::new();
        let mut control_endpoints = Vec::new();
        let mut workers = Vec::new();

        // Drain any endpoints already swapped out into retired_in.
        while let Ok(endpoint) = self.retired_in.pop() {
            retired_endpoints.push(*endpoint);
        }

        let ClapBridgeCallback {
            active,
            mut replacement_in,
            deferred_retired,
            ..
        } = retired_callback.callback;

        let active_generation = active.generation;
        retired_endpoints.push(*active);
        if let Some(deferred) = deferred_retired {
            retired_endpoints.push(*deferred);
        }
        while let Ok(uninstalled) = replacement_in.pop() {
            retired_endpoints.push(*uninstalled);
        }

        if let Some(prepared) = self.prepared.take() {
            retired_endpoints.push(*prepared.callback_endpoint);
            control_endpoints.push(prepared.control_endpoint);
            workers.push(prepared.worker);
        }

        for entry in self.retiring.drain(..) {
            control_endpoints.push(entry.control_endpoint);
            if let Some(worker) = entry.worker {
                workers.push(worker);
            }
        }

        if let Some(worker) = self.active_worker.take() {
            workers.push(worker);
        }
        control_endpoints.push(self.active_control);

        ClapBridgeRetirement {
            generation: active_generation,
            retired_endpoints,
            control_endpoints,
            workers,
        }
    }

    fn allocate_next_generation(&mut self) -> Result<u64, ClapBridgeError> {
        let observed = self
            .active_control
            .shared
            .active_generation
            .load(Ordering::Acquire);
        let base = self.next_generation.max(observed);
        let next = base
            .checked_add(1)
            .ok_or(ClapBridgeError::GenerationExhausted)?;
        self.next_generation = next;
        Ok(next)
    }
}
