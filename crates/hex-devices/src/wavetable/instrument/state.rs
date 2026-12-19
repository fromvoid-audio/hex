//! Parameter descriptors, payload codec, and validated state for `hex.instrument.wavetable`.

use crate::wavetable::{MIN_FRAME_SIZE, WavetableError, WavetableInterpolation, WavetableLimits};
use hex_lattice_contract::{
    DeviceAssetReference, DeviceAssetSlot, DeviceContractError, DeviceTypeId, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};

pub const WAVETABLE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.wavetable");
pub const WAVETABLE_STATE_VERSION: u32 = 2;
pub const MAX_WAVETABLE_VOICES: usize = 32;
pub const DEFAULT_WAVETABLE_VOICES: u8 = 16;
pub const DEFAULT_WAVETABLE_FRAME_SIZE: u16 = 256;
pub const MAX_WAVETABLE_EVENTS: usize = 1024;
pub(super) const DEFAULT_MAX_EVENTS_PER_BLOCK: usize = 259;

const PAYLOAD_MAGIC_V1: [u8; 4] = *b"HWT1";
pub(super) const PAYLOAD_BYTES: usize = 28;

/// Normalized table morph position (`0.0..=1.0`).
pub const TABLE_POSITION: ParameterId = ParameterId::from_static(1);
/// Master linear output gain (`0.0..=4.0`).
pub const GAIN: ParameterId = ParameterId::from_static(2);
/// Linear amplitude attack time in seconds (`0.0..=10.0 s`).
pub const ATTACK: ParameterId = ParameterId::from_static(3);
/// Linear amplitude release time in seconds (`0.0..=10.0 s`).
pub const RELEASE: ParameterId = ParameterId::from_static(4);
/// Intra-cycle waveform interpolation (`0 = linear`, `1 = cubic hermite`).
pub const INTERPOLATION: ParameterId = ParameterId::from_static(5);
/// Bounded voice count (`1..=32`).
pub const VOICE_LIMIT: ParameterId = ParameterId::from_static(6);

const INTERPOLATION_LABELS: [&str; 2] = ["linear", "cubic hermite"];

pub(super) const DESCRIPTORS: [ParameterDescriptor; 6] = [
    ParameterDescriptor {
        id: TABLE_POSITION,
        label: hex_lattice_contract::ParameterLabel::from_static("table position"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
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
        id: ATTACK,
        label: hex_lattice_contract::ParameterLabel::from_static("attack"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 10.0,
            unit: Some("s"),
        },
        default: ParameterValue::Float(0.002),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: RELEASE,
        label: hex_lattice_contract::ParameterLabel::from_static("release"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 10.0,
            unit: Some("s"),
        },
        default: ParameterValue::Float(0.02),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: INTERPOLATION,
        label: hex_lattice_contract::ParameterLabel::from_static("interpolation"),
        kind: ParameterKind::Choice {
            labels: &INTERPOLATION_LABELS,
        },
        default: ParameterValue::Choice(1),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: VOICE_LIMIT,
        label: hex_lattice_contract::ParameterLabel::from_static("voice limit"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: MAX_WAVETABLE_VOICES as f32,
            unit: None,
        },
        default: ParameterValue::Float(DEFAULT_WAVETABLE_VOICES as f32),
        presentation: ParameterPresentation::Linear,
    },
];

pub(super) fn interp_to_u8(mode: WavetableInterpolation) -> u8 {
    match mode {
        WavetableInterpolation::Linear => 0,
        WavetableInterpolation::CubicHermite => 1,
    }
}

pub(super) fn interp_from_u8(raw: u8) -> Result<WavetableInterpolation, DeviceContractError> {
    match raw {
        0 => Ok(WavetableInterpolation::Linear),
        1 => Ok(WavetableInterpolation::CubicHermite),
        _ => Err(DeviceContractError::MalformedState),
    }
}

pub(super) fn map_wavetable_error(error: WavetableError) -> DeviceContractError {
    match error {
        WavetableError::InvalidLimits
        | WavetableError::InvalidSampleRate
        | WavetableError::InvalidFrameSize
        | WavetableError::InvalidOscillatorSettings
        | WavetableError::WorkLimitExceeded => DeviceContractError::InvalidParameterValue,
        WavetableError::InvalidIdentity
        | WavetableError::UnalignedFrameCount
        | WavetableError::TableCountOutOfBounds
        | WavetableError::MemoryLimitExceeded
        | WavetableError::NonFiniteSample
        | WavetableError::SourceUnavailable => DeviceContractError::AssetResourcesUnavailable,
    }
}

/// Only explicitly selected factory patches may render without media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavetableSource {
    Empty,
    BasicShapes,
    Asset(DeviceAssetSlot),
}
impl WavetableSource {
    pub fn slot(self) -> Option<DeviceAssetSlot> {
        match self {
            Self::Asset(slot) => Some(slot),
            Self::Empty | Self::BasicShapes => None,
        }
    }
}

/// Authored scalar state for `hex.instrument.wavetable` (no PCM or leases).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavetableState {
    pub source: WavetableSource,
    pub frame_size: u16,
    pub table_position: f32,
    pub gain: f32,
    pub attack_seconds: f32,
    pub release_seconds: f32,
    pub interpolation: WavetableInterpolation,
    pub voice_limit: u8,
}

