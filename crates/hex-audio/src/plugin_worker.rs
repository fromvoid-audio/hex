//! Joining control custody for the exact copied endpoint. The processor closure
//! runs only on this worker and must bound its own IPC calls/child supervision.
//! This is not installed-plugin process admission or crash recovery authority.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use hex_lattice_contract::ForeignProcessorBinding as Binding;
pub use hex_plugin_host::EditorShortcut;
use hex_plugin_host::transport::*;
pub use hex_plugin_host::transport::{CommittedQuantum, CommittedQuantumState, ReceivedProgram};
use std::{
    sync::atomic::Ordering::{Acquire, Release},
    sync::{Arc, atomic::AtomicU64},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod capture;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod controller;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod deadline;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use controller::{
    NativeWorkerAuthoredParameterProgress, NativeWorkerControllerProgress,
    NativeWorkerControllerQuery, NativeWorkerGuardedEditorWriteProgress,
};
pub use hex_plugin_host::protocol::{
    ControllerRequest, EditorAdmissionState, PARAMETER_PAGE_SIZE, ParameterConversion,
    ParameterConversionStatus, ParameterEdit, ParameterEditKind, ParameterPageQuery, ParameterText,
    PluginEditorPosition, PluginEditorState, RecoveryEdits,
};

/// One successful slow helper exchange; diagnostic only, never audio acceptance.
/// Samples are best-effort and may be discarded when their source retires.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlowPluginExchange {
    pub binding: Binding,
    pub sequence: u64,
    /// Exact queue-commit to worker-pickup wall time in nanoseconds when both
    /// callback and worker share an admitted [`crate::callback_clock::CallbackClock`].
    /// `None` when the callback clock is unavailable or omitted; never fabricated.
    pub queue_to_pickup_ns: Option<u64>,
    /// Wall time between this worker's last empty live poll and the return of
    /// the next accepted pickup. No empty observation means no sample.
    pub empty_poll_to_pickup_ns: Option<u64>,
    /// Worker wall time from the last live park call returning to pickup.
    /// The call can return immediately, so this does not prove a kernel wake.
    pub park_return_to_pickup_ns: Option<u64>,
    pub exchange_ns: u64,
    /// Native SDK processing duration in nanoseconds, or `None` when SDK-side
    /// timing is absent/unavailable (logged explicitly as `unavailable`).
    pub sdk_process_ns: Option<u64>,
    /// CPU time on the original SDK processing thread, when available.
    pub sdk_thread_cpu_ns: Option<u64>,
    pub quantum_ns: u64,
    /// Samples dropped since the previous successful drain, saturating.
    pub dropped: u64,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod edits;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use edits::StoppedEditProgress;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod parameter_change;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod parameters;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use parameter_change::{
    NativeParameterHold, NativeWorkerParameterChange, NativeWorkerParameterProgress,
    ProcessedParameterChange,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use parameters::{MAX_OBSERVED_PARAMETERS, NativeParameterValue, NativeParameterValues};
mod storage;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use capture::{
    NativeWorkerCapture, NativeWorkerCaptureProgress, NativeWorkerGuardedCaptureProgress,
    NativeWorkerParameterApplication, NativeWorkerSequencedCaptureProgress,
    NativeWorkerStateAfterGuardedWrite, NativeWorkerStateAfterParameter,
};
/// Non-terminal helper refusal carried by [`NativeWorkerCaptureProgress::Refused`].
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use hex_plugin_host::protocol::StateCaptureRefusal;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use storage::{NativeWorkerResourceBound, NativeWorkerStorage};

mod signal;
use signal::*;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod clap;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use clap::{ClapEditorStatus, ClapWorker};
mod state;
pub(crate) use state::Reaper;
use state::*;
mod transport;
pub(crate) use transport::spawn;
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use transport::*;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod start;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use start::NativeWorkerStartFailure;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod native;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use native::{NativeWorker, NativeWorkerRetirement};

#[cfg(test)]
mod tests;

crate::include_vst3_sdk_tests! {
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    #[path = "../tests/native_vst3_sdk/plugin_worker_native.rs"]
    pub(crate) mod native_tests;
}
