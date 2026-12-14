//! Bounded nested native Instrument Rack for one retained native source
//! (`INSTRUMENT_RACK_MAX_DEPTH == 2`).
//!
//! Fans a single host event stream (`NativeInstrumentEvent` with stable
//! `occurrence_id`s, paired note-offs, MPE, and shared controller events) to two
//! independent native instrument branches (or bounded depth-2 nested Instrument
//! Racks) prepared through the existing `NativeInstrumentRegistry` (no parallel
//! registry, no per-track clones), aligns branch algorithmic latencies across
//! levels with exact-capacity control-allocated delay rings, and sums weighted
//! branch outputs once.
//!
//! Nesting is explicitly bounded at `INSTRUMENT_RACK_MAX_DEPTH == 2`: deeper
//! nesting (`depth > 2`), duplicate rack/branch/device identities across levels
//! (cycles/self-reference), and budget overflows are refused on control before
//! touching active state. All child runtimes, delay rings, and chunk scratch
//! buffers are allocated on control; callback processing performs zero
//! allocations, locks, I/O, or final drops.

mod definition;
mod delay;
mod runtime;
mod spec;
#[cfg(test)]
mod tests;

pub use definition::InstrumentRackDefinition;
use definition::{BranchDeviceResources, InstrumentRackZoneRetargetProof};
use delay::RackCompensationDelay;
pub use runtime::InstrumentRackRuntime;
#[cfg(test)]
use runtime::shift_event_offset;
use runtime::{BranchRuntime, RoutedOccurrence};
pub use spec::{
    InstrumentRackBranchSpec, InstrumentRackOverlapPolicy, InstrumentRackSpec, InstrumentRackZone,
};

use crate::{
    DevicePreparationContext, DeviceResourceView, DeviceResources,
    InstrumentHistoryRetargetPreparation, MAX_MAIN_PASS_DELAY_FRAMES, MutableInstrumentRuntime,
    NativeInstrumentClock, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentOccurrenceGain, NativeInstrumentRegistry, NativeInstrumentRuntimeError,
    NativeInstrumentRuntimeLimits, OffsetClock, PreparedAnalyticNote,
    PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
    SamplePlayhead, StereoFrame,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceContractError, DeviceTypeId,
    MAX_DEVICE_ASSET_REFERENCES, MAX_NATIVE_DEVICE_STATE_BYTES, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation,
    ParameterValue,
};
use std::{any::Any, num::NonZeroU64};

/// Reserved native instrument type ID for a bounded two-branch Instrument Rack.
pub const INSTRUMENT_RACK_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rack.instrument");
/// Prior v1 wire format (full-range layer routing) migrated cleanly to v2.
pub const INSTRUMENT_RACK_STATE_VERSION_V1: u32 = 1;
/// v2 wire format adding per-branch key/velocity zones and overlap policy.
pub const INSTRUMENT_RACK_STATE_VERSION: u32 = 2;
/// v3 wire format extending v2 with per-branch child asset references so
/// asset-backed instruments (such as Sampler) can be hosted inside an
/// Instrument Rack. Encoded automatically whenever any branch carries asset
/// references; asset-free racks continue encoding as v2.
pub const INSTRUMENT_RACK_STATE_VERSION_V3: u32 = 3;
pub const INSTRUMENT_RACK_RUNTIME_VERSION: u32 = 2;
pub const INSTRUMENT_RACK_BRANCH_COUNT: usize = 2;
/// Explicit nesting ceiling: outer Instrument Rack (depth 1) may host nested
/// Instrument Racks (depth 2) whose branches contain flat native instruments only.
pub const INSTRUMENT_RACK_MAX_DEPTH: usize = 2;
pub const INSTRUMENT_RACK_MAX_BRANCH_GAIN: f32 = 4.0;
pub const INSTRUMENT_RACK_MAX_COMPENSATION_DELAY_FRAMES: u32 = MAX_MAIN_PASS_DELAY_FRAMES;
pub const INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK: usize = 259;
pub const INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES: usize = 64;
const INSTRUMENT_RACK_CHUNK_FRAMES: usize = 256;
const RACK_STATE_MAGIC: &[u8; 4] = b"HXRK";

pub const PARAM_BRANCH_1_GAIN: ParameterId = ParameterId::from_static(1);
pub const PARAM_BRANCH_1_BYPASS: ParameterId = ParameterId::from_static(2);
pub const PARAM_BRANCH_2_GAIN: ParameterId = ParameterId::from_static(3);
pub const PARAM_BRANCH_2_BYPASS: ParameterId = ParameterId::from_static(4);

const DESCRIPTORS: [ParameterDescriptor; 4] = [
    ParameterDescriptor {
        id: PARAM_BRANCH_1_GAIN,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 1 gain"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: INSTRUMENT_RACK_MAX_BRANCH_GAIN,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: PARAM_BRANCH_1_BYPASS,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 1 bypass"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: PARAM_BRANCH_2_GAIN,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 2 gain"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: INSTRUMENT_RACK_MAX_BRANCH_GAIN,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: PARAM_BRANCH_2_BYPASS,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 2 bypass"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
];
