//! Drum Rack specification validation, binary state codec (v1–v5), and asset aggregation.

use super::*;

impl DrumRackSpec {
    /// Consecutive receive notes, each triggering middle C on its own instrument.
    pub fn empty_grid(
        rack_id: NonZeroU64,
        base_note: u8,
        pad_count: usize,
    ) -> Result<Self, DeviceContractError> {
        if !(1..=DRUM_RACK_MAX_PADS).contains(&pad_count) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut pads = Vec::with_capacity(pad_count);
        for idx in 0..pad_count {
            let receive_note = base_note
                .checked_add(idx as u8)
                .filter(|&n| n <= 127)
                .ok_or(DeviceContractError::InvalidParameterValue)?;
            let pad_id = NonZeroU64::new((idx as u64) + 1).ok_or(DeviceContractError::InvalidId)?;
            let device_id =
                NonZeroU64::new(100 + (idx as u64) + 1).ok_or(DeviceContractError::InvalidId)?;
            pads.push(DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id,
                device_id,
                name: format!("pad {}", idx + 1),
                receive_note,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: None,
            });
        }
        Ok(Self {
            rack_id,
            gain: 1.0,
            pads,
        })
    }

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
            if pad.effects.len() > MAX_PAD_EFFECTS {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            if (!pad.effects.is_empty() && pad.state.is_none())
                || pad.effects.iter().any(|fx| {
                    !fx.state.asset_references().is_empty()
                        || fx.state.type_id() == DRUM_RACK_TYPE_ID
                        || fx.state.type_id() == INSTRUMENT_RACK_TYPE_ID
                })
            {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            for (i, fx) in pad.effects.iter().enumerate() {
                if pad.effects[..i].iter().any(|other| other.id == fx.id) {
                    return Err(DeviceContractError::InvalidId);
                }
            }
            if pad.name.trim().is_empty() || pad.name.len() > DRUM_RACK_MAX_PAD_NAME_BYTES {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            if pad.color > 8 || pad.receive_note > 127 || pad.play_note > 127 {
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
                // Only the aggregate envelope gets the kit budget. Child
                // instruments retain the original native leaf limit.
                if child.payload().len() > hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES {
                    return Err(DeviceContractError::StateTooLarge);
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
        if state.is_none() {
            pad.effects.clear();
        }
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
    pub(super) fn compute_asset_bindings(
        &self,
    ) -> Result<DrumRackAssetBindings, DeviceContractError> {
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

    /// Encode this validated Drum Rack into a current v5 `NativeDeviceState`,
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

    pub(super) fn encode_state_version(
        &self,
        version: u32,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        if version < DRUM_RACK_STATE_VERSION_V3 && self.pads.len() > 16 {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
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
            if version >= DRUM_RACK_STATE_VERSION_V4 {
                bytes.push(pad.color | (u8::from(pad.soloed) << 4));
            } else if pad.color != 0 || pad.soloed {
                return Err(DeviceContractError::UnsupportedStateVersion);
            }
            if version >= DRUM_RACK_STATE_VERSION_V2 {
                bytes.extend_from_slice(&pad.output_port.get().to_le_bytes());
            }

            match &pad.state {
                None => bytes.push(0),
                Some(child) => {
                    bytes.push(1);
                    encode_device(&mut bytes, child)?;
                }
            }
            if version >= DRUM_RACK_STATE_VERSION {
                bytes.push(pad.effects.len() as u8);
                for fx in &pad.effects {
                    bytes.push(fx.id.get());
                    bytes.push(u8::from(fx.bypassed));
                    encode_device(&mut bytes, &fx.state)?;
                }
            } else if !pad.effects.is_empty() {
                return Err(DeviceContractError::UnsupportedStateVersion);
            }
        }

        if bytes.len() > hex_lattice_contract::MAX_DRUM_RACK_STATE_BYTES {
            return Err(DeviceContractError::StateTooLarge);
        }
        let state = NativeDeviceState::new(DRUM_RACK_TYPE_ID, version, bytes)?;
        state.with_asset_references(bindings.outer_refs)
    }

    /// Strictly decode and validate a current v5 Drum Rack `NativeDeviceState`.
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        Self::decode_state_raw(state, false)
    }

    /// Decode and migrate a supported v1, v2, v3, v4 or v5 Drum Rack `NativeDeviceState`
    /// into the current canonical `DrumRackSpec`.
    pub fn decode_and_migrate_state(
        state: &NativeDeviceState,
    ) -> Result<Self, DeviceContractError> {
        Self::decode_state_raw(state, true)
    }

    fn decode_state_raw(
        state: &NativeDeviceState,
        allow_legacy: bool,
    ) -> Result<Self, DeviceContractError> {
        if state.type_id() != DRUM_RACK_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        let version = state.state_version();
        let valid_version = version == DRUM_RACK_STATE_VERSION
            || (allow_legacy
                && matches!(
                    version,
                    DRUM_RACK_STATE_VERSION_V1
                        | DRUM_RACK_STATE_VERSION_V2
                        | DRUM_RACK_STATE_VERSION_V3
                        | DRUM_RACK_STATE_VERSION_V4
                ));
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
        if pad_count > DRUM_RACK_MAX_PADS
            || (version < DRUM_RACK_STATE_VERSION_V3 && pad_count > 16)
        {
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
            let flags = if version >= DRUM_RACK_STATE_VERSION_V4 {
                read_u8(bytes, &mut cursor)?
            } else {
                0
            };
            if flags & !0x1f != 0 {
                return Err(DeviceContractError::MalformedState);
            }
            let output_port = if version >= DRUM_RACK_STATE_VERSION_V2 {
                let raw_port = read_u32(bytes, &mut cursor)?;
                let nz = std::num::NonZeroU32::new(raw_port)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
                NativeOutputPortId::new(nz)
            } else {
                NativeOutputPortId::MAIN_STEREO
            };
            let child_state = match read_u8(bytes, &mut cursor)? {
                0 => None,
                1 => Some(decode_device(bytes, &mut cursor)?),
                _ => return Err(DeviceContractError::MalformedState),
            };

            let count = if version >= DRUM_RACK_STATE_VERSION {
                usize::from(read_u8(bytes, &mut cursor)?)
            } else {
                0
            };
            if count > MAX_PAD_EFFECTS {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            let effects = (0..count)
                .map(|_| {
                    let id = NonZeroU8::new(read_u8(bytes, &mut cursor)?)
                        .ok_or(DeviceContractError::InvalidId)?;
                    let bypassed = match read_u8(bytes, &mut cursor)? {
                        0 => false,
                        1 => true,
                        _ => return Err(DeviceContractError::MalformedState),
                    };
                    Ok::<_, DeviceContractError>(PadEffect {
                        id,
                        bypassed,
                        state: decode_device(bytes, &mut cursor)?,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            pads.push(DrumRackPadSpec {
                effects,
                soloed: flags & 16 != 0,
                color: flags & 15,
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

fn encode_device(
    bytes: &mut Vec<u8>,
    child: &NativeDeviceState,
) -> Result<(), DeviceContractError> {
    let child_type = child.type_id();
    let type_str = child_type.as_str()?;
    let type_bytes = type_str.as_bytes();
    let type_len =
        u16::try_from(type_bytes.len()).map_err(|_| DeviceContractError::StateTooLarge)?;
    bytes.extend_from_slice(&type_len.to_le_bytes());
    bytes.extend_from_slice(type_bytes);
    bytes.extend_from_slice(&child.state_version().to_le_bytes());
    bytes.extend_from_slice(&child.input_gain_millidb().to_le_bytes());
    bytes.extend_from_slice(&child.output_gain_millidb().to_le_bytes());
    let payload = child.payload();
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| DeviceContractError::StateTooLarge)?;
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes.extend_from_slice(payload);
    let refs = child.asset_references();
    let ref_count =
        u16::try_from(refs.len()).map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?;
    bytes.extend_from_slice(&ref_count.to_le_bytes());
    for reference in refs {
        bytes.extend_from_slice(&reference.slot.value().to_le_bytes());
        bytes.extend_from_slice(&reference.asset.value().to_le_bytes());
    }
    Ok(())
}

fn decode_device(
    bytes: &[u8],
    cursor: &mut usize,
) -> Result<NativeDeviceState, DeviceContractError> {
    let type_len = usize::from(read_u16(bytes, cursor)?);
    let type_bytes = read_slice(bytes, cursor, type_len)?;
    let type_str =
        std::str::from_utf8(type_bytes).map_err(|_| DeviceContractError::MalformedState)?;
    let type_id = DeviceTypeId::new(type_str)?;
    let version = read_u32(bytes, cursor)?;
    let input_gain_millidb = i32::from_le_bytes(read_array::<4>(bytes, cursor)?);
    let output_gain_millidb = i32::from_le_bytes(read_array::<4>(bytes, cursor)?);
    let payload_len = usize::try_from(read_u32(bytes, cursor)?)
        .map_err(|_| DeviceContractError::MalformedState)?;
    let payload = read_slice(bytes, cursor, payload_len)?;
    let ref_count = usize::from(read_u16(bytes, cursor)?);
    if ref_count > MAX_DEVICE_ASSET_REFERENCES {
        return Err(DeviceContractError::RuntimeBudgetExceeded);
    }
    let mut refs = Vec::with_capacity(ref_count);
    for _ in 0..ref_count {
        let slot = DeviceAssetSlot::new(read_u32(bytes, cursor)?)?;
        let asset = DeviceAssetKey::new(read_u64(bytes, cursor)?)?;
        refs.push(DeviceAssetReference { slot, asset });
    }
    let child = NativeDeviceState::new(type_id, version, payload.to_vec())?
        .with_input_gain_millidb(input_gain_millidb)?
        .with_output_gain_millidb(output_gain_millidb)?
        .with_asset_references(refs)?;

    Ok(child)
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
