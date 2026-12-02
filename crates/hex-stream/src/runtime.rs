use crate::{
    endpoint::{Endpoint, EndpointQueues, PageBuffer, ScalarPayload},
    types::{
        CatalogFootprint, ScalarSourceDefinition, SourceDefinition, StreamConfig, StreamFailure,
        StreamFailureKind, StreamRuntimeError, VerifiedCatalog,
    },
    worker::{WorkerQueues, WorkerSignal, run_worker, scalar_backing_count},
};
use hex_engine::{MediaPages, StreamSourceKey};
mod storage;
use rtrb::RingBuffer;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle, Thread},
    time::Duration,
};
pub use storage::{
    AudioStreamStorageError, AudioStreamStorageLedger, AudioStreamStorageReservation,
    AudioStreamStorageSummary, OpaqueStreamCost, OpaqueStreamHandleGroup, StreamHandleLocation,
    StreamOwningHandleObligation, StreamSourceDomainObligation,
};
mod readiness;
pub use readiness::{
    ConstructorPageLoan, PreparedRolePromotion, ProtectedStreamPages, ProtectionRole,
    ReadinessArtifact, ReadinessProgress, ReadinessRefusal, ReadinessStamp, RenderPageRefusal,
    RenderPageReservation, StreamReadinessReservation,
};
mod native_custody;
pub use native_custody::{
    ConstructorStreamDomain, StreamDomainConstructorSummary, StreamDomainSealRefusal,
};
mod pending;
pub use pending::{
    GranularStreamPreparationAllowance, PendingStreamDomain, StreamPreparationAllowance,
    StreamPreparationBound,
};
mod disposal;
#[cfg(test)]
mod read_outcome_tests;
pub use disposal::{PreparedStreamDisposal, StreamDisposalError, StreamDisposalPhase};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePoolReport {
    pub page_buffers: usize,
    pub page_bytes: usize,
    pub cached_pages_returned: usize,
    pub queued_pages_reclaimed: usize,
    pub held_return_pages_reclaimed: usize,
    pub worker_pages_reclaimed: usize,
    pub worker_joined: bool,
    pub accounting_complete: bool,
}

/// Control-side owner of worker lifecycle and the verified source catalog.
/// Keep it alive until every graph and callback endpoint using its generation
/// has been retired.
pub struct StreamControl {
    pair_id: Arc<()>,
    owner: Arc<CatalogOwner>,
}

/// Render-side borrowed page endpoint. It owns bounded cache state and retains
/// the shared catalog owner for its lifetime, but it exposes no worker
/// scheduling or join operations. It may be borrowed by the engine renderer;
/// its destruction, including a possible final owner drop/join, belongs on a
/// control thread.
pub struct StreamCallbackPages {
    pair_id: Arc<()>,
    endpoint: Endpoint,
    max_ready_pages_per_pump: usize,
    _owner: Arc<CatalogOwner>,
}

struct CatalogOwner {
    transport_data: crate::TransportData,
    config: StreamConfig,
    stop: Arc<WorkerSignal>,
    worker_wake: Thread,
    worker: Mutex<Option<JoinHandle<crate::worker::WorkerExit>>>,
    catalog_state: Mutex<CatalogState>,
    #[cfg(test)]
    worker_finished: Arc<AtomicBool>,
}

struct CatalogState {
    receiver: Receiver<Result<VerifiedCatalog, StreamFailureKind>>,
    result: Option<Result<Arc<VerifiedCatalog>, StreamFailureKind>>,
}

/// Opaque lifetime lease for a successfully verified source catalog. It must
/// be retained and reclaimed on a control thread, never in callback rendering.
pub struct CatalogLease {
    owner: Arc<CatalogOwner>,
    catalog: Arc<VerifiedCatalog>,
    pair_id: Arc<()>,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Compatibility facade owning both the control and callback halves.
pub struct StreamRuntime {
    control: Option<StreamControl>,
    pages: Option<StreamCallbackPages>,
}

mod control;
mod errors;
mod lease;
mod lifecycle;
#[cfg(test)]
mod tests;

pub use errors::{ShutdownError, StreamBusy, StreamPairMismatch};

#[cfg(test)]
mod offline_wait_tests;
#[cfg(test)]
mod scalar_tests;
