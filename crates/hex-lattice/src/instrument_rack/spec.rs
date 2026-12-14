use super::*;

/// Canonical key and velocity selection zone (with optional linear fade edges)
/// for one Instrument Rack branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstrumentRackZone {
    pub key_low: u8,
    pub key_fade_low: u8,
    pub key_fade_high: u8,
    pub key_high: u8,
    pub vel_low: u8,
    pub vel_fade_low: u8,
    pub vel_fade_high: u8,
    pub vel_high: u8,
}

impl Default for InstrumentRackZone {
    fn default() -> Self {
        Self {
            key_low: 0,
            key_fade_low: 0,
            key_fade_high: 127,
            key_high: 127,
            vel_low: 1,
            vel_fade_low: 1,
            vel_fade_high: 127,
            vel_high: 127,
        }
    }
}

impl InstrumentRackZone {
    /// Hard-edged key and velocity range with unity gain inside bounds.
    pub const fn hard(key_low: u8, key_high: u8, vel_low: u8, vel_high: u8) -> Self {
        Self {
            key_low,
            key_fade_low: key_low,
            key_fade_high: key_high,
            key_high,
            vel_low,
            vel_fade_low: vel_low,
            vel_fade_high: vel_high,
            vel_high,
        }
    }

    pub const fn has_fade(&self) -> bool {
        self.key_fade_low > self.key_low
            || self.key_fade_high < self.key_high
            || self.vel_fade_low > self.vel_low
            || self.vel_fade_high < self.vel_high
    }

    pub fn validate(&self) -> Result<(), DeviceContractError> {
        if self.key_low > self.key_fade_low
            || self.key_fade_low > self.key_fade_high
            || self.key_fade_high > self.key_high
            || self.key_high > 127
            || self.vel_low == 0
            || self.vel_low > self.vel_fade_low
            || self.vel_fade_low > self.vel_fade_high
            || self.vel_fade_high > self.vel_high
            || self.vel_high > 127
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    /// Evaluate deterministic zone membership and linear fade gain in `(0.0, 1.0]`.
    /// Returns `None` when the note falls outside either key or velocity bounds.
    pub fn evaluate_gain(&self, pitch: u8, velocity: u8) -> Option<f32> {
        if pitch < self.key_low
            || pitch > self.key_high
            || velocity < self.vel_low
            || velocity > self.vel_high
        {
            return None;
        }
        let key_gain = if pitch < self.key_fade_low {
            (f32::from(pitch - self.key_low) + 1.0)
                / (f32::from(self.key_fade_low - self.key_low) + 1.0)
        } else if pitch > self.key_fade_high {
            (f32::from(self.key_high - pitch) + 1.0)
                / (f32::from(self.key_high - self.key_fade_high) + 1.0)
        } else {
            1.0
        };
        let vel_gain = if velocity < self.vel_fade_low {
            (f32::from(velocity - self.vel_low) + 1.0)
                / (f32::from(self.vel_fade_low - self.vel_low) + 1.0)
        } else if velocity > self.vel_fade_high {
            (f32::from(self.vel_high - velocity) + 1.0)
                / (f32::from(self.vel_high - self.vel_fade_high) + 1.0)
        } else {
            1.0
        };
        Some((key_gain * vel_gain).clamp(0.0, 1.0))
    }
}

/// Deterministic overlap resolution policy when multiple branches match a note.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstrumentRackOverlapPolicy {
    /// Every matching active branch sounds with its evaluated zone fade gain.
    #[default]
    Layer,
    /// Only the first matching active branch in canonical order (branch 0 before 1) sounds.
    ExclusiveFirstMatch,
}

/// Authored specification for one branch of a bounded two-branch Instrument Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentRackBranchSpec {
    pub branch_id: NonZeroU64,
    pub device_id: NonZeroU64,
    pub gain: f32,
    pub bypassed: bool,
    pub zone: InstrumentRackZone,
    /// `None` represents an empty or removed instrument slot.
    pub state: Option<NativeDeviceState>,
}

/// Authored specification for a bounded two-branch Instrument Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentRackSpec {
    pub rack_id: NonZeroU64,
    pub overlap_policy: InstrumentRackOverlapPolicy,
    pub branches: [InstrumentRackBranchSpec; INSTRUMENT_RACK_BRANCH_COUNT],
}

