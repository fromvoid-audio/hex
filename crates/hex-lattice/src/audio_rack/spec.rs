use super::*;
use hex_lattice_contract::{MAX_NATIVE_DEVICE_STATE_BYTES, NativeDeviceState};
use std::num::NonZeroU64;

/// One serial effect device inside an Audio Rack branch.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRackDeviceSpec {
    pub device_id: NonZeroU64,
    pub state: NativeDeviceState,
    pub bypassed: bool,
}

/// One parallel effect branch inside an Audio Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRackBranchSpec {
    pub branch_id: NonZeroU64,
    pub gain: f32,
    pub muted: bool,
    pub devices: Vec<AudioRackDeviceSpec>,
}

/// Complete control-side specification for one bounded nested Audio Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRackSpec {
    pub rack_id: NonZeroU64,
    pub sample_rate: u32,
    pub bypassed: bool,
    pub branches: [AudioRackBranchSpec; AUDIO_RACK_BRANCH_COUNT],
    pub macros: Vec<AudioRackMacroSpec>,
    pub variations: Vec<AudioRackMacroVariation>,
}

struct AudioRackValidationState {
    expected_rate: u32,
    seen_racks: Vec<u64>,
    seen_branches: Vec<u64>,
    seen_devices: Vec<u64>,
    total_devices: usize,
}

impl AudioRackSpec {
    /// An empty parallel insert. Branch zero carries the original signal,
    /// branch one holds the serial effects. Both start at half gain.
    pub fn effect_container(
        rack_id: NonZeroU64,
        sample_rate: u32,
        branch_ids: [NonZeroU64; AUDIO_RACK_BRANCH_COUNT],
    ) -> Self {
        Self {
            rack_id,
            sample_rate,
            bypassed: false,
            branches: branch_ids.map(|branch_id| AudioRackBranchSpec {
                branch_id,
                gain: 0.5,
                muted: false,
                devices: Vec::new(),
            }),
            macros: Vec::new(),
            variations: Vec::new(),
        }
    }

    /// Validate rack metadata, unique rack/branch/child identities across all
    /// levels, finite gains, device/nested caps, and bounded nesting depth.
    pub fn validate(&self, limits: &AudioRackLimits) -> Result<(), AudioRackError> {
        if limits.max_block_frames == 0
            || limits.max_block_frames > AUDIO_RACK_MAX_BLOCK_FRAMES
            || limits.max_devices_per_branch == 0
            || limits.max_devices_per_branch > AUDIO_RACK_MAX_DEVICES_PER_BRANCH
            || limits.max_depth == 0
            || limits.max_depth > AUDIO_RACK_MAX_DEPTH
            || limits.max_nested_racks_per_branch > AUDIO_RACK_MAX_NESTED_RACKS_PER_BRANCH
            || limits.max_compensation_delay_frames > AUDIO_RACK_MAX_COMPENSATION_DELAY_FRAMES
            || limits.max_pair_bytes == 0
            || limits.max_work_units_per_block == 0
        {
            return Err(AudioRackError::RuntimeBudgetExceeded);
        }
        let mut state = AudioRackValidationState {
            expected_rate: self.sample_rate,
            seen_racks: Vec::new(),
            seen_branches: Vec::new(),
            seen_devices: Vec::new(),
            total_devices: 0,
        };
        self.validate_at_depth(limits, 1, &mut state)
    }

    fn validate_at_depth(
        &self,
        limits: &AudioRackLimits,
        depth: usize,
        state: &mut AudioRackValidationState,
    ) -> Result<(), AudioRackError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(self.sample_rate)
            || self.sample_rate != state.expected_rate
        {
            return Err(AudioRackError::InvalidSampleRate);
        }
        if depth == 0 || depth > limits.max_depth {
            return Err(AudioRackError::RecursionProhibited);
        }
        let rack_raw = self.rack_id.get();
        if state.seen_racks.contains(&rack_raw) {
            return Err(AudioRackError::DuplicateRackId);
        }
        state.seen_racks.push(rack_raw);

