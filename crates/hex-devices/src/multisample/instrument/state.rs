//! Authored multisample zone state, validation, and V1/V2 payload codecs.

use super::{
    DEFAULT_VOICE_LIMIT, HEADER_BYTES, MAX_DEVICE_ASSET_REFERENCES, MAX_VELOCITY, MAX_VOICES,
    MAX_ZONES, MIN_VELOCITY, MULTISAMPLE_STATE_VERSION, MULTISAMPLE_STATE_VERSION_V1,
    MULTISAMPLE_TYPE_ID, PAYLOAD_MAGIC_V1, PAYLOAD_MAGIC_V2, ZONE_BYTES_V1, ZONE_BYTES_V2,
    overlap_from_u8, overlap_to_u8,
};
use crate::multisample::{KeyZoneSpec, MAX_LAYERED_ZONES_PER_KEY, ZoneOverlapPolicy};
use hex_lattice_contract::{
    DeviceAssetReference, DeviceAssetSlot, DeviceContractError, NativeDeviceState,
};

/// Authored multisample instrument state (no PCM, paths, or host leases).
#[derive(Clone, Debug, PartialEq)]
pub struct MultisampleState {
    pub gain: f32,
    pub overlap_policy: ZoneOverlapPolicy,
    pub voice_limit: u8,
    pub zones: Vec<KeyZoneSpec>,
}

