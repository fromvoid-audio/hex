//! Actual native sources in the existing Root. Fixed cells and per-source DATA
//! capacity are reserved before helper start. Preparation alone grants no graph
//! authority: accepted original worker/callback construction, unique endpoint
//! loans, actual node matching and original graph references close that witness.
//! Source reports retain custody through native disposal and recovery.
use super::*;
use crate::plugin_effects::NativeEffectReference;
use hex_lattice::ProcessorInstanceIdentity;
use hex_lattice_contract::{ForeignProcessorBinding as Binding, NativeDeviceState};
use hex_plugin_host::native::{
    self, Cancellation, Pending, PreparationDisposal, PreparationFailure,
};
use hex_plugin_worker::macos::build_identity::InstanceBuild;
use std::sync::{TryLockError, atomic::AtomicU8};

mod capture;
mod clap;
mod custody;
mod retiring_edits;
mod root;
pub use retiring_edits::{
    Progress as RetiringEditProgress, Receipt as RetiringEditReceipt, RetiringEditLease,
};
mod completion;
mod definition;
mod effect;
mod endpoints;
mod epoch;
pub(super) mod ordinary;
mod parameter_extension;
mod program;
mod references;
mod state_approval;
mod warm_scratch;
pub(crate) use ordinary::OrdinaryNativeReferences;
pub(crate) use warm_scratch::{WarmScratchAcquisition, WarmScratchKey};
mod resources;
pub(crate) use endpoints::{NativeEndpointBank, NativeEndpointEnvelope};
pub(super) use references::References;

const MAX_SOURCES: usize = hex_lattice::MAX_STATEFUL_PROCESSORS;
type Cancellations = [Option<Cancellation>; MAX_SOURCES];
struct EndpointSignal {
    requested: AtomicU8,
    // Written only by actual callback installation/return. Queue admission is
    // not an endpoint ACK and this observation grants no graph admission.
    installed: AtomicBool,
    // Published by the owning callback before a predecessor graph can return.
    // An ordinary successor can still own that source in an inherited tail.
    runtime_required: AtomicBool,
}
impl EndpointSignal {
    fn new() -> Self {
        Self {
            requested: AtomicU8::new(0),
            installed: AtomicBool::new(false),
            runtime_required: AtomicBool::new(false),
        }
    }
    fn load(&self, order: Ordering) -> bool {
        self.requested.load(order) & RETURN_REQUESTED != 0
    }
    fn request_return(&self) {
        self.requested.fetch_or(RETURN_REQUESTED, Ordering::AcqRel);
    }
    fn reserve(&self) -> Option<EndpointReturnFence<'_>> {
        self.requested
            .compare_exchange(0, RETURN_RESERVED, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(EndpointReturnFence {
            signal: self,
            decided: false,
        })
    }
}
// A request is sticky until the endpoint is returned. The reserved bit is
// held only by the callback and never delays a control-side return request.
const RETURN_REQUESTED: u8 = 1;
const RETURN_RESERVED: u8 = 2;

pub(crate) struct EndpointReturnFence<'a> {
    signal: &'a EndpointSignal,
    decided: bool,
}
impl EndpointReturnFence<'_> {
    pub(crate) fn is_live(&self) -> bool {
        !self.signal.load(Ordering::Acquire)
    }
    pub(crate) fn try_order_before_return(&mut self) -> bool {
        if self.decided
            || self
                .signal
                .requested
                .compare_exchange(
                    RETURN_RESERVED,
                    RETURN_RESERVED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
        {
            return false;
        }
        self.decided = true;
        true
    }
}
impl Drop for EndpointReturnFence<'_> {
    fn drop(&mut self) {
        self.signal
            .requested
            .fetch_and(!RETURN_RESERVED, Ordering::Release);
    }
}