struct InstrumentRackSeenIds {
    racks: [u64; 3],
    racks_len: usize,
    branches: [u64; 6],
    branches_len: usize,
    devices: [u64; 6],
    devices_len: usize,
}

impl InstrumentRackSeenIds {
    fn new() -> Self {
        Self {
            racks: [0; 3],
            racks_len: 0,
            branches: [0; 6],
            branches_len: 0,
            devices: [0; 6],
            devices_len: 0,
        }
    }

    fn push_unique<const N: usize>(
        ids: &mut [u64; N],
        len: &mut usize,
        raw: u64,
    ) -> Result<(), DeviceContractError> {
        if ids[..*len].contains(&raw) {
            return Err(DeviceContractError::InvalidId);
        }
        if *len >= ids.len() {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        ids[*len] = raw;
        *len += 1;
        Ok(())
    }
}

pub(super) struct InstrumentRackAssetBindings {
    pub(super) outer_refs: Vec<DeviceAssetReference>,
    pub(super) per_branch_maps:
        [Vec<(DeviceAssetSlot, DeviceAssetSlot)>; INSTRUMENT_RACK_BRANCH_COUNT],
}

impl InstrumentRackSpec {
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        let mut seen = InstrumentRackSeenIds::new();
        self.validate_at_depth(1, &mut seen)
    }

    pub(super) fn has_asset_references(&self) -> bool {
        self.branches.iter().any(|branch| {
            branch
                .state
                .as_ref()
                .is_some_and(|state| !state.asset_references().is_empty())
        })
    }

    /// Collect deduplicated outer `DeviceAssetReference`s and per-branch
    /// `(outer_slot, child_slot)` remap tables across both branches.
    pub(super) fn compute_asset_bindings(
        &self,
    ) -> Result<InstrumentRackAssetBindings, DeviceContractError> {
        let mut outer_refs: Vec<DeviceAssetReference> = Vec::new();
        let mut per_branch_maps: [Vec<(DeviceAssetSlot, DeviceAssetSlot)>;
            INSTRUMENT_RACK_BRANCH_COUNT] = [Vec::new(), Vec::new()];
        for (index, branch) in self.branches.iter().enumerate() {
            let Some(state) = &branch.state else {
                continue;
            };
            for reference in state.asset_references() {
                let outer_slot = if let Some(existing) =
                    outer_refs.iter().find(|r| r.asset == reference.asset)
                {
                    existing.slot
                } else {
                    let next_index = outer_refs.len() + 1;
                    if next_index > MAX_DEVICE_ASSET_REFERENCES {
                        return Err(DeviceContractError::StateTooLarge);
                    }
                    let raw = u32::try_from(next_index)
                        .map_err(|_| DeviceContractError::StateTooLarge)?;
                    let slot = DeviceAssetSlot::new(raw)?;
                    outer_refs.push(DeviceAssetReference {
                        slot,
                        asset: reference.asset,
                    });
                    slot
                };
                per_branch_maps[index].push((outer_slot, reference.slot));
            }
        }
        Ok(InstrumentRackAssetBindings {
            outer_refs,
            per_branch_maps,
        })
    }

