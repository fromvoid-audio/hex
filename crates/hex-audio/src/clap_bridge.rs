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

use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE, is_supported_device_sample_rate,
};
use hex_plugin_host::clap::{
    CLAP_MAX_BLOCK_FRAMES, CLAP_MAX_INPUT_EVENTS, CLAP_MAX_LATENCY_FRAMES, CLAP_MAX_NOTE_PORTS,
    CLAP_MAX_OUTPUT_EVENTS, CLAP_MAX_TAIL_FRAMES, ClapDrainLedger, ClapInputEvent,
    ClapLatencyMetadata, ClapOutputEvent, ClapSessionError,
};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::fmt;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

/// Minimum admitted sample rate for the CLAP realtime bridge (Hz).
pub const CLAP_BRIDGE_MIN_SAMPLE_RATE: u32 = MIN_DEVICE_SAMPLE_RATE;
/// Maximum admitted sample rate for the CLAP realtime bridge (Hz).
pub const CLAP_BRIDGE_MAX_SAMPLE_RATE: u32 = MAX_DEVICE_SAMPLE_RATE;
/// Minimum preallocated slot ring capacity.
pub const CLAP_BRIDGE_MIN_SLOT_CAPACITY: usize = 2;
/// Maximum preallocated slot ring capacity.
pub const CLAP_BRIDGE_MAX_SLOT_CAPACITY: usize = 16;
/// Bounded linear de-click crossfade length across discontinuities, faults, and live swaps.
pub const CLAP_BRIDGE_DECLICK_FRAMES: usize = 32;
/// Maximum number of swapped-out generations awaiting control reclamation concurrently.
pub const CLAP_BRIDGE_MAX_PENDING_RETIREMENTS: usize = 4;

const SENTINEL_INPUT_EVENT: ClapInputEvent = ClapInputEvent::ParamValue {
    sample_offset: 0,
    param_id: 0,
    value: 0.0,
};

const SENTINEL_OUTPUT_EVENT: ClapOutputEvent = ClapOutputEvent::ParamAck {
    sample_offset: 0,
    param_id: 0,
    value: 0.0,
};

/// Typed configuration, lifecycle, and replacement errors for the CLAP realtime bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapBridgeError {
    InvalidSampleRate(u32),
    InvalidBlockFrames(usize),
    LatencyExceedsLimit { requested: u32, max: u32 },
    TailExceedsLimit { requested: u32, max: u32 },
    InvalidSlotCapacity(usize),
    EventCapacityExceeded,
    WorkerSpawnFailed,
    ReplacementAlreadyPrepared,
    NoReplacementPrepared,
    RetirementCapacityReached,
    GenerationExhausted,
}

impl fmt::Display for ClapBridgeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidSampleRate(rate) => {
                write!(
                    out,
                    "invalid clap bridge sample rate {rate} hz (expected {CLAP_BRIDGE_MIN_SAMPLE_RATE}..={CLAP_BRIDGE_MAX_SAMPLE_RATE})"
                )
            }
            Self::InvalidBlockFrames(frames) => {
                write!(
                    out,
                    "invalid clap bridge max block frames {frames} (expected 1..={CLAP_MAX_BLOCK_FRAMES})"
                )
            }
            Self::LatencyExceedsLimit { requested, max } => {
                write!(
                    out,
                    "clap bridge latency {requested} frames exceeds limit {max}"
                )
            }
            Self::TailExceedsLimit { requested, max } => {
                write!(
                    out,
                    "clap bridge tail {requested} frames exceeds limit {max}"
                )
            }
            Self::InvalidSlotCapacity(capacity) => {
                write!(
                    out,
                    "invalid clap bridge slot capacity {capacity} (expected {CLAP_BRIDGE_MIN_SLOT_CAPACITY}..={CLAP_BRIDGE_MAX_SLOT_CAPACITY})"
                )
            }
            Self::EventCapacityExceeded => write!(out, "clap bridge event capacity exceeded"),
            Self::WorkerSpawnFailed => write!(out, "failed to spawn clap bridge worker thread"),
            Self::ReplacementAlreadyPrepared => {
                write!(out, "clap bridge replacement is already prepared")
            }
            Self::NoReplacementPrepared => write!(out, "no clap bridge replacement is prepared"),
            Self::RetirementCapacityReached => {
                write!(
                    out,
                    "clap bridge pending retirement capacity reached; reclaim before committing"
                )
            }
            Self::GenerationExhausted => write!(out, "clap bridge generation counter exhausted"),
        }
    }
}

impl std::error::Error for ClapBridgeError {}

/// Failure returned by [`ClapBridgeControl::prepare_replacement`] distinguishing bridge
/// validation/lifecycle failures from caller-supplied processor preparation failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClapReplacementError<E> {
    Bridge(ClapBridgeError),
    Prepare(E),
}

impl<E: fmt::Display> fmt::Display for ClapReplacementError<E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bridge(error) => write!(out, "{error}"),
            Self::Prepare(error) => write!(out, "clap replacement preparation failed: {error}"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for ClapReplacementError<E> {}

/// Validated scheduling, buffering, latency, tail, and ring-capacity configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapBridgeConfig {
    pub sample_rate: u32,
    pub max_block_frames: usize,
    pub processing_latency_frames: u32,
    pub tail_frames: u32,
    pub slot_capacity: usize,
}

impl ClapBridgeConfig {
    /// Validate every numeric bound and compute the truthful fixed latency report.
    pub fn validate(&self) -> Result<ClapLatencyReport, ClapBridgeError> {
        if !is_supported_device_sample_rate(self.sample_rate) {
            return Err(ClapBridgeError::InvalidSampleRate(self.sample_rate));
        }
        if self.max_block_frames == 0 || self.max_block_frames > CLAP_MAX_BLOCK_FRAMES {
            return Err(ClapBridgeError::InvalidBlockFrames(self.max_block_frames));
        }
        if self.processing_latency_frames > CLAP_MAX_LATENCY_FRAMES {
            return Err(ClapBridgeError::LatencyExceedsLimit {
                requested: self.processing_latency_frames,
                max: CLAP_MAX_LATENCY_FRAMES,
            });
        }
        if self.tail_frames > CLAP_MAX_TAIL_FRAMES {
            return Err(ClapBridgeError::TailExceedsLimit {
                requested: self.tail_frames,
                max: CLAP_MAX_TAIL_FRAMES,
            });
        }
        if !(CLAP_BRIDGE_MIN_SLOT_CAPACITY..=CLAP_BRIDGE_MAX_SLOT_CAPACITY)
            .contains(&self.slot_capacity)
        {
            return Err(ClapBridgeError::InvalidSlotCapacity(self.slot_capacity));
        }

        let one_quantum_bridge_frames = u32::try_from(self.max_block_frames)
            .map_err(|_| ClapBridgeError::InvalidBlockFrames(self.max_block_frames))?;
        let buffered_latency_frames = self
            .processing_latency_frames
            .checked_add(one_quantum_bridge_frames)
            .ok_or(ClapBridgeError::LatencyExceedsLimit {
                requested: self.processing_latency_frames,
                max: CLAP_MAX_LATENCY_FRAMES,
            })?;

        Ok(ClapLatencyReport {
            processing_latency_frames: self.processing_latency_frames,
            one_quantum_bridge_frames,
            buffered_latency_frames,
            tail_frames: self.tail_frames,
        })
    }
}

/// Truthful fixed buffering latency accounting for the non-blocking 1-quantum CLAP bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapLatencyReport {
    /// Plugin-declared internal processing latency in frames.
    pub processing_latency_frames: u32,
    /// Fixed 1-quantum bridge buffering latency (`max_block_frames`); never zero.
    pub one_quantum_bridge_frames: u32,
    /// Total fixed latency (`processing_latency_frames + one_quantum_bridge_frames`).
    pub buffered_latency_frames: u32,
    /// Bounded finite tail budget enforced by [`ClapDrainLedger`].
    pub tail_frames: u32,
}

impl ClapLatencyReport {
    /// Convert to [`hex_plugin_host::clap::ClapLatencyMetadata`] with explicit bridge buffering.
    pub const fn to_latency_metadata(&self) -> ClapLatencyMetadata {
        ClapLatencyMetadata {
            plugin_processing_samples: self.processing_latency_frames,
            bridge_buffering_samples: Some(self.one_quantum_bridge_frames),
            hardware_latency_samples: None,
            max_tail_frames: self.tail_frames,
        }
    }
}

/// Transport continuity or discontinuity signal delivered with each callback quantum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransportEvent {
    #[default]
    Continue,
    Stop,
    Pause,
    Seek {
        target_sample: u64,
    },
    LoopWrap {
        target_sample: u64,
    },
    SampleRateChanged {
        new_rate: u32,
    },
}

impl TransportEvent {
    /// Returns `true` for every event that fences in-flight prior-generation audio.
    pub const fn is_discontinuity(&self) -> bool {
        !matches!(self, Self::Continue)
    }
}

/// Status stamped on a worker response or reported in a callback block outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClapResponseStatus {
    #[default]
    Ok,
    TailDrain,
    Underrun,
    Timeout,
    Crashed,
    StaleGeneration,
}

/// Outcome returned by the off-callback worker processor closure for one slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapWorkerResult {
    Ok,
    TailDrain,
    Timeout,
    Crashed,
}

/// Fixed-capacity preallocated input event array (zero heap growth on callback).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClapBridgeInputEvents {
    events: [ClapInputEvent; CLAP_MAX_INPUT_EVENTS],
    len: usize,
}

impl Default for ClapBridgeInputEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl ClapBridgeInputEvents {
    pub const fn new() -> Self {
        Self {
            events: [SENTINEL_INPUT_EVENT; CLAP_MAX_INPUT_EVENTS],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, event: ClapInputEvent) -> Result<(), ClapBridgeError> {
        if self.len >= CLAP_MAX_INPUT_EVENTS {
            return Err(ClapBridgeError::EventCapacityExceeded);
        }
        self.events[self.len] = event;
        self.len += 1;
        Ok(())
    }

    pub fn copy_from_slice(&mut self, slice: &[ClapInputEvent]) -> Result<(), ClapBridgeError> {
        if slice.len() > CLAP_MAX_INPUT_EVENTS {
            return Err(ClapBridgeError::EventCapacityExceeded);
        }
        self.events[..slice.len()].copy_from_slice(slice);
        self.len = slice.len();
        Ok(())
    }

    pub fn as_slice(&self) -> &[ClapInputEvent] {
        &self.events[..self.len]
    }
}

/// Fixed-capacity preallocated output event array (zero heap growth on callback).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClapBridgeOutputEvents {
    events: [ClapOutputEvent; CLAP_MAX_OUTPUT_EVENTS],
    len: usize,
}

impl Default for ClapBridgeOutputEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl ClapBridgeOutputEvents {
    pub const fn new() -> Self {
        Self {
            events: [SENTINEL_OUTPUT_EVENT; CLAP_MAX_OUTPUT_EVENTS],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, event: ClapOutputEvent) -> Result<(), ClapBridgeError> {
        if self.len >= CLAP_MAX_OUTPUT_EVENTS {
            return Err(ClapBridgeError::EventCapacityExceeded);
        }
        self.events[self.len] = event;
        self.len += 1;
        Ok(())
    }

    pub fn copy_from(&mut self, other: &Self) {
        let len = other.len.min(CLAP_MAX_OUTPUT_EVENTS);
        self.events[..len].copy_from_slice(&other.events[..len]);
        self.len = len;
    }

    pub fn as_slice(&self) -> &[ClapOutputEvent] {
        &self.events[..self.len]
    }
}

/// Owned fixed-size request payload inside one preallocated [`ClapBridgeSlot`].
#[derive(Clone, Debug)]
pub struct ClapBridgeRequest {
    pub generation: u64,
    pub sequence: u64,
    pub sample_position: u64,
    pub frame_count: usize,
    pub sample_rate: u32,
    pub transport_event: TransportEvent,
    pub drain: bool,
    pub left: [f32; CLAP_MAX_BLOCK_FRAMES],
    pub right: [f32; CLAP_MAX_BLOCK_FRAMES],
    pub events: ClapBridgeInputEvents,
}

impl ClapBridgeRequest {
    fn new() -> Self {
        Self {
            generation: 0,
            sequence: 0,
            sample_position: 0,
            frame_count: 0,
            sample_rate: 0,
            transport_event: TransportEvent::Continue,
            drain: false,
            left: [0.0; CLAP_MAX_BLOCK_FRAMES],
            right: [0.0; CLAP_MAX_BLOCK_FRAMES],
            events: ClapBridgeInputEvents::new(),
        }
    }

