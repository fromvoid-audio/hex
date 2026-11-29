//! Bounded nested native Audio Rack with latency-compensated parallel sum.
//!
//! An Audio Rack owns two ordered serial effect branches (`AUDIO_RACK_BRANCH_COUNT == 2`)
//! prepared through the existing `NativeDeviceRegistry` (never a parallel registry)
//! and summed in exact phase alignment by delaying the lower-latency branch by
//! `rack_latency_frames - branch_latency_frames`.
//!
//! Nesting is explicitly bounded at `AUDIO_RACK_MAX_DEPTH == 2`: an outer Audio
//! Rack branch may host up to `AUDIO_RACK_MAX_NESTED_RACKS_PER_BRANCH` nested
//! depth-2 Audio Racks inline with serial leaf devices. Deeper nesting
//! (`depth > 2`), duplicate rack/branch/device identities across levels
//! (self-reference/cycles), unknown latencies, and budget overflows are rejected
//! atomically on control before touching active state. All branch chains, nested
//! racks, compensation delay rings, rack-bypass dry delays, and block scratch
//! buffers are preallocated on control so callback rendering performs zero
//! allocations, locks, I/O, or final drops.

mod history;
mod macros;
mod runtime;
mod spec;
#[cfg(test)]
mod tests;

pub use history::{AudioRackEdit, AudioRackHistory};
pub use macros::{
    AUDIO_RACK_MAX_MACROS, AUDIO_RACK_MAX_MAPPINGS_PER_MACRO, AUDIO_RACK_MAX_VARIATION_NAME_BYTES,
    AUDIO_RACK_MAX_VARIATIONS, AudioRackMacroMapping, AudioRackMacroPolarity,
    AudioRackMacroPrecedence, AudioRackMacroSpec, AudioRackMacroTarget, AudioRackMacroVariation,
    AudioRackMacroVariationEntry, ResolvedMacroAssignment, resolve_rack_macros_on_control,
};
pub use runtime::AudioRackRuntime;
pub use spec::{AudioRackBranchSpec, AudioRackDeviceSpec, AudioRackSpec};

use crate::{MAX_MAIN_PASS_DELAY_FRAMES, MAX_PROCESSOR_BANK_RUNTIME_BYTES};
use hex_lattice_contract::{DeviceContractError, DeviceTypeId};
use std::fmt;

/// Reserved native device type identifier for an Audio Rack.
pub const AUDIO_RACK_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rack.audio");
/// Prior flat-only wire format version migrated cleanly to `AUDIO_RACK_STATE_VERSION`.
pub const AUDIO_RACK_STATE_VERSION_V1_FLAT: u32 = 1;
/// Prior depth-2 nested wire format version (without macros) migrated cleanly to v4.
pub const AUDIO_RACK_STATE_VERSION_V2_NESTED: u32 = 2;
/// Prior macro-mapping wire format version (without variations) migrated cleanly to v4.
pub const AUDIO_RACK_STATE_VERSION_V3_MACROS: u32 = 3;
/// Current persisted wire format version supporting depth-2 nested racks, macro
/// mappings, and named macro variations.
pub const AUDIO_RACK_STATE_VERSION: u32 = 4;
const AUDIO_RACK_STATE_MAGIC: &[u8; 4] = b"HXAR";
/// Fixed parallel branch count for this bounded Audio Rack contract.
pub const AUDIO_RACK_BRANCH_COUNT: usize = 2;
/// Explicit nesting ceiling: outer Audio Rack (depth 1) may host nested Audio
/// Racks (depth 2) whose branches contain flat serial devices only.
pub const AUDIO_RACK_MAX_DEPTH: usize = 2;
/// Maximum serial effect devices admitted in one branch.
pub const AUDIO_RACK_MAX_DEVICES_PER_BRANCH: usize = 16;
/// Maximum nested Audio Racks admitted inside one outer branch.
pub const AUDIO_RACK_MAX_NESTED_RACKS_PER_BRANCH: usize = 2;
/// Maximum total device slots across an entire nested Audio Rack tree.
pub const AUDIO_RACK_MAX_TOTAL_DEVICES: usize = 64;
/// Maximum per-branch latency compensation delay in frames.
pub const AUDIO_RACK_MAX_COMPENSATION_DELAY_FRAMES: u32 = MAX_MAIN_PASS_DELAY_FRAMES;
/// Maximum audio block length admitted by preallocated rack scratch storage.
pub const AUDIO_RACK_MAX_BLOCK_FRAMES: usize = 4_096;
/// Default combined runtime + scratch byte ceiling for one Audio Rack tree.
pub const AUDIO_RACK_MAX_PAIR_BYTES: usize = MAX_PROCESSOR_BANK_RUNTIME_BYTES;
/// Maximum linear branch gain (`+12 dB`).
pub const AUDIO_RACK_MAX_BRANCH_GAIN: f32 = 4.0;
/// Default work ceiling per block across outer and nested stages.
pub const AUDIO_RACK_MAX_WORK_UNITS_PER_BLOCK: usize =
    (AUDIO_RACK_MAX_TOTAL_DEVICES + 16) * AUDIO_RACK_MAX_BLOCK_FRAMES;

