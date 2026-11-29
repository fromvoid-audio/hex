//! Bounded native Drum Rack for one retained native source.
//!
//! Routes a single host MIDI event stream (`NativeInstrumentEvent` with stable
//! `occurrence_id`s, paired note-offs, MPE, and shared controller events) across
//! up to `DRUM_RACK_MAX_PADS` independent native pad instruments (including
//! sample-backed `Sampler` pads) prepared through the existing
//! `NativeInstrumentRegistry` and host `DeviceResources` custody.
//!
//! # Contract & Semantics
//! - **Pad identity & mapping**: Each pad owns a unique non-zero `pad_id`,
//!   unique non-zero `device_id`, bounded non-empty display `name`, unique
//!   incoming `receive_note` (`0..=127`), outgoing `play_note` (`0..=127`),
//!   optional `choke_group` (`1..=DRUM_RACK_MAX_CHOKE_GROUPS`), linear `gain`,
//!   `muted` flag, and optional child `NativeDeviceState`.
//! - **Same-pitch overlap**: Overlapping `NoteOn`s on the same `receive_note`
//!   carry distinct `occurrence_id`s and route independently to the matched pad;
//!   each `NoteOff` targets only its matching `occurrence_id`.
//! - **Choke groups**: When a pad in choke group `g` receives a `NoteOn`, every
//!   currently held occurrence on *other* active pads in the same choke group `g`
//!   receives an immediate `NoteOff` at the exact same `frame_offset`. Its
//!   routed entry is marked released so a subsequent clip `NoteOff` never
//!   produces an orphaned note-off or stuck note.
//! - **Empty / muted / unmapped pads**: `NoteOn` for an unmapped pitch, empty
//!   pad, or muted pad is ignored; its paired `NoteOff` is ignored cleanly.
//! - **Velocity**: Incoming `velocity` is preserved verbatim to the matched pad.
//! - **Asset custody**: Child `DeviceAssetReference`s are aggregated onto the
//!   outer Drum Rack `NativeDeviceState` with deterministic non-zero outer
//!   `DeviceAssetSlot`s (`1..=N`) and remapped back to each pad's original child
//!   slots through a zero-allocation stack `DeviceResources` view. No parallel
//!   sample storage owner is created; missing assets fail preparation with
//!   `DeviceContractError::AssetResourcesUnavailable`.
//! - **Nesting**: Nested Drum Racks and Instrument Racks are refused explicitly
//!   (`UnsupportedProcessingClass`).
//! - **Real-time safety**: All child runtimes, delay rings, and event scratch
//!   buffers are allocated on control. Callback processing performs zero heap
//!   allocations, locks, I/O, or final drops.

#[cfg(test)]
mod tests;

use crate::{
    DevicePreparationContext, DeviceResourceView, DeviceResources, INSTRUMENT_RACK_TYPE_ID,
    InstrumentHistoryRetargetPreparation, MAX_MAIN_PASS_DELAY_FRAMES, MAX_NATIVE_OUTPUT_PORTS,
    MultiOutputInstrumentRuntime, MutableInstrumentRuntime, NativeInstrumentClock,
    NativeInstrumentDefinition, NativeInstrumentEvent, NativeInstrumentOccurrenceGain,
    NativeInstrumentRegistry, NativeInstrumentRuntimeError, NativeInstrumentRuntimeLimits,
    NativeOutputChannelLayout, NativeOutputPortDescriptor, NativeOutputPortId, OffsetClock,
    PreparedAnalyticNote, PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime,
    PreparedNativeInstrument, StereoFrame,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceContractError, DeviceTypeId,
    MAX_DEVICE_ASSET_REFERENCES, MAX_NATIVE_DEVICE_STATE_BYTES, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation,
    ParameterValue,
};
use std::{
    any::Any,
    num::{NonZeroU8, NonZeroU64},
    sync::Arc,
};

/// Reserved native instrument type ID for a bounded Drum Rack.
pub const DRUM_RACK_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rack.drum");
/// Prior v1 wire format (single main output per pad) migrated cleanly to v2.
pub const DRUM_RACK_STATE_VERSION_V1: u32 = 1;
/// Current v2 wire format adding explicit per-pad native output port (`HXDR`).
pub const DRUM_RACK_STATE_VERSION: u32 = 2;
pub const DRUM_RACK_RUNTIME_VERSION: u32 = 2;
pub const DRUM_RACK_MAX_PADS: usize = 16;
pub const DRUM_RACK_MAX_CHOKE_GROUPS: u8 = 16;
pub const DRUM_RACK_MAX_PAD_NAME_BYTES: usize = 48;
pub const DRUM_RACK_MAX_PAD_GAIN: f32 = 4.0;
pub const DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES: u32 = MAX_MAIN_PASS_DELAY_FRAMES;
pub const DRUM_RACK_MAX_EVENTS_PER_BLOCK: usize = 259;
pub const DRUM_RACK_MAX_ACTIVE_OCCURRENCES: usize = 64;
const DRUM_RACK_CHUNK_FRAMES: usize = 256;
const DRUM_RACK_STATE_MAGIC: &[u8; 4] = b"HXDR";

pub const PARAM_DRUM_RACK_GAIN: ParameterId = ParameterId::from_static(1);

const DESCRIPTORS: [ParameterDescriptor; 1] = [ParameterDescriptor {
    id: PARAM_DRUM_RACK_GAIN,
    label: "drum rack gain",
    kind: ParameterKind::Float {
        min: 0.0,
        max: DRUM_RACK_MAX_PAD_GAIN,
        unit: None,
    },
    default: ParameterValue::Float(1.0),
    presentation: ParameterPresentation::Linear,
}];

/// Authored specification for one pad in a bounded Drum Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct DrumRackPadSpec {
    pub pad_id: NonZeroU64,
    pub device_id: NonZeroU64,
    pub name: String,
    pub receive_note: u8,
    pub play_note: u8,
    pub choke_group: Option<NonZeroU8>,
    pub gain: f32,
    pub muted: bool,
    /// Explicit native output port (`MAIN_STEREO` or `AUX_STEREO`).
    pub output_port: NativeOutputPortId,
    /// `None` represents an empty or cleared pad slot.
    pub state: Option<NativeDeviceState>,
}

/// Authored specification for a bounded Drum Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct DrumRackSpec {
    pub rack_id: NonZeroU64,
    pub gain: f32,
    pub pads: Vec<DrumRackPadSpec>,
}

