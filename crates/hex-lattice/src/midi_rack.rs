//! Bounded two-branch native MIDI Rack before one instrument, supporting up to
//! depth 2 nesting (`MIDI_RACK_MAX_DEPTH == 2`).
//!
//! Fans a single host event stream (`NativeInstrumentEvent` with stable
//! `occurrence_id`s, paired note-offs, MPE, and shared controller events) to
//! two ordered MIDI-processing branches prepared through the existing
//! `NativeMidiProcessorRegistry` (never a parallel registry or second
//! scheduler) and merges their outputs deterministically before the track's
//! instrument.
//!
//! Each rack level translates its emitted downstream occurrences into a
//! disjoint rack-owned `occurrence_id` namespace (`>= GENERATED_OCCURRENCE_ID_BASE`)
//! so simultaneous overlapping notes, transformed pitches, and duplicate pitch
//! outputs across nested branches stay independent and release cleanly with
//! zero stuck notes.
//!
//! Nesting is explicitly bounded at `MIDI_RACK_MAX_DEPTH == 2`: an outer MIDI
//! Rack branch may host one nested MIDI Rack whose branches contain flat leaf
//! MIDI processors. Deeper nesting (`depth > 2`), duplicate rack/branch/device
//! identities across levels (cycles/self-references), and capacity overflows
//! are explicitly refused on control before touching active state. All child
//! runtimes and scratch storage are allocated on control; callback processing
//! performs zero allocations, locks, I/O, or final drops.

mod definition;
mod runtime;

#[cfg(test)]
mod tests;

pub use self::definition::{MidiRackDefinition, PreparedMidiRack};

use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_NATIVE_DEVICE_STATE_BYTES, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::num::NonZeroU64;

/// Reserved native MIDI processor type ID for a bounded two-branch MIDI Rack.
pub const MIDI_RACK_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rack.midi");
pub const MIDI_RACK_STATE_VERSION: u32 = 1;
pub const MIDI_RACK_RUNTIME_VERSION: u32 = 1;
pub const MIDI_RACK_BRANCH_COUNT: usize = 2;
/// Explicit nesting ceiling: outer MIDI Rack (depth 1) may host nested MIDI
/// Racks (depth 2) whose branches contain leaf MIDI processors only.
pub const MIDI_RACK_MAX_DEPTH: usize = 2;
pub const MIDI_RACK_MAX_INPUT_EVENTS: usize = 259;
pub const MIDI_RACK_MAX_OUTPUT_EVENTS: usize = 259;
pub const MIDI_RACK_MAX_ACTIVE_OCCURRENCES: usize = 64;
/// Per-branch active occurrence ceiling (`32 * 2 == 64`), guaranteeing combined
/// downstream occurrences never exceed the host instrument voice budget.
pub const MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES: usize =
    MIDI_RACK_MAX_ACTIVE_OCCURRENCES / MIDI_RACK_BRANCH_COUNT;
pub const MIDI_RACK_MAX_WORK_UNITS: usize = MIDI_RACK_MAX_INPUT_EVENTS * 4;
const MIDI_RACK_STATE_MAGIC: &[u8; 4] = b"HXMR";

pub const PARAM_MIDI_RACK_BRANCH_1_BYPASS: ParameterId = ParameterId::from_static(1);
pub const PARAM_MIDI_RACK_BRANCH_2_BYPASS: ParameterId = ParameterId::from_static(2);

const DESCRIPTORS: [ParameterDescriptor; 2] = [
    ParameterDescriptor {
        id: PARAM_MIDI_RACK_BRANCH_1_BYPASS,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 1 bypass"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: PARAM_MIDI_RACK_BRANCH_2_BYPASS,
        label: hex_lattice_contract::ParameterLabel::from_static("branch 2 bypass"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(false),
        presentation: ParameterPresentation::Linear,
    },
];

/// Authored specification for one branch of a bounded two-branch MIDI Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct MidiRackBranchSpec {
    pub branch_id: NonZeroU64,
    pub device_id: NonZeroU64,
    /// When `true`, new onsets/CCs are muted on this branch while already-held
    /// occurrences still receive their paired `NoteOff`s.
    pub bypassed: bool,
    /// `None` represents a dry pass-through branch; `Some` prepares a child
    /// MIDI processor from `NativeMidiProcessorRegistry`.
    pub state: Option<NativeDeviceState>,
}

