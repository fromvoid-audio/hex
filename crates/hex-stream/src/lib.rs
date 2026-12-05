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

mod endpoint;
mod footprint;
mod granular;
mod granular_bank;
mod granular_checkpoint_cache;
mod granular_control;
mod granular_page;
mod granular_seek;
mod granular_source;
mod granular_worker;
mod reference;
mod runtime;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(test)]
pub(crate) mod test_temp;
mod types;
mod worker;

// --- Core runtime, configuration, and error surface ---
pub use hex_engine::{StreamPageExtent, StreamResourceExtent};
pub use runtime::{
    AudioStreamStorageError, ConstructorPageLoan, ConstructorStreamDomain,
    GranularStreamPreparationAllowance, PagePoolReport, PendingStreamDomain, PreparedRolePromotion,
    ProtectedStreamPages, ProtectionRole, ReadinessArtifact, ReadinessProgress, ReadinessRefusal,
    ReadinessStamp, RenderPageRefusal, RenderPageReservation, ShutdownError, StreamCallbackPages,
    StreamControl, StreamDomainConstructorSummary, StreamPreparationAllowance,
    StreamPreparationBound, StreamReadinessReservation, StreamRuntime,
};
pub use types::{
    PageKey, ResourcePageKey, ScalarSourceDefinition, SourceDefinition, StreamConfig,
    StreamFailure, StreamFailureKind, StreamRuntimeError,
};

// --- Granular worker bank and source preparation ---
pub use granular_bank::{GranularBankAllowance, GranularBankError, GranularWorkerBank};
pub use granular_control::{GranularWorkerAllowance, GranularWorkerControl};
pub use granular_source::{
    GranularSourceBuffers, GranularSourceError, GranularSourcePreparation,
    GranularSourcePreparationLimits, VerifiedGranularSource,
};

// --- Integration-test and example verification surface ---
pub use endpoint::EndpointStats;
pub use granular::{
    VerifiedGranularBuffers, VerifiedGranularStepError, advance_verified_granular_on_control,
    scan_verified_granular_region_on_control,
};
pub use granular_checkpoint_cache::{
    CheckpointCacheError, CheckpointRecord, VerifiedGranularCheckpointCache,
};
pub use granular_page::{GranularPageError, GranularPageProgress, VerifiedGranularPages};
pub use granular_seek::{
    GranularSeekProgress, MAX_GRANULAR_PREROLL_FRAMES, VerifiedGranularCursor,
};
pub use granular_worker::{
    GranularWorkerError, GranularWorkerExitReason, GranularWorkerKey, GranularWorkerOutcome,
    GranularWorkerQueues, GranularWorkerRequest, GranularWorkerResult, GranularWorkerSeek,
    run_granular_worker,
};
pub use reference::{VerifiedReferenceChannel, scan_reference_channel_on_control};
pub use runtime::{
    AudioStreamStorageLedger, AudioStreamStorageReservation, OpaqueStreamHandleGroup,
    StreamHandleLocation,
};

// --- Crate-internal re-exports (no longer exposed on the public root API) ---
#[allow(unused_imports)]
pub(crate) use footprint::{
    AllocationData, EndpointData, StreamDataFootprint, TransportData, WorkerData,
};
#[allow(unused_imports)]
pub(crate) use granular::advance_verified_warp_on_control;
#[allow(unused_imports)]
pub(crate) use granular_bank::{GranularBankData, GranularBankRefusal};
#[allow(unused_imports)]
pub(crate) use granular_control::{GranularWorkerData, GranularWorkerStopped};
#[allow(unused_imports)]
pub(crate) use granular_page::CompletedGranularPage;
#[allow(unused_imports)]
pub(crate) use granular_seek::MAX_GRANULAR_SEEK_STEPS;
#[allow(unused_imports)]
pub(crate) use granular_worker::GranularWorkerExit;
#[allow(unused_imports)]
pub(crate) use runtime::{
    AudioStreamStorageSummary, CatalogLease, OpaqueStreamCost, PreparedStreamDisposal, StreamBusy,
    StreamDisposalError, StreamDisposalPhase, StreamDomainSealRefusal,
    StreamOwningHandleObligation, StreamPairMismatch, StreamSourceDomainObligation,
};
#[allow(unused_imports)]
pub(crate) use types::{CatalogFootprint, ScalarSharedData};
#[allow(unused_imports)]
pub(crate) use worker::granular::GranularRuntimeData;
