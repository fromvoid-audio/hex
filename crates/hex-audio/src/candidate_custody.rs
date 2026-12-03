//! Bounded candidate custody with exact root/slot/incarnation/runtime identity.
//!
//! Reservation, queue acceptance, installation, source readiness, terminal return and normal
//! physical disposal are separate transitions. Synchronous refusal preserves the original
//! owner/container; accepted tickets and scalar acknowledgments grant no cleanup authority. Full
//! return queues retain the actual owner in persistent held storage. Never-installed and
//! final-active returns retain distinct physical paths. Control/lifecycle execution records
//! Pending before destructive takes, retains the first failed payload and remaining owners, and
//! never reuses occupancy after an incomplete destructor, worker join or page-pool conservation
//! check.
use crate::candidate_catalog::{CandidateDomain, CatalogCustody};
use hex_engine::{
    AudioCandidateDisposed, AudioCandidateIdentity, AudioCandidateOwner, OwnedAudioInputs,
};
use std::{
    any::Any,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

mod eligible;
mod eligible_bridge;
mod lifecycle;
#[cfg(test)]
mod tests;

pub(crate) use eligible::DomainEnvelope;
crate::include_vst3_sdk_tests! {
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    pub(crate) use eligible::native_sources::tests as native_source_test_fixture;
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use eligible::native_sources::OrdinaryNativeReferences;
pub(crate) use eligible::publication::{
    Active as ActiveEligibleCandidate, FinalReturn as EligibleFinalReturn, InstallDecision,
    Queued as QueuedEligibleCandidate, Returned as ReturnedEligibleCandidate, StageAction,
    StreamInstall, StreamOutcome, StreamProgress, TempoStreamWindow,
};
pub(crate) use eligible::{
    ActiveView as StreamActiveView, OrdinaryStreams, QuantumFailure, QuantumPins,
};
pub use eligible::{
    AudioCandidateCancellationResult, AudioCandidateDomainPreparationFailure,
    AudioCandidateDomainPreparationProgress, AudioCandidateDomainRefusal,
    AudioCandidateDomainReservation, AudioCandidateDomainStartError, AudioCandidateDomainToken,
    AudioCandidateDomainUsage, AudioCandidateEligibleStageRefusal,
    AudioCandidatePreparationProgress, AudioCandidatePreparationRefusal,
    AudioCandidatePreparationReservation, AudioCandidatePreparationToken,
    AudioCandidatePublicationReservation,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use eligible::{
    EndpointReturnFence, NativeEndpointBank, NativeEndpointEnvelope, WarmScratchAcquisition,
    WarmScratchKey,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use eligible::{
    NativeSourceDataReservation, NativeSourcePreparationProgress, NativeSourcePreparationReturn,
    RetiringEditLease, RetiringEditProgress, RetiringEditReceipt,
};

static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    root: u64,
    slot: usize,
    incarnation: u64,
    owner: AudioCandidateIdentity,
}

/// Nonowning token. Abandonment cannot release a slot, owner or charge.
pub struct AudioCandidateTicket {
    stamp: Stamp,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) struct NativeEpochTarget(Stamp);

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl AudioCandidateTicket {
    pub(crate) fn native_epoch_target(&self, root: u64) -> Option<NativeEpochTarget> {
        (self.stamp.root == root).then_some(NativeEpochTarget(self.stamp))
    }
}

pub struct AudioCandidateStageRefusal {
    pub reason: &'static str,
    pub owner: AudioCandidateOwner,
    pub domains: Vec<CandidateDomain>,
}

/// Actual original-bank recovery, independently of complete-cost eligibility.
pub struct AudioCandidateRecovery {
    pub inputs: OwnedAudioInputs,
    pub disposed: AudioCandidateDisposed,
    pub return_kind: AudioCandidateReturnKind,
}

/// Classification only. The READY result also requires normal physical cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCandidateReturnKind {
    NeverInstalled,
    FinalActive,
    Replaced,
    /// Displaced on the callback by an explicit one-way handoff to ordinary
    /// worker-owned publication on a combined-configured output.
    HandedOffToOrdinary,
    /// Exact callback-observed native Stop, before successor construction.
    /// This has no replacement manifest and is not terminal backend shutdown.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    StoppedForNativeEpoch,
}

/// Named custody metadata only. Runtime, opaque Arc/channel/OS and all PR233
/// unresolved costs remain Unknown; this cannot be used as an admission total.
#[derive(Clone, Copy, Debug)]
pub struct AudioCandidateCustodyReport {
    pub occupied_slots: usize,
    pub metadata_bytes: Option<usize>,
    pub runtime_and_shared_overhead_unknown: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Vacant,
    Reserved,
    Accepted,
    Returned,
    Cleaning,
    Complete,
    Failed,
}

struct Slot {
    incarnation: u64,
    identity: Option<AudioCandidateIdentity>,
    phase: Phase,
    catalog: Option<CatalogCustody>,
    returned: Option<ReturnedCandidate>,
    ready: Option<AudioCandidateRecovery>,
    domain_count: usize,
}

impl Slot {
    fn vacant() -> Self {
        Self {
            incarnation: 0,
            identity: None,
            phase: Phase::Vacant,
            catalog: None,
            returned: None,
            ready: None,
            domain_count: 0,
        }
    }
}

struct Bank {
    root: u64,
    closing: bool,
    slots: Vec<Slot>,
    scheduled: bool,
    retiring: bool,
}

/// Dedicated exclusive cleanup custody is separate from the ordinary bank lock.
struct Execution {
    stamp: Stamp,
    owner: AudioCandidateOwner,
    return_kind: AudioCandidateReturnKind,
    catalog: CatalogCustody,
    disposed: Option<AudioCandidateDisposed>,
    inputs: Option<OwnedAudioInputs>,
    failed: bool,
    first_panic: Option<Box<dyn Any + Send>>,
    #[cfg(test)]
    _probe: Option<ExecutionDropProbe>,
}

#[cfg(test)]
struct ExecutionDropProbe(Box<dyn FnMut() + Send>);

#[cfg(test)]
impl Drop for ExecutionDropProbe {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[derive(Default)]
struct Work {
    current: Option<Execution>,
    bank_drop: Option<(Stamp, AudioCandidateRecovery)>,
    bank_drop_pending: bool,
    metadata_drop_pending: bool,
    first_panic: Option<Box<dyn Any + Send>>,
    #[cfg(test)]
    last_thread: Option<std::thread::ThreadId>,
}

struct AbandonedReturns {
    receiver: rtrb::Consumer<crate::prepared::ReturnedPublication>,
    held: Option<crate::prepared::ReturnedPublication>,
    pending: bool,
    first_panic: Option<Box<dyn Any + Send>>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct AbandonedNativeEndpointReturns {
    receiver: Option<rtrb::Consumer<NativeEndpointEnvelope>>,
    held: Option<NativeEndpointEnvelope>,
}

struct Inner {
    root: u64,
    eligible: eligible::Custody,
    bank: Mutex<Bank>,
    execution: Mutex<Work>,
    abandoned: AtomicBool,
    returns: Mutex<Option<AbandonedReturns>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_returns: Mutex<Option<AbandonedNativeEndpointReturns>>,
}

#[derive(Clone)]
pub(crate) struct CandidateRoot(Arc<Inner>);

pub(crate) struct QueuedCandidate {
    pub(crate) stamp: Stamp,
    pub(crate) owner: AudioCandidateOwner,
}

/// Only the actual pre-install callback rejection constructs this carrier.
pub(crate) struct ReturnedCandidate {
    stamp: Stamp,
    owner: AudioCandidateOwner,
    return_kind: AudioCandidateReturnKind,
}

/// Only the actual active-slot extraction with both native authorities can mint
/// this distinct carrier; queue rejection cannot manufacture it.
pub(crate) enum FinalActiveReturn {
    Unclaimed {
        stamp: Stamp,
        owner: AudioCandidateOwner,
    },
    Eligible(EligibleFinalReturn),
}

pub(crate) struct ActiveCandidate {
    stamp: Stamp,
    pub(crate) owner: AudioCandidateOwner,
}

impl FinalActiveReturn {
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn identity(&self) -> AudioCandidateIdentity {
        match self {
            Self::Unclaimed { owner, .. } => owner.identity(),
            Self::Eligible(value) => value.identity(),
        }
    }
}

impl ActiveCandidate {
    pub(crate) fn install(
        value: QueuedCandidate,
        root: &CandidateRoot,
    ) -> Result<Self, QueuedCandidate> {
        if value.stamp.root != root.root_id()
            || value.stamp.owner != value.owner.identity()
            || value.owner.phase() != hex_engine::AudioCandidateDisposalPhase::Owned
        {
            return Err(value);
        }
        Ok(Self {
            stamp: value.stamp,
            owner: value.owner,
        })
    }

    pub(crate) fn return_final(
        self,
        authority: &crate::native_callback_owner::FinalReleaseAuthority,
    ) -> Result<FinalActiveReturn, Self> {
        if !authority.matches(self.stamp.root) {
            return Err(self);
        }
        Ok(FinalActiveReturn::Unclaimed {
            stamp: self.stamp,
            owner: self.owner,
        })
    }
}

impl QueuedCandidate {
    pub(crate) fn reject_before_install(self) -> ReturnedCandidate {
        ReturnedCandidate {
            stamp: self.stamp,
            owner: self.owner,
            return_kind: AudioCandidateReturnKind::NeverInstalled,
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CandidateRoot {
    pub(crate) fn actual_control_backing_bytes(&self) -> Option<usize> {
        self.0.eligible.actual_control_backing_bytes()
    }

    pub(crate) fn worker_control_storage_quote(
        reservation: AudioCandidatePublicationReservation,
    ) -> Option<usize> {
        std::mem::size_of::<Inner>()
            .checked_add(crate::prepared::RETIRED.checked_mul(std::mem::size_of::<Slot>())?)?
            .checked_add(eligible::pages::signal_data_bytes()?)?
            .checked_add(crate::prepared::worker_publication_queue_storage_quote()?)?
            .checked_add(eligible::publication::publication_backing_quote(
                reservation,
            )?)
    }

    pub(crate) fn new(capacity: usize) -> Result<Self, &'static str> {
        let root = NEXT_ROOT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| "candidate root identity exhausted")?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| "could not reserve candidate custody")?;
        slots.resize_with(capacity, Slot::vacant);
        let root = Self(Arc::new(Inner {
            root,
            eligible: eligible::Custody::default(),
            bank: Mutex::new(Bank {
                root,
                closing: false,
                slots,
                scheduled: false,
                retiring: false,
            }),
            execution: Mutex::new(Work::default()),
            abandoned: AtomicBool::new(false),
            returns: Mutex::new(None),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_returns: Mutex::new(None),
        }));
        // Some supported std mutex implementations allocate lazily at first
        // lock. Initialize every actual lock during channel construction,
        // never during the legacy allocation-free control reclaim contract.
        drop(lock(&root.0.bank));
        drop(lock(&root.0.execution));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        drop(lock(&root.0.native_returns));
        drop(lock(&root.0.returns));
        root.0.eligible.prewarm_on_control();
        Ok(root)
    }

    /// Ordinary control lock spans reservation and queue push: terminal closure
    /// cannot race a late accepted push after draining the callback consumer.
    pub(crate) fn stage<R>(
        &self,
        owner: AudioCandidateOwner,
        domains: Vec<CandidateDomain>,
        enqueue: impl FnOnce(QueuedCandidate) -> Result<R, QueuedCandidate>,
    ) -> Result<(R, AudioCandidateTicket), AudioCandidateStageRefusal> {
        if self.0.eligible.enabled() {
            return Err(AudioCandidateStageRefusal {
                reason: "constructor Root requires scoped eligible claims",
                owner,
                domains,
            });
        }
        let catalog = match CatalogCustody::prepare(&owner, domains) {
            Ok(catalog) => catalog,
            Err(domains) => {
                return Err(AudioCandidateStageRefusal {
                    reason: "candidate catalog custody differs",
                    owner,
                    domains,
                });
            }
        };
        let mut bank = lock(&self.0.bank);
        if bank
            .slots
            .iter()
            .try_fold(catalog.domain_count(), |n, s| n.checked_add(s.domain_count))
            .is_none_or(|n| n > crate::prepared::RETIRED)
        {
            drop(bank);
            return Err(AudioCandidateStageRefusal {
                reason: "candidate domain custody is full",
                owner,
                domains: catalog.into_pairs(),
            });
        }
        let index = (!bank.closing)
            .then(|| bank.slots.iter().position(|s| s.phase == Phase::Vacant))
            .flatten();
        let Some(index) = index else {
            drop(bank);
            return Err(AudioCandidateStageRefusal {
                reason: "candidate custody is full or closing",
                owner,
                domains: catalog.into_pairs(),
            });
        };
        let Some(incarnation) = bank.slots[index].incarnation.checked_add(1) else {
            drop(bank);
            return Err(AudioCandidateStageRefusal {
                reason: "candidate incarnation exhausted",
                owner,
                domains: catalog.into_pairs(),
            });
        };
        let stamp = Stamp {
            root: bank.root,
            slot: index,
            incarnation,
            owner: owner.identity(),
        };
        let slot = &mut bank.slots[index];
        slot.incarnation = incarnation;
        slot.identity = Some(stamp.owner);
        slot.phase = Phase::Reserved;
        slot.domain_count = catalog.domain_count();
        slot.catalog = Some(catalog);
        match enqueue(QueuedCandidate { stamp, owner }) {
            Ok(value) => {
                slot.phase = Phase::Accepted;
                Ok((value, AudioCandidateTicket { stamp }))
            }
            Err(queued) => {
                let catalog = slot.catalog.take();
                slot.phase = Phase::Vacant;
                slot.identity = None;
                slot.domain_count = 0;
                drop(bank);
                let domains = catalog.map(CatalogCustody::into_pairs).unwrap_or_default();
                Err(AudioCandidateStageRefusal {
                    reason: "candidate publication queue is full",
                    owner: queued.owner,
                    domains,
                })
            }
        }
    }

    pub(crate) fn close(&self) {
        lock(&self.0.bank).closing = true;
        self.0.eligible.close();
    }

    pub(crate) fn root_id(&self) -> u64 {
        self.0.root
    }

    pub(crate) fn same_root(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
pub(crate) mod granular_test_fixture;