/// Authored specification for a bounded two-branch MIDI Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct MidiRackSpec {
    pub rack_id: NonZeroU64,
    pub branches: [MidiRackBranchSpec; MIDI_RACK_BRANCH_COUNT],
}

impl Default for MidiRackSpec {
    fn default() -> Self {
        Self {
            rack_id: NonZeroU64::MIN,
            branches: [
                MidiRackBranchSpec {
                    branch_id: NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN),
                    device_id: NonZeroU64::new(101).unwrap_or(NonZeroU64::MIN),
                    bypassed: false,
                    state: None,
                },
                MidiRackBranchSpec {
                    branch_id: NonZeroU64::new(2).unwrap_or(NonZeroU64::MIN),
                    device_id: NonZeroU64::new(102).unwrap_or(NonZeroU64::MIN),
                    bypassed: true,
                    state: None,
                },
            ],
        }
    }
}

impl MidiRackSpec {
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        let mut seen_racks = [0_u64; 3];
        let mut seen_racks_len = 0_usize;
        let mut seen_branches = [0_u64; 6];
        let mut seen_branches_len = 0_usize;
        let mut seen_devices = [0_u64; 6];
        let mut seen_devices_len = 0_usize;
        self.validate_at_depth(
            1,
            &mut seen_racks,
            &mut seen_racks_len,
            &mut seen_branches,
            &mut seen_branches_len,
            &mut seen_devices,
            &mut seen_devices_len,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_at_depth(
        &self,
        depth: usize,
        seen_racks: &mut [u64; 3],
        seen_racks_len: &mut usize,
        seen_branches: &mut [u64; 6],
        seen_branches_len: &mut usize,
        seen_devices: &mut [u64; 6],
        seen_devices_len: &mut usize,
    ) -> Result<(), DeviceContractError> {
        if depth == 0 || depth > MIDI_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let rack_raw = self.rack_id.get();
        if seen_racks[..*seen_racks_len].contains(&rack_raw) {
            return Err(DeviceContractError::InvalidId);
        }
        if *seen_racks_len >= seen_racks.len() {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        seen_racks[*seen_racks_len] = rack_raw;
        *seen_racks_len += 1;

        for branch in &self.branches {
            let b_raw = branch.branch_id.get();
            if seen_branches[..*seen_branches_len].contains(&b_raw) {
                return Err(DeviceContractError::InvalidId);
            }
            if *seen_branches_len >= seen_branches.len() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            seen_branches[*seen_branches_len] = b_raw;
            *seen_branches_len += 1;

            let d_raw = branch.device_id.get();
            if seen_devices[..*seen_devices_len].contains(&d_raw) {
                return Err(DeviceContractError::InvalidId);
            }
            if *seen_devices_len >= seen_devices.len() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            seen_devices[*seen_devices_len] = d_raw;
            *seen_devices_len += 1;

            if let Some(state) = &branch.state {
                state.type_id().validate()?;
                if state.state_version() == 0 {
                    return Err(DeviceContractError::InvalidStateVersion);
                }
                if !state.asset_references().is_empty() {
                    return Err(DeviceContractError::AssetResourcesUnavailable);
                }
                if state.type_id() == MIDI_RACK_TYPE_ID {
                    if depth >= MIDI_RACK_MAX_DEPTH {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    let nested = Self::decode_state_raw(state)?;
                    nested.validate_at_depth(
                        depth + 1,
                        seen_racks,
                        seen_racks_len,
                        seen_branches,
                        seen_branches_len,
                        seen_devices,
                        seen_devices_len,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Encode this rack spec into a strictly validated v1 `NativeDeviceState`.
    pub fn encode_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MIDI_RACK_STATE_MAGIC);
        bytes.extend_from_slice(&self.rack_id.get().to_le_bytes());
        for branch in &self.branches {
            bytes.extend_from_slice(&branch.branch_id.get().to_le_bytes());
            bytes.extend_from_slice(&branch.device_id.get().to_le_bytes());
            bytes.push(u8::from(branch.bypassed));
            match &branch.state {
                None => bytes.push(0),
                Some(state) => {
                    bytes.push(1);
                    let child_type = state.type_id();
                    let type_str = child_type.as_str()?;
                    let type_len = u16::try_from(type_str.len())
                        .map_err(|_| DeviceContractError::StateTooLarge)?;
                    let payload_len = u32::try_from(state.payload().len())
                        .map_err(|_| DeviceContractError::StateTooLarge)?;
                    bytes.extend_from_slice(&type_len.to_le_bytes());
                    bytes.extend_from_slice(type_str.as_bytes());
                    bytes.extend_from_slice(&state.state_version().to_le_bytes());
                    bytes.extend_from_slice(&state.input_gain_millidb().to_le_bytes());
                    bytes.extend_from_slice(&state.output_gain_millidb().to_le_bytes());
                    bytes.extend_from_slice(&payload_len.to_le_bytes());
                    bytes.extend_from_slice(state.payload());
                }
            }
            if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                return Err(DeviceContractError::StateTooLarge);
            }
        }
        NativeDeviceState::new(MIDI_RACK_TYPE_ID, MIDI_RACK_STATE_VERSION, bytes)
    }

    /// Strictly decode and validate a v1 MIDI Rack `NativeDeviceState` (up to
    /// `MIDI_RACK_MAX_DEPTH == 2`).
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        let spec = Self::decode_state_raw(state)?;
        spec.validate()?;
        Ok(spec)
    }

    pub(super) fn decode_state_raw(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != MIDI_RACK_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != MIDI_RACK_STATE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        if !state.asset_references().is_empty() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        let payload = state.payload();
        let mut cursor = 0_usize;
        let read_bytes = |cursor: &mut usize, len: usize| -> Result<&[u8], DeviceContractError> {
            let end = cursor
                .checked_add(len)
                .ok_or(DeviceContractError::MalformedState)?;
            let slice = payload
                .get(*cursor..end)
                .ok_or(DeviceContractError::MalformedState)?;
            *cursor = end;
            Ok(slice)
        };

        if read_bytes(&mut cursor, 4)? != MIDI_RACK_STATE_MAGIC {
            return Err(DeviceContractError::MalformedState);
        }
        let rack_raw = u64::from_le_bytes(
            read_bytes(&mut cursor, 8)?
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let rack_id = NonZeroU64::new(rack_raw).ok_or(DeviceContractError::InvalidId)?;

        let mut branches = Vec::with_capacity(MIDI_RACK_BRANCH_COUNT);
        for _ in 0..MIDI_RACK_BRANCH_COUNT {
            let branch_raw = u64::from_le_bytes(
                read_bytes(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            );
            let branch_id = NonZeroU64::new(branch_raw).ok_or(DeviceContractError::InvalidId)?;
            let device_raw = u64::from_le_bytes(
                read_bytes(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            );
            let device_id = NonZeroU64::new(device_raw).ok_or(DeviceContractError::InvalidId)?;
            let bypassed = match read_bytes(&mut cursor, 1)?[0] {
                0 => false,
                1 => true,
                _ => return Err(DeviceContractError::MalformedState),
            };
            let has_state = match read_bytes(&mut cursor, 1)?[0] {
                0 => false,
                1 => true,
                _ => return Err(DeviceContractError::MalformedState),
            };
            let child_state = if has_state {
                let type_len = usize::from(u16::from_le_bytes(
                    read_bytes(&mut cursor, 2)?
                        .try_into()
                        .map_err(|_| DeviceContractError::MalformedState)?,
                ));
                let type_str = std::str::from_utf8(read_bytes(&mut cursor, type_len)?)
                    .map_err(|_| DeviceContractError::MalformedState)?;
                let child_type = DeviceTypeId::new(type_str)?;
                let child_version = u32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| DeviceContractError::MalformedState)?,
                );
                let input_gain_millidb = i32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| DeviceContractError::MalformedState)?,
                );
                let output_gain_millidb = i32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| DeviceContractError::MalformedState)?,
                );
                let child_payload_len = usize::try_from(u32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| DeviceContractError::MalformedState)?,
                ))
                .map_err(|_| DeviceContractError::MalformedState)?;
                let child_payload = read_bytes(&mut cursor, child_payload_len)?.to_vec();
                let decoded = NativeDeviceState::new(child_type, child_version, child_payload)?
                    .with_input_gain_millidb(input_gain_millidb)?
                    .with_output_gain_millidb(output_gain_millidb)?;
                Some(decoded)
            } else {
                None
            };
            branches.push(MidiRackBranchSpec {
                branch_id,
                device_id,
                bypassed,
                state: child_state,
            });
        }
        if cursor != payload.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let branches: [MidiRackBranchSpec; MIDI_RACK_BRANCH_COUNT] = branches
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(Self { rack_id, branches })
    }
}