/// Caller-supplied finite ceilings validated on control before preparing a rack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioRackLimits {
    pub max_pair_bytes: usize,
    pub max_devices_per_branch: usize,
    pub max_depth: usize,
    pub max_nested_racks_per_branch: usize,
    pub max_compensation_delay_frames: u32,
    pub max_block_frames: usize,
    pub max_work_units_per_block: usize,
}

impl Default for AudioRackLimits {
    fn default() -> Self {
        Self {
            max_pair_bytes: AUDIO_RACK_MAX_PAIR_BYTES,
            max_devices_per_branch: AUDIO_RACK_MAX_DEVICES_PER_BRANCH,
            max_depth: AUDIO_RACK_MAX_DEPTH,
            max_nested_racks_per_branch: AUDIO_RACK_MAX_NESTED_RACKS_PER_BRANCH,
            max_compensation_delay_frames: AUDIO_RACK_MAX_COMPENSATION_DELAY_FRAMES,
            max_block_frames: AUDIO_RACK_MAX_BLOCK_FRAMES,
            max_work_units_per_block: AUDIO_RACK_MAX_WORK_UNITS_PER_BLOCK,
        }
    }
}

/// Errors reported by Audio Rack validation, preparation, history, or rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioRackError {
    InvalidSampleRate,
    InvalidGain,
    DuplicateRackId,
    DuplicateBranchId,
    DuplicateDeviceId,
    RecursionProhibited,
    BranchDeviceCapacityExceeded,
    NestedRackCapacityExceeded,
    UnknownBranchLatency,
    CompensationDelayExceeded,
    RuntimeBudgetExceeded,
    WorkBudgetExceeded,
    AllocationFailed,
    BlockNotStarted,
    BlockTooLarge,
    InvalidEditIndex,
    UnknownTargetId,
    InvalidNestedState,
    DuplicateMacroId,
    InvalidMacroValue,
    InvalidMacroRange,
    MacroCapacityExceeded,
    MacroMappingCapacityExceeded,
    DuplicateMacroTarget,
    InvalidMacroTarget,
    UnsupportedMacroTarget,
    DuplicateVariationId,
    InvalidVariationName,
    VariationCapacityExceeded,
    InvalidVariationEntry,
    DeviceContract(DeviceContractError),
}

impl AudioRackError {
    /// Allocation-free lowercase diagnostic message.
    pub const fn diagnostic_message(self) -> &'static str {
        match self {
            Self::InvalidSampleRate => "audio rack sample rate is out of range",
            Self::InvalidGain => "audio rack branch gain must be finite and within range",
            Self::DuplicateRackId => {
                "audio rack hierarchy must not repeat rack identities or cycle"
            }
            Self::DuplicateBranchId => "audio rack branches must have distinct identities",
            Self::DuplicateDeviceId => "audio rack child devices must have distinct identities",
            Self::RecursionProhibited => "nested audio rack exceeds maximum nesting depth",
            Self::BranchDeviceCapacityExceeded => "audio rack branch device limit is exceeded",
            Self::NestedRackCapacityExceeded => "audio rack branch nested rack limit is exceeded",
            Self::UnknownBranchLatency => "audio rack child device has unknown algorithmic latency",
            Self::CompensationDelayExceeded => {
                "audio rack branch latency difference exceeds compensation delay limit"
            }
            Self::RuntimeBudgetExceeded => "audio rack runtime exceeds caller storage budget",
            Self::WorkBudgetExceeded => "audio rack exceeds caller block work budget",
            Self::AllocationFailed => "audio rack control-side allocation failed",
            Self::BlockNotStarted => "audio rack transactional block was not started",
            Self::BlockTooLarge => "audio rack block length exceeds preallocated scratch capacity",
            Self::InvalidEditIndex => "audio rack edit target index is out of range",
            Self::UnknownTargetId => "audio rack edit target identity was not found",
            Self::InvalidNestedState => {
                "audio rack state payload is malformed or unsupported version"
            }
            Self::DuplicateMacroId => "audio rack macros must have distinct identities",
            Self::InvalidMacroValue => "audio rack macro value must be finite within 0..=1",
            Self::InvalidMacroRange => {
                "audio rack macro mapping range must satisfy 0 <= min <= max <= 1"
            }
            Self::MacroCapacityExceeded => "audio rack macro limit is exceeded",
            Self::MacroMappingCapacityExceeded => "audio rack macro mapping limit is exceeded",
            Self::DuplicateMacroTarget => {
                "audio rack parameter target may not be mapped twice in the same rack"
            }
            Self::InvalidMacroTarget => "audio rack macro target device is missing or invalid",
            Self::UnsupportedMacroTarget => {
                "audio rack macro target parameter is unknown, read-only, or structural"
            }
            Self::DuplicateVariationId => "audio rack variations must have distinct identities",
            Self::InvalidVariationName => {
                "audio rack variation name must be non-empty and within length limit"
            }
            Self::VariationCapacityExceeded => "audio rack variation limit is exceeded",
            Self::InvalidVariationEntry => {
                "audio rack variation references a missing, stale, or duplicate macro"
            }
            Self::DeviceContract(_) => "audio rack child device contract failed",
        }
    }
}

impl fmt::Display for AudioRackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.diagnostic_message())
    }
}

impl std::error::Error for AudioRackError {}

impl From<DeviceContractError> for AudioRackError {
    fn from(error: DeviceContractError) -> Self {
        Self::DeviceContract(error)
    }
}