impl WavetableState {
    /// Explicit empty silent state (unbound slot, 0 asset references).
    pub const fn empty() -> Self {
        Self {
            source: WavetableSource::Empty,
            frame_size: DEFAULT_WAVETABLE_FRAME_SIZE,
            table_position: 0.0,
            gain: 1.0,
            attack_seconds: 0.002,
            release_seconds: 0.02,
            interpolation: WavetableInterpolation::CubicHermite,
            voice_limit: DEFAULT_WAVETABLE_VOICES,
        }
    }

    pub fn validate(self) -> Result<(), DeviceContractError> {
        let frame_size = usize::from(self.frame_size);
        if (self.source == WavetableSource::BasicShapes
            && self.frame_size != DEFAULT_WAVETABLE_FRAME_SIZE)
            || !(MIN_FRAME_SIZE..=WavetableLimits::DEFAULT.max_frame_size).contains(&frame_size)
            || !frame_size.is_power_of_two()
        {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.table_position.is_finite() || !(0.0..=1.0).contains(&self.table_position) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.gain.is_finite() || !(0.0..=4.0).contains(&self.gain) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.attack_seconds.is_finite() || !(0.0..=10.0).contains(&self.attack_seconds) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.release_seconds.is_finite() || !(0.0..=10.0).contains(&self.release_seconds) {
            return Err(DeviceContractError::MalformedState);
        }
        if self.voice_limit == 0 || usize::from(self.voice_limit) > MAX_WAVETABLE_VOICES {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(())
    }

    pub fn encode_payload(self) -> Result<Vec<u8>, DeviceContractError> {
        self.validate()?;
        let mut out = Vec::new();
        out.try_reserve_exact(PAYLOAD_BYTES)
            .map_err(|_| DeviceContractError::MalformedState)?;
        out.extend_from_slice(if self.source == WavetableSource::BasicShapes {
            b"HWF2"
        } else {
            b"HWT2"
        });
        out.push(interp_to_u8(self.interpolation));
        out.push(self.voice_limit);
        out.extend_from_slice(&self.frame_size.to_le_bytes());
        let raw_slot = self.source.slot().map_or(0_u32, DeviceAssetSlot::value);
        out.extend_from_slice(&raw_slot.to_le_bytes());
        out.extend_from_slice(&self.table_position.to_le_bytes());
        out.extend_from_slice(&self.gain.to_le_bytes());
        out.extend_from_slice(&self.attack_seconds.to_le_bytes());
        out.extend_from_slice(&self.release_seconds.to_le_bytes());
        Ok(out)
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, DeviceContractError> {
        Self::decode_versioned(WAVETABLE_STATE_VERSION, payload)
    }

    pub fn decode_versioned(version: u32, payload: &[u8]) -> Result<Self, DeviceContractError> {
        let factory = match (version, payload.get(..4)) {
            (1, Some(magic)) if magic == PAYLOAD_MAGIC_V1 => false,
            (2, Some(b"HWT2")) => false,
            (2, Some(b"HWF2")) => true,
            (1 | 2, _) => return Err(DeviceContractError::MalformedState),
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if payload.len() != PAYLOAD_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let interpolation = interp_from_u8(payload[4])?;
        let voice_limit = payload[5];
        let frame_size = u16::from_le_bytes([payload[6], payload[7]]);
        let raw_slot = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
        let source = match (factory, raw_slot) {
            (true, 0) => WavetableSource::BasicShapes,
            (true, _) => return Err(DeviceContractError::MalformedState),
            (false, 0) => WavetableSource::Empty,
            (false, id) => WavetableSource::Asset(
                DeviceAssetSlot::new(id).map_err(|_| DeviceContractError::MalformedState)?,
            ),
        };
        let table_position =
            f32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
        let gain = f32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
        let attack_seconds =
            f32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
        let release_seconds =
            f32::from_le_bytes([payload[24], payload[25], payload[26], payload[27]]);
        let state = Self {
            source,
            frame_size,
            table_position,
            gain,
            attack_seconds,
            release_seconds,
            interpolation,
            voice_limit,
        };
        state.validate()?;
        Ok(state)
    }

    pub fn to_native(self) -> Result<NativeDeviceState, DeviceContractError> {
        let payload = self.encode_payload()?;
        NativeDeviceState::new(WAVETABLE_TYPE_ID, WAVETABLE_STATE_VERSION, payload)
    }

    /// Encode bound wavetable state with its single validated host `DeviceAssetReference`.
    pub fn to_native_with_asset(
        self,
        reference: DeviceAssetReference,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if self.source.slot() != Some(reference.slot) {
            return Err(DeviceContractError::MalformedState);
        }
        self.to_native()?.with_asset_references(vec![reference])
    }

    pub fn from_native(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != WAVETABLE_TYPE_ID {
            return Err(DeviceContractError::MalformedState);
        }
        let decoded = Self::decode_versioned(state.state_version(), state.payload())?;
        validate_asset_binding(decoded.source.slot(), state.asset_references())?;
        Ok(decoded)
    }
}

pub(super) fn validate_asset_binding(
    slot: Option<DeviceAssetSlot>,
    references: &[DeviceAssetReference],
) -> Result<(), DeviceContractError> {
    match slot {
        None => {
            if !references.is_empty() {
                return Err(DeviceContractError::MalformedState);
            }
        }
        Some(expected_slot) => {
            if references.len() != 1 || references[0].slot != expected_slot {
                return Err(DeviceContractError::MalformedState);
            }
        }
    }
    Ok(())
}