    pub fn left_slice(&self) -> &[f32] {
        &self.left[..self.frame_count.min(CLAP_MAX_BLOCK_FRAMES)]
    }

    pub fn right_slice(&self) -> &[f32] {
        &self.right[..self.frame_count.min(CLAP_MAX_BLOCK_FRAMES)]
    }
}

/// Owned fixed-size response payload inside one preallocated [`ClapBridgeSlot`].
#[derive(Clone, Debug)]
pub struct ClapBridgeResponse {
    pub generation: u64,
    pub sequence: u64,
    pub sample_position: u64,
    pub frame_count: usize,
    pub status: ClapResponseStatus,
    pub left: [f32; CLAP_MAX_BLOCK_FRAMES],
    pub right: [f32; CLAP_MAX_BLOCK_FRAMES],
    pub events: ClapBridgeOutputEvents,
}

impl ClapBridgeResponse {
    fn new() -> Self {
        Self {
            generation: 0,
            sequence: 0,
            sample_position: 0,
            frame_count: 0,
            status: ClapResponseStatus::Ok,
            left: [0.0; CLAP_MAX_BLOCK_FRAMES],
            right: [0.0; CLAP_MAX_BLOCK_FRAMES],
            events: ClapBridgeOutputEvents::new(),
        }
    }

    fn clear_header(&mut self) {
        self.generation = 0;
        self.sequence = 0;
        self.sample_position = 0;
        self.frame_count = 0;
        self.status = ClapResponseStatus::Ok;
        self.events.clear();
    }

    pub fn left_slice(&self) -> &[f32] {
        &self.left[..self.frame_count.min(CLAP_MAX_BLOCK_FRAMES)]
    }

    pub fn right_slice(&self) -> &[f32] {
        &self.right[..self.frame_count.min(CLAP_MAX_BLOCK_FRAMES)]
    }

    pub fn left_mut(&mut self) -> &mut [f32] {
        let frames = self.frame_count.min(CLAP_MAX_BLOCK_FRAMES);
        &mut self.left[..frames]
    }

    pub fn right_mut(&mut self) -> &mut [f32] {
        let frames = self.frame_count.min(CLAP_MAX_BLOCK_FRAMES);
        &mut self.right[..frames]
    }
}

/// Preallocated request/response carrier moved across bounded `rtrb` SPSC rings.
///
/// Allocated once on control and dropped strictly on control after callback quiescence
/// and worker join; never allocated or dropped on the audio callback thread.
pub struct ClapBridgeSlot {
    pub request: ClapBridgeRequest,
    pub response: ClapBridgeResponse,
    drop_counter: Option<Arc<AtomicUsize>>,
}

impl ClapBridgeSlot {
    fn new(drop_counter: Option<Arc<AtomicUsize>>) -> Box<Self> {
        Box::new(Self {
            request: ClapBridgeRequest::new(),
            response: ClapBridgeResponse::new(),
            drop_counter,
        })
    }
}

impl Drop for ClapBridgeSlot {
    fn drop(&mut self) {
        if let Some(counter) = &self.drop_counter {
            counter.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Borrowed stereo PCM and bounded event buffers for one callback block.
pub struct ClapBlockBuffers<'a> {
    pub in_left: &'a [f32],
    pub in_right: &'a [f32],
    pub in_events: &'a [ClapInputEvent],
    pub out_left: &'a mut [f32],
    pub out_right: &'a mut [f32],
    pub out_events: &'a mut ClapBridgeOutputEvents,
}

/// Observable per-block result returned by [`ClapBridgeCallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapBlockOutcome {
    pub generation: u64,
    pub sequence: u64,
    pub sample_position: u64,
    pub frame_count: usize,
    pub status: ClapResponseStatus,
    pub declick_active: bool,
    pub faulted: bool,
    pub drain_remaining_frames: u32,
    pub stale_discarded_in_block: usize,
    pub output_event_count: usize,
}

/// Lock-free atomic diagnostic snapshot readable from control without blocking callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClapBridgeDiagnosticsSnapshot {
    pub active_generation: u64,
    pub blocks_submitted: u64,
    pub blocks_completed: u64,
    pub worker_processed: u64,
    pub underruns: u64,
    pub stale_dropped: u64,
    pub faults: u64,
}

/// Reclamation receipt produced strictly on control after worker join and slot drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapRetirementReport {
    pub generation: u64,
    pub reclaimed_slots: usize,
    pub worker_joined: bool,
}

const WORKER_SPIN_ITERS: u32 = 16;
const WORKER_ACTIVE_WINDOW: Duration = Duration::from_millis(250);
const WORKER_ACTIVE_POLL: Duration = Duration::from_micros(250);
const WORKER_IDLE_BACKOFF_SCHEDULE: &[Duration] = &[
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
];

/// Stack-only adaptive park-timeout backoff for the off-callback CLAP worker.
///
/// Keeps sub-millisecond polling during active streaming (`< active_window`), then
/// escalates monotonically along `idle_schedule` when quiet instead of burning 500 Hz
/// idle wakeups. Control-side shutdown unparks immediately.
struct WorkerIdleBackoff {
    active_window: Duration,
    active_poll: Duration,
    idle_schedule: &'static [Duration],
    last_activity: Instant,
    idle_step: usize,
}

impl WorkerIdleBackoff {
    fn new(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
    ) -> Self {
        Self::new_at(active_window, active_poll, idle_schedule, Instant::now())
    }

    fn new_at(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
        now: Instant,
    ) -> Self {
        Self {
            active_window,
            active_poll,
            idle_schedule,
            last_activity: now,
            idle_step: 0,
        }
    }

    fn record_activity(&mut self) {
        self.record_activity_at(Instant::now());
    }

    fn record_activity_at(&mut self, now: Instant) {
        self.last_activity = now;
        self.idle_step = 0;
    }

    fn next_wait(&mut self) -> Duration {
        self.next_wait_at(Instant::now())
    }

    fn next_wait_at(&mut self, now: Instant) -> Duration {
        if now.saturating_duration_since(self.last_activity) < self.active_window
            || self.idle_schedule.is_empty()
        {
            self.idle_step = 0;
            return self.active_poll;
        }
        let idx = self.idle_step.min(self.idle_schedule.len() - 1);
        self.idle_step = (self.idle_step + 1).min(self.idle_schedule.len() - 1);
        self.idle_schedule[idx]
    }
}

struct ClapBridgeShared {
    active_generation: AtomicU64,
    shutdown_requested: AtomicBool,
    signal_epoch: AtomicU64,
    worker_parked: AtomicBool,
    blocks_submitted: AtomicU64,
    blocks_completed: AtomicU64,
    worker_processed: AtomicU64,
    underruns: AtomicU64,
    stale_dropped: AtomicU64,
    faults: AtomicU64,
    worker_thread: OnceLock<Thread>,
}

impl ClapBridgeShared {
    fn new(generation: u64) -> Self {
        Self {
            active_generation: AtomicU64::new(generation),
            shutdown_requested: AtomicBool::new(false),
            signal_epoch: AtomicU64::new(0),
            worker_parked: AtomicBool::new(false),
            blocks_submitted: AtomicU64::new(0),
            blocks_completed: AtomicU64::new(0),
            worker_processed: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            stale_dropped: AtomicU64::new(0),
            faults: AtomicU64::new(0),
            worker_thread: OnceLock::new(),
        }
    }

    fn snapshot(&self) -> ClapBridgeDiagnosticsSnapshot {
        ClapBridgeDiagnosticsSnapshot {
            active_generation: self.active_generation.load(Ordering::Acquire),
            blocks_submitted: self.blocks_submitted.load(Ordering::Relaxed),
            blocks_completed: self.blocks_completed.load(Ordering::Relaxed),
            worker_processed: self.worker_processed.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            stale_dropped: self.stale_dropped.load(Ordering::Relaxed),
            faults: self.faults.load(Ordering::Relaxed),
        }
    }

    /// Wait-free, syscall-free signal called strictly from the audio callback thread
    /// after pushing a block or discontinuity marker into `to_worker`.
    #[inline]
    fn signal_work_on_callback(&self) {
        self.signal_epoch.fetch_add(1, Ordering::Release);
    }

