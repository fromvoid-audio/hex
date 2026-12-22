//! Configuration, error, event, slot, and diagnostics types for the CLAP realtime bridge.

use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE, is_supported_device_sample_rate,
};
use hex_plugin_host::clap::{
    CLAP_MAX_BLOCK_FRAMES, CLAP_MAX_INPUT_EVENTS, CLAP_MAX_LATENCY_FRAMES, CLAP_MAX_NOTE_PORTS,
    CLAP_MAX_OUTPUT_EVENTS, CLAP_MAX_TAIL_FRAMES, ClapInputEvent, ClapLatencyMetadata,
    ClapOutputEvent,
};
use std::fmt;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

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

pub(super) const SENTINEL_OUTPUT_EVENT: ClapOutputEvent = ClapOutputEvent::ParamAck {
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

/// One callback can consume the whole FIFO, spanning multiple worker responses.
pub(super) const OUTPUT_FIFO_EVENT_CAPACITY: usize = CLAP_MAX_OUTPUT_EVENTS * 2;

/// A worker can push one block of events. A callback can return the full FIFO.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClapBridgeOutputEvents {
    events: [ClapOutputEvent; OUTPUT_FIFO_EVENT_CAPACITY],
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
            events: [SENTINEL_OUTPUT_EVENT; OUTPUT_FIFO_EVENT_CAPACITY],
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
        self.copy_from_fifo(other.as_slice());
    }

    pub(super) fn copy_from_fifo(&mut self, events: &[ClapOutputEvent]) {
        self.events[..events.len()].copy_from_slice(events);
        self.len = events.len();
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

    pub(super) fn clear_header(&mut self) {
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
    pub(super) fn new(drop_counter: Option<Arc<AtomicUsize>>) -> Box<Self> {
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

pub(super) fn validate_input_events(events: &[ClapInputEvent], frames: usize) -> bool {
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

pub(super) fn validate_output_events(events: &ClapBridgeOutputEvents, frames: usize) -> bool {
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