impl MultisampleState {
    /// Explicit empty silent state (0 zones, 0 asset references).
    pub fn empty() -> Self {
        Self {
            gain: 1.0,
            overlap_policy: ZoneOverlapPolicy::FirstMatch,
            voice_limit: DEFAULT_VOICE_LIMIT,
            zones: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), DeviceContractError> {
        if !self.gain.is_finite() || !(0.0..=4.0).contains(&self.gain) {
            return Err(DeviceContractError::MalformedState);
        }
        if self.voice_limit == 0 || usize::from(self.voice_limit) > MAX_VOICES {
            return Err(DeviceContractError::MalformedState);
        }
        if self.zones.len() > MAX_ZONES {
            return Err(DeviceContractError::MalformedState);
        }
        for zone in &self.zones {
            zone.validate()
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        if self.overlap_policy == ZoneOverlapPolicy::LayerAll {
            for key in 0..=127_u8 {
                let key_count = self.zones.iter().filter(|z| z.contains_key(key)).count();
                if key_count > MAX_LAYERED_ZONES_PER_KEY {
                    for velocity in MIN_VELOCITY..=MAX_VELOCITY {
                        let count = self
                            .zones
                            .iter()
                            .filter(|z| z.contains(key, velocity))
                            .count();
                        if count > MAX_LAYERED_ZONES_PER_KEY {
                            return Err(DeviceContractError::MalformedState);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn encode_payload(&self) -> Result<Vec<u8>, DeviceContractError> {
        self.validate()?;
        let total_bytes = HEADER_BYTES
            .checked_add(
                self.zones
                    .len()
                    .checked_mul(ZONE_BYTES_V2)
                    .ok_or(DeviceContractError::MalformedState)?,
            )
            .ok_or(DeviceContractError::MalformedState)?;
        let mut out = Vec::new();
        out.try_reserve_exact(total_bytes)
            .map_err(|_| DeviceContractError::MalformedState)?;
        out.extend_from_slice(&PAYLOAD_MAGIC_V2);
        out.push(overlap_to_u8(self.overlap_policy));
        out.push(self.voice_limit);
        let zone_count =
            u16::try_from(self.zones.len()).map_err(|_| DeviceContractError::MalformedState)?;
        out.extend_from_slice(&zone_count.to_le_bytes());
        out.extend_from_slice(&self.gain.to_le_bytes());
        for zone in &self.zones {
            out.extend_from_slice(&zone.slot.value().to_le_bytes());
            out.push(zone.low_key);
            out.push(zone.high_key);
            out.push(zone.root_key);
            out.push(0); // reserved flags byte
            out.push(zone.low_velocity);
            out.push(zone.high_velocity);
            out.extend_from_slice(&[0, 0]); // reserved padding bytes
            out.extend_from_slice(&zone.detune_cents.to_le_bytes());
            out.extend_from_slice(&zone.gain.to_le_bytes());
            out.extend_from_slice(&zone.release_seconds.to_le_bytes());
        }
        Ok(out)
    }

    /// Encode historical v1 (`HMS1`, key-zone-only) payload for explicit
    /// prior-format migration testing. Refuses zones whose velocity range is
    /// narrower than full (`1..=127`).
    #[cfg(test)]
    pub fn encode_v1_payload(&self) -> Result<Vec<u8>, DeviceContractError> {
        self.validate()?;
        for zone in &self.zones {
            if zone.low_velocity != MIN_VELOCITY || zone.high_velocity != MAX_VELOCITY {
                return Err(DeviceContractError::MalformedState);
            }
        }
        let total_bytes = HEADER_BYTES + self.zones.len() * ZONE_BYTES_V1;
        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&PAYLOAD_MAGIC_V1);
        out.push(overlap_to_u8(self.overlap_policy));
        out.push(self.voice_limit);
        out.extend_from_slice(&(self.zones.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.gain.to_le_bytes());
        for zone in &self.zones {
            out.extend_from_slice(&zone.slot.value().to_le_bytes());
            out.push(zone.low_key);
            out.push(zone.high_key);
            out.push(zone.root_key);
            out.push(0);
            out.extend_from_slice(&zone.detune_cents.to_le_bytes());
            out.extend_from_slice(&zone.gain.to_le_bytes());
            out.extend_from_slice(&zone.release_seconds.to_le_bytes());
        }
        Ok(out)
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, DeviceContractError> {
        Self::decode_versioned_payload(MULTISAMPLE_STATE_VERSION, payload)
    }

    pub fn decode_versioned_payload(
        state_version: u32,
        payload: &[u8],
    ) -> Result<Self, DeviceContractError> {
        let (expected_magic, zone_stride, has_velocity) = match state_version {
            MULTISAMPLE_STATE_VERSION_V1 => (PAYLOAD_MAGIC_V1, ZONE_BYTES_V1, false),
            MULTISAMPLE_STATE_VERSION => (PAYLOAD_MAGIC_V2, ZONE_BYTES_V2, true),
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if payload.len() < HEADER_BYTES || payload[0..4] != expected_magic {
            return Err(DeviceContractError::MalformedState);
        }
        let overlap_policy = overlap_from_u8(payload[4])?;
        let voice_limit = payload[5];
        let zone_count = usize::from(u16::from_le_bytes([payload[6], payload[7]]));
        if zone_count > MAX_ZONES {
            return Err(DeviceContractError::MalformedState);
        }
        let expected_len = HEADER_BYTES
            .checked_add(
                zone_count
                    .checked_mul(zone_stride)
                    .ok_or(DeviceContractError::MalformedState)?,
            )
            .ok_or(DeviceContractError::MalformedState)?;
        if payload.len() != expected_len {
            return Err(DeviceContractError::MalformedState);
        }
        let gain = f32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
        let mut zones = Vec::new();
        zones
            .try_reserve_exact(zone_count)
            .map_err(|_| DeviceContractError::MalformedState)?;
        for index in 0..zone_count {
            let base = HEADER_BYTES + index * zone_stride;
            let raw_slot = u32::from_le_bytes([
                payload[base],
                payload[base + 1],
                payload[base + 2],
                payload[base + 3],
            ]);
            let slot =
                DeviceAssetSlot::new(raw_slot).map_err(|_| DeviceContractError::MalformedState)?;
            let low_key = payload[base + 4];
            let high_key = payload[base + 5];
            let root_key = payload[base + 6];
            let reserved = payload[base + 7];
            if reserved != 0 {
                return Err(DeviceContractError::MalformedState);
            }
            let (low_velocity, high_velocity, floats_offset) = if has_velocity {
                if payload[base + 10] != 0 || payload[base + 11] != 0 {
                    return Err(DeviceContractError::MalformedState);
                }
                (payload[base + 8], payload[base + 9], base + 12)
            } else {
                (MIN_VELOCITY, MAX_VELOCITY, base + 8)
            };
            let detune_cents = f32::from_le_bytes([
                payload[floats_offset],
                payload[floats_offset + 1],
                payload[floats_offset + 2],
                payload[floats_offset + 3],
            ]);
            let zone_gain = f32::from_le_bytes([
                payload[floats_offset + 4],
                payload[floats_offset + 5],
                payload[floats_offset + 6],
                payload[floats_offset + 7],
            ]);
            let release_seconds = f32::from_le_bytes([
                payload[floats_offset + 8],
                payload[floats_offset + 9],
                payload[floats_offset + 10],
                payload[floats_offset + 11],
            ]);
            zones.push(KeyZoneSpec {
                slot,
                low_key,
                high_key,
                low_velocity,
                high_velocity,
                root_key,
                detune_cents,
                gain: zone_gain,
                release_seconds,
            });
        }
        let state = Self {
            gain,
            overlap_policy,
            voice_limit,
            zones,
        };
        state.validate()?;
        Ok(state)
    }

    pub fn to_native(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let payload = self.encode_payload()?;
        NativeDeviceState::new(MULTISAMPLE_TYPE_ID, MULTISAMPLE_STATE_VERSION, payload)
    }

    /// Encode authored state and attach validated host `DeviceAssetReference`s.
    pub fn to_native_with_assets(
        &self,
        references: Vec<DeviceAssetReference>,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        validate_asset_references(&self.zones, &references)?;
        self.to_native()?.with_asset_references(references)
    }

    pub fn from_native(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != MULTISAMPLE_TYPE_ID {
            return Err(DeviceContractError::MalformedState);
        }
        let decoded = Self::decode_versioned_payload(state.state_version(), state.payload())?;
        validate_asset_references(&decoded.zones, state.asset_references())?;
        Ok(decoded)
    }
}

pub(super) fn validate_asset_references(
    zones: &[KeyZoneSpec],
    references: &[DeviceAssetReference],
) -> Result<(), DeviceContractError> {
    if zones.is_empty() {
        if !references.is_empty() {
            return Err(DeviceContractError::MalformedState);
        }
        return Ok(());
    }
    if references.is_empty() || references.len() > MAX_DEVICE_ASSET_REFERENCES {
        return Err(DeviceContractError::MalformedState);
    }
    for zone in zones {
        if !references.iter().any(|r| r.slot == zone.slot) {
            return Err(DeviceContractError::MalformedState);
        }
    }
    for reference in references {
        if !zones.iter().any(|z| z.slot == reference.slot) {
            return Err(DeviceContractError::MalformedState);
        }
    }
    Ok(())
}