    /// Control-side wake used exclusively during shutdown/Drop so a parked worker
    /// exits immediately. Never call from an audio callback thread.
    fn unpark_for_shutdown_on_control(&self) {
        self.worker_parked.store(false, Ordering::SeqCst);
        if let Some(thread) = self.worker_thread.get() {
            thread.unpark();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SubmittedBlockMeta {
    sequence: u64,
    sample_position: u64,
    frame_count: usize,
}

struct SubmittedRing {
    entries: [SubmittedBlockMeta; CLAP_BRIDGE_MAX_SLOT_CAPACITY],
    head: usize,
    len: usize,
    capacity: usize,
}

impl SubmittedRing {
    fn new(capacity: usize) -> Self {
        Self {
            entries: [SubmittedBlockMeta::default(); CLAP_BRIDGE_MAX_SLOT_CAPACITY],
            head: 0,
            len: 0,
            capacity: capacity.min(CLAP_BRIDGE_MAX_SLOT_CAPACITY),
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn push(&mut self, meta: SubmittedBlockMeta) -> bool {
        if self.len >= self.capacity {
            return false;
        }
        let idx = (self.head + self.len) % self.capacity;
        self.entries[idx] = meta;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<SubmittedBlockMeta> {
        if self.len == 0 {
            return None;
        }
        let entry = self.entries[self.head];
        self.head = (self.head + 1) % self.capacity;
        self.len -= 1;
        Some(entry)
    }
}

struct ActiveEndpoint {
    config: ClapBridgeConfig,
    latency: ClapLatencyReport,
    generation: u64,
    initial_generation: u64,
    next_sequence: u64,
    sample_position: u64,
    current_sample_rate: u32,
    primed_for_gen: bool,
    stopped: bool,
    paused: bool,
    draining_tail: bool,
    faulted: bool,
    last_fault_status: ClapResponseStatus,
    pending_discontinuity: Option<TransportEvent>,
    drain_ledger: ClapDrainLedger,
    submitted: SubmittedRing,
    free_slots: [Option<Box<ClapBridgeSlot>>; CLAP_BRIDGE_MAX_SLOT_CAPACITY],
    free_len: usize,
    slot_capacity: usize,
    to_worker: Producer<Box<ClapBridgeSlot>>,
    from_worker: Consumer<Box<ClapBridgeSlot>>,
    retire_to_control: Producer<Box<ClapBridgeSlot>>,
    recycle_from_control: Consumer<Box<ClapBridgeSlot>>,
    shared: Arc<ClapBridgeShared>,
}

impl ActiveEndpoint {
    fn new(
        config: ClapBridgeConfig,
        latency: ClapLatencyReport,
        generation: u64,
        drop_counter: Option<Arc<AtomicUsize>>,
    ) -> (Box<Self>, ClapBridgeWorkerEndpoint, ActiveEndpointControl) {
        let cap = config.slot_capacity;
        let (to_worker, worker_rx) = RingBuffer::new(cap);
        let (worker_tx, from_worker) = RingBuffer::new(cap);
        let (retire_to_control, retire_from_callback) = RingBuffer::new(cap);
        let (recycle_to_callback, recycle_from_control) = RingBuffer::new(cap);
        let shared = Arc::new(ClapBridgeShared::new(generation));

        let mut free_slots: [Option<Box<ClapBridgeSlot>>; CLAP_BRIDGE_MAX_SLOT_CAPACITY] =
            std::array::from_fn(|_| None);
        for slot in free_slots.iter_mut().take(cap) {
            *slot = Some(ClapBridgeSlot::new(drop_counter.clone()));
        }

        let callback_endpoint = Box::new(Self {
            config,
            latency,
            generation,
            initial_generation: generation,
            next_sequence: 1,
            sample_position: 0,
            current_sample_rate: config.sample_rate,
            primed_for_gen: false,
            stopped: false,
            paused: false,
            draining_tail: false,
            faulted: false,
            last_fault_status: ClapResponseStatus::Ok,
            pending_discontinuity: None,
            drain_ledger: ClapDrainLedger::new(config.tail_frames),
            submitted: SubmittedRing::new(cap),
            free_slots,
            free_len: cap,
            slot_capacity: cap,
            to_worker,
            from_worker,
            retire_to_control,
            recycle_from_control,
            shared: Arc::clone(&shared),
        });

        let worker_endpoint = ClapBridgeWorkerEndpoint {
            generation,
            from_callback: worker_rx,
            to_callback: worker_tx,
            shared: Arc::clone(&shared),
        };

        let control_endpoint = ActiveEndpointControl {
            config,
            latency,
            initial_generation: generation,
            retire_from_callback,
            recycle_to_callback,
            shared,
        };

        (callback_endpoint, worker_endpoint, control_endpoint)
    }

    fn pop_free_slot(&mut self) -> Option<Box<ClapBridgeSlot>> {
        if self.free_len == 0 {
            return None;
        }
        self.free_len -= 1;
        self.free_slots[self.free_len].take()
    }

    fn push_free_slot(&mut self, slot: Box<ClapBridgeSlot>) {
        if self.free_len < self.slot_capacity {
            self.free_slots[self.free_len] = Some(slot);
            self.free_len += 1;
        } else {
            // Unreachable under the conservation invariant; fall back to retire ring
            // so a slot never drops on the audio callback thread.
            let _ = self.retire_to_control.push(slot);
        }
    }

    /// Route a stale-generation slot to `retire_to_control` when safe, or recycle it
    /// locally if control has not pumped yet and no other free slot remains.
    /// Never drops a slot on the audio callback thread.
    fn route_stale_slot(&mut self, slot: Box<ClapBridgeSlot>) {
        if self.free_len > 0 && !self.retire_to_control.is_full() {
            if let Err(PushError::Full(slot)) = self.retire_to_control.push(slot) {
                self.push_free_slot(slot);
            }
        } else {
            self.push_free_slot(slot);
        }
    }

    fn reclaim_recycled_slots(&mut self) {
        for _ in 0..self.slot_capacity {
            if self.free_len >= self.slot_capacity {
                break;
            }
            match self.recycle_from_control.pop() {
                Ok(slot) => self.push_free_slot(slot),
                Err(_) => break,
            }
        }
    }

    fn record_fault(&mut self, status: ClapResponseStatus) {
        self.faulted = true;
        self.last_fault_status = status;
        self.shared.faults.fetch_add(1, Ordering::Relaxed);
    }

    fn advance_generation_for_discontinuity(&mut self, event: TransportEvent) {
        match self.generation.checked_add(1) {
            Some(next) => {
                self.generation = next;
                self.shared.active_generation.store(next, Ordering::Release);
            }
            None => {
                self.record_fault(ClapResponseStatus::Crashed);
            }
        }
        self.drain_ledger.reset();
        self.draining_tail = false;
        self.submitted.clear();
        self.primed_for_gen = false;
        self.pending_discontinuity = Some(event);
    }

    fn drain_stale_only(&mut self) -> usize {
        let mut stale = 0;
        for _ in 0..self.slot_capacity {
            let Ok(slot) = self.from_worker.pop() else {
                break;
            };
            if slot.response.generation != self.generation {
                stale += 1;
                self.shared.stale_dropped.fetch_add(1, Ordering::Relaxed);
                self.route_stale_slot(slot);
            } else {
                self.push_free_slot(slot);
            }
        }
        stale
    }

    fn try_send_discontinuity_marker(&mut self) {
        let Some(event) = self.pending_discontinuity else {
            return;
        };
        if self.to_worker.is_full() {
            return;
        }
        let Some(mut slot) = self.pop_free_slot() else {
            return;
        };
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        slot.request.generation = self.generation;
        slot.request.sequence = sequence;
        slot.request.sample_position = self.sample_position;
        slot.request.frame_count = 0;
        slot.request.sample_rate = self.current_sample_rate;
        slot.request.transport_event = event;
        slot.request.drain = false;
        slot.request.events.clear();
        slot.response.clear_header();

        match self.to_worker.push(slot) {
            Ok(()) => {
                self.pending_discontinuity = None;
                self.shared.signal_work_on_callback();
            }
            Err(PushError::Full(slot)) => {
                self.push_free_slot(slot);
            }
        }
    }

    /// Reclaim and drop every slot owned by this endpoint strictly on the control thread.
    fn drain_all_slots_on_control(mut self) -> usize {
        let mut reclaimed = 0;
        for slot in &mut self.free_slots {
            if let Some(boxed) = slot.take() {
                drop(boxed);
                reclaimed += 1;
            }
        }
        self.free_len = 0;
        while let Ok(boxed) = self.from_worker.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        while let Ok(boxed) = self.recycle_from_control.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

struct ActiveEndpointControl {
    config: ClapBridgeConfig,
    latency: ClapLatencyReport,
    initial_generation: u64,
    retire_from_callback: Consumer<Box<ClapBridgeSlot>>,
    recycle_to_callback: Producer<Box<ClapBridgeSlot>>,
    shared: Arc<ClapBridgeShared>,
}

impl ActiveEndpointControl {
    fn drain_retired_slots_on_control(&mut self) -> usize {
        let mut reclaimed = 0;
        while let Ok(boxed) = self.retire_from_callback.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

/// Worker-side bounded ring endpoint consumed either by [`ClapBridgeWorker::spawn`]
/// or driven deterministically in unit tests without spawning threads.
pub struct ClapBridgeWorkerEndpoint {
    generation: u64,
    from_callback: Consumer<Box<ClapBridgeSlot>>,
    to_callback: Producer<Box<ClapBridgeSlot>>,
    shared: Arc<ClapBridgeShared>,
}

impl ClapBridgeWorkerEndpoint {
    /// Generation stamped when this endpoint was created.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Non-blocking receive of the next request slot from the callback.
    pub fn try_recv_request(&mut self) -> Option<Box<ClapBridgeSlot>> {
        self.from_callback.pop().ok()
    }

    /// Non-blocking return of a processed slot back to the callback.
    pub fn try_send_response(
        &mut self,
        slot: Box<ClapBridgeSlot>,
    ) -> Result<(), Box<ClapBridgeSlot>> {
        self.to_callback.push(slot).map_err(|PushError::Full(s)| s)
    }

    /// Process one queued request slot synchronously using `processor` (for deterministic tests).
    pub fn step_once<F>(&mut self, mut processor: F) -> bool
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult,
    {
        let Some(mut slot) = self.try_recv_request() else {
            return false;
        };
        execute_slot(&mut slot, &mut processor);
        self.shared.worker_processed.fetch_add(1, Ordering::Relaxed);
        let _ = self.to_callback.push(slot);
        true
    }

    fn drain_all_slots_on_control(mut self) -> usize {
        let mut reclaimed = 0;
        while let Ok(boxed) = self.from_callback.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

fn execute_slot<F>(slot: &mut ClapBridgeSlot, processor: &mut F)
where
    F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult,
{
    let frames = slot.request.frame_count.min(CLAP_MAX_BLOCK_FRAMES);
    slot.response.generation = slot.request.generation;
    slot.response.sequence = slot.request.sequence;
    slot.response.sample_position = slot.request.sample_position;
    slot.response.frame_count = frames;
    slot.response.events.clear();
    slot.response.left[..frames].fill(0.0);
    slot.response.right[..frames].fill(0.0);

    let result = processor(&slot.request, &mut slot.response);
    slot.response.status = match result {
        ClapWorkerResult::Ok => ClapResponseStatus::Ok,
        ClapWorkerResult::TailDrain => ClapResponseStatus::TailDrain,
        ClapWorkerResult::Timeout => ClapResponseStatus::Timeout,
        ClapWorkerResult::Crashed => ClapResponseStatus::Crashed,
    };
    // Re-stamp authoritative routing identity so a processor cannot forge epoch/sequence.
    slot.response.generation = slot.request.generation;
    slot.response.sequence = slot.request.sequence;
    slot.response.sample_position = slot.request.sample_position;
    slot.response.frame_count = frames;
}

struct ClapWorkerJoinOutcome {
    processed_blocks: u64,
    unreturned_slots: Vec<Box<ClapBridgeSlot>>,
    endpoint: ClapBridgeWorkerEndpoint,
}

/// Joining off-callback worker thread owning the CLAP processor closure.
///
/// [`Drop`] unconditionally signals shutdown, unparks, and joins the worker thread so a
/// live worker is never detached and cleanup ownership is never leaked.
pub struct ClapBridgeWorker {
    generation: u64,
    shared: Arc<ClapBridgeShared>,
    join: Option<JoinHandle<ClapWorkerJoinOutcome>>,
}

impl ClapBridgeWorker {
    /// Spawn a joining off-callback worker thread for `endpoint`.
    pub fn spawn<F>(
        endpoint: ClapBridgeWorkerEndpoint,
        mut processor: F,
    ) -> Result<Self, ClapBridgeError>
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        let generation = endpoint.generation;
        let shared = Arc::clone(&endpoint.shared);
        let handle = thread::Builder::new()
            .name(format!("hex-clap-bridge-g{generation}"))
            .spawn(move || {
                let mut endpoint = endpoint;
                let mut processed_blocks: u64 = 0;
                let mut unreturned_slots: Vec<Box<ClapBridgeSlot>> = Vec::new();
                let mut backoff = WorkerIdleBackoff::new(
                    WORKER_ACTIVE_WINDOW,
                    WORKER_ACTIVE_POLL,
                    WORKER_IDLE_BACKOFF_SCHEDULE,
                );
                let mut seen_epoch: u64 = 0;
                let mut idle_spins: u32 = 0;

                loop {
                    if endpoint.shared.shutdown_requested.load(Ordering::SeqCst) {
                        break;
                    }
                    match endpoint.from_callback.pop() {
                        Ok(mut slot) => {
                            idle_spins = 0;
                            seen_epoch = endpoint.shared.signal_epoch.load(Ordering::Acquire);
                            backoff.record_activity();
                            execute_slot(&mut slot, &mut processor);
                            processed_blocks = processed_blocks.saturating_add(1);
                            endpoint
                                .shared
                                .worker_processed
                                .fetch_add(1, Ordering::Relaxed);
                            if let Err(PushError::Full(slot)) = endpoint.to_callback.push(slot) {
                                unreturned_slots.push(slot);
                            }
                        }
                        Err(_) => {
                            if endpoint.shared.shutdown_requested.load(Ordering::SeqCst) {
                                break;
                            }
                            let current_epoch =
                                endpoint.shared.signal_epoch.load(Ordering::Acquire);
                            if current_epoch != seen_epoch {
                                seen_epoch = current_epoch;
                                idle_spins = 0;
                                continue;
                            }
                            if idle_spins < WORKER_SPIN_ITERS {
                                idle_spins += 1;
                                std::hint::spin_loop();
                                continue;
                            }
                            endpoint.shared.worker_parked.store(true, Ordering::SeqCst);
                            if endpoint.shared.shutdown_requested.load(Ordering::SeqCst)
                                || endpoint.shared.signal_epoch.load(Ordering::Acquire)
                                    != seen_epoch
                            {
                                endpoint.shared.worker_parked.store(false, Ordering::SeqCst);
                                continue;
                            }
                            thread::park_timeout(backoff.next_wait());
                            endpoint.shared.worker_parked.store(false, Ordering::SeqCst);
                        }
                    }
                }

                while let Ok(slot) = endpoint.from_callback.pop() {
                    unreturned_slots.push(slot);
                }

                ClapWorkerJoinOutcome {
                    processed_blocks,
                    unreturned_slots,
                    endpoint,
                }
            })
            .map_err(|_| ClapBridgeError::WorkerSpawnFailed)?;

        let _ = shared.worker_thread.set(handle.thread().clone());

        Ok(Self {
            generation,
            shared,
            join: Some(handle),
        })
    }

    /// Generation owned by this worker.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Signal the worker thread to exit cleanly without waiting.
    pub fn request_shutdown(&self) {
        self.shared.shutdown_requested.store(true, Ordering::SeqCst);
        self.shared.unpark_for_shutdown_on_control();
    }

    /// Shut down, join the worker thread, and drop any worker-held slots on control.
    pub fn join_and_reclaim(mut self) -> ClapRetirementReport {
        let (reclaimed_slots, worker_joined) = self.join_inner();
        ClapRetirementReport {
            generation: self.generation,
            reclaimed_slots,
            worker_joined,
        }
    }

    fn join_inner(&mut self) -> (usize, bool) {
        self.request_shutdown();
        let Some(handle) = self.join.take() else {
            return (0, false);
        };
        match handle.join() {
            Ok(outcome) => {
                let _ = outcome.processed_blocks;
                let mut reclaimed = 0;
                for slot in outcome.unreturned_slots {
                    drop(slot);
                    reclaimed += 1;
                }
                reclaimed += outcome.endpoint.drain_all_slots_on_control();
                (reclaimed, true)
            }
            Err(_) => (0, true),
        }
    }
}

impl Drop for ClapBridgeWorker {
    fn drop(&mut self) {
        let _ = self.join_inner();
    }
}

/// Realtime audio-callback half of the CLAP bridge.
///
/// Every method on this type performs zero allocations, zero deallocations, zero locks,
/// zero blocking IPC waits, and zero slot/endpoint drops.
pub struct ClapBridgeCallback {
    active: Box<ActiveEndpoint>,
    replacement_in: Consumer<Box<ActiveEndpoint>>,
    retired_out: Producer<Box<ActiveEndpoint>>,
    deferred_retired: Option<Box<ActiveEndpoint>>,
    last_out: [f32; 2],
    declick_from: [f32; 2],
    declick_remaining: usize,
    fade_in_on_next_valid: bool,
}

/// Quiescent callback half moved back to control for off-callback destruction.
///
/// Constructing this via [`ClapBridgeCallback::retire_for_control`] performs zero
/// allocations and zero drops on the audio callback thread.
pub struct ClapBridgeRetiredCallback {
    callback: ClapBridgeCallback,
}

impl ClapBridgeCallback {
    /// Active generation epoch currently fenced on the callback.
    pub fn active_generation(&self) -> u64 {
        self.active.generation
    }

    /// Truthful fixed buffering latency for the active generation.
    pub fn latency_report(&self) -> ClapLatencyReport {
        self.active.latency
    }

    /// Current callback sample clock position.
    pub fn sample_position(&self) -> u64 {
        self.active.sample_position
    }

    /// Current active sample rate (Hz).
    pub fn sample_rate(&self) -> u32 {
        self.active.current_sample_rate
    }

    /// Remaining finite tail frames in [`ClapDrainLedger`].
    pub fn remaining_tail_frames(&self) -> u32 {
        self.active.drain_ledger.remaining_tail_frames()
    }

    /// Returns `true` if a discontinuity is latched awaiting free queue capacity.
    pub fn has_pending_discontinuity(&self) -> bool {
        self.active.pending_discontinuity.is_some()
    }

    /// Returns `true` if the active generation has latched a fail-closed fault.
    pub fn is_faulted(&self) -> bool {
        self.active.faulted
    }

    /// Move the quiescent callback half into a control-owned retirement carrier without
    /// dropping any slots, rings, or endpoints on the audio callback thread.
    pub fn retire_for_control(self) -> ClapBridgeRetiredCallback {
        ClapBridgeRetiredCallback { callback: self }
    }

    /// Process one audio quantum strictly without allocating, freeing, locking, or blocking.
    pub fn process_block(
        &mut self,
        buffers: ClapBlockBuffers<'_>,
        transport_event: TransportEvent,
    ) -> ClapBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        self.poll_live_replacement();
        self.active.reclaim_recycled_slots();
        buffers.out_events.clear();

        let frames = buffers.in_left.len();
        if frames == 0
            || frames > self.active.config.max_block_frames
            || buffers.in_right.len() != frames
            || buffers.out_left.len() != frames
            || buffers.out_right.len() != frames
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            let safe_len = buffers.out_left.len().min(buffers.out_right.len());
            self.write_silence_with_declick(
                &mut buffers.out_left[..safe_len],
                &mut buffers.out_right[..safe_len],
            );
            buffers.out_left[safe_len..].fill(0.0);
            buffers.out_right[safe_len..].fill(0.0);
            return self.make_outcome(0, ClapResponseStatus::Crashed, 0, 0);
        }

        if buffers
            .in_left
            .iter()
            .chain(buffers.in_right.iter())
            .any(|sample| !sample.is_finite())
            || !validate_input_events(buffers.in_events, frames)
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
        }

        match transport_event {
            TransportEvent::Continue => {
                if self.active.stopped || self.active.paused {
                    self.active.stopped = false;
                    self.active.paused = false;
                    self.active.drain_ledger.reset();
                    self.active.draining_tail = false;
                    self.active.primed_for_gen = false;
                    self.active.submitted.clear();
                } else if self.active.draining_tail
                    && self
                        .active
                        .drain_ledger
                        .record_block(false, frames as u32)
                        .is_err()
                {
                    // Negative re-trigger control: refusing normal audio mid-drain without a
                    // transport discontinuity preserves ClapDrainLedger ordering invariants.
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                    return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
                }
            }
            TransportEvent::Stop => {
                self.active.sample_position = 0;
                self.active.stopped = true;
                self.active.paused = false;
                self.active
                    .advance_generation_for_discontinuity(TransportEvent::Stop);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::Pause => {
                self.active.paused = true;
                self.active
                    .advance_generation_for_discontinuity(TransportEvent::Pause);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::Seek { target_sample } | TransportEvent::LoopWrap { target_sample } => {
                self.active.sample_position = target_sample;
                self.active.stopped = false;
                self.active.paused = false;
                self.active
                    .advance_generation_for_discontinuity(transport_event);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::SampleRateChanged { new_rate } => {
                if !is_supported_device_sample_rate(new_rate) {
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                    return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
                }
                self.active.current_sample_rate = new_rate;
                self.active
                    .advance_generation_for_discontinuity(transport_event);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
        }

        if self.active.faulted {
            let stale = self.active.drain_stale_only();
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, self.active.last_fault_status, stale, 0);
        }

        if self.active.stopped || self.active.paused {
            let stale = self.active.drain_stale_only();
            self.active.try_send_discontinuity_marker();
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, ClapResponseStatus::Ok, stale, 0);
        }

        // Phase 1: Receive any expected worker output for the previous quantum.
        let (status, stale_discarded) = self.receive_expected_output(
            frames,
            buffers.out_left,
            buffers.out_right,
            buffers.out_events,
            false,
        );

        // Phase 2: Submit the current block to the off-callback worker (if still healthy).
        if !self.active.faulted {
            let _ = self.active.drain_ledger.record_block(false, frames as u32);
            self.submit_audio_block(
                frames,
                buffers.in_left,
                buffers.in_right,
                buffers.in_events,
                false,
            );
            self.active.sample_position = self.active.sample_position.saturating_add(frames as u64);
        }

        let output_event_count = buffers.out_events.len();
        self.make_outcome(frames, status, stale_discarded, output_event_count)
    }

    /// Advance explicit finite tail draining governed by [`ClapDrainLedger`].
    ///
    /// Submits zeroed PCM and zero input events with `drain = true` until the bounded tail
    /// budget is exhausted, then fails closed to de-clicked silence.
    pub fn process_tail_drain_block(
        &mut self,
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_events: &mut ClapBridgeOutputEvents,
    ) -> ClapBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        self.poll_live_replacement();
        self.active.reclaim_recycled_slots();
        out_events.clear();

        let frames = out_left.len();
        if frames == 0 || frames > self.active.config.max_block_frames || out_right.len() != frames
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            let safe_len = out_left.len().min(out_right.len());
            self.write_silence_with_declick(&mut out_left[..safe_len], &mut out_right[..safe_len]);
            out_left[safe_len..].fill(0.0);
            out_right[safe_len..].fill(0.0);
            return self.make_outcome(0, ClapResponseStatus::Crashed, 0, 0);
        }

        if self.active.faulted {
            let stale = self.active.drain_stale_only();
            self.write_silence_with_declick(out_left, out_right);
            return self.make_outcome(frames, self.active.last_fault_status, stale, 0);
        }

        let (mut status, stale_discarded) =
            self.receive_expected_output(frames, out_left, out_right, out_events, true);

        if !self.active.faulted {
            match self.active.drain_ledger.record_block(true, frames as u32) {
                Ok(()) => {
                    self.active.draining_tail = true;
                    let silence = [0.0f32; CLAP_MAX_BLOCK_FRAMES];
                    self.submit_audio_block(
                        frames,
                        &silence[..frames],
                        &silence[..frames],
                        &[],
                        true,
                    );
                    self.active.sample_position =
                        self.active.sample_position.saturating_add(frames as u64);
                }
                Err(ClapSessionError::DrainCeilingExceeded) => {
                    self.active.draining_tail = true;
                    if status == ClapResponseStatus::Ok && out_events.is_empty() {
                        status = ClapResponseStatus::TailDrain;
                    }
                }
                Err(_) => {
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(out_left, out_right);
                    return self.make_outcome(
                        frames,
                        ClapResponseStatus::Crashed,
                        stale_discarded,
                        0,
                    );
                }
            }
        }

        let output_event_count = out_events.len();
        self.make_outcome(frames, status, stale_discarded, output_event_count)
    }

    fn poll_live_replacement(&mut self) {
        if let Some(deferred) = self.deferred_retired.take()
            && let Err(PushError::Full(deferred)) = self.retired_out.push(deferred)
        {
            self.deferred_retired = Some(deferred);
            return;
        }
        if self.retired_out.slots() == 0 {
            return;
        }
        if let Ok(next) = self.replacement_in.pop() {
            let old = std::mem::replace(&mut self.active, next);
            if let Err(PushError::Full(old)) = self.retired_out.push(old) {
                self.deferred_retired = Some(old);
            }
            self.engage_declick();
            self.fade_in_on_next_valid = true;
        }
    }

    fn receive_expected_output(
        &mut self,
        frames: usize,
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_events: &mut ClapBridgeOutputEvents,
        draining_call: bool,
    ) -> (ClapResponseStatus, usize) {
        let Some(expected) = self.active.submitted.pop() else {
            let stale = self.active.drain_stale_only();
            if draining_call
                && self.active.draining_tail
                && self.active.drain_ledger.remaining_tail_frames() == 0
            {
                self.write_silence_with_declick(out_left, out_right);
                return (ClapResponseStatus::TailDrain, stale);
            }
            if self.active.primed_for_gen && !draining_call {
                self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(out_left, out_right);
                return (ClapResponseStatus::Underrun, stale);
            }
            // Truthful 1-quantum prime latency on the first block of a generation.
            self.write_silence_with_declick(out_left, out_right);
            return (ClapResponseStatus::Ok, stale);
        };

        let mut stale_discarded = 0usize;
        let mut matched_status: Option<ClapResponseStatus> = None;

        for _ in 0..self.active.slot_capacity {
            let Ok(slot) = self.active.from_worker.pop() else {
                break;
            };
            if slot.response.generation != self.active.generation {
                stale_discarded += 1;
                self.active
                    .shared
                    .stale_dropped
                    .fetch_add(1, Ordering::Relaxed);
                self.active.route_stale_slot(slot);
                continue;
            }
            if slot.response.frame_count == 0 {
                // Control-only discontinuity marker returning from worker.
                self.active.push_free_slot(slot);
                continue;
            }
            if slot.response.sequence < expected.sequence {
                // Late response from a previously missed quantum; discard without replay.
                stale_discarded += 1;
                self.active
                    .shared
                    .stale_dropped
                    .fetch_add(1, Ordering::Relaxed);
                self.active.route_stale_slot(slot);
                continue;
            }
            if slot.response.sequence > expected.sequence
                || slot.response.sample_position != expected.sample_position
                || slot.response.frame_count != expected.frame_count
                || slot.response.frame_count > frames
            {
                self.active.push_free_slot(slot);
                self.active.record_fault(ClapResponseStatus::Crashed);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(out_left, out_right);
                return (ClapResponseStatus::Crashed, stale_discarded);
            }

            match slot.response.status {
                ClapResponseStatus::Ok | ClapResponseStatus::TailDrain => {
                    let n = slot.response.frame_count;
                    let valid_pcm = slot.response.left[..n]
                        .iter()
                        .chain(slot.response.right[..n].iter())
                        .all(|sample| sample.is_finite());
                    let valid_events = validate_output_events(&slot.response.events, n);
                    if !valid_pcm || !valid_events {
                        self.active.push_free_slot(slot);
                        self.active.record_fault(ClapResponseStatus::Crashed);
                        self.engage_declick();
                        self.fade_in_on_next_valid = true;
                        self.write_silence_with_declick(out_left, out_right);
                        return (ClapResponseStatus::Crashed, stale_discarded);
                    }
                    if self.fade_in_on_next_valid {
                        self.engage_declick();
                        self.fade_in_on_next_valid = false;
                    }
                    self.write_output_with_declick(
                        &slot.response.left[..n],
                        &slot.response.right[..n],
                        &mut out_left[..n],
                        &mut out_right[..n],
                    );
                    if n < frames {
                        self.write_silence_with_declick(&mut out_left[n..], &mut out_right[n..]);
                    }
                    out_events.copy_from(&slot.response.events);
                    let status = slot.response.status;
                    self.active
                        .shared
                        .blocks_completed
                        .fetch_add(1, Ordering::Relaxed);
                    self.active.push_free_slot(slot);
                    matched_status = Some(status);
                    break;
                }
                ClapResponseStatus::Timeout | ClapResponseStatus::Crashed => {
                    let fault_status = slot.response.status;
                    self.active.push_free_slot(slot);
                    self.active.record_fault(fault_status);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(out_left, out_right);
                    return (fault_status, stale_discarded);
                }
                ClapResponseStatus::StaleGeneration => {
                    stale_discarded += 1;
                    self.active
                        .shared
                        .stale_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    self.active.route_stale_slot(slot);
                }
                ClapResponseStatus::Underrun => {
                    self.active.push_free_slot(slot);
                    break;
                }
            }
        }

        match matched_status {
            Some(status) => (status, stale_discarded),
            None => {
                self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(out_left, out_right);
                (ClapResponseStatus::Underrun, stale_discarded)
            }
        }
    }

    fn submit_audio_block(
        &mut self,
        frames: usize,
        in_left: &[f32],
        in_right: &[f32],
        in_events: &[ClapInputEvent],
        drain: bool,
    ) {
        if self.active.to_worker.is_full() {
            return;
        }
        let Some(mut slot) = self.active.pop_free_slot() else {
            return;
        };
        let sequence = self.active.next_sequence;
        let transport_event = self
            .active
            .pending_discontinuity
            .take()
            .unwrap_or(TransportEvent::Continue);

        slot.request.generation = self.active.generation;
        slot.request.sequence = sequence;
        slot.request.sample_position = self.active.sample_position;
        slot.request.frame_count = frames;
        slot.request.sample_rate = self.active.current_sample_rate;
        slot.request.transport_event = transport_event;
        slot.request.drain = drain;
        slot.request.left[..frames].copy_from_slice(&in_left[..frames]);
        slot.request.right[..frames].copy_from_slice(&in_right[..frames]);
        let _ = slot.request.events.copy_from_slice(in_events);
        slot.response.clear_header();

        match self.active.to_worker.push(slot) {
            Ok(()) => {
                self.active.next_sequence = self.active.next_sequence.saturating_add(1);
                let _ = self.active.submitted.push(SubmittedBlockMeta {
                    sequence,
                    sample_position: self.active.sample_position,
                    frame_count: frames,
                });
                self.active.primed_for_gen = true;
                self.active
                    .shared
                    .blocks_submitted
                    .fetch_add(1, Ordering::Relaxed);
                self.active.shared.signal_work_on_callback();
            }
            Err(PushError::Full(slot)) => {
                if transport_event.is_discontinuity() {
                    self.active.pending_discontinuity = Some(transport_event);
                }
                self.active.push_free_slot(slot);
            }
        }
    }

    fn engage_declick(&mut self) {
        self.declick_from = self.last_out;
        self.declick_remaining = CLAP_BRIDGE_DECLICK_FRAMES;
    }

    fn write_silence_with_declick(&mut self, out_left: &mut [f32], out_right: &mut [f32]) {
        for (l, r) in out_left.iter_mut().zip(out_right.iter_mut()) {
            if self.declick_remaining > 0 {
                let step = CLAP_BRIDGE_DECLICK_FRAMES - self.declick_remaining;
                let fade = (CLAP_BRIDGE_DECLICK_FRAMES - step - 1) as f32
                    / CLAP_BRIDGE_DECLICK_FRAMES as f32;
                let out_l = self.declick_from[0] * fade;
                let out_r = self.declick_from[1] * fade;
                *l = out_l;
                *r = out_r;
                self.last_out = [out_l, out_r];
                self.declick_remaining -= 1;
            } else {
                *l = 0.0;
                *r = 0.0;
                self.last_out = [0.0, 0.0];
            }
        }
    }

    fn write_output_with_declick(
        &mut self,
        src_left: &[f32],
        src_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        for (((&sl, &sr), dl), dr) in src_left
            .iter()
            .zip(src_right.iter())
            .zip(out_left.iter_mut())
            .zip(out_right.iter_mut())
        {
            if self.declick_remaining > 0 {
                let step = CLAP_BRIDGE_DECLICK_FRAMES - self.declick_remaining;
                let t = (step + 1) as f32 / CLAP_BRIDGE_DECLICK_FRAMES as f32;
                let inv = 1.0 - t;
                let out_l = self.declick_from[0] * inv + sl * t;
                let out_r = self.declick_from[1] * inv + sr * t;
                *dl = out_l;
                *dr = out_r;
                self.last_out = [out_l, out_r];
                self.declick_remaining -= 1;
            } else {
                *dl = sl;
                *dr = sr;
                self.last_out = [sl, sr];
            }
        }
    }

    fn make_outcome(
        &self,
        frame_count: usize,
        status: ClapResponseStatus,
        stale_discarded_in_block: usize,
        output_event_count: usize,
    ) -> ClapBlockOutcome {
        ClapBlockOutcome {
            generation: self.active.generation,
            sequence: self.active.next_sequence.saturating_sub(1),
            sample_position: self.active.sample_position,
            frame_count,
            status,
            declick_active: self.declick_remaining > 0,
            faulted: self.active.faulted,
            drain_remaining_frames: self.active.drain_ledger.remaining_tail_frames(),
            stale_discarded_in_block,
            output_event_count,
        }
    }
}

fn validate_input_events(events: &[ClapInputEvent], frames: usize) -> bool {
    if events.len() > CLAP_MAX_INPUT_EVENTS {
        return false;
    }
    let mut prior: Option<u32> = None;
    for event in events {
        let offset = event.sample_offset();
        if (offset as usize) >= frames || prior.is_some_and(|prev| prev > offset) {
            return false;
        }
        prior = Some(offset);
        match *event {
            ClapInputEvent::NoteOn {
                port_index,
                channel,
                key,
                velocity,
                ..
            }
            | ClapInputEvent::NoteOff {
                port_index,
                channel,
                key,
                velocity,
                ..
            } => {
                if usize::from(port_index) >= CLAP_MAX_NOTE_PORTS
                    || channel > 15
                    || key > 127
                    || !velocity.is_finite()
                    || !(0.0..=1.0).contains(&velocity)
                {
                    return false;
                }
            }
            ClapInputEvent::ParamValue { value, .. } => {
                if !value.is_finite() {
                    return false;
                }
            }
            ClapInputEvent::MidiCc7 {
                port_index,
                channel,
                value,
                ..
            } => {
                if usize::from(port_index) >= CLAP_MAX_NOTE_PORTS || channel > 15 || value > 127 {
                    return false;
                }
            }
        }
    }
    true
}

fn validate_output_events(events: &ClapBridgeOutputEvents, frames: usize) -> bool {
    if events.len() > CLAP_MAX_OUTPUT_EVENTS {
        return false;
    }
    let mut prior: Option<u32> = None;
    for event in events.as_slice() {
        let offset = match *event {
            ClapOutputEvent::ParamAck {
                sample_offset,
                value,
                ..
            } => {
                if !value.is_finite() {
                    return false;
                }
                sample_offset
            }
            ClapOutputEvent::NoteOut {
                sample_offset,
                port_index,
                channel,
                key,
                ..
            } => {
                if usize::from(port_index) >= CLAP_MAX_NOTE_PORTS || channel > 15 || key > 127 {
                    return false;
                }
                sample_offset
            }
        };
        if (offset as usize) >= frames || prior.is_some_and(|prev| prev > offset) {
            return false;
        }
        prior = Some(offset);
    }
    true
}

struct PreparedReplacement {
    generation: u64,
    callback_endpoint: Box<ActiveEndpoint>,
    control_endpoint: ActiveEndpointControl,
    worker: ClapBridgeWorker,
}

struct RetiringGeneration {
    initial_generation: u64,
    control_endpoint: ActiveEndpointControl,
    worker: Option<ClapBridgeWorker>,
}

/// Control-owned retirement bundle for one swapped-out generation or a full bridge teardown.
pub struct ClapBridgeRetirement {
    generation: u64,
    retired_endpoints: Vec<ActiveEndpoint>,
    control_endpoints: Vec<ActiveEndpointControl>,
    workers: Vec<ClapBridgeWorker>,
}

impl ClapBridgeRetirement {
    /// Generation identifier associated with this retirement bundle.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Join every owned worker thread and reclaim/drop every preallocated slot strictly
    /// on the control thread.
    pub fn join_and_reclaim(mut self) -> ClapRetirementReport {
        let mut reclaimed_slots = 0usize;
        let mut worker_joined = false;

        for mut worker in self.workers.drain(..) {
            let (worker_reclaimed, joined) = worker.join_inner();
            reclaimed_slots += worker_reclaimed;
            worker_joined |= joined;
        }

        for endpoint in self.retired_endpoints.drain(..) {
            reclaimed_slots += endpoint.drain_all_slots_on_control();
        }

        for mut control in self.control_endpoints.drain(..) {
            reclaimed_slots += control.drain_retired_slots_on_control();
        }

        ClapRetirementReport {
            generation: self.generation,
            reclaimed_slots,
            worker_joined,
        }
    }
}

/// Control-plane owner for the CLAP realtime bridge: diagnostics, stale-slot recycling,
/// prepared live replacement / rollback, and off-callback retirement reclamation.
pub struct ClapBridgeControl {
    next_generation: u64,
    active_control: ActiveEndpointControl,
    active_worker: Option<ClapBridgeWorker>,
    prepared: Option<PreparedReplacement>,
    replacement_out: Producer<Box<ActiveEndpoint>>,
    retired_in: Consumer<Box<ActiveEndpoint>>,
    retiring: Vec<RetiringGeneration>,
}

impl ClapBridgeControl {
    /// Active configuration validated for the current generation.
    pub fn config(&self) -> ClapBridgeConfig {
        self.active_control.config
    }

    /// Truthful fixed buffering latency report for the active generation.
    pub fn latency_report(&self) -> ClapLatencyReport {
        self.active_control.latency
    }

    /// Current authoritative generation epoch observed on the bridge.
    pub fn active_generation(&self) -> u64 {
        self.active_control
            .shared
            .active_generation
            .load(Ordering::Acquire)
    }

    /// Snapshot lock-free diagnostic counters for the active generation.
    pub fn diagnostics(&self) -> ClapBridgeDiagnosticsSnapshot {
        self.active_control.shared.snapshot()
    }

    /// Attach a manually spawned [`ClapBridgeWorker`] created from [`ClapBridgePair::new`].
    pub fn attach_worker(&mut self, worker: ClapBridgeWorker) {
        self.active_worker = Some(worker);
    }

    /// Count stale-generation slots currently queued in `retire_to_control`.
    pub fn retired_stale_slot_count(&self) -> usize {
        self.active_control.retire_from_callback.slots()
    }

    /// Drain stale-generation slots from `retire_to_control` and return them to the
    /// callback's `recycle_from_control` ring without dropping or reallocating.
    pub fn recycle_retired_slots(&mut self) -> usize {
        let mut recycled = 0;
        while !self.active_control.recycle_to_callback.is_full() {
            let Ok(mut slot) = self.active_control.retire_from_callback.pop() else {
                break;
            };
            slot.response.clear_header();
            match self.active_control.recycle_to_callback.push(slot) {
                Ok(()) => recycled += 1,
                Err(PushError::Full(slot)) => {
                    drop(slot);
                    break;
                }
            }
        }
        recycled
    }

    /// Prepare a replacement generation off-callback without disrupting the active generation.
    ///
    /// If validation or `prepare` fails, no state is published and the active generation
    /// continues uninterrupted with zero leaked threads or slots.
    pub fn prepare_replacement<F, P, E>(
        &mut self,
        config: ClapBridgeConfig,
        prepare: P,
    ) -> Result<ClapLatencyReport, ClapReplacementError<E>>
    where
        P: FnOnce(ClapLatencyReport) -> Result<F, E>,
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        self.prepare_replacement_with_drop_counter(config, None, prepare)
    }

    /// Variant of [`Self::prepare_replacement`] attaching an optional slot drop counter
    /// for off-callback reclamation verification.
    pub fn prepare_replacement_with_drop_counter<F, P, E>(
        &mut self,
        config: ClapBridgeConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
        prepare: P,
    ) -> Result<ClapLatencyReport, ClapReplacementError<E>>
    where
        P: FnOnce(ClapLatencyReport) -> Result<F, E>,
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        if self.prepared.is_some() {
            return Err(ClapReplacementError::Bridge(
                ClapBridgeError::ReplacementAlreadyPrepared,
            ));
        }
        let latency = config.validate().map_err(ClapReplacementError::Bridge)?;
        let processor = prepare(latency).map_err(ClapReplacementError::Prepare)?;

        let generation = self
            .allocate_next_generation()
            .map_err(ClapReplacementError::Bridge)?;
        let (callback_endpoint, worker_endpoint, control_endpoint) =
            ActiveEndpoint::new(config, latency, generation, drop_counter);
        let worker = ClapBridgeWorker::spawn(worker_endpoint, processor)
            .map_err(ClapReplacementError::Bridge)?;

        self.prepared = Some(PreparedReplacement {
            generation,
            callback_endpoint,
            control_endpoint,
            worker,
        });
        Ok(latency)
    }

    /// Roll back a prepared replacement, joining its worker and dropping all its slots
    /// on control while the active generation continues uninterrupted.
    pub fn rollback_replacement(&mut self) -> Result<ClapRetirementReport, ClapBridgeError> {
        let prepared = self
            .prepared
            .take()
            .ok_or(ClapBridgeError::NoReplacementPrepared)?;
        let retirement = ClapBridgeRetirement {
            generation: prepared.generation,
            retired_endpoints: vec![*prepared.callback_endpoint],
            control_endpoints: vec![prepared.control_endpoint],
            workers: vec![prepared.worker],
        };
        Ok(retirement.join_and_reclaim())
    }

    /// Atomically publish the prepared replacement generation to the callback.
    ///
    /// Returns the newly committed generation epoch. Once the callback runs one block and
    /// swaps out the previous generation, call [`Self::take_retired`] and
    /// [`ClapBridgeRetirement::join_and_reclaim`] on control to join the old worker and
    /// reclaim all old slots.
    pub fn commit_replacement(&mut self) -> Result<u64, ClapBridgeError> {
        if self.retiring.len() >= CLAP_BRIDGE_MAX_PENDING_RETIREMENTS
            || self.replacement_out.is_full()
        {
            return Err(ClapBridgeError::RetirementCapacityReached);
        }
        let prepared = self
            .prepared
            .take()
            .ok_or(ClapBridgeError::NoReplacementPrepared)?;

        let new_generation = prepared.generation;
        if let Err(PushError::Full(endpoint)) =
            self.replacement_out.push(prepared.callback_endpoint)
        {
            self.prepared = Some(PreparedReplacement {
                generation: new_generation,
                callback_endpoint: endpoint,
                control_endpoint: prepared.control_endpoint,
                worker: prepared.worker,
            });
            return Err(ClapBridgeError::RetirementCapacityReached);
        }

        let old_control = std::mem::replace(&mut self.active_control, prepared.control_endpoint);
        let old_worker = self.active_worker.replace(prepared.worker);
        self.retiring.push(RetiringGeneration {
            initial_generation: old_control.initial_generation,
            control_endpoint: old_control,
            worker: old_worker,
        });

        Ok(new_generation)
    }

    /// Pop one swapped-out generation returned by the callback for off-callback joining
    /// and reclamation on control.
    pub fn take_retired(&mut self) -> Option<ClapBridgeRetirement> {
        let endpoint = self.retired_in.pop().ok()?;
        let initial_gen = endpoint.initial_generation;
        let idx = self
            .retiring
            .iter()
            .position(|entry| entry.initial_generation == initial_gen);
        let (control_endpoints, workers) = match idx {
            Some(pos) => {
                let entry = self.retiring.remove(pos);
                let workers = entry.worker.into_iter().collect();
                (vec![entry.control_endpoint], workers)
            }
            None => (Vec::new(), Vec::new()),
        };

        Some(ClapBridgeRetirement {
            generation: endpoint.generation,
            retired_endpoints: vec![*endpoint],
            control_endpoints,
            workers,
        })
    }

    /// Combine control with the quiescent [`ClapBridgeRetiredCallback`] for final worker
    /// join and 100% off-callback slot reclamation.
    pub fn into_retirement(
        mut self,
        retired_callback: ClapBridgeRetiredCallback,
    ) -> ClapBridgeRetirement {
        let mut retired_endpoints = Vec::new();
        let mut control_endpoints = Vec::new();
        let mut workers = Vec::new();

        // Drain any endpoints already swapped out into retired_in.
        while let Ok(endpoint) = self.retired_in.pop() {
            retired_endpoints.push(*endpoint);
        }

        let ClapBridgeCallback {
            active,
            mut replacement_in,
            deferred_retired,
            ..
        } = retired_callback.callback;

        let active_generation = active.generation;
        retired_endpoints.push(*active);
        if let Some(deferred) = deferred_retired {
            retired_endpoints.push(*deferred);
        }
        while let Ok(uninstalled) = replacement_in.pop() {
            retired_endpoints.push(*uninstalled);
        }

        if let Some(prepared) = self.prepared.take() {
            retired_endpoints.push(*prepared.callback_endpoint);
            control_endpoints.push(prepared.control_endpoint);
            workers.push(prepared.worker);
        }

        for entry in self.retiring.drain(..) {
            control_endpoints.push(entry.control_endpoint);
            if let Some(worker) = entry.worker {
                workers.push(worker);
            }
        }

        if let Some(worker) = self.active_worker.take() {
            workers.push(worker);
        }
        control_endpoints.push(self.active_control);

        ClapBridgeRetirement {
            generation: active_generation,
            retired_endpoints,
            control_endpoints,
            workers,
        }
    }

    fn allocate_next_generation(&mut self) -> Result<u64, ClapBridgeError> {
        let observed = self
            .active_control
            .shared
            .active_generation
            .load(Ordering::Acquire);
        let base = self.next_generation.max(observed);
        let next = base
            .checked_add(1)
            .ok_or(ClapBridgeError::GenerationExhausted)?;
        self.next_generation = next;
        Ok(next)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use hex_plugin_host::clap::ClapOutputEvent;
    use std::sync::atomic::AtomicU64;

    fn test_config() -> ClapBridgeConfig {
        ClapBridgeConfig {
            sample_rate: 48_000,
            max_block_frames: 64,
            processing_latency_frames: 16,
            tail_frames: 128,
            slot_capacity: 4,
        }
    }

    fn wait_for_worker_blocks(control: &ClapBridgeControl, expected: u64) {
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while control.diagnostics().worker_processed < expected {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for worker_processed >= {expected} (actual {})",
                control.diagnostics().worker_processed
            );
            thread::sleep(Duration::from_micros(100));
        }
    }

    #[test]
    fn config_validation_and_truthful_buffering_latency() {
        let cfg = test_config();
        let report = cfg.validate().expect("valid config");
        assert_eq!(report.processing_latency_frames, 16);
        assert_eq!(report.one_quantum_bridge_frames, 64);
        assert_eq!(report.buffered_latency_frames, 80);
        assert_eq!(report.tail_frames, 128);
        assert!(
            report.buffered_latency_frames > report.processing_latency_frames,
            "bridge must never claim zero-latency IPC"
        );
        let meta = report.to_latency_metadata();
        assert_eq!(meta.plugin_processing_samples, 16);
        assert_eq!(meta.bridge_buffering_samples, Some(64));
        assert_eq!(meta.max_tail_frames, 128);

        // Negative bounds checks.
        assert_eq!(
            ClapBridgeConfig {
                sample_rate: 4_000,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidSampleRate(4_000))
        );
        assert_eq!(
            ClapBridgeConfig {
                sample_rate: 384_000,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidSampleRate(384_000))
        );
        assert_eq!(
            ClapBridgeConfig {
                max_block_frames: 0,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidBlockFrames(0))
        );
        assert_eq!(
            ClapBridgeConfig {
                max_block_frames: CLAP_MAX_BLOCK_FRAMES + 1,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidBlockFrames(
                CLAP_MAX_BLOCK_FRAMES + 1
            ))
        );
        assert_eq!(
            ClapBridgeConfig {
                processing_latency_frames: CLAP_MAX_LATENCY_FRAMES + 1,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::LatencyExceedsLimit {
                requested: CLAP_MAX_LATENCY_FRAMES + 1,
                max: CLAP_MAX_LATENCY_FRAMES,
            })
        );
        assert_eq!(
            ClapBridgeConfig {
                tail_frames: CLAP_MAX_TAIL_FRAMES + 1,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::TailExceedsLimit {
                requested: CLAP_MAX_TAIL_FRAMES + 1,
                max: CLAP_MAX_TAIL_FRAMES,
            })
        );
        assert_eq!(
            ClapBridgeConfig {
                slot_capacity: 1,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidSlotCapacity(1))
        );
        assert_eq!(
            ClapBridgeConfig {
                slot_capacity: CLAP_BRIDGE_MAX_SLOT_CAPACITY + 1,
                ..cfg
            }
            .validate(),
            Err(ClapBridgeError::InvalidSlotCapacity(
                CLAP_BRIDGE_MAX_SLOT_CAPACITY + 1
            ))
        );
    }

    #[test]
    fn steady_state_stereo_audio_and_events_round_trip_with_one_quantum_latency() {
        let cfg = test_config();
        let (control, mut callback) = ClapBridgePair::spawn(cfg, |req, resp| {
            let frames = req.frame_count;
            for i in 0..frames {
                resp.left[i] = req.left[i] * 0.5;
                resp.right[i] = req.right[i] * -0.25;
            }
            for &event in req.events.as_slice() {
                match event {
                    ClapInputEvent::ParamValue {
                        sample_offset,
                        param_id,
                        value,
                    } => {
                        let _ = resp.events.push(ClapOutputEvent::ParamAck {
                            sample_offset,
                            param_id,
                            value,
                        });
                    }
                    ClapInputEvent::NoteOn {
                        sample_offset,
                        port_index,
                        channel,
                        key,
                        note_id,
                        ..
                    } => {
                        let _ = resp.events.push(ClapOutputEvent::NoteOut {
                            sample_offset,
                            port_index,
                            channel,
                            key,
                            note_id,
                            is_note_on: true,
                        });
                    }
                    _ => {}
                }
            }
            ClapWorkerResult::Ok
        })
        .expect("spawn bridge");

        let in_l1 = [0.8f32; 64];
        let in_r1 = [0.4f32; 64];
        let events1 = [
            ClapInputEvent::NoteOn {
                sample_offset: 4,
                port_index: 0,
                channel: 1,
                key: 60,
                note_id: 7,
                velocity: 0.75,
            },
            ClapInputEvent::ParamValue {
                sample_offset: 12,
                param_id: 42,
                value: 0.5,
            },
        ];
        let mut out_l = [1.0f32; 64];
        let mut out_r = [1.0f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();

        // Block 1: truthful 1-quantum prime latency (exact silence, zero underruns).
        let o1 = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l1,
                in_right: &in_r1,
                in_events: &events1,
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(o1.status, ClapResponseStatus::Ok);
        assert!(!o1.faulted);
        assert_eq!(o1.sample_position, 64);
        assert_eq!(out_l, [0.0; 64]);
        assert_eq!(out_r, [0.0; 64]);
        assert!(out_events.is_empty());
        assert_eq!(control.diagnostics().underruns, 0);

        wait_for_worker_blocks(&control, 1);

        // Block 2 receives Block 1's exact processed stereo PCM & output events.
        let in_l2 = [0.2f32; 64];
        let in_r2 = [-0.8f32; 64];
        let o2 = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l2,
                in_right: &in_r2,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(o2.status, ClapResponseStatus::Ok);
        assert_eq!(o2.sample_position, 128);
        assert_eq!(o2.output_event_count, 2);
        assert_eq!(out_l, [0.4f32; 64]);
        assert_eq!(out_r, [-0.1f32; 64]);
        assert_eq!(
            out_events.as_slice(),
            &[
                ClapOutputEvent::NoteOut {
                    sample_offset: 4,
                    port_index: 0,
                    channel: 1,
                    key: 60,
                    note_id: 7,
                    is_note_on: true,
                },
                ClapOutputEvent::ParamAck {
                    sample_offset: 12,
                    param_id: 42,
                    value: 0.5,
                },
            ]
        );

        wait_for_worker_blocks(&control, 2);

        // Block 3 receives Block 2's exact output.
        let o3 = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.0; 64],
                in_right: &[0.0; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(o3.status, ClapResponseStatus::Ok);
        assert_eq!(out_l, [0.1f32; 64]);
        assert_eq!(out_r, [0.2f32; 64]);
        assert!(out_events.is_empty());

        let retired = callback.retire_for_control();
        let report = control.into_retirement(retired).join_and_reclaim();
        assert!(report.worker_joined);
        assert_eq!(report.reclaimed_slots, cfg.slot_capacity);
    }

    #[test]
    fn transport_discontinuities_fence_stale_outputs_and_stop_wins_under_full_queue() {
        let cfg = ClapBridgeConfig {
            slot_capacity: 2,
            ..test_config()
        };
        let (mut control, mut callback, mut worker) =
            ClapBridgePair::new(cfg).expect("create bridge").split();

        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();

        // Fill the entire 2-slot queue so `to_worker` is 100% full and `free_slots` is empty.
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.9; 64],
                in_right: &[0.9; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.9; 64],
                in_right: &[0.9; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(control.diagnostics().blocks_submitted, 2);

        // Now Stop arrives while queue is completely full!
        let stop_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.9; 64],
                in_right: &[0.9; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Stop,
        );
        assert_eq!(stop_out.generation, 2);
        assert_eq!(stop_out.sample_position, 0);
        assert!(
            callback.has_pending_discontinuity(),
            "Stop must remain latched when queue is full"
        );
        assert_eq!(out_l, [0.0; 64]);

        // Worker drains the 2 stale gen-1 requests and returns loud 0.9 audio.
        let mut saw_events = Vec::new();
        while worker.step_once(|req, resp| {
            saw_events.push((req.generation, req.transport_event));
            resp.left[..req.frame_count].fill(0.9);
            resp.right[..req.frame_count].fill(0.9);
            ClapWorkerResult::Ok
        }) {}
        assert_eq!(
            saw_events,
            vec![(1, TransportEvent::Continue), (1, TransportEvent::Continue)]
        );

        // Next callback (still stopped) fences both stale gen-1 responses, routes stale slots
        // without mixing 0.9 into output, and delivers the latched Stop marker to worker!
        let after_stop = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(after_stop.stale_discarded_in_block, 2);
        assert_eq!(control.diagnostics().stale_dropped, 2);
        assert!(
            !callback.has_pending_discontinuity(),
            "latched Stop delivered once slots freed"
        );
        assert_eq!(
            out_l, [0.0; 64],
            "stale gen-1 audio must never mix into output"
        );
        assert!(control.retired_stale_slot_count() >= 1);
        assert_eq!(control.recycle_retired_slots(), 1);

        // Verify worker receives the latched Stop marker on gen 2!
        let mut delivered_event = None;
        assert!(worker.step_once(|req, _resp| {
            delivered_event = Some((req.generation, req.transport_event));
            ClapWorkerResult::Ok
        }));
        assert_eq!(delivered_event, Some((2, TransportEvent::Stop)));

        // Exercise Seek, LoopWrap, Pause, and SampleRateChanged fencing & state updates.
        let seek_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Seek {
                target_sample: 4_096,
            },
        );
        assert_eq!(seek_out.generation, 3);
        assert_eq!(seek_out.sample_position, 4_160);

        let loop_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::LoopWrap { target_sample: 512 },
        );
        assert_eq!(loop_out.generation, 4);
        assert_eq!(loop_out.sample_position, 576);

        let pause_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Pause,
        );
        assert_eq!(pause_out.generation, 5);
        assert_eq!(pause_out.sample_position, 576);

        let rate_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::SampleRateChanged { new_rate: 96_000 },
        );
        assert_eq!(rate_out.generation, 6);
        assert_eq!(callback.sample_rate(), 96_000);

        let retired = callback.retire_for_control();
        let report = control.into_retirement(retired).join_and_reclaim();
        let worker_reclaimed = worker.drain_all_slots_on_control();
        assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);
    }

    #[test]
    fn underrun_timeout_crash_and_non_finite_pcm_fail_closed_with_declick() {
        let cfg = test_config();
        let (control, mut callback, mut worker) =
            ClapBridgePair::new(cfg).expect("create bridge").split();

        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();

        // Prime + play steady 0.8 output so last_out = [0.8, 0.8].
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.8; 64],
                in_right: &[0.8; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].copy_from_slice(req.left_slice());
            resp.right[..req.frame_count].copy_from_slice(req.right_slice());
            ClapWorkerResult::Ok
        }));
        let ok = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.8; 64],
                in_right: &[0.8; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(ok.status, ClapResponseStatus::Ok);
        assert_eq!(out_l[63], 0.8);

        // 1. Underrun: worker does NOT step before next callback -> de-clicked silence!
        let underrun = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.8; 64],
                in_right: &[0.8; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(underrun.status, ClapResponseStatus::Underrun);
        assert!(!underrun.faulted);
        assert_eq!(control.diagnostics().underruns, 1);
        // Smooth linear fade from 0.8 to 0.0 across first 32 frames, exact 0.0 afterwards.
        assert!(out_l[0] < 0.8 && out_l[0] > 0.7);
        assert!(out_l[15] < out_l[0] && out_l[15] > 0.3);
        assert_eq!(out_l[31], 0.0);
        assert_eq!(&out_l[32..], &[0.0; 32]);

        // Worker catches up (late seq 2 + current seq 3): callback drops late seq 2 and
        // smoothly fades back in with seq 3!
        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].fill(0.4);
            resp.right[..req.frame_count].fill(0.4);
            ClapWorkerResult::Ok
        }));
        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].fill(0.6);
            resp.right[..req.frame_count].fill(0.6);
            ClapWorkerResult::Ok
        }));
        let recovered = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.6; 64],
                in_right: &[0.6; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(recovered.status, ClapResponseStatus::Ok);
        assert_eq!(recovered.stale_discarded_in_block, 1);
        assert!(out_l[0] > 0.0 && out_l[0] < 0.1, "smooth fade-in from 0.0");
        assert_eq!(out_l[31], 0.6);
        assert_eq!(out_l[63], 0.6);

        // 2. Non-finite PCM fault -> fail-closed de-clicked silence + fault counter!
        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].fill(f32::NAN);
            resp.right[..req.frame_count].fill(f32::INFINITY);
            ClapWorkerResult::Ok
        }));
        let nan_fault = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.6; 64],
                in_right: &[0.6; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert!(nan_fault.faulted);
        assert_eq!(nan_fault.status, ClapResponseStatus::Crashed);
        assert_eq!(control.diagnostics().faults, 1);
        assert!(out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()));
        assert!(out_l[0] > 0.5 && out_l[0] < 0.6);
        assert_eq!(&out_l[31..], &[0.0; 33]);

        let retired = callback.retire_for_control();
        let report = control.into_retirement(retired).join_and_reclaim();
        let worker_reclaimed = worker.drain_all_slots_on_control();
        assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);

        // 3. Explicit Timeout & Crashed worker results fail closed cleanly.
        for injected in [ClapWorkerResult::Timeout, ClapWorkerResult::Crashed] {
            let (ctrl, mut cb, mut wk) = ClapBridgePair::new(cfg).expect("create bridge").split();
            let _ = cb.process_block(
                ClapBlockBuffers {
                    in_left: &[0.5; 64],
                    in_right: &[0.5; 64],
                    in_events: &[],
                    out_left: &mut out_l,
                    out_right: &mut out_r,
                    out_events: &mut out_events,
                },
                TransportEvent::Continue,
            );
            assert!(wk.step_once(|_req, _resp| injected));
            let res = cb.process_block(
                ClapBlockBuffers {
                    in_left: &[0.5; 64],
                    in_right: &[0.5; 64],
                    in_events: &[],
                    out_left: &mut out_l,
                    out_right: &mut out_r,
                    out_events: &mut out_events,
                },
                TransportEvent::Continue,
            );
            assert!(res.faulted);
            assert_eq!(
                res.status,
                match injected {
                    ClapWorkerResult::Timeout => ClapResponseStatus::Timeout,
                    ClapWorkerResult::Crashed => ClapResponseStatus::Crashed,
                    _ => ClapResponseStatus::Ok,
                }
            );
            assert_eq!(ctrl.diagnostics().faults, 1);
            assert_eq!(out_l, [0.0; 64]);
            let retired = cb.retire_for_control();
            let r = ctrl.into_retirement(retired).join_and_reclaim();
            let wr = wk.drain_all_slots_on_control();
            assert_eq!(r.reclaimed_slots + wr, cfg.slot_capacity);
        }
    }

    #[test]
    fn finite_tail_drain_enforces_budget_and_negative_retrigger_control() {
        let cfg = ClapBridgeConfig {
            max_block_frames: 64,
            tail_frames: 128,
            ..test_config()
        };
        let (control, mut callback, mut worker) =
            ClapBridgePair::new(cfg).expect("create bridge").split();

        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();

        // Drain block 1 (submits 64 drain frames -> 64 remaining).
        let d1 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
        assert_eq!(d1.drain_remaining_frames, 64);
        assert!(!d1.faulted);

        let mut saw_drain = Vec::new();
        assert!(worker.step_once(|req, resp| {
            saw_drain.push((req.drain, req.left_slice().iter().all(|&s| s == 0.0)));
            resp.left[..req.frame_count].fill(0.25);
            resp.right[..req.frame_count].fill(-0.25);
            ClapWorkerResult::TailDrain
        }));
        assert_eq!(saw_drain, vec![(true, true)]);

        // Drain block 2 (receives block 1's 0.25 tail, submits 64 more -> 0 remaining).
        let d2 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
        assert_eq!(d2.status, ClapResponseStatus::TailDrain);
        assert_eq!(d2.drain_remaining_frames, 0);
        assert_eq!(out_l, [0.25; 64]);
        assert_eq!(out_r, [-0.25; 64]);

        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].fill(0.125);
            resp.right[..req.frame_count].fill(-0.125);
            ClapWorkerResult::TailDrain
        }));

        // Drain block 3 receives block 2's 0.125 tail; tail ceiling blocks submitting block 3.
        let d3 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
        assert_eq!(d3.status, ClapResponseStatus::TailDrain);
        assert_eq!(d3.drain_remaining_frames, 0);
        assert_eq!(out_l, [0.125; 64]);
        assert!(!worker.step_once(|_, _| ClapWorkerResult::TailDrain));

        // Drain block 4: ceiling exhausted, outputs exact silence without underrun or fault.
        let d4 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
        assert_eq!(d4.status, ClapResponseStatus::TailDrain);
        assert!(!d4.faulted);
        assert_eq!(control.diagnostics().underruns, 0);
        assert_eq!(out_l, [0.0; 64]);

        // Negative re-trigger control: calling Continue mid-drain without a discontinuity
        // must be rejected (DrainOrderViolation -> fail-closed fault).
        let retrigger = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert!(retrigger.faulted);
        assert_eq!(control.diagnostics().faults, 1);

        let retired = callback.retire_for_control();
        let report = control.into_retirement(retired).join_and_reclaim();
        let worker_reclaimed = worker.drain_all_slots_on_control();
        assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);
    }

    #[test]
    fn live_replacement_commit_rollback_and_off_callback_slot_drop_ownership() {
        let cfg = test_config();
        let gen1_drops = Arc::new(AtomicUsize::new(0));
        let gen2_drops = Arc::new(AtomicUsize::new(0));
        let gen3_drops = Arc::new(AtomicUsize::new(0));
        let worker_runs = Arc::new(AtomicU64::new(0));
        let runs1 = Arc::clone(&worker_runs);

        let (mut control, mut callback) = ClapBridgePair::spawn_with_drop_counter(
            cfg,
            Some(Arc::clone(&gen1_drops)),
            move |req, resp| {
                runs1.fetch_add(1, Ordering::Relaxed);
                resp.left[..req.frame_count].fill(0.4);
                resp.right[..req.frame_count].fill(0.4);
                ClapWorkerResult::Ok
            },
        )
        .expect("spawn gen1");

        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();

        // Run gen 1 steady state.
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &[1.0; 64],
                in_right: &[1.0; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        wait_for_worker_blocks(&control, 1);
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &[1.0; 64],
                in_right: &[1.0; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(out_l, [0.4; 64]);

        // 1. Failed preparation leaves active gen 1 completely untouched.
        let failed = control.prepare_replacement::<fn(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult, _, &str>(
            cfg,
            |_| Err("simulated plugin init failure"),
        );
        assert_eq!(
            failed,
            Err(ClapReplacementError::Prepare(
                "simulated plugin init failure"
            ))
        );
        assert_eq!(callback.active_generation(), 1);

        // 2. Prepared replacement rolled back cleanly on control (zero leaked slots/threads).
        let _ = control
            .prepare_replacement_with_drop_counter(
                cfg,
                Some(Arc::clone(&gen2_drops)),
                |_latency| -> Result<_, &'static str> {
                    Ok(|req: &ClapBridgeRequest, resp: &mut ClapBridgeResponse| {
                        resp.left[..req.frame_count].fill(0.9);
                        resp.right[..req.frame_count].fill(0.9);
                        ClapWorkerResult::Ok
                    })
                },
            )
            .expect("prepare rollback candidate");
        assert_eq!(gen2_drops.load(Ordering::Acquire), 0);
        let rollback_report = control.rollback_replacement().expect("rollback");
        assert!(rollback_report.worker_joined);
        assert_eq!(rollback_report.reclaimed_slots, cfg.slot_capacity);
        assert_eq!(gen2_drops.load(Ordering::Acquire), cfg.slot_capacity);
        assert_eq!(callback.active_generation(), 1);

        // 3. Prepare and commit replacement gen 3!
        let _ = control
            .prepare_replacement_with_drop_counter(
                cfg,
                Some(Arc::clone(&gen3_drops)),
                |_latency| -> Result<_, &'static str> {
                    Ok(|req: &ClapBridgeRequest, resp: &mut ClapBridgeResponse| {
                        resp.left[..req.frame_count].fill(-0.6);
                        resp.right[..req.frame_count].fill(-0.6);
                        ClapWorkerResult::Ok
                    })
                },
            )
            .expect("prepare commit candidate");
        let committed_gen = control.commit_replacement().expect("commit replacement");
        assert!(committed_gen > 1);

        // Callback swaps on next block with zero drops on callback and de-click fade-out.
        let swap_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[1.0; 64],
                in_right: &[1.0; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(swap_out.generation, committed_gen);
        assert_eq!(
            gen1_drops.load(Ordering::Acquire),
            0,
            "gen 1 slots must NOT drop on the audio callback thread"
        );
        assert!(
            out_l[0] < 0.4 && out_l[0] > 0.3,
            "de-click fade-out from 0.4"
        );
        assert_eq!(out_l[31], 0.0);

        // Control reclaims retired gen 1 off-callback.
        let gen1_retirement = control.take_retired().expect("retired gen 1 ready");
        let gen1_report = gen1_retirement.join_and_reclaim();
        assert!(gen1_report.worker_joined);
        assert_eq!(gen1_report.reclaimed_slots, cfg.slot_capacity);
        assert_eq!(
            gen1_drops.load(Ordering::Acquire),
            cfg.slot_capacity,
            "100% of gen 1 slots dropped on control"
        );

        // New gen 3 produces audio smoothly with de-click fade-in.
        wait_for_worker_blocks(&control, 1);
        let gen3_out = callback.process_block(
            ClapBlockBuffers {
                in_left: &[1.0; 64],
                in_right: &[1.0; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(gen3_out.status, ClapResponseStatus::Ok);
        assert!(
            out_l[0] < 0.0 && out_l[0] > -0.1,
            "de-click fade-in to -0.6"
        );
        assert_eq!(out_l[31], -0.6);
        assert_eq!(out_l[63], -0.6);

        // Final teardown: 0 drops on retire_for_control, 100% drops on control join_and_reclaim.
        let retired_cb = callback.retire_for_control();
        assert_eq!(gen3_drops.load(Ordering::Acquire), 0);
        let final_report = control.into_retirement(retired_cb).join_and_reclaim();
        assert!(final_report.worker_joined);
        assert_eq!(final_report.reclaimed_slots, cfg.slot_capacity);
        assert_eq!(gen3_drops.load(Ordering::Acquire), cfg.slot_capacity);
    }

    #[test]
    fn worker_drop_joins_live_thread_and_error_messages_are_lowercase() {
        let cfg = test_config();
        let (_, _callback, worker_endpoint) =
            ClapBridgePair::new(cfg).expect("create pair").split();
        let exited = Arc::new(AtomicBool::new(false));
        struct ExitFlag(Arc<AtomicBool>);
        impl Drop for ExitFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let guard = ExitFlag(Arc::clone(&exited));
        let worker = ClapBridgeWorker::spawn(worker_endpoint, move |_req, _resp| {
            let _keep = &guard;
            ClapWorkerResult::Ok
        })
        .expect("spawn worker");
        assert!(!exited.load(Ordering::Acquire));
        drop(worker);
        assert!(
            exited.load(Ordering::Acquire),
            "Drop on ClapBridgeWorker must shut down and join the worker thread"
        );

        let errors = [
            ClapBridgeError::InvalidSampleRate(1),
            ClapBridgeError::InvalidBlockFrames(0),
            ClapBridgeError::LatencyExceedsLimit {
                requested: 99_999,
                max: CLAP_MAX_LATENCY_FRAMES,
            },
            ClapBridgeError::TailExceedsLimit {
                requested: 999_999,
                max: CLAP_MAX_TAIL_FRAMES,
            },
            ClapBridgeError::InvalidSlotCapacity(1),
            ClapBridgeError::EventCapacityExceeded,
            ClapBridgeError::WorkerSpawnFailed,
            ClapBridgeError::ReplacementAlreadyPrepared,
            ClapBridgeError::NoReplacementPrepared,
            ClapBridgeError::RetirementCapacityReached,
            ClapBridgeError::GenerationExhausted,
        ];
        for err in errors {
            let text = err.to_string();
            assert!(
                !text.chars().any(char::is_uppercase),
                "bridge error text must be lowercase: {text:?}"
            );
        }
    }

    #[test]
    fn callback_signaling_advances_epoch_without_unparking_worker() {
        let cfg = test_config();
        let (_control, mut callback, worker_endpoint) =
            ClapBridgePair::new(cfg).expect("create pair").split();
        let shared = Arc::clone(&worker_endpoint.shared);
        assert_eq!(shared.signal_epoch.load(Ordering::Acquire), 0);

        // Register a parked dummy thread to prove callback submission and
        // discontinuity signaling never call Thread::unpark().
        let woke_early = Arc::new(AtomicBool::new(false));
        let woke_clone = Arc::clone(&woke_early);
        let shared_clone = Arc::clone(&shared);
        let probe = thread::spawn(move || {
            let _ = shared_clone.worker_thread.set(thread::current());
            thread::park_timeout(Duration::from_millis(80));
            if !shared_clone.shutdown_requested.load(Ordering::Acquire) {
                woke_clone.store(true, Ordering::Release);
            }
        });
        while shared.worker_thread.get().is_none() {
            std::hint::spin_loop();
        }

        let in_l = [0.25_f32; 64];
        let in_r = [0.25_f32; 64];
        let mut out_l = [0.0_f32; 64];
        let mut out_r = [0.0_f32; 64];
        let mut out_events = ClapBridgeOutputEvents::new();
        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                out_left: &mut out_l,
                out_right: &mut out_r,
                in_events: &[],
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(shared.signal_epoch.load(Ordering::Acquire), 1);

        let _ = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                out_left: &mut out_l,
                out_right: &mut out_r,
                in_events: &[],
                out_events: &mut out_events,
            },
            TransportEvent::Stop,
        );
        assert!(shared.signal_epoch.load(Ordering::Acquire) >= 2);

        shared.shutdown_requested.store(true, Ordering::SeqCst);
        shared.unpark_for_shutdown_on_control();
        probe.join().expect("join probe");
        assert!(
            !woke_early.load(Ordering::Acquire),
            "audio callback must never unpark worker thread"
        );
    }

    #[test]
    fn worker_idle_backoff_escalates_and_resets_on_activity() {
        let start = Instant::now();
        let mut backoff = WorkerIdleBackoff::new_at(
            WORKER_ACTIVE_WINDOW,
            WORKER_ACTIVE_POLL,
            WORKER_IDLE_BACKOFF_SCHEDULE,
            start,
        );
        assert_eq!(backoff.next_wait_at(start), WORKER_ACTIVE_POLL);
        assert_eq!(
            backoff.next_wait_at(start + Duration::from_millis(249)),
            WORKER_ACTIVE_POLL
        );
        let idle = start + WORKER_ACTIVE_WINDOW;
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(1));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(2));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(4));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(8));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(16));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(16));

        backoff.record_activity_at(idle);
        assert_eq!(backoff.next_wait_at(idle), WORKER_ACTIVE_POLL);
    }

    #[test]
    fn config_sample_rate_matches_lattice_contract_bounds() {
        assert_eq!(CLAP_BRIDGE_MIN_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE);
        assert_eq!(CLAP_BRIDGE_MAX_SAMPLE_RATE, MAX_DEVICE_SAMPLE_RATE);
        for rate in [
            MIN_DEVICE_SAMPLE_RATE.saturating_sub(1),
            MAX_DEVICE_SAMPLE_RATE.saturating_add(1),
        ] {
            let mut cfg = test_config();
            cfg.sample_rate = rate;
            assert_eq!(
                cfg.validate(),
                Err(ClapBridgeError::InvalidSampleRate(rate))
            );
        }
        for rate in [MIN_DEVICE_SAMPLE_RATE, MAX_DEVICE_SAMPLE_RATE] {
            let mut cfg = test_config();
            cfg.sample_rate = rate;
            assert!(cfg.validate().is_ok());
        }
    }
}
