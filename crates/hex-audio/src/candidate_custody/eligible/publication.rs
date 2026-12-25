//! The opted-in Root's actual runtime/anchor cells. Installation remains a
//! separate callback fact; normal runtime Drop and original-origin fanout
//! precede anchor cleanup and READY report publication.
use super::*;
use hex_engine::{
    AudioCandidateAnchors, AudioCandidateConstructorSummary, AudioCandidateRuntimeDisposed,
    AudioCandidateTransfer, AudioStorageLedgerReservation, ClaimedAudioCandidateRuntime,
};
use std::sync::atomic::{AtomicU32, AtomicUsize};
const PENDING: u32 = 0;
const APPLYING: u32 = 1;
const CANCELLED: u32 = 2;
const FINISHED: u32 = 3;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCandidateCancellationResult {
    Cancelled,
    Applying,
    Complete,
    Unavailable,
}
mod active;
mod resources;
mod streaming;
use resources::RootResourceWitness;
pub(super) use resources::remaining_handle_reservation;
pub(in crate::candidate_custody) use streaming::OrdinaryReservation;
pub(crate) use streaming::{ActiveView, OrdinaryStreams, QuantumFailure, QuantumPins};
pub(crate) use streaming::{
    StageAction, StreamInstall, StreamOutcome, StreamProgress, StreamRenderLanes, TempoStreamWindow,
};
mod preparation;
use preparation::PreparationExecution;
pub use preparation::{
    AudioCandidatePreparationProgress, AudioCandidatePreparationRefusal,
    AudioCandidatePreparationReservation, AudioCandidatePreparationToken,
};
mod disposal;
mod staging;
pub(crate) use active::{Active, FinalReturn, InstallDecision};

