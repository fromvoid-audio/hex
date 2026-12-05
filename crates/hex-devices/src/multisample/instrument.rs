//! Registered native resident multisample instrument (`hex.instrument.multisample`).
//!
//! Distinct from `hex.instrument.sampler` (Simpler-equivalent single-sample
//! instrument): maps finite resident key-and-velocity zones (`1..=64` zones
//! across host-leased `DeviceResources`) with inclusive `[low_key, high_key]`
//! and `[low_velocity, high_velocity]` (`1..=127`) bounds, per-zone root pitch,
//! detune, gain, release, explicit deterministic overlap policies (`FirstMatch`,
//! `HighestRootProximity`, `LayerAll`), simultaneous same-note occurrences,
//! and bounded voice-limit with oldest-releasing voice stealing.
//!
//! # Ownership & Supported Persisted Schemas
//! - Original PCM and source leases stay exclusively with the host
//!   (`ResidentDeviceAssets` / `PreparedDeviceResources`). The opaque
//!   `NativeDeviceState` payload stores only authored zone metadata and
//!   references host assets strictly via `NativeDeviceState::asset_references()`.
//! - `PreparedMultisampleInstrumentRuntime` and `MultisampleInstrumentRuntime`
//!   are 100% fixed inline storage with zero heap children so
//!   `resource_factory_inline_bytes` and `fixed_storage_bytes` are exact and
//!   callbacks perform zero allocations or frees.
//! - **Supported persisted state versions:**
//!   - **v1 (`HMS1`, 20 bytes/zone):** historical key-zone-only schema from `#3468`.
//!     Migrated losslessly in memory to v2 (`low_velocity = 1`, `high_velocity = 127`)
//!     while preserving host gains and `asset_references`.
//!   - **v2 (`HMS2`, 24 bytes/zone, current):** key-plus-velocity zone schema from
//!     `#3480`.
//!   - Version 0 and versions > 2 are explicitly rejected (`UnsupportedStateVersion`).

use super::{
    MAX_SAMPLE_RATE, MAX_VELOCITY, MAX_VOICES, MAX_ZONES, MIN_SAMPLE_RATE, MIN_VELOCITY,
    MultisampleError, ZoneOverlapPolicy,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_DEVICE_ASSET_REFERENCES, ParameterDescriptor,
    ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};

pub const MULTISAMPLE_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.instrument.multisample");
pub const MULTISAMPLE_STATE_VERSION_V1: u32 = 1;
pub const MULTISAMPLE_STATE_VERSION: u32 = 2;
pub const MAX_INSTRUMENT_EVENTS: usize = 1024;
pub const DEFAULT_VOICE_LIMIT: u8 = 32;

const PAYLOAD_MAGIC_V1: [u8; 4] = *b"HMS1";
const PAYLOAD_MAGIC_V2: [u8; 4] = *b"HMS2";
const HEADER_BYTES: usize = 12;
const ZONE_BYTES_V1: usize = 20;
const ZONE_BYTES_V2: usize = 24;

/// Master linear output gain (`0.0..=4.0`).
pub const GAIN: ParameterId = ParameterId::from_static(1);
/// Overlap selection policy (`0 = first match`, `1 = highest root proximity`, `2 = layer all`).
pub const OVERLAP_POLICY: ParameterId = ParameterId::from_static(2);
/// Maximum simultaneous sounding voices (`1..=64`).
pub const VOICE_LIMIT: ParameterId = ParameterId::from_static(3);

const OVERLAP_LABELS: [&str; 3] = ["first match", "highest root proximity", "layer all"];

const DESCRIPTORS: [ParameterDescriptor; 3] = [
    ParameterDescriptor {
        id: GAIN,
        label: hex_lattice_contract::ParameterLabel::from_static("gain"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 4.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: OVERLAP_POLICY,
        label: hex_lattice_contract::ParameterLabel::from_static("overlap policy"),
        kind: ParameterKind::Choice {
            labels: &OVERLAP_LABELS,
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: VOICE_LIMIT,
        label: hex_lattice_contract::ParameterLabel::from_static("voice limit"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: MAX_VOICES as f32,
            unit: None,
        },
        default: ParameterValue::Float(DEFAULT_VOICE_LIMIT as f32),
        presentation: ParameterPresentation::Linear,
    },
];

fn overlap_to_u8(policy: ZoneOverlapPolicy) -> u8 {
    match policy {
        ZoneOverlapPolicy::FirstMatch => 0,
        ZoneOverlapPolicy::HighestRootProximity => 1,
        ZoneOverlapPolicy::LayerAll => 2,
    }
}

fn overlap_from_u8(raw: u8) -> Result<ZoneOverlapPolicy, DeviceContractError> {
    match raw {
        0 => Ok(ZoneOverlapPolicy::FirstMatch),
        1 => Ok(ZoneOverlapPolicy::HighestRootProximity),
        2 => Ok(ZoneOverlapPolicy::LayerAll),
        _ => Err(DeviceContractError::MalformedState),
    }
}

fn map_multisample_error(error: MultisampleError) -> DeviceContractError {
    match error {
        MultisampleError::InvalidLimits
        | MultisampleError::InvalidSampleRate
        | MultisampleError::InvalidZoneSpec
        | MultisampleError::OverlapLayerLimitExceeded => DeviceContractError::InvalidParameterValue,
        MultisampleError::EmptyZoneMap | MultisampleError::TooManyZones => {
            DeviceContractError::MalformedState
        }
        MultisampleError::MissingSource
        | MultisampleError::InvalidSource
        | MultisampleError::NonFiniteSample
        | MultisampleError::MemoryLimitExceeded
        | MultisampleError::SourceUnavailable => DeviceContractError::AssetResourcesUnavailable,
        MultisampleError::InvalidEventBatch
        | MultisampleError::EventCapacityExceeded
        | MultisampleError::VoiceCapacityExceeded => DeviceContractError::InvalidParameterValue,
    }
}

mod prepare;
mod render;
mod runtime;
mod state;
#[cfg(test)]
mod tests;

pub use prepare::{
    MULTISAMPLE_DEFINITION, MultisampleDefinition, PreparedMultisampleInstrumentRuntime,
};
pub use runtime::MultisampleInstrumentRuntime;
pub use state::MultisampleState;
