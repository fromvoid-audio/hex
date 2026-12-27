//! Note-triggered parameter snapshots codec and preparation.
//!
//! Version 1 encodes `glide_micros: u32` (LE), `note_count: u8` (`0..=24`),
//! followed by `note_count` strictly sorted unique pitch records, each holding
//! `pitch: u8` (`0..=127`) and `OUTPUT_COUNT` signed normalized offsets as
//! little-endian `i16` values in `-i16::MAX..=i16::MAX` (`-1.0..=1.0`).
//! Version 2 uses the same records for 25..=128 pitches. Both decode into
//! the same settings. Sparse patches retain their original v1 representation.
//!
//! Each output channel (`ModulationOutputId(1..=8)`) prepares one independent
//! `NoteSnapshotChannel` using identity range transfer so routed destinations
//! receive the exact stored signed offset relative to their base preset value.
use hex_lattice::{MAX_NOTE_SNAPSHOT_NOTES, ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, ModulationOutputId, NativeDeviceState,
};

pub const TYPE_ID: DeviceTypeId = hex_lattice_contract::modulator::NOTE_SNAPSHOTS;
pub const OUTPUT_COUNT: usize = 8;
pub const MAX_NOTES: usize = MAX_NOTE_SNAPSHOT_NOTES;
pub const MAX_GLIDE_MICROS: u32 = 2_000_000;
const VERSION: u32 = 1;
const FULL_KEYBOARD_VERSION: u32 = 2;
const LEGACY_MAX_NOTES: usize = 24;
const RECORD_BYTES: usize = 1 + OUTPUT_COUNT * 2;
const HEADER_BYTES: usize = 5;

