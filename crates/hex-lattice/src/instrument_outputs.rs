//! Bounded typed native instrument multi-output port descriptors, routing, PDC,
//! atomic history, and zero-allocation callback router.
//!
//! Single-output native instruments continue to expose only `MAIN_STEREO` (never
//! decorative ports) and retain the existing shared-source receiver path.
//! Multi-output native instruments (up to `MAX_NATIVE_OUTPUT_PORTS == 2` stereo
//! outputs, e.g., Drum Rack main + aux buses) declare explicit port descriptors
//! and route each port to validated `Track`, `Return`, or `Unconnected`
//! destinations with bounded fanout, cycle refusal, exact PDC compensation,
//! atomic Undo/Redo history, strict binary snapshot encoding, and zero callback
//! allocations.

#[cfg(test)]
mod tests;

use crate::{
    DeviceResources, MAX_MAIN_PASS_DELAY_FRAMES, NativeInstrumentClock, NativeInstrumentEvent,
    NativeInstrumentRuntimeError, StereoFrame,
};
use std::{
    fmt,
    num::{NonZeroU32, NonZeroU64},
};

/// Maximum stereo output ports supported by one bounded native instrument.
pub const MAX_NATIVE_OUTPUT_PORTS: usize = 2;
/// Maximum simultaneous destinations one output port may fan out to.
pub const MAX_NATIVE_OUTPUT_FANOUT_PER_PORT: usize = 4;
/// Maximum total configured routes across all ports of one source.
pub const MAX_NATIVE_OUTPUT_ROUTES: usize =
    MAX_NATIVE_OUTPUT_PORTS * MAX_NATIVE_OUTPUT_FANOUT_PER_PORT;
/// Maximum registered graph destinations validated per routing plan.
pub const MAX_NATIVE_OUTPUT_DESTINATIONS: usize = 64;
/// Maximum graph edges traversed during cycle detection.
pub const MAX_NATIVE_OUTPUT_GRAPH_EDGES: usize = 256;
/// Maximum per-route PDC compensation delay in frames.
pub const MAX_NATIVE_OUTPUT_COMPENSATION_DELAY_FRAMES: u32 = MAX_MAIN_PASS_DELAY_FRAMES;
/// Maximum block size admitted by preallocated router scratch storage.
pub const MAX_NATIVE_OUTPUT_BLOCK_FRAMES: usize = 4_096;
/// Maximum linear route gain (`+12 dB`).
pub const MAX_NATIVE_OUTPUT_ROUTE_GAIN: f32 = 4.0;
/// Current strict binary persistence format version for multi-output plans.
pub const NATIVE_MULTI_OUTPUT_PLAN_VERSION: u32 = 1;
const PLAN_MAGIC: &[u8; 4] = b"HXMO";

/// Stable non-zero identifier for one native instrument output port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeOutputPortId(NonZeroU32);

impl NativeOutputPortId {
    pub const MAIN_STEREO: Self = Self(NonZeroU32::MIN);
    pub const AUX_STEREO: Self = Self(NonZeroU32::MIN.saturating_add(1));

    pub const fn new(id: NonZeroU32) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Explicit channel layout for a native instrument output port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeOutputChannelLayout {
    Stereo,
}

/// Static descriptor for one native instrument output port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeOutputPortDescriptor {
    pub id: NativeOutputPortId,
    pub label: &'static str,
    pub layout: NativeOutputChannelLayout,
    pub algorithmic_latency_frames: u32,
}

/// Explicit routing destination for a native instrument output port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeOutputDestination {
    Track(NonZeroU64),
    Return(NonZeroU64),
    Unconnected,
}

/// Validated graph destination metadata supplied on control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeOutputDestinationInfo {
    pub destination: NativeOutputDestination,
    pub latency_frames: u32,
}

/// Directed audio routing edge used for cycle detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeGraphEdge {
    pub from: NativeOutputDestination,
    pub to: NativeOutputDestination,
}

/// Control-side graph snapshot against which a multi-output plan is validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeMultiOutputTopology {
    /// Track hosting the multi-output source; routing back into this node
    /// directly or transitively is rejected as a cycle.
    pub source_host: NativeOutputDestination,
    pub destinations: Vec<NativeOutputDestinationInfo>,
    pub edges: Vec<NativeGraphEdge>,
}

/// One typed multi-output route from `(source_id, port_id)` to a destination.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeMultiOutputRoute {
    pub route_id: NonZeroU64,
    pub source_id: NonZeroU64,
    pub port_id: NativeOutputPortId,
    pub destination: NativeOutputDestination,
    pub gain: f32,
    pub enabled: bool,
}

/// Finite caller-supplied limits validated on control before preparing a router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeMultiOutputLimits {
    pub max_pair_bytes: usize,
    pub max_fanout_per_port: usize,
    pub max_routes: usize,
    pub max_compensation_delay_frames: u32,
    pub max_block_frames: usize,
    pub max_work_units_per_block: usize,
}

