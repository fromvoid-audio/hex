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

impl InstrumentRackSpec {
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
        if depth == 0 || depth > INSTRUMENT_RACK_MAX_DEPTH {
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
            let branch_raw = branch.branch_id.get();
            if seen_branches[..*seen_branches_len].contains(&branch_raw) {
                return Err(DeviceContractError::InvalidId);
            }
            if *seen_branches_len >= seen_branches.len() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            seen_branches[*seen_branches_len] = branch_raw;
            *seen_branches_len += 1;

            let dev_raw = branch.device_id.get();
            if seen_devices[..*seen_devices_len].contains(&dev_raw) {
                return Err(DeviceContractError::InvalidId);
            }
            if *seen_devices_len >= seen_devices.len() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            seen_devices[*seen_devices_len] = dev_raw;
            *seen_devices_len += 1;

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
                if !state.asset_references().is_empty() {
                    return Err(DeviceContractError::AssetResourcesUnavailable);
                }
                if state.type_id() == INSTRUMENT_RACK_TYPE_ID {
                    if depth >= INSTRUMENT_RACK_MAX_DEPTH {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    let nested = Self::decode_state_raw(state, true)?;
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

    /// Encode this rack spec into a strictly validated v2 `NativeDeviceState`
    /// envelope compatible with `hex-project`'s retained `NativeSource` storage.
    pub fn encode_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        self.encode_state_version(INSTRUMENT_RACK_STATE_VERSION)
    }

    /// Encode a default-zone layer rack into the prior v1 wire format for
    /// migration testing. Refuses non-default zones or overlap policies.
    pub fn encode_v1_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        if self.overlap_policy != InstrumentRackOverlapPolicy::Layer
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
                }
            }
            if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                return Err(DeviceContractError::StateTooLarge);
            }
        }
        NativeDeviceState::new(INSTRUMENT_RACK_TYPE_ID, version, bytes)
    }

    /// Strictly decode and validate a current v2 Instrument Rack `NativeDeviceState`.
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        let spec = Self::decode_state_raw(state, false)?;
        spec.validate()?;
        Ok(spec)
    }

    /// Decode and migrate a v1 or v2 Instrument Rack `NativeDeviceState` into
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
            || (allow_v1 && version == INSTRUMENT_RACK_STATE_VERSION_V1);
        if !valid_version {
            return Err(DeviceContractError::UnsupportedStateVersion);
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
                let decoded = NativeDeviceState::new(child_type, child_version, child_payload)?
                    .with_input_gain_millidb(input_gain_millidb)?
                    .with_output_gain_millidb(output_gain_millidb)?;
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
        Ok(Self {
            rack_id,
            overlap_policy,
            branches: [branch_a, branch_b],
        })
    }
}