        for branch in &self.branches {
            let branch_raw = branch.branch_id.get();
            if state.seen_branches.contains(&branch_raw) {
                return Err(AudioRackError::DuplicateBranchId);
            }
            state.seen_branches.push(branch_raw);

            if !branch.gain.is_finite()
                || !(0.0..=AUDIO_RACK_MAX_BRANCH_GAIN).contains(&branch.gain)
            {
                return Err(AudioRackError::InvalidGain);
            }
            if branch.devices.len() > limits.max_devices_per_branch {
                return Err(AudioRackError::BranchDeviceCapacityExceeded);
            }
            let mut nested_count = 0_usize;
            for device in &branch.devices {
                let raw_id = device.device_id.get();
                if state.seen_devices.contains(&raw_id) {
                    return Err(AudioRackError::DuplicateDeviceId);
                }
                state.seen_devices.push(raw_id);
                state.total_devices = state
                    .total_devices
                    .checked_add(1)
                    .ok_or(AudioRackError::BranchDeviceCapacityExceeded)?;
                if state.total_devices > AUDIO_RACK_MAX_TOTAL_DEVICES {
                    return Err(AudioRackError::BranchDeviceCapacityExceeded);
                }
                if device.state.type_id() == AUDIO_RACK_TYPE_ID {
                    if depth >= limits.max_depth {
                        return Err(AudioRackError::RecursionProhibited);
                    }
                    nested_count += 1;
                    if nested_count > limits.max_nested_racks_per_branch {
                        return Err(AudioRackError::NestedRackCapacityExceeded);
                    }
                    let nested = Self::decode_state_raw(&device.state, false)?;
                    nested.validate_at_depth(limits, depth + 1, state)?;
                }
            }
        }
        macros::validate_macros(self)?;
        Ok(())
    }

    /// Encode this Audio Rack spec into a strictly validated v4 `NativeDeviceState`
    /// supporting bounded depth-2 nesting, macro mappings, and macro variations.
    pub fn encode_state(&self) -> Result<NativeDeviceState, AudioRackError> {
        self.validate(&AudioRackLimits::default())?;
        self.encode_state_version(AUDIO_RACK_STATE_VERSION)
    }

    /// Encode an Audio Rack spec without variations into the prior v3 wire format
    /// for migration testing. Rejects specs with variations.
    pub fn encode_v3_macros_state(&self) -> Result<NativeDeviceState, AudioRackError> {
        if !self.variations.is_empty() {
            return Err(AudioRackError::InvalidNestedState);
        }
        self.validate(&AudioRackLimits::default())?;
        self.encode_state_version(AUDIO_RACK_STATE_VERSION_V3_MACROS)
    }

    /// Encode a depth-2 nested Audio Rack spec without macros or variations into
    /// the prior v2 wire format for migration testing.
    pub fn encode_v2_nested_state(&self) -> Result<NativeDeviceState, AudioRackError> {
        if !self.macros.is_empty() || !self.variations.is_empty() {
            return Err(AudioRackError::InvalidNestedState);
        }
        self.validate(&AudioRackLimits::default())?;
        self.encode_state_version(AUDIO_RACK_STATE_VERSION_V2_NESTED)
    }

    /// Encode a flat (depth-1 only) Audio Rack spec without macros or variations
    /// into the prior v1 wire format for migration testing.
    pub fn encode_v1_flat_state(&self) -> Result<NativeDeviceState, AudioRackError> {
        if !self.macros.is_empty() || !self.variations.is_empty() {
            return Err(AudioRackError::InvalidNestedState);
        }
        let flat_limits = AudioRackLimits {
            max_depth: 1,
            ..AudioRackLimits::default()
        };
        self.validate(&flat_limits)?;
        self.encode_state_version(AUDIO_RACK_STATE_VERSION_V1_FLAT)
    }

    pub(super) fn encode_state_version(
        &self,
        version: u32,
    ) -> Result<NativeDeviceState, AudioRackError> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(AUDIO_RACK_STATE_MAGIC);
        bytes.extend_from_slice(&self.rack_id.get().to_le_bytes());
        bytes.extend_from_slice(&self.sample_rate.to_le_bytes());
        bytes.push(u8::from(self.bypassed));
        for branch in &self.branches {
            bytes.extend_from_slice(&branch.branch_id.get().to_le_bytes());
            bytes.extend_from_slice(&branch.gain.to_le_bytes());
            bytes.push(u8::from(branch.muted));
            let count = u16::try_from(branch.devices.len())
                .map_err(|_| AudioRackError::BranchDeviceCapacityExceeded)?;
            bytes.extend_from_slice(&count.to_le_bytes());
            for device in &branch.devices {
                bytes.extend_from_slice(&device.device_id.get().to_le_bytes());
                bytes.push(u8::from(device.bypassed));
                let child_type = device.state.type_id();
                let type_str = child_type.as_str()?;
                let type_len = u16::try_from(type_str.len())
                    .map_err(|_| AudioRackError::InvalidNestedState)?;
                let payload_len = u32::try_from(device.state.payload().len())
                    .map_err(|_| AudioRackError::InvalidNestedState)?;
                bytes.extend_from_slice(&type_len.to_le_bytes());
                bytes.extend_from_slice(type_str.as_bytes());
                bytes.extend_from_slice(&device.state.state_version().to_le_bytes());
                bytes.extend_from_slice(&device.state.input_gain_millidb().to_le_bytes());
                bytes.extend_from_slice(&device.state.output_gain_millidb().to_le_bytes());
                bytes.extend_from_slice(&payload_len.to_le_bytes());
                bytes.extend_from_slice(device.state.payload());
                if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                    return Err(AudioRackError::RuntimeBudgetExceeded);
                }
            }
        }
        if version >= AUDIO_RACK_STATE_VERSION_V3_MACROS {
            let macro_count = u16::try_from(self.macros.len())
                .map_err(|_| AudioRackError::MacroCapacityExceeded)?;
            bytes.extend_from_slice(&macro_count.to_le_bytes());
            for m in &self.macros {
                bytes.extend_from_slice(&m.macro_id.get().to_le_bytes());
                bytes.extend_from_slice(&m.value.to_le_bytes());
                bytes.push(u8::from(m.bypassed));
                let map_count = u16::try_from(m.mappings.len())
                    .map_err(|_| AudioRackError::MacroMappingCapacityExceeded)?;
                bytes.extend_from_slice(&map_count.to_le_bytes());
                for mapping in &m.mappings {
                    bytes.extend_from_slice(&mapping.target.rack_id.get().to_le_bytes());
                    bytes.extend_from_slice(&mapping.target.device_id.get().to_le_bytes());
                    bytes.extend_from_slice(&mapping.target.parameter_id.value().to_le_bytes());
                    bytes.extend_from_slice(&mapping.min_normalized.to_le_bytes());
                    bytes.extend_from_slice(&mapping.max_normalized.to_le_bytes());
                    bytes.push(match mapping.polarity {
                        AudioRackMacroPolarity::Normal => 0,
                        AudioRackMacroPolarity::Inverted => 1,
                    });
                    bytes.push(match mapping.precedence {
                        AudioRackMacroPrecedence::MacroOverridesAuthored => 0,
                        AudioRackMacroPrecedence::AutomationOverridesMacro => 1,
                    });
                    bytes.push(u8::from(mapping.bypassed));
                }
                if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                    return Err(AudioRackError::RuntimeBudgetExceeded);
                }
            }
        }
        if version >= AUDIO_RACK_STATE_VERSION {
            let var_count = u16::try_from(self.variations.len())
                .map_err(|_| AudioRackError::VariationCapacityExceeded)?;
            bytes.extend_from_slice(&var_count.to_le_bytes());
            for variation in &self.variations {
                bytes.extend_from_slice(&variation.variation_id.get().to_le_bytes());
                bytes.extend_from_slice(&variation.rack_id.get().to_le_bytes());
                let name_bytes = variation.name.as_bytes();
                let name_len = u16::try_from(name_bytes.len())
                    .map_err(|_| AudioRackError::InvalidVariationName)?;
                bytes.extend_from_slice(&name_len.to_le_bytes());
                bytes.extend_from_slice(name_bytes);
                let entry_count = u16::try_from(variation.entries.len())
                    .map_err(|_| AudioRackError::InvalidVariationEntry)?;
                bytes.extend_from_slice(&entry_count.to_le_bytes());
                for entry in &variation.entries {
                    bytes.extend_from_slice(&entry.macro_id.get().to_le_bytes());
                    bytes.extend_from_slice(&entry.value.to_le_bytes());
                }
                if bytes.len() > MAX_NATIVE_DEVICE_STATE_BYTES {
                    return Err(AudioRackError::RuntimeBudgetExceeded);
                }
            }
        }
        Ok(NativeDeviceState::new(AUDIO_RACK_TYPE_ID, version, bytes)?)
    }

    /// Strictly decode and validate a current v4 Audio Rack `NativeDeviceState`.
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, AudioRackError> {
        let spec = Self::decode_state_raw(state, false)?;
        spec.validate(&AudioRackLimits::default())?;
        Ok(spec)
    }

    /// Decode and migrate a v1 flat, v2 nested, v3 macro, or v4 variation Audio
    /// Rack `NativeDeviceState` into the current canonical `AudioRackSpec`,
    /// rejecting unsupported or malformed payloads explicitly.
    pub fn decode_and_migrate_state(state: &NativeDeviceState) -> Result<Self, AudioRackError> {
        let mut spec = Self::decode_state_raw(state, true)?;
        if state.state_version() == AUDIO_RACK_STATE_VERSION_V1_FLAT {
            let flat_limits = AudioRackLimits {
                max_depth: 1,
                ..AudioRackLimits::default()
            };
            spec.validate(&flat_limits)?;
            return Ok(spec);
        }
        // Upgrade any prior-version nested rack states to current v4 before validation.
        for branch in &mut spec.branches {
            for device in &mut branch.devices {
                if device.state.type_id() == AUDIO_RACK_TYPE_ID
                    && device.state.state_version() != AUDIO_RACK_STATE_VERSION
                {
                    let nested = Self::decode_state_raw(&device.state, true)?;
                    device.state = nested
                        .encode_state_version(AUDIO_RACK_STATE_VERSION)?
                        .with_host_metadata_from(&device.state)?;
                }
            }
        }
        spec.validate(&AudioRackLimits::default())?;
        Ok(spec)
    }

    pub(super) fn decode_state_raw(
        state: &NativeDeviceState,
        allow_prior: bool,
    ) -> Result<Self, AudioRackError> {
        if state.type_id() != AUDIO_RACK_TYPE_ID {
            return Err(AudioRackError::InvalidNestedState);
        }
        let version = state.state_version();
        let valid_version = version == AUDIO_RACK_STATE_VERSION
            || (allow_prior
                && (version == AUDIO_RACK_STATE_VERSION_V1_FLAT
                    || version == AUDIO_RACK_STATE_VERSION_V2_NESTED
                    || version == AUDIO_RACK_STATE_VERSION_V3_MACROS));
        if !valid_version || !state.asset_references().is_empty() {
            return Err(AudioRackError::InvalidNestedState);
        }
        let payload = state.payload();
        let mut cursor = 0_usize;
        let read_bytes = |cursor: &mut usize, len: usize| -> Result<&[u8], AudioRackError> {
            let end = cursor
                .checked_add(len)
                .ok_or(AudioRackError::InvalidNestedState)?;
            let slice = payload
                .get(*cursor..end)
                .ok_or(AudioRackError::InvalidNestedState)?;
            *cursor = end;
            Ok(slice)
        };
        if read_bytes(&mut cursor, 4)? != AUDIO_RACK_STATE_MAGIC {
            return Err(AudioRackError::InvalidNestedState);
        }
        let rack_raw = u64::from_le_bytes(
            read_bytes(&mut cursor, 8)?
                .try_into()
                .map_err(|_| AudioRackError::InvalidNestedState)?,
        );
        let rack_id = NonZeroU64::new(rack_raw).ok_or(AudioRackError::InvalidNestedState)?;
        let sample_rate = u32::from_le_bytes(
            read_bytes(&mut cursor, 4)?
                .try_into()
                .map_err(|_| AudioRackError::InvalidNestedState)?,
        );
        let bypassed = match read_bytes(&mut cursor, 1)?[0] {
            0 => false,
            1 => true,
            _ => return Err(AudioRackError::InvalidNestedState),
        };

        let mut branches = Vec::with_capacity(AUDIO_RACK_BRANCH_COUNT);
        for _ in 0..AUDIO_RACK_BRANCH_COUNT {
            let branch_raw = u64::from_le_bytes(
                read_bytes(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| AudioRackError::InvalidNestedState)?,
            );
            let branch_id =
                NonZeroU64::new(branch_raw).ok_or(AudioRackError::InvalidNestedState)?;
            let gain = f32::from_le_bytes(
                read_bytes(&mut cursor, 4)?
                    .try_into()
                    .map_err(|_| AudioRackError::InvalidNestedState)?,
            );
            let muted = match read_bytes(&mut cursor, 1)?[0] {
                0 => false,
                1 => true,
                _ => return Err(AudioRackError::InvalidNestedState),
            };
            let dev_count = usize::from(u16::from_le_bytes(
                read_bytes(&mut cursor, 2)?
                    .try_into()
                    .map_err(|_| AudioRackError::InvalidNestedState)?,
            ));
            if dev_count > AUDIO_RACK_MAX_DEVICES_PER_BRANCH {
                return Err(AudioRackError::BranchDeviceCapacityExceeded);
            }
            let mut devices = Vec::with_capacity(dev_count);
            for _ in 0..dev_count {
                let dev_raw = u64::from_le_bytes(
                    read_bytes(&mut cursor, 8)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let device_id =
                    NonZeroU64::new(dev_raw).ok_or(AudioRackError::InvalidNestedState)?;
                let dev_bypassed = match read_bytes(&mut cursor, 1)?[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(AudioRackError::InvalidNestedState),
                };
                let type_len = usize::from(u16::from_le_bytes(
                    read_bytes(&mut cursor, 2)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                ));
                let type_str = std::str::from_utf8(read_bytes(&mut cursor, type_len)?)
                    .map_err(|_| AudioRackError::InvalidNestedState)?;
                let child_type =
                    DeviceTypeId::new(type_str).map_err(|_| AudioRackError::InvalidNestedState)?;
                let child_version = u32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let input_gain_millidb = i32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let output_gain_millidb = i32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let payload_len = usize::try_from(u32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                ))
                .map_err(|_| AudioRackError::InvalidNestedState)?;
                let child_payload = read_bytes(&mut cursor, payload_len)?.to_vec();
                let child_state = NativeDeviceState::new(child_type, child_version, child_payload)
                    .map_err(|_| AudioRackError::InvalidNestedState)?
                    .with_input_gain_millidb(input_gain_millidb)
                    .map_err(|_| AudioRackError::InvalidNestedState)?
                    .with_output_gain_millidb(output_gain_millidb)
                    .map_err(|_| AudioRackError::InvalidNestedState)?;
                devices.push(AudioRackDeviceSpec {
                    device_id,
                    state: child_state,
                    bypassed: dev_bypassed,
                });
            }
            branches.push(AudioRackBranchSpec {
                branch_id,
                gain,
                muted,
                devices,
            });
        }
        let mut macros_vec = Vec::new();
        if version >= AUDIO_RACK_STATE_VERSION_V3_MACROS {
            let macro_count = usize::from(u16::from_le_bytes(
                read_bytes(&mut cursor, 2)?
                    .try_into()
                    .map_err(|_| AudioRackError::InvalidNestedState)?,
            ));
            if macro_count > AUDIO_RACK_MAX_MACROS {
                return Err(AudioRackError::MacroCapacityExceeded);
            }
            for _ in 0..macro_count {
                let macro_raw = u64::from_le_bytes(
                    read_bytes(&mut cursor, 8)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let macro_id =
                    NonZeroU64::new(macro_raw).ok_or(AudioRackError::InvalidNestedState)?;
                let value = f32::from_le_bytes(
                    read_bytes(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let m_bypassed = match read_bytes(&mut cursor, 1)?[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(AudioRackError::InvalidNestedState),
                };
                let map_count = usize::from(u16::from_le_bytes(
                    read_bytes(&mut cursor, 2)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                ));
                if map_count > AUDIO_RACK_MAX_MAPPINGS_PER_MACRO {
                    return Err(AudioRackError::MacroMappingCapacityExceeded);
                }
                let mut mappings = Vec::with_capacity(map_count);
                for _ in 0..map_count {
                    let t_rack_raw = u64::from_le_bytes(
                        read_bytes(&mut cursor, 8)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let t_rack =
                        NonZeroU64::new(t_rack_raw).ok_or(AudioRackError::InvalidNestedState)?;
                    let t_dev_raw = u64::from_le_bytes(
                        read_bytes(&mut cursor, 8)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let t_dev =
                        NonZeroU64::new(t_dev_raw).ok_or(AudioRackError::InvalidNestedState)?;
                    let t_param_raw = u32::from_le_bytes(
                        read_bytes(&mut cursor, 4)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let t_param = hex_lattice_contract::ParameterId::new(t_param_raw)
                        .map_err(|_| AudioRackError::InvalidNestedState)?;
                    let min_normalized = f32::from_le_bytes(
                        read_bytes(&mut cursor, 4)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let max_normalized = f32::from_le_bytes(
                        read_bytes(&mut cursor, 4)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let polarity = match read_bytes(&mut cursor, 1)?[0] {
                        0 => AudioRackMacroPolarity::Normal,
                        1 => AudioRackMacroPolarity::Inverted,
                        _ => return Err(AudioRackError::InvalidNestedState),
                    };
                    let precedence = match read_bytes(&mut cursor, 1)?[0] {
                        0 => AudioRackMacroPrecedence::MacroOverridesAuthored,
                        1 => AudioRackMacroPrecedence::AutomationOverridesMacro,
                        _ => return Err(AudioRackError::InvalidNestedState),
                    };
                    let map_bypassed = match read_bytes(&mut cursor, 1)?[0] {
                        0 => false,
                        1 => true,
                        _ => return Err(AudioRackError::InvalidNestedState),
                    };
                    mappings.push(AudioRackMacroMapping {
                        target: AudioRackMacroTarget {
                            rack_id: t_rack,
                            device_id: t_dev,
                            parameter_id: t_param,
                        },
                        min_normalized,
                        max_normalized,
                        polarity,
                        precedence,
                        bypassed: map_bypassed,
                    });
                }
                macros_vec.push(AudioRackMacroSpec {
                    macro_id,
                    value,
                    bypassed: m_bypassed,
                    mappings,
                });
            }
        }
        let mut variations_vec = Vec::new();
        if version >= AUDIO_RACK_STATE_VERSION {
            let var_count = usize::from(u16::from_le_bytes(
                read_bytes(&mut cursor, 2)?
                    .try_into()
                    .map_err(|_| AudioRackError::InvalidNestedState)?,
            ));
            if var_count > AUDIO_RACK_MAX_VARIATIONS {
                return Err(AudioRackError::VariationCapacityExceeded);
            }
            for _ in 0..var_count {
                let var_raw = u64::from_le_bytes(
                    read_bytes(&mut cursor, 8)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let variation_id =
                    NonZeroU64::new(var_raw).ok_or(AudioRackError::InvalidNestedState)?;
                let var_rack_raw = u64::from_le_bytes(
                    read_bytes(&mut cursor, 8)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                );
                let var_rack_id =
                    NonZeroU64::new(var_rack_raw).ok_or(AudioRackError::InvalidNestedState)?;
                let name_len = usize::from(u16::from_le_bytes(
                    read_bytes(&mut cursor, 2)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                ));
                if name_len > AUDIO_RACK_MAX_VARIATION_NAME_BYTES {
                    return Err(AudioRackError::InvalidVariationName);
                }
                let name = std::str::from_utf8(read_bytes(&mut cursor, name_len)?)
                    .map_err(|_| AudioRackError::InvalidNestedState)?
                    .to_owned();
                let entry_count = usize::from(u16::from_le_bytes(
                    read_bytes(&mut cursor, 2)?
                        .try_into()
                        .map_err(|_| AudioRackError::InvalidNestedState)?,
                ));
                if entry_count > AUDIO_RACK_MAX_MACROS {
                    return Err(AudioRackError::InvalidVariationEntry);
                }
                let mut entries = Vec::with_capacity(entry_count);
                for _ in 0..entry_count {
                    let e_macro_raw = u64::from_le_bytes(
                        read_bytes(&mut cursor, 8)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    let e_macro_id =
                        NonZeroU64::new(e_macro_raw).ok_or(AudioRackError::InvalidNestedState)?;
                    let e_value = f32::from_le_bytes(
                        read_bytes(&mut cursor, 4)?
                            .try_into()
                            .map_err(|_| AudioRackError::InvalidNestedState)?,
                    );
                    entries.push(AudioRackMacroVariationEntry {
                        macro_id: e_macro_id,
                        value: e_value,
                    });
                }
                variations_vec.push(AudioRackMacroVariation {
                    variation_id,
                    rack_id: var_rack_id,
                    name,
                    entries,
                });
            }
        }
        if cursor != payload.len() {
            return Err(AudioRackError::InvalidNestedState);
        }
        let branches: [AudioRackBranchSpec; AUDIO_RACK_BRANCH_COUNT] = branches
            .try_into()
            .map_err(|_| AudioRackError::InvalidNestedState)?;
        Ok(Self {
            rack_id,
            sample_rate,
            bypassed,
            branches,
            macros: macros_vec,
            variations: variations_vec,
        })
    }
}
