//! # Purpose
//! Own verified WAV and sealed scalar source workers, fixed typed page pools and borrowed project-rate page-cache
//! endpoints.
//!
//! # Dependencies
//! Uses hex-engine/hex-project contracts, hex-media readers/conversion, hex-warp's
//! bounded pitch/granular renderers, hex-storage readers and rtrb ownership queues.
//! On Apple silicon, the disk worker can use the existing safe qos-threads dependency
//! once its dense live catalog is prepared. Offline work and the audio callback
//! make no scheduling request. The OS may decline it.
//!
//! # Does not own
//! Does not edit projects, own CPAL or decode/hash on callback. Only the joining control owner
//! wakes/joins workers; page endpoints are destroyed on control after callback quiescence.
// Boxed entries keep the 4096-frame payload at a stable address while ownership
// moves through the bounded worker, ready and return queues.
#![allow(clippy::vec_box)]

mod footprint;
mod granular;
mod granular_bank;
#[cfg(test)]
pub(crate) mod test_temp;
pub use granular_bank::{
    GranularBankAllowance, GranularBankData, GranularBankError, GranularBankRefusal,
    GranularWorkerBank,
};
mod granular_control;
pub use granular_control::{
    GranularWorkerAllowance, GranularWorkerControl, GranularWorkerData, GranularWorkerStopped,
};
mod granular_checkpoint_cache;
mod granular_page;
mod granular_seek;
mod granular_source;
mod granular_worker;
pub use granular_checkpoint_cache::{
    CheckpointCacheError, CheckpointRecord, VerifiedGranularCheckpointCache,
};
pub use granular_page::{
    CompletedGranularPage, GranularPageError, GranularPageProgress, VerifiedGranularPages,
};
pub use granular_seek::{
    GranularSeekProgress, MAX_GRANULAR_PREROLL_FRAMES, MAX_GRANULAR_SEEK_STEPS,
    VerifiedGranularCursor,
};
pub use granular_source::{
    GranularSourceBuffers, GranularSourceError, GranularSourcePreparation,
    GranularSourcePreparationLimits, VerifiedGranularSource,
};
pub use granular_worker::{
    GranularWorkerError, GranularWorkerExit, GranularWorkerExitReason, GranularWorkerKey,
    GranularWorkerOutcome, GranularWorkerQueues, GranularWorkerRequest, GranularWorkerResult,
    GranularWorkerSeek, run_granular_worker,
};
mod reference;
pub use footprint::{AllocationData, EndpointData, StreamDataFootprint, TransportData, WorkerData};
pub use granular::{
    VerifiedGranularBuffers, VerifiedGranularStepError, advance_verified_granular_on_control,
    advance_verified_warp_on_control, scan_verified_granular_region_on_control,
};
pub use reference::{VerifiedReferenceChannel, scan_reference_channel_on_control};
mod endpoint;
mod runtime;
#[cfg(feature = "test-support")]
pub mod test_support;
mod types;
mod worker;
pub use worker::granular::GranularRuntimeData;

pub use endpoint::EndpointStats;
pub use hex_engine::{StreamPageExtent, StreamResourceExtent};
pub use runtime::{
    AudioStreamStorageError, AudioStreamStorageLedger, AudioStreamStorageReservation,
    AudioStreamStorageSummary, CatalogLease, ConstructorPageLoan, ConstructorStreamDomain,
    GranularStreamPreparationAllowance, OpaqueStreamCost, OpaqueStreamHandleGroup, PagePoolReport,
    PendingStreamDomain, PreparedRolePromotion, PreparedStreamDisposal, ProtectedStreamPages,
    ProtectionRole, ReadinessArtifact, ReadinessProgress, ReadinessRefusal, ReadinessStamp,
    RenderPageRefusal, RenderPageReservation, ShutdownError, StreamBusy, StreamCallbackPages,
    StreamControl, StreamDisposalError, StreamDisposalPhase, StreamDomainConstructorSummary,
    StreamDomainSealRefusal, StreamHandleLocation, StreamOwningHandleObligation,
    StreamPairMismatch, StreamPreparationAllowance, StreamPreparationBound,
    StreamReadinessReservation, StreamRuntime, StreamSourceDomainObligation,
};
pub use types::{
    CatalogFootprint, PageKey, ResourcePageKey, ScalarSharedData, ScalarSourceDefinition,
    SourceDefinition, StreamConfig, StreamFailure, StreamFailureKind, StreamRuntimeError,
};
