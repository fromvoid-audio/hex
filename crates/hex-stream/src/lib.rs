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
pub use endpoint::EndpointStats;
pub use hex_engine::{StreamPageExtent, StreamResourceExtent};
/// Worker-side space probe for streaming a recording to disk. Never call on the audio thread.
pub use hex_storage::project_folder::recording_space;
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

// --- Test-only verification surface ---
#[cfg(any(test, feature = "test-support"))]
pub use granular::{
    VerifiedGranularBuffers, VerifiedGranularStepError, advance_verified_granular_on_control,
    scan_verified_granular_region_on_control,
};
#[cfg(any(test, feature = "test-support"))]
pub use granular_checkpoint_cache::{
    CheckpointCacheError, CheckpointRecord, VerifiedGranularCheckpointCache,
};
#[cfg(any(test, feature = "test-support"))]
pub use granular_page::{GranularPageError, GranularPageProgress, VerifiedGranularPages};
#[cfg(any(test, feature = "test-support"))]
pub use granular_seek::{
    GranularSeekProgress, MAX_GRANULAR_PREROLL_FRAMES, VerifiedGranularCursor,
};
#[cfg(any(test, feature = "test-support"))]
pub use granular_worker::{
    GranularWorkerError, GranularWorkerExitReason, GranularWorkerKey, GranularWorkerOutcome,
    GranularWorkerQueues, GranularWorkerRequest, GranularWorkerResult, GranularWorkerSeek,
    run_granular_worker,
};
#[cfg(any(test, feature = "test-support"))]
pub use reference::{VerifiedReferenceChannel, scan_reference_channel_on_control};
#[cfg(any(test, feature = "test-support"))]
pub use runtime::{
    AudioStreamStorageLedger, AudioStreamStorageReservation, OpaqueStreamHandleGroup,
    StreamHandleLocation,
};

// --- Crate-internal re-exports ---
pub(crate) use footprint::{
    AllocationData, EndpointData, StreamDataFootprint, TransportData, WorkerData,
};
pub(crate) use granular::advance_verified_warp_on_control;
pub(crate) use granular_bank::GranularBankData;
pub(crate) use granular_control::GranularWorkerData;
pub(crate) use granular_page::CompletedGranularPage;
pub(crate) use granular_worker::GranularWorkerExit;
pub(crate) use types::ScalarSharedData;
pub(crate) use worker::granular::GranularRuntimeData;