impl Default for NativeMultiOutputLimits {
    fn default() -> Self {
        Self {
            max_pair_bytes: 2 * 1024 * 1024,
            max_fanout_per_port: MAX_NATIVE_OUTPUT_FANOUT_PER_PORT,
            max_routes: MAX_NATIVE_OUTPUT_ROUTES,
            max_compensation_delay_frames: MAX_NATIVE_OUTPUT_COMPENSATION_DELAY_FRAMES,
            max_block_frames: MAX_NATIVE_OUTPUT_BLOCK_FRAMES,
            max_work_units_per_block: MAX_NATIVE_OUTPUT_ROUTES * MAX_NATIVE_OUTPUT_BLOCK_FRAMES * 4,
        }
    }
}

/// Errors reported on invalid descriptors, stale/deleted/cyclic/saturated routes,
/// persistence corruption, or callback contract violations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiOutputRoutingError {
    InvalidPortDescriptors,
    InvalidLimits,
    StaleSourceIdentity,
    UnknownPort,
    UnknownDestination,
    DuplicateRouteId,
    DuplicateRoute,
    CyclicRoute,
    FanoutBudgetExceeded,
    OutputBudgetExceeded,
    InvalidGain,
    CompensationDelayExceeded,
    RuntimeBudgetExceeded,
    WorkBudgetExceeded,
    AllocationFailed,
    BlockNotStarted,
    BlockTooLarge,
    PortBufferMismatch,
    MissingDestinationBuffer,
    RouteNotFound,
    MalformedPlanBytes,
    UnsupportedPlanVersion,
}

impl MultiOutputRoutingError {
    /// Allocation-free lowercase diagnostic message.
    pub const fn diagnostic_message(self) -> &'static str {
        match self {
            Self::InvalidPortDescriptors => "native output port descriptors are invalid",
            Self::InvalidLimits => "native multi-output routing limits are invalid",
            Self::StaleSourceIdentity => "route references a stale or mismatched source identity",
            Self::UnknownPort => "route references an unknown native output port",
            Self::UnknownDestination => "route references a missing or deleted destination",
            Self::DuplicateRouteId => "multi-output plan contains duplicate route identities",
            Self::DuplicateRoute => "multi-output plan contains duplicate port-destination routes",
            Self::CyclicRoute => "multi-output route would create an audio feedback cycle",
            Self::FanoutBudgetExceeded => "output port fanout exceeds configured limit",
            Self::OutputBudgetExceeded => "multi-output route count exceeds configured limit",
            Self::InvalidGain => "multi-output route gain must be finite and within range",
            Self::CompensationDelayExceeded => {
                "multi-output latency difference exceeds compensation delay limit"
            }
            Self::RuntimeBudgetExceeded => "multi-output router exceeds caller storage budget",
            Self::WorkBudgetExceeded => "multi-output router exceeds caller block work budget",
            Self::AllocationFailed => "multi-output router control allocation failed",
            Self::BlockNotStarted => "multi-output router transactional block was not started",
            Self::BlockTooLarge => {
                "multi-output block length exceeds preallocated scratch capacity"
            }
            Self::PortBufferMismatch => "multi-output port input slice count or length mismatches",
            Self::MissingDestinationBuffer => {
                "multi-output destination buffer is missing or mismatched"
            }
            Self::RouteNotFound => "multi-output route identity was not found",
            Self::MalformedPlanBytes => "multi-output routing plan bytes are malformed",
            Self::UnsupportedPlanVersion => "multi-output routing plan version is unsupported",
        }
    }
}

impl fmt::Display for MultiOutputRoutingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.diagnostic_message())
    }
}

impl std::error::Error for MultiOutputRoutingError {}

/// Validate native instrument output port descriptors (1..=2 sorted unique IDs,
/// lowercase labels, bounded latency, no decorative ports).
pub fn validate_output_port_descriptors(
    ports: &[NativeOutputPortDescriptor],
) -> Result<(), MultiOutputRoutingError> {
    if ports.is_empty() || ports.len() > MAX_NATIVE_OUTPUT_PORTS {
        return Err(MultiOutputRoutingError::InvalidPortDescriptors);
    }
    let mut prev_id = 0_u32;
    for port in ports {
        let raw = port.id.get();
        if raw <= prev_id
            || port.label.is_empty()
            || port.label.len() > 64
            || port.label.trim() != port.label
            || port
                .label
                .chars()
                .any(|c| c.is_control() || c.is_uppercase())
            || port.algorithmic_latency_frames > MAX_NATIVE_OUTPUT_COMPENSATION_DELAY_FRAMES
        {
            return Err(MultiOutputRoutingError::InvalidPortDescriptors);
        }
        prev_id = raw;
    }
    Ok(())
}

mod history;
mod plan;
mod router;

pub use history::{NativeMultiOutputEdit, NativeMultiOutputHistory};
pub use plan::NativeMultiOutputPlan;
pub use router::{
    MultiOutputDestinationBuffer, MultiOutputInstrumentRuntime, PreparedMultiOutputRouter,
};