#[derive(Clone, Copy, Debug)]
pub struct AudioCandidatePublicationReservation {
    pub runtime_slots: usize,
    pub archive_slots: usize,
    pub member_rows: usize,
    pub transfer_rows: usize,
    pub receipt_rows: usize,
    pub data_rows: usize,
    pub handle_rows: usize,
    pub max_retained_data_bytes: usize,
    pub max_construction_peak_data_bytes: usize,
}
impl AudioCandidatePublicationReservation {
    /// Pure requested-capacity quote for a new normal worker channel and this
    /// publication bank. It is neither allocator/RSS nor native admission proof.
    pub fn worker_control_storage_quote(self) -> Option<usize> {
        if self.runtime_slots == 0
            || self.archive_slots == 0
            || self.receipt_rows < self.runtime_slots
        {
            return None;
        }
        crate::candidate_custody::CandidateRoot::worker_control_storage_quote(self)
    }
    fn ledger(self) -> AudioStorageLedgerReservation {
        AudioStorageLedgerReservation {
            data_rows: self.data_rows,
            handle_rows: self.handle_rows,
            root_rows: 1,
            max_retained_bytes: self.max_retained_data_bytes,
            max_construction_peak_bytes: self.max_construction_peak_data_bytes,
        }
    }
}
/// Constructor-created payload, one per reserved runtime cell. Actual private
/// claims hold its handles and the same Root that retains the covering anchors.
/// Atomics are callback observations, never detached provenance declarations.
struct Life {
    incarnation: AtomicU64,
    live: AtomicBool,
    revision: AtomicU64,
    cancellation: AtomicU32,
    successor_dependencies: AtomicUsize,
}
struct RuntimeSlot {
    incarnation: u64,
    identity: Option<AudioCandidateIdentity>,
    preparation_reservation: Option<AudioCandidatePreparationReservation>,
    preparation_retiring: bool,
    preparation_metadata_pending: bool,
    phase: Phase,
    archive: usize,
    life: Arc<Life>,
    anchors: Option<AudioCandidateAnchors>,
    domains: Vec<AudioCandidateDomainToken>,
    domain_refs: [Option<AudioCandidateDomainToken>; 2],
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_refs: native_sources::References,
    streaming: Option<streaming::Workspace>,
    summary: Option<AudioCandidateConstructorSummary>,
    context_generation: u64,
    policy: Option<crate::prepared::PublicationPolicy>,
    retained: usize,
    peak: usize,
    returned: Option<Returned>,
    ready: Option<AudioCandidateRecovery>,
}
impl RuntimeSlot {
    fn vacant() -> Self {
        Self {
            incarnation: 0,
            identity: None,
            preparation_reservation: None,
            preparation_retiring: false,
            preparation_metadata_pending: false,
            phase: Phase::Vacant,
            archive: 0,
            life: Arc::new(Life {
                incarnation: AtomicU64::new(0),
                live: AtomicBool::new(false),
                revision: AtomicU64::new(0),
                cancellation: AtomicU32::new(0),
                successor_dependencies: AtomicUsize::new(0),
            }),
            anchors: None,
            domains: Vec::new(),
            domain_refs: [None; 2],
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_refs: native_sources::References::default(),
            streaming: None,
            summary: None,
            context_generation: 0,
            policy: None,
            retained: 0,
            peak: 0,
            returned: None,
            ready: None,
        }
    }
}
#[derive(Default)]
pub(super) struct Bank {
    slots: Vec<RuntimeSlot>,
    archives: Vec<bool>,
    reservation: Option<AudioCandidatePublicationReservation>,
    metadata_bytes: usize,
    stream_extents: Option<usize>,
    // Ordinary graphs keep their registered-resource owner. These bounded
    // references protect the same original native cells, without creating a
    // constructor runtime/claim or cloning a native worker/endpoint.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) ordinary_native: native_sources::ordinary::ReferenceCounts,
}
struct Execution {
    returned: Returned,
    proof: Option<AudioCandidateRuntimeDisposed>,
    proof_recorded: bool,
    disposed: Option<AudioCandidateDisposed>,
    inputs: Option<OwnedAudioInputs>,
    pending: bool,
    failed: bool,
    first_panic: Option<Box<dyn Any + Send>>,
    metadata_tokens: Option<Vec<AudioCandidateDomainToken>>,
}
struct BankDrop {
    stamp: Stamp,
    recovery: Option<AudioCandidateRecovery>,
    pending: bool,
    first_panic: Option<Box<dyn Any + Send>>,
}
#[derive(Default)]
pub(super) struct Work {
    preparations: Vec<Option<PreparationExecution>>,
    anchors: Vec<Option<AudioCandidateAnchors>>,
    executions: Vec<Option<Execution>>,
    failed_payloads: Vec<Option<Box<dyn Any + Send>>>,
    banks: Vec<Option<BankDrop>>,
}
/// No public constructor/Clone/Arc accessor. Actual retained covering custody
/// is installed before these handles can leave Control for the existing queue.
struct Claims {
    root: CandidateRoot,
    life: Arc<Life>,
    stamp: Stamp,
    successor_dependency: bool,
    resources: RootResourceWitness,
}
#[derive(Clone, Copy)]
pub(in crate::candidate_custody) struct Header {
    pub(in crate::candidate_custody) revision: u64,
    pub(in crate::candidate_custody) context_generation: u64,
    pub(in crate::candidate_custody) policy: crate::prepared::PublicationPolicy,
}
struct StagePreflight<'a> {
    root: &'a CandidateRoot,
    owner: &'a AudioCandidateOwner,
    domains: &'a Vec<AudioCandidateDomainToken>,
    header: Header,
    summary: AudioCandidateConstructorSummary,
    preparation: Option<AudioCandidatePreparationToken>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    source_work: &'a native_sources::Work,
}
struct StageCommit {
    runtime: ClaimedAudioCandidateRuntime,
    anchors: AudioCandidateAnchors,
    domains: Vec<AudioCandidateDomainToken>,
    header: Header,
    summary: AudioCandidateConstructorSummary,
    plan: StagePlan,
    state: Box<State>,
}
struct StagePlan {
    prepared: bool,
    stamp: Stamp,
    archive: usize,
    retained: usize,
    peak: usize,
    resources: Option<RootResourceWitness>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_refs: native_sources::References,
}
struct State {
    stamp: Stamp,
    revision: u64,
    context_generation: u64,
    policy: crate::prepared::PublicationPolicy,
    runtime: Option<ClaimedAudioCandidateRuntime>,
    retired_runtime: Option<ClaimedAudioCandidateRuntime>,
    claims: Option<Claims>,
    spare_successor: Option<Claims>,
    covering_successor: Option<Claims>,
    manifest: Option<AudioCandidateTransfer>,
    domain_refs: [Option<AudioCandidateDomainToken>; 2],
    streaming: Option<streaming::Workspace>,
    receipt: Option<crate::prepared::PublicationReceiptOwner>,
}
pub(crate) struct Queued {
    state: Box<State>,
    pub(crate) insert_cut: Option<u64>,
    mute_fade_restarts: u8,
}
pub(crate) struct Returned {
    state: Option<Box<State>>,
    stamp: Stamp,
    kind: AudioCandidateReturnKind,
}
impl Returned {
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_runtime_address(&self) -> Option<usize> {
        self.state
            .as_ref()?
            .runtime
            .as_ref()?
            .test_runtime_address()
    }
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_track_boxes(
        &self,
        track: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        self.state
            .as_ref()?
            .runtime
            .as_ref()?
            .test_track_boxes(track)
    }
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_manifest_counts(
        &self,
        origin: AudioCandidateIdentity,
    ) -> Option<(usize, usize)> {
        let manifest = self.state.as_ref()?.manifest.as_ref()?;
        Some((manifest.moved_groups(), manifest.moved_groups_from(origin)))
    }
}
impl Queued {
    /// Called at the actual queue rejection frontier, never at staging time.
    pub(crate) fn reject_before_install(self) -> Returned {
        if let Some(receipt) = self.state.receipt.as_ref() {
            receipt.returned(None);
        }
        if let Some(claims) = self.state.claims.as_ref() {
            claims.life.cancellation.store(FINISHED, Ordering::Release);
        }
        Returned {
            stamp: self.state.stamp,
            state: Some(self.state),
            kind: AudioCandidateReturnKind::NeverInstalled,
        }
    }
}
impl Bank {
    pub(super) fn cleanup_failed(&self) -> bool {
        self.slots.iter().any(|s| s.phase == Phase::Failed)
    }

