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
use crate::candidate_catalog::CandidateDomain;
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
    StreamInstall, StreamOutcome, StreamProgress, StreamRenderLanes, TempoStreamWindow,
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
    NativeSourceDataReservation, NativeSourcePreparationProgress, NativeSourcePreparationRequest,
    NativeSourcePreparationReturn, RetiringEditLease, RetiringEditProgress, RetiringEditReceipt,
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

struct Bank {
    #[cfg(test)]
    root: u64,
    closing: bool,
    scheduled: bool,
    retiring: bool,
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
    abandoned: AtomicBool,
    returns: Mutex<Option<AbandonedReturns>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_returns: Mutex<Option<AbandonedNativeEndpointReturns>>,
    control_wake: crate::prepared::ControlWakeSignal,
}

#[derive(Clone)]
pub(crate) struct CandidateRoot(Arc<Inner>);

/// Only the actual active-slot extraction with both native authorities can mint
/// this distinct carrier; queue rejection cannot manufacture it.
pub(crate) struct FinalActiveReturn(pub(crate) EligibleFinalReturn);

impl FinalActiveReturn {
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn identity(&self) -> AudioCandidateIdentity {
        self.0.identity()
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Non-owning weak handle used by control endpoints (`ClientEndpoints`) to park
/// or wake stream workers on transport transitions without altering
/// `CandidateRoot`'s strong reference count.
pub(crate) struct StreamIdleHandle(std::sync::Weak<Inner>);

impl StreamIdleHandle {
    pub(crate) fn set_idle(&self, idle: bool) {
        if let Some(inner) = self.0.upgrade() {
            inner.eligible.set_stream_domains_idle(idle);
        }
    }
}

impl CandidateRoot {
    pub(crate) fn stream_idle_handle(&self) -> StreamIdleHandle {
        StreamIdleHandle(Arc::downgrade(&self.0))
    }

    pub(crate) fn set_stream_domains_idle(&self, idle: bool) {
        self.0.eligible.set_stream_domains_idle(idle);
    }

    #[cfg(test)]
    pub(crate) fn test_all_stream_domains_idle_parked(&self) -> bool {
        self.0.eligible.test_all_stream_domains_idle_parked()
    }

    #[cfg(test)]
    pub(crate) fn test_any_stream_domain_idle_parked(&self) -> bool {
        self.0.eligible.test_any_stream_domain_idle_parked()
    }

    pub(crate) fn actual_control_backing_bytes(&self) -> Option<usize> {
        self.0.eligible.actual_control_backing_bytes()
    }

    pub(crate) fn worker_control_storage_quote(
        reservation: AudioCandidatePublicationReservation,
    ) -> Option<usize> {
        std::mem::size_of::<Inner>()
            .checked_add(eligible::pages::signal_data_bytes()?)?
            .checked_add(crate::prepared::worker_publication_queue_storage_quote()?)?
            .checked_add(eligible::publication::publication_backing_quote(
                reservation,
            )?)
    }

    pub(crate) fn new(_capacity: usize) -> Result<Self, &'static str> {
        let root = NEXT_ROOT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| "candidate root identity exhausted")?;
        let root = Self(Arc::new(Inner {
            root,
            eligible: eligible::Custody::default(),
            bank: Mutex::new(Bank {
                #[cfg(test)]
                root,
                closing: false,
                scheduled: false,
                retiring: false,
            }),
            abandoned: AtomicBool::new(false),
            returns: Mutex::new(None),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_returns: Mutex::new(None),
            control_wake: crate::prepared::ControlWakeSignal::default(),
        }));
        // Some supported std mutex implementations allocate lazily at first
        // lock. Initialize every actual lock during channel construction,
        // never during the allocation-free control reclaim contract.
        drop(lock(&root.0.bank));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        drop(lock(&root.0.native_returns));
        drop(lock(&root.0.returns));
        root.0.control_wake.prewarm();
        root.0.eligible.prewarm_on_control();
        Ok(root)
    }

    pub(crate) fn close(&self) {
        lock(&self.0.bank).closing = true;
        self.0.eligible.close();
        self.0.control_wake.notify();
    }

    pub(crate) fn control_wake_snapshot(&self) -> u64 {
        self.0.control_wake.snapshot()
    }

    pub(crate) fn notify_control_progress(&self) {
        self.0.control_wake.notify();
    }

    pub(crate) fn wait_control_progress_since(&self, seen: u64, timeout: std::time::Duration) {
        self.0.control_wake.wait_since(seen, timeout);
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