/// Per-cell allowances charged for the whole configured pool before any child
/// or cancellation pair starts. These are reserved capacity, not allocated bytes
/// or a producer/resource witness. The same fixed pool also reserves its
/// constructor-derived shared-handle bound. Actual endpoint/resource sealing
/// remains necessary before native publication.
#[derive(Clone, Copy, Debug)]
pub struct NativeSourceDataReservation {
    pub max_retained_data_bytes: usize,
    pub max_construction_peak_data_bytes: usize,
}
impl NativeSourceDataReservation {
    /// Whole fixed pool's listed metadata and per-source DATA allowances.
    /// These are reserved capacities, not actual allocations or opaque native
    /// RSS. The output owner adds them to its existing domain reservation before
    /// configuration; Root still checks actual construction and every admission.
    pub fn pool_data_bytes(self, capacity: usize) -> Option<(usize, usize)> {
        self.validate().ok()?;
        if capacity == 0 || capacity > MAX_SOURCES {
            return None;
        }
        let metadata =
            capacity.checked_mul(std::mem::size_of::<Slot>() + std::mem::size_of::<Execution>())?;
        Some((
            metadata.checked_add(capacity.checked_mul(self.max_retained_data_bytes)?)?,
            metadata.checked_add(capacity.checked_mul(self.max_construction_peak_data_bytes)?)?,
        ))
    }
    fn validate(self) -> Result<(), &'static str> {
        let file = usize::try_from(hex_plugin_worker::MAX_BINARY)
            .map_err(|_| "native validation file bound overflow")?;
        if self.max_retained_data_bytes == 0
            || self
                .max_retained_data_bytes
                .checked_add(file)
                .is_none_or(|minimum| minimum > self.max_construction_peak_data_bytes)
        {
            return Err("native source data reservation is invalid");
        }
        Ok(())
    }
}
pub(super) fn empty_cancellations() -> Cancellations {
    std::array::from_fn(|_| None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeSourcePreparationProgress {
    Preparing,
    Facts(hex_plugin_host::protocol::Facts),
    /// Final native ACK retained by Root; endpoints/resources remain unsealed.
    Prepared {
        facts: hex_plugin_host::protocol::Facts,
        presentation: hex_plugin_host::protocol::Presentation,
    },
    /// Actual unsplit worker/endpoint pair retained by Root, not publication.
    Effect {
        prepared: hex_lattice::foreign::PreparedForeignProcessor,
    },
    Retiring,
    /// Source-owner disposal finished; the original return awaits recovery.
    /// This is never prepared-instance or graph acceptance.
    Complete,
    Failed,
}
/// Original construction outcome after actual native disposal AND normal
/// control-side source-owner destruction. Report metadata remains until
/// recovery. Original typed diagnostics move with their backing; presentation
/// is caller-owned. Any unique endpoint loan must have returned first.
pub struct NativeSourcePreparationReturn {
    pub binding: Binding,
    pub disposal: PreparationDisposal,
    pub error: Option<hex_plugin_host::Error>,
    pub cleanup_error: Option<hex_plugin_host::Error>,
}
struct Slot {
    binding: Option<Binding>,
    identity: Option<ProcessorInstanceIdentity>,
    phase: Phase,
    starting: bool,
    retiring: bool,
    release_instrument_gates: bool,
    retiring_edit_reserved: bool,
    retiring_edit_shutdown: Option<retiring_edits::Shutdown>,
    facts: Option<hex_plugin_host::protocol::Facts>,
    presentation: Option<(
        hex_plugin_host::protocol::Presentation,
        hex_plugin_host::protocol::PresentationPlan,
    )>,
    processor: Option<hex_lattice::foreign::PreparedForeignProcessor>,
    cancellation: Option<Cancellation>,
    cancellation_requested: bool,
    endpoint_loaned: bool,
    endpoint_return: Option<Arc<EndpointSignal>>,
    warm_scratch: Option<warm_scratch::WarmScratchSlot>,
    warm_scratch_disabled: bool,
    auto_reap: bool,
}
impl Slot {
    fn vacant() -> Self {
        Self {
            binding: None,
            identity: None,
            phase: Phase::Vacant,
            starting: false,
            retiring: false,
            release_instrument_gates: false,
            retiring_edit_reserved: false,
            retiring_edit_shutdown: None,
            facts: None,
            presentation: None,
            processor: None,
            cancellation: None,
            cancellation_requested: false,
            endpoint_loaned: false,
            endpoint_return: None,
            warm_scratch: None,
            warm_scratch_disabled: false,
            auto_reap: false,
        }
    }
    // One Root-owned in-flight request per source. Mark only after the actual
    // token exists; a close before token construction is serviced on install.
    fn request_cancellation(&mut self) -> Option<Cancellation> {
        if self.cancellation_requested {
            return None;
        }
        let cancellation = self.cancellation.as_ref()?.clone();
        self.cancellation_requested = true;
        Some(cancellation)
    }
}
#[derive(Default)]
pub(super) struct Bank {
    slots: Vec<Slot>,
    next_epoch: u64,
    limits: Option<NativeSourceDataReservation>,
    pub(super) retained_reserved: usize,
    pub(super) peak_reserved: usize,
    resources: Option<resources::PoolResources>,
}
impl Bank {
    pub(super) fn cleanup_failed(&self) -> bool {
        self.slots.iter().any(|s| s.phase == Phase::Failed)
    }

    /// Mark an accepted VST3 instrument displaced by an approved cut or paused
    /// fenced edit so control releases its held gates before retiring the worker.
    pub(super) fn retire_displaced_instrument_on_control(
        &mut self,
        binding: Binding,
        references: &References,
    ) {
        if let Some(index) = self.index(binding)
            && references.contains(index)
        {
            let slot = &mut self.slots[index];
            if slot.phase == Phase::Accepted
                && slot
                    .processor
                    .is_some_and(|processor| processor.is_instrument_profile())
            {
                slot.release_instrument_gates = true;
                slot.retiring = true;
            }
        }
    }

    pub(super) fn occupied(&self) -> bool {
        self.slots.iter().any(|s| s.phase != Phase::Vacant)
    }
    pub(super) fn has_work(&self, abandoned: bool, publication: &publication::Bank) -> bool {
        self.slots.iter().enumerate().any(|(index, s)| {
            s.phase == Phase::Failed
                || s.phase == Phase::Cleaning
                || (s.retiring
                    && s.phase != Phase::Vacant
                    && s.phase != Phase::Complete
                    && !publication.references_native_source(index))
                || ((abandoned || s.auto_reap) && s.phase == Phase::Complete)
        })
    }
    pub(super) fn request_unreferenced_returns(&self, publication: &publication::Bank) {
        for (index, source) in self.slots.iter().enumerate() {
            if source.retiring
                && !publication.references_native_source(index)
                && let Some(signal) = &source.endpoint_return
                && !signal.runtime_required.load(Ordering::Acquire)
            {
                signal.request_return();
            }
        }
    }
    pub(super) fn close(&mut self, cancellations: &mut Cancellations) {
        for (slot, target) in self.slots.iter_mut().zip(cancellations) {
            if slot.phase != Phase::Vacant {
                slot.warm_scratch = None;
                slot.retiring = true;
                if let Some(signal) = &slot.endpoint_return {
                    signal.request_return();
                }
                // A fully constructed effect retires through its existing
                // joining worker/SDK stop. In-flight preparation cancels now.
                if slot.processor.is_none() || slot.phase == Phase::Failed {
                    // Failed/unwound custody cannot enter normal retirement;
                    // wake its original guardian without releasing any owner.
                    *target = slot.request_cancellation();
                }
            }
        }
    }
    fn index(&self, binding: Binding) -> Option<usize> {
        self.slots.iter().position(|s| {
            s.binding == Some(binding)
                && s.identity
                    .is_some_and(|identity| identity.device_id() == binding.instance)
        })
    }
}
enum Owner {
    Clap(Box<crate::plugin_effects::ClapEffect>),
    Pending(Box<Pending>),
    Prepared(native::Prepared),
    Quiescent(native::Quiescent),
    Effect(crate::plugin_effects::NativeEffect),
    Loaned(crate::plugin_effects::NativeEffectControl),
    WorkerRefused(crate::plugin_worker::NativeWorkerStartFailure),
    Refused(PreparationFailure),
}

pub struct NativeSourcePreparationRequest<'a> {
    pub identity: ProcessorInstanceIdentity,
    pub graph: u64,
    pub build: &'a InstanceBuild,
    pub source: native::Source,
    pub preparation: native::Preparation,
    pub restore: Option<NativeDeviceState>,
    pub trust: native::TrustUserCode,
    pub timings: Option<&'a mut native::StartupTimings>,
}
#[derive(Default)]
struct Execution {
    owner: Option<Owner>,
    // Unique source facts survive only the original quiescence/resume carrier.
    renewal: Option<crate::plugin_effects::NativeEffectRenewal>,
    // Canonical project state retained across preparation when a fresh worker
    // restores live captured runtime bytes from its predecessor.
    canonical_state: Option<NativeDeviceState>,
    error: Option<hex_plugin_host::Error>,
    cleanup_error: Option<hex_plugin_host::Error>,
    // Constructor refusals retain their original cause in the actual owner
    // until disposal. Explicit cancellation of a valid source is not a failure.
    constructor_refused: bool,
    disposal: Option<PreparationDisposal>,
    retiring_edits: Option<retiring_edits::Drain>,
    pending: bool,
    first_panic: Option<Box<dyn Any + Send>>,
}
impl Execution {
    fn cause(&self) -> Option<&hex_plugin_host::Error> {
        self.error.as_ref().or_else(|| {
            if !self.constructor_refused {
                return None;
            }
            match self.owner.as_ref()? {
                Owner::Refused(owner) => Some(owner.cause()),
                Owner::WorkerRefused(owner) => Some(owner.cause()),
                _ => None,
            }
        })
    }
    fn take_constructor_cause(&mut self) {
        if self.constructor_refused {
            let cause = match self.owner.as_mut() {
                Some(Owner::Refused(owner)) => Some(owner.take_cause_on_control()),
                Some(Owner::WorkerRefused(owner)) => Some(owner.take_cause_on_control()),
                _ => None,
            };
            if cause.is_some() {
                self.error = cause;
                self.constructor_refused = false;
            }
        }
    }
}
#[derive(Default)]
pub(super) struct Work {
    cells: Vec<Execution>,
}

#[cfg(test)]
mod unit_tests;

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../../../tests/native_vst3_sdk/candidate_native_sources/mod.rs"]
    pub(crate) mod tests;
}