fn version_for_count(count: usize) -> u32 {
    if count <= LEGACY_MAX_NOTES {
        VERSION
    } else {
        FULL_KEYBOARD_VERSION
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteSnapshot {
    pub pitch: u8,
    pub offsets: [i16; OUTPUT_COUNT],
}

impl NoteSnapshot {
    pub const fn zero(pitch: u8) -> Self {
        Self {
            pitch,
            offsets: [0; OUTPUT_COUNT],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub glide_micros: u32,
    pub snapshots: Vec<NoteSnapshot>,
}

pub fn index_for_output(output: ModulationOutputId) -> Option<usize> {
    let index = (output.value() - 1) as usize;
    (index < OUTPUT_COUNT).then_some(index)
}

pub fn output_for_index(index: usize) -> Option<ModulationOutputId> {
    (index < OUTPUT_COUNT)
        .then(|| ModulationOutputId::new((index + 1) as u32).ok())
        .flatten()
}

pub fn quantize_offset(normalized: f32) -> Result<i16, Error> {
    if !normalized.is_finite() {
        return Err(Error::InvalidParameterValue);
    }
    let clamped = f64::from(normalized.clamp(-1.0, 1.0));
    let scaled = (clamped * f64::from(i16::MAX)).round();
    Ok((scaled as i32).clamp(-i32::from(i16::MAX), i32::from(i16::MAX)) as i16)
}

pub fn dequantize_offset(raw: i16) -> f32 {
    f32::from(raw.max(-i16::MAX)) / f32::from(i16::MAX)
}

impl Settings {
    fn validate(&self) -> Result<(), Error> {
        if self.glide_micros > MAX_GLIDE_MICROS || self.snapshots.len() > MAX_NOTES {
            return Err(Error::InvalidParameterValue);
        }
        for (index, snapshot) in self.snapshots.iter().enumerate() {
            if snapshot.pitch > 127 || snapshot.offsets.contains(&i16::MIN) {
                return Err(Error::InvalidParameterValue);
            }
            if index > 0 && self.snapshots[index - 1].pitch >= snapshot.pitch {
                return Err(Error::InvalidParameterValue);
            }
        }
        Ok(())
    }

    pub fn offset_for(&self, pitch: u8, channel: usize) -> Option<f32> {
        if channel >= OUTPUT_COUNT {
            return None;
        }
        let idx = self
            .snapshots
            .binary_search_by_key(&pitch, |entry| entry.pitch)
            .ok()?;
        Some(dequantize_offset(self.snapshots[idx].offsets[channel]))
    }

    pub fn set_offset(
        &mut self,
        pitch: u8,
        channel: usize,
        normalized_offset: f32,
    ) -> Result<(), Error> {
        if pitch > 127 || channel >= OUTPUT_COUNT {
            return Err(Error::InvalidParameterValue);
        }
        let quantized = quantize_offset(normalized_offset)?;
        match self
            .snapshots
            .binary_search_by_key(&pitch, |entry| entry.pitch)
        {
            Ok(index) => {
                self.snapshots[index].offsets[channel] = quantized;
                Ok(())
            }
            Err(index) => {
                if self.snapshots.len() >= MAX_NOTES {
                    return Err(Error::RuntimeBudgetExceeded);
                }
                let mut entry = NoteSnapshot::zero(pitch);
                entry.offsets[channel] = quantized;
                self.snapshots.insert(index, entry);
                Ok(())
            }
        }
    }

    pub fn remove_note(&mut self, pitch: u8) -> bool {
        match self
            .snapshots
            .binary_search_by_key(&pitch, |entry| entry.pitch)
        {
            Ok(index) => {
                self.snapshots.remove(index);
                true
            }
            Err(_) => false,
        }
    }

    pub fn clear_channel(&mut self, channel: usize) {
        if channel >= OUTPUT_COUNT {
            return;
        }
        for entry in &mut self.snapshots {
            entry.offsets[channel] = 0;
        }
    }

    pub fn encode(&self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let mut payload = Vec::with_capacity(HEADER_BYTES + self.snapshots.len() * RECORD_BYTES);
        payload.extend_from_slice(&self.glide_micros.to_le_bytes());
        payload.push(self.snapshots.len() as u8);
        for snapshot in &self.snapshots {
            payload.push(snapshot.pitch);
            for offset in snapshot.offsets {
                payload.extend_from_slice(&offset.to_le_bytes());
            }
        }
        NativeDeviceState::new(TYPE_ID, version_for_count(self.snapshots.len()), payload)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        let payload = state.payload();
        if payload.len() < HEADER_BYTES {
            return Err(Error::MalformedState);
        }
        let glide_micros = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let count = usize::from(payload[4]);
        let expected_len = HEADER_BYTES + count * RECORD_BYTES;
        if payload.len() != expected_len || state.state_version() != version_for_count(count) {
            return Err(Error::MalformedState);
        }
        if count > MAX_NOTES {
            return Err(Error::InvalidParameterValue);
        }
        let mut snapshots = Vec::with_capacity(count);
        let mut cursor = HEADER_BYTES;
        for _ in 0..count {
            let pitch = payload[cursor];
            cursor += 1;
            let mut offsets = [0i16; OUTPUT_COUNT];
            for slot in &mut offsets {
                *slot = i16::from_le_bytes([payload[cursor], payload[cursor + 1]]);
                cursor += 2;
            }
            snapshots.push(NoteSnapshot { pitch, offsets });
        }
        let settings = Self {
            glide_micros,
            snapshots,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn prepare(
        &self,
        id: ModulationSourceId,
        sample_rate: u32,
        output: ModulationOutputId,
    ) -> Result<PreparedModulationSource, Error> {
        self.validate()?;
        let channel = index_for_output(output).ok_or(Error::InvalidId)?;
        let glide_frames = if self.glide_micros == 0 {
            0
        } else {
            let scaled =
                (u64::from(self.glide_micros) * u64::from(sample_rate) + 500_000) / 1_000_000;
            u32::try_from(scaled.max(1)).map_err(|_| Error::InvalidParameterValue)?
        };
        let mut entries = [(0u8, 0i16); MAX_NOTES];
        let count = self.snapshots.len();
        for (slot, snapshot) in entries.iter_mut().zip(&self.snapshots) {
            *slot = (snapshot.pitch, snapshot.offsets[channel]);
        }
        Ok(PreparedModulationSource::note_snapshots(
            id,
            sample_rate,
            glide_frames,
            &entries[..count],
        )?
        .with_output(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_keyboard_preserves_all_eight_offsets_and_legacy_patch_bytes() {
        let mut settings = Settings {
            glide_micros: 42_000,
            ..Settings::default()
        };
        for pitch in 0u8..24 {
            settings.set_offset(pitch, 0, -0.5).unwrap();
        }
        let legacy = settings.encode().unwrap();
        assert_eq!(legacy.state_version(), 1);
        assert_eq!(Settings::decode(&legacy).unwrap(), settings);
        for pitch in 24u8..=127 {
            for channel in 0..OUTPUT_COUNT {
                let value = (f32::from(pitch) - 64.0 + channel as f32) / 72.0;
                settings.set_offset(pitch, channel, value).unwrap();
            }
        }
        let full = settings.encode().unwrap();
        assert_eq!(full.state_version(), 2);
        let decoded = Settings::decode(&full).unwrap();
        assert_eq!(decoded, settings);
        assert_eq!(decoded.snapshots.len(), 128);
        for channel in 0..OUTPUT_COUNT {
            decoded
                .prepare(
                    ModulationSourceId::new(1).unwrap(),
                    48_000,
                    output_for_index(channel).unwrap(),
                )
                .unwrap();
        }
        for (version, payload) in [
            (1, full.payload()),
            (2, legacy.payload()),
            (3, full.payload()),
        ] {
            let invalid = NativeDeviceState::new(TYPE_ID, version, payload.to_vec()).unwrap();
            assert!(Settings::decode(&invalid).is_err());
        }
        for pitch in 25u8..=127 {
            assert!(settings.remove_note(pitch));
        }
        assert_eq!(settings.encode().unwrap().state_version(), 2);
        assert!(settings.remove_note(24));
        assert_eq!(settings.encode().unwrap(), legacy);
    }

    #[test]
    fn note_snapshots_roundtrip_quantize_and_reject_malformed_payloads() {
        let mut settings = Settings {
            glide_micros: 25_000,
            snapshots: Vec::new(),
        };
        settings.set_offset(64, 0, -0.5).unwrap();
        settings.set_offset(60, 0, 1.0).unwrap();
        settings.set_offset(60, 3, -1.0).unwrap();
        assert_eq!(settings.snapshots.len(), 2);
        assert_eq!(settings.snapshots[0].pitch, 60);
        assert_eq!(settings.snapshots[1].pitch, 64);

        let encoded = settings.encode().unwrap();
        let decoded = Settings::decode(&encoded).unwrap();
        assert_eq!(decoded, settings);
        assert!((decoded.offset_for(60, 0).unwrap() - 1.0).abs() < 1e-4);
        assert!((decoded.offset_for(60, 3).unwrap() + 1.0).abs() < 1e-4);
        assert!((decoded.offset_for(64, 0).unwrap() + 0.5).abs() < 1e-4);
        assert_eq!(decoded.offset_for(62, 0), None);

        // Removing a note preserves sorted invariant.
        assert!(settings.remove_note(60));
        assert!(!settings.remove_note(60));
        assert_eq!(settings.snapshots.len(), 1);
        assert_eq!(settings.snapshots[0].pitch, 64);

        // Reject truncated, unsorted, out-of-range pitch, i16::MIN, and >MAX_GLIDE_MICROS.
        let truncated = NativeDeviceState::new(TYPE_ID, VERSION, vec![0, 0, 0, 0]).unwrap();
        assert_eq!(Settings::decode(&truncated), Err(Error::MalformedState));

        let mut bad_glide = vec![0; HEADER_BYTES];
        bad_glide[..4].copy_from_slice(&(MAX_GLIDE_MICROS + 1).to_le_bytes());
        let bad_glide = NativeDeviceState::new(TYPE_ID, VERSION, bad_glide).unwrap();
        assert_eq!(
            Settings::decode(&bad_glide),
            Err(Error::InvalidParameterValue)
        );

        let mut bad_pitch = vec![0; HEADER_BYTES + RECORD_BYTES];
        bad_pitch[4] = 1;
        bad_pitch[5] = 128;
        let bad_pitch = NativeDeviceState::new(TYPE_ID, VERSION, bad_pitch).unwrap();
        assert_eq!(
            Settings::decode(&bad_pitch),
            Err(Error::InvalidParameterValue)
        );

        let mut bad_min = vec![0; HEADER_BYTES + RECORD_BYTES];
        bad_min[4] = 1;
        bad_min[5] = 60;
        bad_min[6..8].copy_from_slice(&i16::MIN.to_le_bytes());
        let bad_min = NativeDeviceState::new(TYPE_ID, VERSION, bad_min).unwrap();
        assert_eq!(
            Settings::decode(&bad_min),
            Err(Error::InvalidParameterValue)
        );

        let id = ModulationSourceId::new(1).unwrap();
        assert_eq!(
            decoded
                .prepare(id, 48_000, ModulationOutputId::new(9).unwrap())
                .unwrap_err(),
            Error::InvalidId
        );
    }
}
