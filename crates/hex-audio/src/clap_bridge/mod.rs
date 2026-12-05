//! Bounded non-blocking CLAP realtime audio bridge and off-callback retirement (`M29 #2533`).
//!
//! # Purpose
//! Own the realtime audio-callback half, bounded preallocated slot rings, truthful
//! 1-quantum buffering latency policy, transport discontinuity fencing, linear de-click
//! crossfading, finite tail drain enforcement (`ClapDrainLedger`), joining off-callback
//! worker thread, and prepared live replacement with explicit off-callback reclamation.
//!
//! # Real-Time & Ownership Contract
//! - Zero heap allocations, zero deallocations, zero locks, zero blocking IPC waits, and
//!   zero `Box<ClapBridgeSlot>` or endpoint drops on the audio callback thread.
//! - Fixed buffering latency is always reported truthfully as
//!   `processing_latency_frames + max_block_frames` (one quantum bridge latency).
//! - Every slot carries monotonic `generation`, `sequence`, and `sample_position`.
//!   Responses from superseded generations are fenced and routed to `retire_to_control`
//!   (or recycled without dropping if control has not pumped yet and no free slot remains).
//! - Transport discontinuities (`Stop`, `Pause`, `Seek`, `LoopWrap`, `SampleRateChanged`)
//!   advance `generation`, latch even when `to_worker` is full so `Stop`/`Seek` are never
//!   silently lost, engage a bounded linear de-click fade, and reset `ClapDrainLedger`.
//! - Faults (`Timeout`, `Crashed`, non-finite PCM, malformed events, clock/sequence
//!   mismatch, illegal drain re-trigger) fail closed to de-clicked silence and increment
//!   bounded atomic diagnostic counters.
//! - Final slot/endpoint reclamation and worker thread joining occur strictly on the
//!   control thread after callback quiescence (`retire_for_control` -> `join_and_reclaim`).
//!
//! # Does not own
//! Does not load native CLAP binaries, perform unsafe FFI, edit projects, or own GPUI.
//! Native CLAP helper execution remains behind the off-callback worker processor closure.

mod callback;
mod control;
mod endpoint;
#[cfg(test)]
mod tests;
mod types;
mod worker;

pub use callback::{ClapBridgeCallback, ClapBridgeRetiredCallback};
pub use control::{ClapBridgeControl, ClapBridgeRetirement};
pub use endpoint::ClapBridgeWorkerEndpoint;
pub use types::{
    CLAP_BRIDGE_DECLICK_FRAMES, CLAP_BRIDGE_MAX_PENDING_RETIREMENTS, CLAP_BRIDGE_MAX_SAMPLE_RATE,
    CLAP_BRIDGE_MAX_SLOT_CAPACITY, CLAP_BRIDGE_MIN_SAMPLE_RATE, CLAP_BRIDGE_MIN_SLOT_CAPACITY,
    ClapBlockBuffers, ClapBlockOutcome, ClapBridgeConfig, ClapBridgeDiagnosticsSnapshot,
    ClapBridgeError, ClapBridgeInputEvents, ClapBridgeOutputEvents, ClapBridgeRequest,
    ClapBridgeResponse, ClapBridgeSlot, ClapLatencyReport, ClapReplacementError,
    ClapResponseStatus, ClapRetirementReport, ClapWorkerResult, TransportEvent,
};
pub use worker::ClapBridgeWorker;

use endpoint::ActiveEndpoint;
use rtrb::RingBuffer;
use std::sync::{Arc, atomic::AtomicUsize};

/// Preallocated bounded CLAP realtime bridge halves before worker spawn or split.
pub struct ClapBridgePair {
    pub control: ClapBridgeControl,
    pub callback: ClapBridgeCallback,
    pub worker_endpoint: ClapBridgeWorkerEndpoint,
}

impl ClapBridgePair {
    /// Construct a preallocated `(control, callback, worker_endpoint)` bundle without
    /// spawning a thread (useful for custom worker hosting or deterministic unit tests).
    pub fn new(config: ClapBridgeConfig) -> Result<Self, ClapBridgeError> {
        Self::new_with_drop_counter(config, None)
    }

    /// Construct a preallocated bridge bundle with an optional slot drop counter for
    /// verifying zero callback drops and 100% control-side reclamation.
    pub fn new_with_drop_counter(
        config: ClapBridgeConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
    ) -> Result<Self, ClapBridgeError> {
        let latency = config.validate()?;
        let initial_generation = 1;
        let (callback_endpoint, worker_endpoint, control_endpoint) =
            ActiveEndpoint::new(config, latency, initial_generation, drop_counter);

        let (replacement_out, replacement_in) = RingBuffer::new(2);
        let (retired_out, retired_in) = RingBuffer::new(CLAP_BRIDGE_MAX_PENDING_RETIREMENTS);

        let callback = ClapBridgeCallback {
            active: callback_endpoint,
            replacement_in,
            retired_out,
            deferred_retired: None,
            last_out: [0.0, 0.0],
            declick_from: [0.0, 0.0],
            declick_remaining: 0,
            fade_in_on_next_valid: false,
        };

        let control = ClapBridgeControl {
            next_generation: initial_generation,
            active_control: control_endpoint,
            active_worker: None,
            prepared: None,
            replacement_out,
            retired_in,
            retiring: Vec::new(),
        };

        Ok(Self {
            control,
            callback,
            worker_endpoint,
        })
    }

    /// Deconstruct into `(control, callback, worker_endpoint)`.
    pub fn split(
        self,
    ) -> (
        ClapBridgeControl,
        ClapBridgeCallback,
        ClapBridgeWorkerEndpoint,
    ) {
        (self.control, self.callback, self.worker_endpoint)
    }

    /// Construct a preallocated bridge pair and spawn its joining off-callback worker.
    pub fn spawn<F>(
        config: ClapBridgeConfig,
        processor: F,
    ) -> Result<(ClapBridgeControl, ClapBridgeCallback), ClapBridgeError>
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        Self::spawn_with_drop_counter(config, None, processor)
    }

    /// Variant of [`Self::spawn`] attaching an optional slot drop counter.
    pub fn spawn_with_drop_counter<F>(
        config: ClapBridgeConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
        processor: F,
    ) -> Result<(ClapBridgeControl, ClapBridgeCallback), ClapBridgeError>
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        let (mut control, callback, worker_endpoint) =
            Self::new_with_drop_counter(config, drop_counter)?.split();
        let worker = ClapBridgeWorker::spawn(worker_endpoint, processor)?;
        control.attach_worker(worker);
        Ok((control, callback))
    }
}