impl DrumRackSpec {
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        if !self.gain.is_finite() || !(0.0..=DRUM_RACK_MAX_PAD_GAIN).contains(&self.gain) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if self.pads.len() > DRUM_RACK_MAX_PADS {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        let mut seen_pads = [0_u64; DRUM_RACK_MAX_PADS];
        let mut seen_devices = [0_u64; DRUM_RACK_MAX_PADS];
        let mut seen_notes = [false; 128];
        let mut total_asset_refs = 0_usize;

        for (index, pad) in self.pads.iter().enumerate() {
            if pad.name.trim().is_empty() || pad.name.len() > DRUM_RACK_MAX_PAD_NAME_BYTES {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if pad.receive_note > 127 || pad.play_note > 127 {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if let Some(group) = pad.choke_group
                && group.get() > DRUM_RACK_MAX_CHOKE_GROUPS
            {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if !pad.gain.is_finite() || !(0.0..=DRUM_RACK_MAX_PAD_GAIN).contains(&pad.gain) {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if pad.output_port != NativeOutputPortId::MAIN_STEREO
                && pad.output_port != NativeOutputPortId::AUX_STEREO
            {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if seen_pads[..index].contains(&pad.pad_id.get())
                || seen_devices[..index].contains(&pad.device_id.get())
            {
                return Err(DeviceContractError::InvalidId);
            }
            if seen_notes[usize::from(pad.receive_note)] {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            seen_pads[index] = pad.pad_id.get();
            seen_devices[index] = pad.device_id.get();
            seen_notes[usize::from(pad.receive_note)] = true;

            if let Some(child) = &pad.state {
                if child.type_id() == DRUM_RACK_TYPE_ID
                    || child.type_id() == INSTRUMENT_RACK_TYPE_ID
                {
                    return Err(DeviceContractError::UnsupportedProcessingClass);
                }
                total_asset_refs = total_asset_refs
                    .checked_add(child.asset_references().len())
                    .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                if total_asset_refs > MAX_DEVICE_ASSET_REFERENCES {
                    return Err(DeviceContractError::RuntimeBudgetExceeded);
                }
            }
        }
        Ok(())
    }

    pub fn pad_by_id(&self, pad_id: NonZeroU64) -> Option<&DrumRackPadSpec> {
        self.pads.iter().find(|pad| pad.pad_id == pad_id)
    }

    pub fn rename_pad(
        &mut self,
        pad_id: NonZeroU64,
        name: impl Into<String>,
    ) -> Result<(), DeviceContractError> {
        let mut candidate = self.clone();
        let Some(pad) = candidate.pads.iter_mut().find(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        pad.name = name.into();
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn remap_pad(
        &mut self,
        pad_id: NonZeroU64,
        receive_note: u8,
        play_note: u8,
    ) -> Result<(), DeviceContractError> {
        let mut candidate = self.clone();
        let Some(pad) = candidate.pads.iter_mut().find(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        pad.receive_note = receive_note;
        pad.play_note = play_note;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn set_pad_choke_group(
        &mut self,
        pad_id: NonZeroU64,
        choke_group: Option<NonZeroU8>,
    ) -> Result<(), DeviceContractError> {
        let mut candidate = self.clone();
        let Some(pad) = candidate.pads.iter_mut().find(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        pad.choke_group = choke_group;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn set_pad_state(
        &mut self,
        pad_id: NonZeroU64,
        state: Option<NativeDeviceState>,
    ) -> Result<(), DeviceContractError> {
        let mut candidate = self.clone();
        let Some(pad) = candidate.pads.iter_mut().find(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        pad.state = state;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn set_pad_output_port(
        &mut self,
        pad_id: NonZeroU64,
        output_port: NativeOutputPortId,
    ) -> Result<(), DeviceContractError> {
        let mut candidate = self.clone();
        let Some(pad) = candidate.pads.iter_mut().find(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        pad.output_port = output_port;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn remove_pad(&mut self, pad_id: NonZeroU64) -> Result<(), DeviceContractError> {
        let Some(index) = self.pads.iter().position(|p| p.pad_id == pad_id) else {
            return Err(DeviceContractError::InvalidId);
        };
        self.pads.remove(index);
        self.validate()
    }

    /// Compute the deterministic outer `DeviceAssetReference` list and per-pad
    /// `(outer_slot, child_slot)` remap table in canonical pad order.
    fn compute_asset_bindings(&self) -> Result<DrumRackAssetBindings, DeviceContractError> {
        let mut outer_refs = Vec::new();
        let mut per_pad_maps = Vec::with_capacity(self.pads.len());
        let mut next_outer_slot = 1_u32;

        for pad in &self.pads {
            let mut pad_map = Vec::new();
            if let Some(child) = &pad.state {
                pad_map.reserve_exact(child.asset_references().len());
                for reference in child.asset_references() {
                    let outer_slot = DeviceAssetSlot::new(next_outer_slot)?;
                    next_outer_slot = next_outer_slot
                        .checked_add(1)
                        .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                    outer_refs.push(DeviceAssetReference {
                        slot: outer_slot,
                        asset: reference.asset,
                    });
                    pad_map.push((outer_slot, reference.slot));
                }
            }
            per_pad_maps.push(pad_map);
        }
        if outer_refs.len() > MAX_DEVICE_ASSET_REFERENCES {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(DrumRackAssetBindings {
            outer_refs,
            per_pad_maps,
        })
    }

    /// Encode this validated Drum Rack into a current v2 `NativeDeviceState`,
    /// aggregating child asset references onto the outer state envelope.
    pub fn encode_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.encode_state_version(DRUM_RACK_STATE_VERSION)
    }

    /// Encode this validated Drum Rack into the prior v1 wire format (only when
    /// every pad targets `MAIN_STEREO`), used for historical migration tests.
    pub fn encode_state_v1(&self) -> Result<NativeDeviceState, DeviceContractError> {
        if self
            .pads
            .iter()
            .any(|pad| pad.output_port != NativeOutputPortId::MAIN_STEREO)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        self.encode_state_version(DRUM_RACK_STATE_VERSION_V1)
    }

    fn encode_state_version(&self, version: u32) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        let bindings = self.compute_asset_bindings()?;
        let mut bytes = Vec::with_capacity(128);
        bytes.extend_from_slice(DRUM_RACK_STATE_MAGIC);
        bytes.extend_from_slice(&self.rack_id.get().to_le_bytes());
        bytes.extend_from_slice(&self.gain.to_le_bytes());
        let pad_count = u8::try_from(self.pads.len())
            .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?;
        bytes.push(pad_count);

        for pad in &self.pads {
            bytes.extend_from_slice(&pad.pad_id.get().to_le_bytes());
            bytes.extend_from_slice(&pad.device_id.get().to_le_bytes());
            let name_bytes = pad.name.as_bytes();
            let name_len = u16::try_from(name_bytes.len())
                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
            bytes.extend_from_slice(&name_len.to_le_bytes());
            bytes.extend_from_slice(name_bytes);
            bytes.push(pad.receive_note);
            bytes.push(pad.play_note);
            bytes.push(pad.choke_group.map_or(0, NonZeroU8::get));
            bytes.extend_from_slice(&pad.gain.to_le_bytes());
            bytes.push(u8::from(pad.muted));
            if version >= DRUM_RACK_STATE_VERSION {
                bytes.extend_from_slice(&pad.output_port.get().to_le_bytes());
            }

            match &pad.state {
                None => bytes.push(0),
                Some(child) => {
                    bytes.push(1);
                    let child_type = child.type_id();
                    let type_str = child_type.as_str()?;
                    let type_bytes = type_str.as_bytes();
                    let type_len = u16::try_from(type_bytes.len())
                        .map_err(|_| DeviceContractError::StateTooLarge)?;
                    bytes.extend_from_slice(&type_len.to_le_bytes());
                    bytes.extend_from_slice(type_bytes);
                    bytes.extend_from_slice(&child.state_version().to_le_bytes());
                    bytes.extend_from_slice(&child.input_gain_millidb().to_le_bytes());
                    bytes.extend_from_slice(&child.output_gain_millidb().to_le_bytes());
                    let payload = child.payload();
                    let payload_len = u32::try_from(payload.len())
                        .map_err(|_| DeviceContractError::StateTooLarge)?;
                    bytes.extend_from_slice(&payload_len.to_le_bytes());
                    bytes.extend_from_slice(payload);
                    let refs = child.asset_references();
                    let ref_count = u16::try_from(refs.len())
                        .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?;
                    bytes.extend_from_slice(&ref_count.to_le_bytes());
                    for reference in refs {
                        bytes.extend_from_slice(&reference.slot.value().to_le_bytes());
                        bytes.extend_from_slice(&reference.asset.value().to_le_bytes());
                    }
                }
            }
        }

        if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
            return Err(DeviceContractError::StateTooLarge);
        }
        let state = NativeDeviceState::new(DRUM_RACK_TYPE_ID, version, bytes)?;
        state.with_asset_references(bindings.outer_refs)
    }

    /// Strictly decode and validate a current v2 Drum Rack `NativeDeviceState`.
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        Self::decode_state_raw(state, false)
    }

    /// Decode and migrate a supported v1 or v2 Drum Rack `NativeDeviceState`
    /// into the current canonical `DrumRackSpec`.
    pub fn decode_and_migrate_state(
        state: &NativeDeviceState,
    ) -> Result<Self, DeviceContractError> {
        Self::decode_state_raw(state, true)
    }

    fn decode_state_raw(
        state: &NativeDeviceState,
        allow_v1: bool,
    ) -> Result<Self, DeviceContractError> {
        if state.type_id() != DRUM_RACK_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        let version = state.state_version();
        let valid_version = version == DRUM_RACK_STATE_VERSION
            || (allow_v1 && version == DRUM_RACK_STATE_VERSION_V1);
        if !valid_version {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let bytes = state.payload();
        let mut cursor = 0_usize;
        let magic = read_slice(bytes, &mut cursor, 4)?;
        if magic != DRUM_RACK_STATE_MAGIC {
            return Err(DeviceContractError::MalformedState);
        }
        let rack_id =
            NonZeroU64::new(read_u64(bytes, &mut cursor)?).ok_or(DeviceContractError::InvalidId)?;
        let gain = f32::from_le_bytes(read_array::<4>(bytes, &mut cursor)?);
        let pad_count = usize::from(read_u8(bytes, &mut cursor)?);
        if pad_count > DRUM_RACK_MAX_PADS {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        let mut pads = Vec::with_capacity(pad_count);
        for _ in 0..pad_count {
            let pad_id = NonZeroU64::new(read_u64(bytes, &mut cursor)?)
                .ok_or(DeviceContractError::InvalidId)?;
            let device_id = NonZeroU64::new(read_u64(bytes, &mut cursor)?)
                .ok_or(DeviceContractError::InvalidId)?;
            let name_len = usize::from(read_u16(bytes, &mut cursor)?);
            if name_len == 0 || name_len > DRUM_RACK_MAX_PAD_NAME_BYTES {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            let name_bytes = read_slice(bytes, &mut cursor, name_len)?;
            let name = std::str::from_utf8(name_bytes)
                .map_err(|_| DeviceContractError::MalformedState)?
                .to_owned();
            let receive_note = read_u8(bytes, &mut cursor)?;
            let play_note = read_u8(bytes, &mut cursor)?;
            let raw_choke = read_u8(bytes, &mut cursor)?;
            let choke_group = NonZeroU8::new(raw_choke);
            let pad_gain = f32::from_le_bytes(read_array::<4>(bytes, &mut cursor)?);
            let muted = match read_u8(bytes, &mut cursor)? {
                0 => false,
                1 => true,
                _ => return Err(DeviceContractError::MalformedState),
            };
            let output_port = if version >= DRUM_RACK_STATE_VERSION {
                let raw_port = read_u32(bytes, &mut cursor)?;
                let nz = std::num::NonZeroU32::new(raw_port)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
                NativeOutputPortId::new(nz)
            } else {
                NativeOutputPortId::MAIN_STEREO
            };
            let child_state = match read_u8(bytes, &mut cursor)? {
                0 => None,
                1 => {
                    let type_len = usize::from(read_u16(bytes, &mut cursor)?);
                    let type_bytes = read_slice(bytes, &mut cursor, type_len)?;
                    let type_str = std::str::from_utf8(type_bytes)
                        .map_err(|_| DeviceContractError::MalformedState)?;
                    let type_id = DeviceTypeId::new(type_str)?;
                    let version = read_u32(bytes, &mut cursor)?;
                    let input_gain_millidb =
                        i32::from_le_bytes(read_array::<4>(bytes, &mut cursor)?);
                    let output_gain_millidb =
                        i32::from_le_bytes(read_array::<4>(bytes, &mut cursor)?);
                    let payload_len = usize::try_from(read_u32(bytes, &mut cursor)?)
                        .map_err(|_| DeviceContractError::MalformedState)?;
                    let payload = read_slice(bytes, &mut cursor, payload_len)?;
                    let ref_count = usize::from(read_u16(bytes, &mut cursor)?);
                    if ref_count > MAX_DEVICE_ASSET_REFERENCES {
                        return Err(DeviceContractError::RuntimeBudgetExceeded);
                    }
                    let mut refs = Vec::with_capacity(ref_count);
                    for _ in 0..ref_count {
                        let slot = DeviceAssetSlot::new(read_u32(bytes, &mut cursor)?)?;
                        let asset = DeviceAssetKey::new(read_u64(bytes, &mut cursor)?)?;
                        refs.push(DeviceAssetReference { slot, asset });
                    }
                    let child = NativeDeviceState::new(type_id, version, payload.to_vec())?
                        .with_input_gain_millidb(input_gain_millidb)?
                        .with_output_gain_millidb(output_gain_millidb)?
                        .with_asset_references(refs)?;
                    Some(child)
                }
                _ => return Err(DeviceContractError::MalformedState),
            };

            pads.push(DrumRackPadSpec {
                pad_id,
                device_id,
                name,
                receive_note,
                play_note,
                choke_group,
                gain: pad_gain,
                muted,
                output_port,
                state: child_state,
            });
        }

        if cursor != bytes.len() {
            return Err(DeviceContractError::MalformedState);
        }

        let spec = Self {
            rack_id,
            gain,
            pads,
        };
        spec.validate()?;
        let bindings = spec.compute_asset_bindings()?;
        if state.asset_references() != bindings.outer_refs.as_slice() {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(spec)
    }
}

struct DrumRackAssetBindings {
    outer_refs: Vec<DeviceAssetReference>,
    per_pad_maps: Vec<Vec<(DeviceAssetSlot, DeviceAssetSlot)>>,
}

/// Zero-allocation stack view presenting one pad's expected child asset slots
/// backed by the host-retained outer `DeviceResources`.
struct PadDeviceResources<'a> {
    parent: &'a dyn DeviceResources,
    mappings: &'a [(DeviceAssetSlot, DeviceAssetSlot)],
}

impl DeviceResources for PadDeviceResources<'_> {
    fn len(&self) -> usize {
        self.mappings.len()
    }

    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
        let &(outer_slot, child_slot) = self.mappings.get(index)?;
        let mut view = self.parent.slot(outer_slot)?;
        view.slot = child_slot;
        Some(view)
    }
}

fn read_slice<'a>(
    bytes: &'a [u8],
    cursor: &mut usize,
    len: usize,
) -> Result<&'a [u8], DeviceContractError> {
    let end = cursor
        .checked_add(len)
        .ok_or(DeviceContractError::MalformedState)?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or(DeviceContractError::MalformedState)?;
    *cursor = end;
    Ok(slice)
}

fn read_array<const N: usize>(
    bytes: &[u8],
    cursor: &mut usize,
) -> Result<[u8; N], DeviceContractError> {
    let slice = read_slice(bytes, cursor, N)?;
    let mut out = [0_u8; N];
    out.copy_from_slice(slice);
    Ok(out)
}

fn read_u8(bytes: &[u8], cursor: &mut usize) -> Result<u8, DeviceContractError> {
    Ok(read_array::<1>(bytes, cursor)?[0])
}

fn read_u16(bytes: &[u8], cursor: &mut usize) -> Result<u16, DeviceContractError> {
    Ok(u16::from_le_bytes(read_array::<2>(bytes, cursor)?))
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, DeviceContractError> {
    Ok(u32::from_le_bytes(read_array::<4>(bytes, cursor)?))
}

fn read_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, DeviceContractError> {
    Ok(u64::from_le_bytes(read_array::<8>(bytes, cursor)?))
}

/// Native instrument definition for a bounded Drum Rack backed by an existing
/// child `NativeInstrumentRegistry`.
pub struct DrumRackDefinition<'a> {
    children: &'a NativeInstrumentRegistry<'a>,
}

impl<'a> DrumRackDefinition<'a> {
    pub fn new(children: &'a NativeInstrumentRegistry<'a>) -> Result<Self, DeviceContractError> {
        if children.definition(DRUM_RACK_TYPE_ID).is_some() {
            return Err(DeviceContractError::DuplicateDeviceType);
        }
        Ok(Self { children })
    }

    /// Prepare a control-side multi-output Drum Rack factory whose pads are
    /// latency-aligned per native output port (`MAIN_STEREO`, and `AUX_STEREO`
    /// only when at least one active pad routes to it).
    pub fn prepare_multi_output_runtime(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
    ) -> Result<PreparedDrumRackMultiOutput, DeviceContractError> {
        let prepared = self.prepare_rack_inner(state, context, limits, true)?;
        Ok(PreparedDrumRackMultiOutput { inner: prepared })
    }

    fn prepare_rack(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        Ok(Box::new(
            self.prepare_rack_inner(state, context, limits, false)?,
        ))
    }

    fn prepare_rack_inner(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
        align_per_port: bool,
    ) -> Result<PreparedDrumRack, DeviceContractError> {
        context.validate_for(state)?;
        let spec = DrumRackSpec::decode_and_migrate_state(state)?;
        let bindings = spec.compute_asset_bindings()?;

        let mut prepared_pads: Vec<PreparedPadFactory> = Vec::new();
        let mut pad_latencies: Vec<u32> = Vec::new();

        for (pad, slot_map) in spec.pads.iter().zip(bindings.per_pad_maps) {
            if pad.muted {
                continue;
            }
            let Some(child_state) = &pad.state else {
                continue;
            };
            let pad_resources = PadDeviceResources {
                parent: context.resources,
                mappings: &slot_map,
            };
            let pad_context = DevicePreparationContext {
                sample_rate: context.sample_rate,
                tuning: context.tuning,
                resources: &pad_resources,
            };
            let prepared_inst = match limits {
                Some(child_limits) => self.children.prepare_instrument_with_runtime_limits(
                    child_state,
                    &pad_context,
                    child_limits,
                )?,
                None => self
                    .children
                    .prepare_instrument(child_state, &pad_context)?,
            };
            let latency = prepared_inst.algorithmic_latency_frames().unwrap_or(0);
            let Some(factory) = prepared_inst.prepare_mutable_runtime()? else {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            };
            let child_latency = factory.algorithmic_latency_frames().unwrap_or(latency);
            if child_latency > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            pad_latencies.push(child_latency);
            prepared_pads.push(PreparedPadFactory {
                pad_id: pad.pad_id,
                device_id: pad.device_id,
                receive_note: pad.receive_note,
                play_note: pad.play_note,
                choke_group: pad.choke_group,
                gain: pad.gain,
                output_port: pad.output_port,
                compensation_delay_frames: 0,
                asset_slot_map: slot_map,
                factory,
            });
        }

        let has_aux_port = prepared_pads
            .iter()
            .any(|pad| pad.output_port == NativeOutputPortId::AUX_STEREO);
        let main_port_latency = prepared_pads
            .iter()
            .zip(&pad_latencies)
            .filter(|(pad, _)| pad.output_port == NativeOutputPortId::MAIN_STEREO)
            .map(|(_, &lat)| lat)
            .max()
            .unwrap_or(0);
        let aux_port_latency = prepared_pads
            .iter()
            .zip(&pad_latencies)
            .filter(|(pad, _)| pad.output_port == NativeOutputPortId::AUX_STEREO)
            .map(|(_, &lat)| lat)
            .max()
            .unwrap_or(0);
        let rack_latency_frames = main_port_latency.max(aux_port_latency);
        if rack_latency_frames > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        for (pad, latency) in prepared_pads.iter_mut().zip(&pad_latencies) {
            let target_latency = if align_per_port {
                if pad.output_port == NativeOutputPortId::AUX_STEREO {
                    aux_port_latency
                } else {
                    main_port_latency
                }
            } else {
                rack_latency_frames
            };
            let comp = target_latency.saturating_sub(*latency);
            if comp > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            pad.compensation_delay_frames = comp;
        }

        let port_count = if has_aux_port { 2 } else { 1 };
        let reported_main_latency = if align_per_port {
            main_port_latency
        } else {
            rack_latency_frames
        };
        let reported_aux_latency = if align_per_port {
            aux_port_latency
        } else {
            rack_latency_frames
        };
        let port_descriptors = [
            NativeOutputPortDescriptor {
                id: NativeOutputPortId::MAIN_STEREO,
                label: "main",
                layout: NativeOutputChannelLayout::Stereo,
                algorithmic_latency_frames: reported_main_latency,
            },
            NativeOutputPortDescriptor {
                id: NativeOutputPortId::AUX_STEREO,
                label: "aux",
                layout: NativeOutputChannelLayout::Stereo,
                algorithmic_latency_frames: reported_aux_latency,
            },
        ];

        let mut max_events = DRUM_RACK_MAX_EVENTS_PER_BLOCK;
        let mut max_active = DRUM_RACK_MAX_ACTIVE_OCCURRENCES;
        let mut max_tail = 0_u64;
        let mut supports_gain = true;
        let mut supports_active_ids = true;
        let mut steals_releasing = true;
        let any_active = !prepared_pads.is_empty();

        for pad in &prepared_pads {
            max_events = max_events.min(pad.factory.max_events_per_block());
            max_active = max_active.min(pad.factory.max_active_occurrences());
            let pad_tail = pad
                .factory
                .max_release_tail_frames()
                .checked_add(u64::from(pad.compensation_delay_frames))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            max_tail = max_tail.max(pad_tail);
            supports_gain &= pad.factory.supports_occurrence_gain();
            supports_active_ids &= pad.factory.supports_active_occurrence_ids();
            steals_releasing &= pad.factory.steals_releasing_voices();
        }

        if !any_active {
            supports_gain = true;
            supports_active_ids = true;
            steals_releasing = false;
        }
        if max_events == 0 || max_active == 0 {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        // Exact control-allocated runtime storage calculation matching fixed_storage_bytes().
        let pads_vec_bytes = prepared_pads
            .len()
            .checked_mul(std::mem::size_of::<PadRuntime>())
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        let chunk_events_bytes = max_events
            .checked_mul(std::mem::size_of::<NativeInstrumentEvent>())
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        let mut twin_bytes = std::mem::size_of::<DrumRackRuntime>()
            .checked_add(pads_vec_bytes)
            .and_then(|sum| sum.checked_add(chunk_events_bytes))
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;

        for pad in &prepared_pads {
            let delay_bytes = usize::try_from(pad.compensation_delay_frames)
                .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?
                .checked_mul(std::mem::size_of::<StereoFrame>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let scratch_events_bytes = max_events
                .checked_mul(std::mem::size_of::<NativeInstrumentEvent>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let slot_map_bytes = pad
                .asset_slot_map
                .len()
                .checked_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            twin_bytes = twin_bytes
                .checked_add(pad.factory.declared_twin_bytes())
                .and_then(|sum| sum.checked_add(delay_bytes))
                .and_then(|sum| sum.checked_add(scratch_events_bytes))
                .and_then(|sum| sum.checked_add(slot_map_bytes))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        }

        if let Some(host_limits) = limits {
            let pair_bytes = twin_bytes
                .checked_mul(2)
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            if pair_bytes > host_limits.max_pair_bytes
                || max_tail > host_limits.max_tail_frames
                || max_events > host_limits.max_events_per_block
                || max_active > host_limits.max_active_occurrences
            {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
        }

        Ok(PreparedDrumRack {
            rack_id: spec.rack_id,
            gain: spec.gain,
            sample_rate: context.sample_rate,
            rack_latency_frames,
            port_descriptors,
            port_count,
            max_events_per_block: max_events,
            max_active_occurrences: max_active,
            max_release_tail_frames: max_tail,
            declared_twin_bytes: twin_bytes,
            supports_occurrence_gain: supports_gain,
            supports_active_occurrence_ids: supports_active_ids,
            steals_releasing_voices: steals_releasing,
            pads: Arc::new(prepared_pads),
        })
    }
}

impl NativeDeviceMetadata for DrumRackDefinition<'_> {
    fn type_id(&self) -> DeviceTypeId {
        DRUM_RACK_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("drum rack")
    }

    fn state_version(&self) -> u32 {
        DRUM_RACK_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let Some(rack_id) = NonZeroU64::new(1) else {
            return Err(DeviceContractError::InvalidId);
        };
        DrumRackSpec {
            rack_id,
            gain: 1.0,
            pads: Vec::new(),
        }
        .encode_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = DrumRackSpec::decode_and_migrate_state(state)?;
        for pad in &mut spec.pads {
            if let Some(child) = &pad.state {
                pad.state = Some(self.children.migrate_state(child)?);
            }
        }
        spec.encode_state()
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let spec = DrumRackSpec::decode_and_migrate_state(state)?;
        match parameter {
            PARAM_DRUM_RACK_GAIN => Ok(ParameterValue::Float(spec.gain)),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = DrumRackSpec::decode_and_migrate_state(state)?;
        match (parameter, value) {
            (PARAM_DRUM_RACK_GAIN, ParameterValue::Float(v))
                if v.is_finite() && (0.0..=DRUM_RACK_MAX_PAD_GAIN).contains(&v) =>
            {
                spec.gain = v;
            }
            (PARAM_DRUM_RACK_GAIN, _) => return Err(DeviceContractError::InvalidParameterValue),
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        spec.encode_state()
    }
}

impl NativeInstrumentDefinition for DrumRackDefinition<'_> {
    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedDrumRackRuntime>())
    }

    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        self.prepare_rack(state, context, None)
    }

    fn prepare_instrument_with_runtime_limits(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: NativeInstrumentRuntimeLimits,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        self.prepare_rack(state, context, Some(limits))
    }
}

struct PreparedPadFactory {
    pad_id: NonZeroU64,
    device_id: NonZeroU64,
    receive_note: u8,
    play_note: u8,
    choke_group: Option<NonZeroU8>,
    gain: f32,
    output_port: NativeOutputPortId,
    compensation_delay_frames: u32,
    asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    factory: Box<dyn PreparedMutableInstrumentRuntime>,
}

/// Control-prepared multi-output Drum Rack factory exposing exact non-decorative
/// native output port descriptors (`MAIN_STEREO`, plus `AUX_STEREO` when used)
/// and creating a zero-allocation `DrumRackRuntime`.
pub struct PreparedDrumRackMultiOutput {
    inner: PreparedDrumRack,
}

impl PreparedDrumRackMultiOutput {
    pub fn output_port_descriptors(&self) -> &[NativeOutputPortDescriptor] {
        &self.inner.port_descriptors[..self.inner.port_count]
    }

    pub const fn declared_twin_bytes(&self) -> usize {
        self.inner.declared_twin_bytes
    }

    pub fn create_runtime(&self) -> DrumRackRuntime {
        self.inner.create_runtime_inner()
    }
}

struct PreparedDrumRack {
    rack_id: NonZeroU64,
    gain: f32,
    sample_rate: u32,
    rack_latency_frames: u32,
    port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    port_count: usize,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    pads: Arc<Vec<PreparedPadFactory>>,
}

impl PreparedDrumRack {
    fn create_runtime_inner(&self) -> DrumRackRuntime {
        let mut pads = Vec::with_capacity(self.pads.len());
        let mut note_to_pad = [None; 128];

        for (index, prepared) in self.pads.iter().enumerate() {
            let delay = if prepared.compensation_delay_frames > 0 {
                Some(DrumCompensationDelay::new_on_control(
                    prepared.compensation_delay_frames as usize,
                ))
            } else {
                None
            };
            let mut asset_slot_map = Vec::with_capacity(prepared.asset_slot_map.len());
            asset_slot_map.extend_from_slice(&prepared.asset_slot_map);
            let event_scratch = vec![
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 1,
                };
                self.max_events_per_block
            ];
            let port_index = if prepared.output_port == NativeOutputPortId::AUX_STEREO {
                1
            } else {
                0
            };
            note_to_pad[usize::from(prepared.receive_note)] = Some(index as u8);
            pads.push(PadRuntime {
                pad_id: prepared.pad_id,
                device_id: prepared.device_id,
                receive_note: prepared.receive_note,
                play_note: prepared.play_note,
                choke_group: prepared.choke_group,
                gain: prepared.gain,
                output_port: prepared.output_port,
                port_index,
                compensation_delay_frames: prepared.compensation_delay_frames,
                asset_slot_map,
                runtime: prepared.factory.create_runtime(),
                delay,
                event_scratch,
                event_len: 0,
            });
        }

        let chunk_events = vec![
            NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            };
            self.max_events_per_block
        ];

        DrumRackRuntime {
            rack_id: self.rack_id,
            gain: self.gain,
            sample_rate: self.sample_rate,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            pads,
            note_to_pad,
            routed: [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            routed_len: 0,
            chunk_events,
            pad_scratch: [[0.0; 2]; DRUM_RACK_CHUNK_FRAMES],
            scratch_dirty: false,
        }
    }
}

impl PreparedNativeInstrument for PreparedDrumRack {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.rack_latency_frames)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedDrumRackRuntime {
            rack_id: self.rack_id,
            gain: self.gain,
            sample_rate: self.sample_rate,
            rack_latency_frames: self.rack_latency_frames,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            max_active_occurrences: self.max_active_occurrences,
            max_release_tail_frames: self.max_release_tail_frames,
            declared_twin_bytes: self.declared_twin_bytes,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            steals_releasing_voices: self.steals_releasing_voices,
            pads: Arc::clone(&self.pads),
        })))
    }
}

struct PreparedDrumRackRuntime {
    rack_id: NonZeroU64,
    gain: f32,
    sample_rate: u32,
    rack_latency_frames: u32,
    port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    port_count: usize,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    pads: Arc<Vec<PreparedPadFactory>>,
}

struct DrumRackRetargetProof {
    rack_id: NonZeroU64,
    sample_rate: u32,
}

impl PreparedInstrumentHistoryRetarget for DrumRackRetargetProof {
    fn declared_fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl PreparedMutableInstrumentRuntime for PreparedDrumRackRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        self.supports_active_occurrence_ids
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.supports_occurrence_gain
    }

    fn steals_releasing_voices(&self) -> bool {
        self.steals_releasing_voices
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.rack_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        DRUM_RACK_RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        self.declared_twin_bytes
    }

    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn max_events_per_block(&self) -> usize {
        self.max_events_per_block
    }

    fn max_active_occurrences(&self) -> usize {
        self.max_active_occurrences
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.max_release_tail_frames
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        let prepared = PreparedDrumRack {
            rack_id: self.rack_id,
            gain: self.gain,
            sample_rate: self.sample_rate,
            rack_latency_frames: self.rack_latency_frames,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            max_active_occurrences: self.max_active_occurrences,
            max_release_tail_frames: self.max_release_tail_frames,
            declared_twin_bytes: self.declared_twin_bytes,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            steals_releasing_voices: self.steals_releasing_voices,
            pads: Arc::clone(&self.pads),
        };
        Box::new(prepared.create_runtime_inner())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            DrumRackRetargetProof {
                rack_id: self.rack_id,
                sample_rate: self.sample_rate,
            },
        )))
    }
}

struct DrumCompensationDelay {
    frames: Vec<StereoFrame>,
    next: usize,
    non_zero_remaining: usize,
}

impl DrumCompensationDelay {
    fn new_on_control(len: usize) -> Self {
        Self {
            frames: vec![[0.0; 2]; len],
            next: 0,
            non_zero_remaining: 0,
        }
    }

    fn process(&mut self, samples: &mut [StereoFrame]) {
        let len = self.frames.len();
        if len == 0 || samples.is_empty() {
            return;
        }
        let n = samples.len();
        if self.non_zero_remaining == 0 && samples.iter().all(|s| s[0] == 0.0 && s[1] == 0.0) {
            self.next = (self.next + n) % len;
            return;
        }
        let mut next = self.next;
        let mut last_nonzero_from_end = 0_usize;
        for (i, sample) in samples.iter_mut().enumerate() {
            let input = *sample;
            if input[0] != 0.0 || input[1] != 0.0 {
                last_nonzero_from_end = n - i;
            }
            let out = self.frames[next];
            self.frames[next] = input;
            next += 1;
            if next == len {
                next = 0;
            }
            *sample = out;
        }
        self.next = next;
        let decayed = self.non_zero_remaining.saturating_sub(n);
        if last_nonzero_from_end > 0 {
            let from_input = len.saturating_sub(last_nonzero_from_end - 1);
            self.non_zero_remaining = decayed.max(from_input);
        } else {
            self.non_zero_remaining = decayed;
        }
    }

    fn reset(&mut self) {
        if self.non_zero_remaining > 0 {
            self.frames.fill([0.0; 2]);
            self.non_zero_remaining = 0;
        }
        self.next = 0;
    }

    #[inline]
    fn is_quiet(&self) -> bool {
        self.non_zero_remaining == 0
    }

    fn copy_from(&mut self, other: &Self) {
        if self.frames.len() == other.frames.len() {
            if self.non_zero_remaining > 0 || other.non_zero_remaining > 0 {
                self.frames.copy_from_slice(&other.frames);
            }
            self.next = other.next;
            self.non_zero_remaining = other.non_zero_remaining;
        }
    }

    fn storage_bytes(&self) -> usize {
        self.frames
            .capacity()
            .saturating_mul(std::mem::size_of::<StereoFrame>())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RoutedPadOccurrence {
    occurrence_id: u64,
    pad_index: u8,
    note_off_sent: bool,
}

impl RoutedPadOccurrence {
    const EMPTY: Self = Self {
        occurrence_id: 0,
        pad_index: 0,
        note_off_sent: false,
    };
}

struct PadRuntime {
    pad_id: NonZeroU64,
    device_id: NonZeroU64,
    receive_note: u8,
    play_note: u8,
    choke_group: Option<NonZeroU8>,
    gain: f32,
    output_port: NativeOutputPortId,
    port_index: usize,
    compensation_delay_frames: u32,
    asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    runtime: Box<dyn MutableInstrumentRuntime>,
    delay: Option<DrumCompensationDelay>,
    event_scratch: Vec<NativeInstrumentEvent>,
    event_len: usize,
}

/// Real-time Drum Rack runtime implementing both `MutableInstrumentRuntime`
/// (single stereo sum) and `MultiOutputInstrumentRuntime` (distinct `MAIN_STEREO`
/// and optional `AUX_STEREO` pad outputs without silent duplication).
pub struct DrumRackRuntime {
    rack_id: NonZeroU64,
    gain: f32,
    sample_rate: u32,
    port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    port_count: usize,
    max_events_per_block: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    pads: Vec<PadRuntime>,
    note_to_pad: [Option<u8>; 128],
    routed: [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
    routed_len: usize,
    chunk_events: Vec<NativeInstrumentEvent>,
    pad_scratch: [StereoFrame; DRUM_RACK_CHUNK_FRAMES],
    scratch_dirty: bool,
}

impl DrumRackRuntime {
    #[inline]
    fn find_routed(
        routed: &[RoutedPadOccurrence],
        len: usize,
        occurrence_id: u64,
    ) -> Option<usize> {
        routed[..len]
            .iter()
            .position(|entry| entry.occurrence_id == occurrence_id)
    }

    /// Single-pass dry-run over `events` returning the bitmask of pads that
    /// receive at least one routed event and the resulting dense routed table.
    fn simulate_touched_pads(
        &self,
        events: &[NativeInstrumentEvent],
    ) -> Result<
        (
            u16,
            [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            usize,
        ),
        NativeInstrumentRuntimeError,
    > {
        let mut sim_routed = [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.routed_len;
        sim_routed[..sim_len].copy_from_slice(&self.routed[..sim_len]);
        let mut touched_mask = 0_u16;
        let all_pads_mask = if self.pads.len() >= 16 {
            u16::MAX
        } else {
            (1_u16 << self.pads.len()) - 1
        };

        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    ..
                } => {
                    let Some(pad_idx_u8) =
                        self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                    else {
                        continue;
                    };
                    let pad_idx = usize::from(pad_idx_u8);
                    let Some(matched_pad) = self.pads.get(pad_idx) else {
                        continue;
                    };
                    if let Some(group) = matched_pad.choke_group {
                        for entry in &mut sim_routed[..sim_len] {
                            let entry_pad = usize::from(entry.pad_index);
                            if entry_pad != pad_idx
                                && !entry.note_off_sent
                                && self
                                    .pads
                                    .get(entry_pad)
                                    .is_some_and(|other| other.choke_group == Some(group))
                            {
                                entry.note_off_sent = true;
                                touched_mask |= 1_u16 << entry_pad;
                            }
                        }
                    }

                    if let Some(existing) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        sim_routed[existing] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                    } else if sim_len < sim_routed.len() {
                        sim_routed[sim_len] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                        sim_len += 1;
                    } else {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }
                    touched_mask |= 1_u16 << pad_idx;
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        let entry = &mut sim_routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            touched_mask |= 1_u16 << usize::from(entry.pad_index);
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id.get())
                    {
                        touched_mask |= 1_u16 << usize::from(sim_routed[slot].pad_index);
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    touched_mask |= all_pads_mask;
                }
            }
        }
        Ok((touched_mask, sim_routed, sim_len))
    }

    /// Extract all events destined for `target_pad` while simulating shared
    /// choke-group state across all pads in exact chronological order.
    fn simulate_events_for_pad(
        &self,
        target_pad: usize,
        events: &[NativeInstrumentEvent],
        out: &mut [NativeInstrumentEvent],
    ) -> Result<
        (
            usize,
            [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            usize,
        ),
        NativeInstrumentRuntimeError,
    > {
        let mut sim_routed = [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.routed_len;
        sim_routed[..sim_len].copy_from_slice(&self.routed[..sim_len]);
        let mut len = 0_usize;
        let cap = self.max_events_per_block.min(out.len());

        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => {
                    let Some(pad_idx_u8) =
                        self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                    else {
                        continue;
                    };
                    let pad_idx = usize::from(pad_idx_u8);
                    let Some(matched_pad) = self.pads.get(pad_idx) else {
                        continue;
                    };
                    if let Some(group) = matched_pad.choke_group {
                        for entry in &mut sim_routed[..sim_len] {
                            let entry_pad = usize::from(entry.pad_index);
                            if entry_pad != pad_idx
                                && !entry.note_off_sent
                                && self
                                    .pads
                                    .get(entry_pad)
                                    .is_some_and(|other| other.choke_group == Some(group))
                            {
                                entry.note_off_sent = true;
                                if entry_pad == target_pad {
                                    if len >= cap {
                                        return Err(
                                            NativeInstrumentRuntimeError::EventCapacityExceeded,
                                        );
                                    }
                                    out[len] = NativeInstrumentEvent::NoteOff {
                                        frame_offset,
                                        occurrence_id: entry.occurrence_id,
                                    };
                                    len += 1;
                                }
                            }
                        }
                    }

                    if let Some(existing) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        sim_routed[existing] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                    } else if sim_len < sim_routed.len() {
                        sim_routed[sim_len] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                        sim_len += 1;
                    } else {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }

                    if pad_idx == target_pad {
                        if len >= cap {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = NativeInstrumentEvent::NoteOn {
                            frame_offset,
                            occurrence_id,
                            pitch: matched_pad.play_note,
                            velocity,
                        };
                        len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        let entry = &mut sim_routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            if usize::from(entry.pad_index) == target_pad {
                                if len >= cap {
                                    return Err(
                                        NativeInstrumentRuntimeError::EventCapacityExceeded,
                                    );
                                }
                                out[len] = event;
                                len += 1;
                            }
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id.get())
                        && usize::from(sim_routed[slot].pad_index) == target_pad
                    {
                        if len >= cap {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    if len >= cap {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    }
                    out[len] = event;
                    len += 1;
                }
            }
        }
        Ok((len, sim_routed, sim_len))
    }

    fn filter_gains_for_pad(
        routed: &[RoutedPadOccurrence],
        routed_len: usize,
        pad_index: usize,
        caller_gains: &[NativeInstrumentOccurrenceGain],
        out: &mut [NativeInstrumentOccurrenceGain; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
    ) -> usize {
        let mut len = 0_usize;
        for &gain in caller_gains {
            if let Some(slot) = Self::find_routed(routed, routed_len, gain.occurrence_id())
                && usize::from(routed[slot].pad_index) == pad_index
                && len < out.len()
            {
                out[len] = gain;
                len += 1;
            }
        }
        len
    }

    fn prune_finished_routed(&mut self) {
        if self.routed_len == 0 {
            return;
        }
        let mut pad_mask = 0_u16;
        for entry in &self.routed[..self.routed_len] {
            pad_mask |= 1_u16 << usize::from(entry.pad_index);
        }
        let mut active_buf = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        while pad_mask != 0 {
            let pad_idx = pad_mask.trailing_zeros() as usize;
            pad_mask &= pad_mask - 1;
            let Some(pad) = self.pads.get(pad_idx) else {
                continue;
            };
            if pad.runtime.is_quiescent() {
                let mut i = 0;
                while i < self.routed_len {
                    if usize::from(self.routed[i].pad_index) == pad_idx {
                        self.routed_len -= 1;
                        self.routed[i] = self.routed[self.routed_len];
                    } else {
                        i += 1;
                    }
                }
            } else if pad.runtime.supports_active_occurrence_ids()
                && let Ok(n) = pad.runtime.active_occurrence_ids(&mut active_buf)
            {
                let active = &active_buf[..n];
                let mut i = 0;
                while i < self.routed_len {
                    let entry = self.routed[i];
                    if usize::from(entry.pad_index) == pad_idx
                        && entry.note_off_sent
                        && !active.contains(&entry.occurrence_id)
                    {
                        self.routed_len -= 1;
                        self.routed[i] = self.routed[self.routed_len];
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }
}

fn shift_event_offset(event: NativeInstrumentEvent, local_offset: usize) -> NativeInstrumentEvent {
    match event {
        NativeInstrumentEvent::Expression { expression, .. } => NativeInstrumentEvent::Expression {
            frame_offset: local_offset,
            expression,
        },
        NativeInstrumentEvent::ControlChange { cc, value, .. } => {
            NativeInstrumentEvent::ControlChange {
                frame_offset: local_offset,
                cc,
                value,
            }
        }
        NativeInstrumentEvent::PitchBend { value, .. } => NativeInstrumentEvent::PitchBend {
            frame_offset: local_offset,
            value,
        },
        NativeInstrumentEvent::NotePressure {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NotePressure {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NotePitchBend {
            occurrence_id,
            cents,
            ..
        } => NativeInstrumentEvent::NotePitchBend {
            frame_offset: local_offset,
            occurrence_id,
            cents,
        },
        NativeInstrumentEvent::NoteTimbre {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NoteTimbre {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NoteOn {
            occurrence_id,
            pitch,
            velocity,
            ..
        } => NativeInstrumentEvent::NoteOn {
            frame_offset: local_offset,
            occurrence_id,
            pitch,
            velocity,
        },
        NativeInstrumentEvent::NoteOff { occurrence_id, .. } => NativeInstrumentEvent::NoteOff {
            frame_offset: local_offset,
            occurrence_id,
        },
    }
}

impl MutableInstrumentRuntime for DrumRackRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        self.supports_active_occurrence_ids
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.supports_occurrence_gain
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        if !self.supports_active_occurrence_ids {
            return Err(NativeInstrumentRuntimeError::UnsupportedActiveOccurrenceIds);
        }
        let mut merged = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut count = 0_usize;
        let mut pad_buf = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        for pad in &self.pads {
            let n = pad.runtime.active_occurrence_ids(&mut pad_buf)?;
            for &id in &pad_buf[..n] {
                if !merged[..count].contains(&id) {
                    if count >= merged.len() {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }
                    merged[count] = id;
                    count += 1;
                }
            }
        }
        merged[..count].sort_unstable();
        if count > output.len() {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        output[..count].copy_from_slice(&merged[..count]);
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.max_events_per_block {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if events.is_empty() {
            for pad in &self.pads {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            }
            return Ok(());
        }
        let (touched_mask, _, _) = self.simulate_touched_pads(events)?;
        if touched_mask == 0 {
            for pad in &self.pads {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            }
            return Ok(());
        }
        if events.len() + self.routed_len <= 16 {
            let mut pad_events = [NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            }; 16];
            for (pad_idx, pad) in self.pads.iter().enumerate() {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                if (touched_mask & (1_u16 << pad_idx)) == 0 {
                    pad.runtime
                        .preflight_events(&[], frame_count, &pad_resources)?;
                } else {
                    let (len, _, _) =
                        self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?;
                    pad.runtime.preflight_events(
                        &pad_events[..len],
                        frame_count,
                        &pad_resources,
                    )?;
                }
            }
            return Ok(());
        }
        let mut pad_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DRUM_RACK_MAX_EVENTS_PER_BLOCK];
        for (pad_idx, pad) in self.pads.iter().enumerate() {
            let pad_resources = PadDeviceResources {
                parent: resources,
                mappings: &pad.asset_slot_map,
            };
            if (touched_mask & (1_u16 << pad_idx)) == 0 {
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            } else {
                let (len, _, _) = self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?;
                pad.runtime
                    .preflight_events(&pad_events[..len], frame_count, &pad_resources)?;
            }
        }
        Ok(())
    }

    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        for pad in &self.pads {
            let pad_resources = PadDeviceResources {
                parent: resources,
                mappings: &pad.asset_slot_map,
            };
            pad.runtime.preflight_clock(clock, frames, &pad_resources)?;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if gains.is_empty() {
            return Ok(());
        }
        if !self.supports_occurrence_gain {
            return Err(NativeInstrumentRuntimeError::UnsupportedOccurrenceGain);
        }
        if gains.len() > DRUM_RACK_MAX_ACTIVE_OCCURRENCES {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        let (touched_mask, sim_routed, sim_len) = self.simulate_touched_pads(events)?;
        let mut pad_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DRUM_RACK_MAX_EVENTS_PER_BLOCK];
        let mut pad_gains = [gains[0]; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        for (pad_idx, pad) in self.pads.iter().enumerate() {
            let g_len =
                Self::filter_gains_for_pad(&sim_routed, sim_len, pad_idx, gains, &mut pad_gains);
            if g_len > 0 {
                let ev_len = if (touched_mask & (1_u16 << pad_idx)) == 0 {
                    0
                } else {
                    self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?
                        .0
                };
                pad.runtime
                    .preflight_occurrence_gains(&pad_events[..ev_len], &pad_gains[..g_len])?;
            }
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, clock, &[], resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        let total_frames = frames.len();
        if total_frames == 0 || self.pads.is_empty() {
            return;
        }
        let mut chunk_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; DRUM_RACK_MAX_ACTIVE_OCCURRENCES]);
        let mut pad_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; DRUM_RACK_MAX_ACTIVE_OCCURRENCES]);

        let mut event_cursor = 0_usize;
        let mut chunk_start = 0_usize;
        while chunk_start < total_frames {
            let chunk_len = (total_frames - chunk_start).min(DRUM_RACK_CHUNK_FRAMES);
            let chunk_end = chunk_start + chunk_len;

            let mut chunk_event_len = 0_usize;
            if event_cursor < events.len() {
                while event_cursor < events.len() && events[event_cursor].frame_offset() < chunk_end
                {
                    if chunk_event_len < self.chunk_events.len() {
                        let local_offset = events[event_cursor]
                            .frame_offset()
                            .saturating_sub(chunk_start);
                        self.chunk_events[chunk_event_len] =
                            shift_event_offset(events[event_cursor], local_offset);
                        chunk_event_len += 1;
                    }
                    event_cursor += 1;
                }
                for idx in 0..chunk_event_len {
                    let ev = self.chunk_events[idx];
                    self.route_single_event(ev);
                }
            }

            let active_gains: &[NativeInstrumentOccurrenceGain] =
                if let Some(storage) = chunk_gains_storage.as_mut() {
                    let gain_len = gains.len().min(storage.len());
                    for (dst, &src) in storage[..gain_len].iter_mut().zip(&gains[..gain_len]) {
                        *dst = src.advance_frames(chunk_start as u64).unwrap_or(src);
                    }
                    &storage[..gain_len]
                } else {
                    &[]
                };

            let offset_clock = clock.map(|base| OffsetClock {
                clock: base,
                offset: chunk_start,
            });
            let chunk_clock_ref: Option<&dyn NativeInstrumentClock> = offset_clock
                .as_ref()
                .map(|c| c as &dyn NativeInstrumentClock);
            let out_slice = &mut frames[chunk_start..chunk_end];
            let rack_gain = self.gain;

            for pad_idx in 0..self.pads.len() {
                let pad_event_len = self.pads[pad_idx].event_len;
                let zero_event_quiescent =
                    pad_event_len == 0 && self.pads[pad_idx].runtime.is_quiescent();
                let delay_quiet = self.pads[pad_idx]
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);

                if zero_event_quiescent && delay_quiet {
                    if self.scratch_dirty {
                        self.pad_scratch[..chunk_len].fill([0.0; 2]);
                        self.scratch_dirty = false;
                    }
                    let scratch = &mut self.pad_scratch[..chunk_len];
                    let pad = &mut self.pads[pad_idx];
                    let pad_resources = PadDeviceResources {
                        parent: resources,
                        mappings: &pad.asset_slot_map,
                    };
                    pad.runtime.process_block_with_clock_and_occurrence_gains(
                        &[],
                        scratch,
                        chunk_clock_ref,
                        &[],
                        &pad_resources,
                    );
                    continue;
                }

                let g_slice: &[NativeInstrumentOccurrenceGain] =
                    if self.supports_occurrence_gain && !active_gains.is_empty() {
                        if let Some(buf) = pad_gains_storage.as_mut() {
                            let g_len = Self::filter_gains_for_pad(
                                &self.routed,
                                self.routed_len,
                                pad_idx,
                                active_gains,
                                buf,
                            );
                            &buf[..g_len]
                        } else {
                            &[]
                        }
                    } else {
                        &[]
                    };
                let scratch = &mut self.pad_scratch[..chunk_len];
                if self.scratch_dirty {
                    scratch.fill([0.0; 2]);
                }
                self.scratch_dirty = true;
                let pad = &mut self.pads[pad_idx];
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime.process_block_with_clock_and_occurrence_gains(
                    &pad.event_scratch[..pad_event_len],
                    scratch,
                    chunk_clock_ref,
                    g_slice,
                    &pad_resources,
                );
                pad.event_len = 0;
                if let Some(delay) = &mut pad.delay {
                    delay.process(scratch);
                }
                let combined_gain = pad.gain * rack_gain;
                if combined_gain != 0.0 {
                    for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                        dst[0] += src[0] * combined_gain;
                        dst[1] += src[1] * combined_gain;
                    }
                }
            }

            self.prune_finished_routed();
            chunk_start = chunk_end;
        }
    }

    fn reset(&mut self) {
        for pad in &mut self.pads {
            pad.runtime.reset();
            pad.event_len = 0;
            if let Some(delay) = &mut pad.delay {
                delay.reset();
            }
        }
        self.routed_len = 0;
        self.scratch_dirty = true;
    }

    fn is_quiescent(&self) -> bool {
        self.pads.iter().all(|pad| {
            pad.runtime.is_quiescent()
                && pad
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet)
        })
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.gain.to_bits() != other.gain.to_bits()
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
            || self.pads.len() != other.pads.len()
        {
            return false;
        }
        self.pads.iter().zip(&other.pads).all(|(a, b)| {
            a.pad_id == b.pad_id
                && a.device_id == b.device_id
                && a.receive_note == b.receive_note
                && a.play_note == b.play_note
                && a.choke_group == b.choke_group
                && a.gain.to_bits() == b.gain.to_bits()
                && a.output_port == b.output_port
                && a.compensation_delay_frames == b.compensation_delay_frames
                && a.asset_slot_map == b.asset_slot_map
                && a.runtime.can_copy_history_from(b.runtime.as_ref())
        })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        if !self.can_copy_history_from(previous) {
            return;
        }
        for (dst, src) in self.pads.iter_mut().zip(&other.pads) {
            dst.runtime.copy_history_from(src.runtime.as_ref());
            if let (Some(dst_delay), Some(src_delay)) = (&mut dst.delay, &src.delay) {
                dst_delay.copy_from(src_delay);
            }
        }
        self.routed[..other.routed_len].copy_from_slice(&other.routed[..other.routed_len]);
        self.routed_len = other.routed_len;
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let Some(retarget_proof) = proof.as_any().downcast_ref::<DrumRackRetargetProof>() else {
            return false;
        };
        if retarget_proof.rack_id != self.rack_id || retarget_proof.sample_rate != self.sample_rate
        {
            return false;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
        {
            return false;
        }
        // Every non-quiescent pad in `other` must exist in `self` with compatible
        // identity, latency compensation, asset slot mapping, and child runtime.
        for src in &other.pads {
            let src_quiescent = src.runtime.is_quiescent()
                && src
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);
            match self.pads.iter().find(|dst| dst.pad_id == src.pad_id) {
                Some(dst) => {
                    if !src_quiescent
                        && (dst.device_id != src.device_id
                            || dst.output_port != src.output_port
                            || dst.compensation_delay_frames != src.compensation_delay_frames
                            || dst.asset_slot_map != src.asset_slot_map
                            || !dst.runtime.can_copy_history_from(src.runtime.as_ref()))
                    {
                        return false;
                    }
                }
                None => {
                    if !src_quiescent {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if !self.can_retarget_history_from(previous, proof) {
            return;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        self.routed_len = 0;
        let mut dst_routed_cursor = 0_usize;

        for (src_idx, src) in other.pads.iter().enumerate() {
            let Some(dst_idx) = self.pads.iter().position(|dst| dst.pad_id == src.pad_id) else {
                continue;
            };
            let dst = &mut self.pads[dst_idx];
            if dst.device_id == src.device_id
                && dst.compensation_delay_frames == src.compensation_delay_frames
                && dst.asset_slot_map == src.asset_slot_map
                && dst.runtime.can_copy_history_from(src.runtime.as_ref())
            {
                dst.runtime.copy_history_from(src.runtime.as_ref());
                if let (Some(dst_delay), Some(src_delay)) = (&mut dst.delay, &src.delay) {
                    dst_delay.copy_from(src_delay);
                }
                for entry in &other.routed[..other.routed_len] {
                    if usize::from(entry.pad_index) == src_idx
                        && dst_routed_cursor < self.routed.len()
                    {
                        self.routed[dst_routed_cursor] = RoutedPadOccurrence {
                            occurrence_id: entry.occurrence_id,
                            pad_index: dst_idx as u8,
                            note_off_sent: entry.note_off_sent,
                        };
                        dst_routed_cursor += 1;
                    }
                }
            }
        }
        self.routed_len = dst_routed_cursor;
    }

    fn fixed_storage_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(
                self.pads
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PadRuntime>()),
            )
            .saturating_add(
                self.chunk_events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<NativeInstrumentEvent>()),
            );
        for pad in &self.pads {
            total = total
                .saturating_add(pad.runtime.fixed_storage_bytes())
                .saturating_add(
                    pad.event_scratch
                        .capacity()
                        .saturating_mul(std::mem::size_of::<NativeInstrumentEvent>()),
                )
                .saturating_add(
                    pad.asset_slot_map
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>()),
                );
            if let Some(delay) = &pad.delay {
                total = total.saturating_add(delay.storage_bytes());
            }
        }
        total
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl DrumRackRuntime {
    fn route_single_event(&mut self, event: NativeInstrumentEvent) {
        match event {
            NativeInstrumentEvent::NoteOn {
                frame_offset,
                occurrence_id,
                pitch,
                velocity,
            } => {
                let Some(pad_idx_u8) = self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                else {
                    return;
                };
                let pad_idx = usize::from(pad_idx_u8);
                let Some((choke_group, play_note)) = self
                    .pads
                    .get(pad_idx)
                    .map(|pad| (pad.choke_group, pad.play_note))
                else {
                    return;
                };
                if let Some(group) = choke_group {
                    for entry in &mut self.routed[..self.routed_len] {
                        let entry_pad = usize::from(entry.pad_index);
                        if entry_pad != pad_idx
                            && !entry.note_off_sent
                            && let Some(other_pad) = self.pads.get_mut(entry_pad)
                            && other_pad.choke_group == Some(group)
                        {
                            entry.note_off_sent = true;
                            if other_pad.event_len < other_pad.event_scratch.len() {
                                other_pad.event_scratch[other_pad.event_len] =
                                    NativeInstrumentEvent::NoteOff {
                                        frame_offset,
                                        occurrence_id: entry.occurrence_id,
                                    };
                                other_pad.event_len += 1;
                            }
                        }
                    }
                }

                if let Some(existing) =
                    Self::find_routed(&self.routed, self.routed_len, occurrence_id)
                {
                    self.routed[existing] = RoutedPadOccurrence {
                        occurrence_id,
                        pad_index: pad_idx_u8,
                        note_off_sent: false,
                    };
                } else if self.routed_len < self.routed.len() {
                    self.routed[self.routed_len] = RoutedPadOccurrence {
                        occurrence_id,
                        pad_index: pad_idx_u8,
                        note_off_sent: false,
                    };
                    self.routed_len += 1;
                } else {
                    return;
                }

                if let Some(pad) = self.pads.get_mut(pad_idx)
                    && pad.event_len < pad.event_scratch.len()
                {
                    pad.event_scratch[pad.event_len] = NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch: play_note,
                        velocity,
                    };
                    pad.event_len += 1;
                }
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(slot) = Self::find_routed(&self.routed, self.routed_len, occurrence_id)
                {
                    let entry = &mut self.routed[slot];
                    if !entry.note_off_sent {
                        entry.note_off_sent = true;
                        if let Some(pad) = self.pads.get_mut(usize::from(entry.pad_index))
                            && pad.event_len < pad.event_scratch.len()
                        {
                            pad.event_scratch[pad.event_len] = event;
                            pad.event_len += 1;
                        }
                    }
                }
            }
            NativeInstrumentEvent::NotePressure { occurrence_id, .. }
            | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
            | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                if let Some(slot) =
                    Self::find_routed(&self.routed, self.routed_len, occurrence_id.get())
                    && let Some(pad) = self.pads.get_mut(usize::from(self.routed[slot].pad_index))
                    && pad.event_len < pad.event_scratch.len()
                {
                    pad.event_scratch[pad.event_len] = event;
                    pad.event_len += 1;
                }
            }
            NativeInstrumentEvent::Expression { .. }
            | NativeInstrumentEvent::ControlChange { .. }
            | NativeInstrumentEvent::PitchBend { .. } => {
                for pad in &mut self.pads {
                    if pad.event_len < pad.event_scratch.len() {
                        pad.event_scratch[pad.event_len] = event;
                        pad.event_len += 1;
                    }
                }
            }
        }
    }
}

impl MultiOutputInstrumentRuntime for DrumRackRuntime {
    fn output_port_descriptors(&self) -> &[NativeOutputPortDescriptor] {
        &self.port_descriptors[..self.port_count]
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        MutableInstrumentRuntime::preflight_events(self, events, frame_count, resources)
    }

    fn process_block_multi_output(
        &mut self,
        events: &[NativeInstrumentEvent],
        outputs: &mut [&mut [StereoFrame]],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if outputs.len() != self.port_count {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        let total_frames = outputs[0].len();
        if outputs.iter().any(|buf| buf.len() != total_frames) {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        for out in outputs.iter_mut() {
            out.fill([0.0; 2]);
        }
        if total_frames == 0 || self.pads.is_empty() {
            return Ok(());
        }

        let mut event_cursor = 0_usize;
        let mut chunk_start = 0_usize;
        while chunk_start < total_frames {
            let chunk_len = (total_frames - chunk_start).min(DRUM_RACK_CHUNK_FRAMES);
            let chunk_end = chunk_start + chunk_len;

            let mut chunk_event_len = 0_usize;
            if event_cursor < events.len() {
                while event_cursor < events.len() && events[event_cursor].frame_offset() < chunk_end
                {
                    if chunk_event_len < self.chunk_events.len() {
                        let local_offset = events[event_cursor]
                            .frame_offset()
                            .saturating_sub(chunk_start);
                        self.chunk_events[chunk_event_len] =
                            shift_event_offset(events[event_cursor], local_offset);
                        chunk_event_len += 1;
                    }
                    event_cursor += 1;
                }
                for idx in 0..chunk_event_len {
                    let ev = self.chunk_events[idx];
                    self.route_single_event(ev);
                }
            }

            let offset_clock = clock.map(|base| OffsetClock {
                clock: base,
                offset: chunk_start,
            });
            let chunk_clock_ref: Option<&dyn NativeInstrumentClock> = offset_clock
                .as_ref()
                .map(|c| c as &dyn NativeInstrumentClock);
            let rack_gain = self.gain;

            for pad in &mut self.pads {
                let pad_event_len = pad.event_len;
                let zero_event_quiescent = pad_event_len == 0 && pad.runtime.is_quiescent();
                let delay_quiet = pad
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);

                if zero_event_quiescent && delay_quiet {
                    if self.scratch_dirty {
                        self.pad_scratch[..chunk_len].fill([0.0; 2]);
                        self.scratch_dirty = false;
                    }
                    let scratch = &mut self.pad_scratch[..chunk_len];
                    let pad_resources = PadDeviceResources {
                        parent: resources,
                        mappings: &pad.asset_slot_map,
                    };
                    pad.runtime.process_block_with_clock_and_occurrence_gains(
                        &[],
                        scratch,
                        chunk_clock_ref,
                        &[],
                        &pad_resources,
                    );
                    continue;
                }

                let scratch = &mut self.pad_scratch[..chunk_len];
                if self.scratch_dirty {
                    scratch.fill([0.0; 2]);
                }
                self.scratch_dirty = true;
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime.process_block_with_clock_and_occurrence_gains(
                    &pad.event_scratch[..pad_event_len],
                    scratch,
                    chunk_clock_ref,
                    &[],
                    &pad_resources,
                );
                pad.event_len = 0;
                if let Some(delay) = &mut pad.delay {
                    delay.process(scratch);
                }
                let combined_gain = pad.gain * rack_gain;
                if combined_gain != 0.0
                    && let Some(port_out) = outputs.get_mut(pad.port_index)
                {
                    let out_slice = &mut port_out[chunk_start..chunk_end];
                    for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                        dst[0] += src[0] * combined_gain;
                        dst[1] += src[1] * combined_gain;
                    }
                }
            }

            self.prune_finished_routed();
            chunk_start = chunk_end;
        }
        Ok(())
    }

    fn reset(&mut self) {
        MutableInstrumentRuntime::reset(self);
    }

    fn is_quiescent(&self) -> bool {
        MutableInstrumentRuntime::is_quiescent(self)
    }

    fn fixed_storage_bytes(&self) -> usize {
        MutableInstrumentRuntime::fixed_storage_bytes(self)
    }
}