    fn validate_at_depth(
        &self,
        depth: usize,
        seen: &mut InstrumentRackSeenIds,
    ) -> Result<(), DeviceContractError> {
        if depth == 0 || depth > INSTRUMENT_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        InstrumentRackSeenIds::push_unique(
            &mut seen.racks,
            &mut seen.racks_len,
            self.rack_id.get(),
        )?;

        for branch in &self.branches {
            InstrumentRackSeenIds::push_unique(
                &mut seen.branches,
                &mut seen.branches_len,
                branch.branch_id.get(),
            )?;
            InstrumentRackSeenIds::push_unique(
                &mut seen.devices,
                &mut seen.devices_len,
                branch.device_id.get(),
            )?;

            if !branch.gain.is_finite()
                || !(0.0..=INSTRUMENT_RACK_MAX_BRANCH_GAIN).contains(&branch.gain)
            {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            branch.zone.validate()?;
            if let Some(state) = &branch.state {
                state.type_id().validate()?;
                if state.state_version() == 0 {
                    return Err(DeviceContractError::InvalidStateVersion);
                }
                if state.type_id() == INSTRUMENT_RACK_TYPE_ID {
                    if depth >= INSTRUMENT_RACK_MAX_DEPTH {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    let nested = Self::decode_state_raw(state, true)?;
                    nested.validate_at_depth(depth + 1, seen)?;
                }
            }
        }
        let _ = self.compute_asset_bindings()?;
        Ok(())
    }

    /// Encode this rack spec into a strictly validated `NativeDeviceState`
    /// envelope compatible with `hex-project`'s retained `NativeSource` storage.
    /// Uses v2 when branches carry no asset references and v3 when any branch
    /// binds device asset resources.
    pub fn encode_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        let version = if self.has_asset_references() {
            INSTRUMENT_RACK_STATE_VERSION_V3
        } else {
            INSTRUMENT_RACK_STATE_VERSION
        };
        self.encode_state_version(version)
    }

    /// Encode a default-zone layer rack into the prior v1 wire format for
    /// migration testing. Refuses non-default zones, overlap policies, or asset references.
    pub fn encode_v1_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        if self.overlap_policy != InstrumentRackOverlapPolicy::Layer
            || self.has_asset_references()
            || self
                .branches
                .iter()
                .any(|b| b.zone != InstrumentRackZone::default())
        {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        self.encode_state_version(INSTRUMENT_RACK_STATE_VERSION_V1)
    }

    fn encode_state_version(&self, version: u32) -> Result<NativeDeviceState, DeviceContractError> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RACK_STATE_MAGIC);
        bytes.extend_from_slice(&self.rack_id.get().to_le_bytes());
        if version >= INSTRUMENT_RACK_STATE_VERSION {
            bytes.push(match self.overlap_policy {
                InstrumentRackOverlapPolicy::Layer => 0,
                InstrumentRackOverlapPolicy::ExclusiveFirstMatch => 1,
            });
        }
        for branch in &self.branches {
            bytes.extend_from_slice(&branch.branch_id.get().to_le_bytes());
            bytes.extend_from_slice(&branch.device_id.get().to_le_bytes());
            bytes.extend_from_slice(&branch.gain.to_le_bytes());
            bytes.push(u8::from(branch.bypassed));
            if version >= INSTRUMENT_RACK_STATE_VERSION {
                bytes.extend_from_slice(&[
                    branch.zone.key_low,
                    branch.zone.key_fade_low,
                    branch.zone.key_fade_high,
                    branch.zone.key_high,
                    branch.zone.vel_low,
                    branch.zone.vel_fade_low,
                    branch.zone.vel_fade_high,
                    branch.zone.vel_high,
                ]);
            }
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
                    if version >= INSTRUMENT_RACK_STATE_VERSION_V3 {
                        let refs = state.asset_references();
                        let ref_count = u16::try_from(refs.len())
                            .map_err(|_| DeviceContractError::StateTooLarge)?;
                        bytes.extend_from_slice(&ref_count.to_le_bytes());
                        for r in refs {
                            bytes.extend_from_slice(&r.slot.value().to_le_bytes());
                            bytes.extend_from_slice(&r.asset.value().to_le_bytes());
                        }
                    }
                }
            }
            if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                return Err(DeviceContractError::StateTooLarge);
            }
        }
        let encoded = NativeDeviceState::new(INSTRUMENT_RACK_TYPE_ID, version, bytes)?;
        if version >= INSTRUMENT_RACK_STATE_VERSION_V3 {
            let bindings = self.compute_asset_bindings()?;
            encoded.with_asset_references(bindings.outer_refs)
        } else {
            Ok(encoded)
        }
    }

    /// Strictly decode and validate a current (v2/v3) Instrument Rack `NativeDeviceState`.
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        let spec = Self::decode_state_raw(state, false)?;
        spec.validate()?;
        Ok(spec)
    }

    /// Decode and migrate a v1, v2, or v3 Instrument Rack `NativeDeviceState` into
    /// the current canonical `InstrumentRackSpec`.
    pub fn decode_and_migrate_state(
        state: &NativeDeviceState,
    ) -> Result<Self, DeviceContractError> {
        let spec = Self::decode_state_raw(state, true)?;
        spec.validate()?;
        Ok(spec)
    }

    fn decode_state_raw(
        state: &NativeDeviceState,
        allow_v1: bool,
    ) -> Result<Self, DeviceContractError> {
        if state.type_id() != INSTRUMENT_RACK_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        let version = state.state_version();
        let valid_version = version == INSTRUMENT_RACK_STATE_VERSION
            || version == INSTRUMENT_RACK_STATE_VERSION_V3
            || (allow_v1 && version == INSTRUMENT_RACK_STATE_VERSION_V1);
        if !valid_version {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        if version < INSTRUMENT_RACK_STATE_VERSION_V3 && !state.asset_references().is_empty() {
            return Err(DeviceContractError::MalformedState);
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

        if read_bytes(&mut cursor, 4)? != RACK_STATE_MAGIC {
            return Err(DeviceContractError::MalformedState);
        }
        let rack_raw = u64::from_le_bytes(
            read_bytes(&mut cursor, 8)?
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let rack_id = NonZeroU64::new(rack_raw).ok_or(DeviceContractError::InvalidId)?;
        let overlap_policy = if version >= INSTRUMENT_RACK_STATE_VERSION {
            match read_bytes(&mut cursor, 1)?[0] {
                0 => InstrumentRackOverlapPolicy::Layer,
                1 => InstrumentRackOverlapPolicy::ExclusiveFirstMatch,
                _ => return Err(DeviceContractError::MalformedState),
            }
        } else {
            InstrumentRackOverlapPolicy::Layer
        };

        let mut branches = Vec::with_capacity(INSTRUMENT_RACK_BRANCH_COUNT);
        for _ in 0..INSTRUMENT_RACK_BRANCH_COUNT {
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
            let gain = f32::from_le_bytes(
                read_bytes(&mut cursor, 4)?
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            );
            let bypassed = match read_bytes(&mut cursor, 1)?[0] {
                0 => false,
                1 => true,
                _ => return Err(DeviceContractError::MalformedState),
            };
            let zone = if version >= INSTRUMENT_RACK_STATE_VERSION {
                let z = read_bytes(&mut cursor, 8)?;
                InstrumentRackZone {
                    key_low: z[0],
                    key_fade_low: z[1],
                    key_fade_high: z[2],
                    key_high: z[3],
                    vel_low: z[4],
                    vel_fade_low: z[5],
                    vel_fade_high: z[6],
                    vel_high: z[7],
                }
            } else {
                InstrumentRackZone::default()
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
                let mut decoded = NativeDeviceState::new(child_type, child_version, child_payload)?
                    .with_input_gain_millidb(input_gain_millidb)?
                    .with_output_gain_millidb(output_gain_millidb)?;
                if version >= INSTRUMENT_RACK_STATE_VERSION_V3 {
                    let ref_count = usize::from(u16::from_le_bytes(
                        read_bytes(&mut cursor, 2)?
                            .try_into()
                            .map_err(|_| DeviceContractError::MalformedState)?,
                    ));
                    if ref_count > MAX_DEVICE_ASSET_REFERENCES {
                        return Err(DeviceContractError::MalformedState);
                    }
                    if ref_count > 0 {
                        let mut refs = Vec::with_capacity(ref_count);
                        for _ in 0..ref_count {
                            let slot_raw = u32::from_le_bytes(
                                read_bytes(&mut cursor, 4)?
                                    .try_into()
                                    .map_err(|_| DeviceContractError::MalformedState)?,
                            );
                            let asset_raw = u64::from_le_bytes(
                                read_bytes(&mut cursor, 8)?
                                    .try_into()
                                    .map_err(|_| DeviceContractError::MalformedState)?,
                            );
                            refs.push(DeviceAssetReference {
                                slot: DeviceAssetSlot::new(slot_raw)?,
                                asset: DeviceAssetKey::new(asset_raw)?,
                            });
                        }
                        decoded = decoded.with_asset_references(refs)?;
                    }
                }
                Some(decoded)
            } else {
                None
            };
            branches.push(InstrumentRackBranchSpec {
                branch_id,
                device_id,
                gain,
                bypassed,
                zone,
                state: child_state,
            });
        }
        if cursor != payload.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let [branch_a, branch_b]: [InstrumentRackBranchSpec; INSTRUMENT_RACK_BRANCH_COUNT] =
            branches
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?;
        let spec = Self {
            rack_id,
            overlap_policy,
            branches: [branch_a, branch_b],
        };
        if version >= INSTRUMENT_RACK_STATE_VERSION_V3 {
            let expected = spec.compute_asset_bindings()?;
            if state.asset_references() != expected.outer_refs.as_slice() {
                return Err(DeviceContractError::MalformedState);
            }
        }
        Ok(spec)
    }
}