    pub(in crate::candidate_custody) fn backing_quote(
        reservation: AudioCandidatePublicationReservation,
    ) -> Result<usize, &'static str> {
        let declared = [
            reservation
                .runtime_slots
                .checked_mul(std::mem::size_of::<Option<PreparationExecution>>()),
            reservation
                .runtime_slots
                .checked_mul(std::mem::size_of::<RuntimeSlot>()),
            reservation
                .archive_slots
                .checked_mul(std::mem::size_of::<bool>()),
            reservation
                .archive_slots
                .checked_mul(std::mem::size_of::<Option<AudioCandidateAnchors>>()),
            reservation
                .receipt_rows
                .checked_mul(std::mem::size_of::<Option<Execution>>()),
            reservation
                .receipt_rows
                .checked_mul(std::mem::size_of::<Option<Box<dyn Any + Send>>>()),
            reservation
                .runtime_slots
                .checked_mul(std::mem::size_of::<Life>()),
            reservation
                .runtime_slots
                .checked_mul(std::mem::size_of::<Option<BankDrop>>()),
        ]
        .into_iter()
        .try_fold(0usize, |sum, value| sum.checked_add(value?))
        .ok_or("constructor publication metadata overflow")?;
        Ok(declared)
    }
    /// All physical cell/receipt/anchor backing and lifecycle handle payloads
    /// are allocated before the first candidate is accepted. No graph count or
    /// process/RSS ceiling is introduced by this caller-selected reservation.
    pub(super) fn prepare(
        reservation: AudioCandidatePublicationReservation,
        base_bytes: usize,
    ) -> Result<(Self, Work), &'static str> {
        if reservation.runtime_slots == 0
            || reservation.archive_slots == 0
            || reservation.receipt_rows < reservation.runtime_slots
            || reservation.max_construction_peak_data_bytes < reservation.max_retained_data_bytes
        {
            return Err("invalid constructor publication reservation");
        }
        // Reject impossible caller requests BEFORE reserving, initializing or
        // allocating per-cell lifecycle payloads. Actual capacities are checked
        // again below; opaque Arc headers remain bounded RESOURCE groups.
        let declared = Self::backing_quote(reservation)?
            .checked_add(base_bytes)
            .ok_or("constructor publication metadata overflow")?;
        if declared > reservation.max_retained_data_bytes
            || declared > reservation.max_construction_peak_data_bytes
        {
            return Err("constructor publication metadata reservation exceeded");
        }
        let mut bank = Self::default();
        let mut work = Work::default();
        bank.slots
            .try_reserve_exact(reservation.runtime_slots)
            .map_err(|_| "could not reserve runtime cells")?;
        bank.archives
            .try_reserve_exact(reservation.archive_slots)
            .map_err(|_| "could not reserve archive cells")?;
        work.anchors
            .try_reserve_exact(reservation.archive_slots)
            .map_err(|_| "could not reserve anchor execution")?;
        work.executions
            .try_reserve_exact(reservation.receipt_rows)
            .map_err(|_| "could not reserve receipt execution")?;
        work.failed_payloads
            .try_reserve_exact(reservation.receipt_rows)
            .map_err(|_| "could not reserve failure custody")?;
        work.preparations
            .try_reserve_exact(reservation.runtime_slots)
            .map_err(|_| "could not reserve preparation cells")?;
        work.preparations
            .resize_with(reservation.runtime_slots, || None);
        work.banks
            .try_reserve_exact(reservation.runtime_slots)
            .map_err(|_| "could not reserve abandoned bank custody")?;
        work.banks.resize_with(reservation.runtime_slots, || None);
        bank.slots
            .resize_with(reservation.runtime_slots, RuntimeSlot::vacant);
        bank.archives.resize(reservation.archive_slots, false);
        work.anchors.resize_with(reservation.archive_slots, || None);
        work.executions
            .resize_with(reservation.receipt_rows, || None);
        work.failed_payloads
            .resize_with(reservation.receipt_rows, || None);
        bank.metadata_bytes = [
            work.preparations
                .capacity()
                .checked_mul(std::mem::size_of::<Option<PreparationExecution>>()),
            bank.slots
                .capacity()
                .checked_mul(std::mem::size_of::<RuntimeSlot>()),
            bank.archives
                .capacity()
                .checked_mul(std::mem::size_of::<bool>()),
            work.anchors
                .capacity()
                .checked_mul(std::mem::size_of::<Option<AudioCandidateAnchors>>()),
            work.executions
                .capacity()
                .checked_mul(std::mem::size_of::<Option<Execution>>()),
            work.failed_payloads
                .capacity()
                .checked_mul(std::mem::size_of::<Option<Box<dyn Any + Send>>>()),
            bank.slots.len().checked_mul(std::mem::size_of::<Life>()),
            work.banks
                .capacity()
                .checked_mul(std::mem::size_of::<Option<BankDrop>>()),
        ]
        .into_iter()
        .try_fold(0usize, |sum, value| sum.checked_add(value?))
        .ok_or("constructor publication metadata overflow")?;
        bank.reservation = Some(reservation);
        Ok((bank, work))
    }
}

pub struct AudioCandidateEligibleStageRefusal {
    pub reason: &'static str,
    pub owner: AudioCandidateOwner,
    pub domains: Vec<AudioCandidateDomainToken>,
}

impl Bank {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn references_native_source(&self, index: usize) -> bool {
        self.ordinary_native.contains(index)
            || self
                .slots
                .iter()
                .any(|slot| slot.phase != Phase::Vacant && slot.native_refs.contains(index))
    }
    pub(super) fn occupied(&self) -> Option<usize> {
        self.reservation?;
        Some(
            self.slots
                .iter()
                .filter(|slot| slot.phase != Phase::Vacant)
                .count(),
        )
    }
    pub(super) fn retained_bytes(&self) -> Option<usize> {
        self.slots
            .iter()
            .try_fold(0usize, |n, slot| n.checked_add(slot.retained))
    }
    pub(super) fn peak_bytes(&self) -> Option<usize> {
        self.slots
            .iter()
            .try_fold(0usize, |n, slot| n.checked_add(slot.peak))
    }
    pub(super) fn has_work(&self, abandoned: bool) -> bool {
        self.slots.iter().any(|slot| {
            matches!(
                slot.phase,
                Phase::Returned | Phase::Cleaning | Phase::Failed
            ) || slot.preparation_metadata_pending
                || (slot.phase == Phase::Reserved && slot.preparation_retiring)
                || (abandoned
                    && matches!(
                        slot.phase,
                        Phase::Accepted | Phase::Complete | Phase::Reserved
                    ))
        })
    }
    pub(super) fn complete(&self) -> bool {
        self.slots.iter().all(|slot| slot.phase == Phase::Vacant)
    }
}

#[cfg(test)]
mod tests;

pub(in crate::candidate_custody) fn publication_backing_quote(
    reservation: AudioCandidatePublicationReservation,
) -> Option<usize> {
    Bank::backing_quote(reservation).ok()
}
