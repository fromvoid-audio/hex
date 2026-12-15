//! Shared `.hexdevice` C ABI v1 parameter wrapping, borrowed-resource dispatch, and definition core.
use super::*;
use hex_lattice_contract::package_abi::{
    CAP_INSTRUMENT_PREPARE, CAP_RESOURCE_PREPARE, CAP_TYPED_PARAMETERS, CHOICE_QUERY,
    PACKAGE_ABI_WIDE_PARAMS, PARAM_AMPLITUDE, PARAM_BOOLEAN, PARAM_CHANNEL_MODE, PARAM_CHOICE,
    PARAM_HZ, PARAM_LOG, PARAM_SETUP, PARAM_STEREO_ONLY, PARAM_UNIT_MASK, PARAM_UNITS,
};

/// Dispatch one C ABI process call using caller-borrowed immutable PCM
/// resources on the stack with zero heap allocations (`#3002`).
pub(super) fn call_process_with_borrowed_resources(
    inst: &mut PackageInstance,
    key: Option<&[StereoFrame]>,
    input: &[[f32; 2]],
    output: &mut [[f32; 2]],
    param_events: &[AbiParamEvent],
    note_events: &[AbiNoteEvent],
    resources: Option<&dyn DeviceResources>,
) -> Result<(), AbiStatus> {
    let Some(resources) = resources else {
        return match key {
            Some(key) => inst.process_with_sidechain(input, key, output, param_events, None),
            None => inst.process(input, output, param_events, note_events),
        };
    };
    with_resource_views(resources, |views| match key {
        Some(key) => inst.process_with_sidechain(input, key, output, param_events, Some(views)),
        None => inst.process_with_resources(input, output, param_events, note_events, views),
    })
}

pub(super) fn borrowed_view(
    resources: &dyn DeviceResources,
    idx: usize,
) -> Result<BorrowedAbiResource<'_>, AbiStatus> {
    let view = resources.get(idx).ok_or(AbiStatus::InvalidArg)?;
    let (layout, pcm) = match view.pcm {
        DeviceResourcePcm::Mono(slice) => (RESOURCE_LAYOUT_MONO, BorrowedAbiPcm::Mono(slice)),
        DeviceResourcePcm::Stereo(slice) => (
            RESOURCE_LAYOUT_STEREO_INTERLEAVED,
            BorrowedAbiPcm::Stereo(slice),
        ),
    };
    let frame_count = u64::try_from(view.pcm.frames()).map_err(|_| AbiStatus::InvalidArg)?;
    Ok(BorrowedAbiResource {
        meta: AbiResourceDescriptor {
            struct_size: std::mem::size_of::<AbiResourceDescriptor>() as u32,
            slot: view.slot.value(),
            asset_id: view.identity.asset.value(),
            sample_rate: view.sample_rate,
            channel_layout: layout,
            frame_count,
            derivation_version: view.identity.derivation_version,
            reserved: 0,
            content_sha256: view.identity.content,
            derivation_sha256: view.identity.derivation,
        },
        pcm,
    })
}

pub(super) fn with_resource_views<T>(
    resources: &dyn DeviceResources,
    run: impl FnOnce(&[BorrowedAbiResource<'_>]) -> Result<T, AbiStatus>,
) -> Result<T, AbiStatus> {
    let count = resources.len();
    if count > MAX_DEVICE_ASSET_REFERENCES {
        return Err(AbiStatus::InvalidArg);
    }
    let mut borrowed = [BorrowedAbiResource {
        meta: AbiResourceDescriptor::empty(),
        pcm: BorrowedAbiPcm::Mono(EMPTY_MONO_PCM),
    }; MAX_DEVICE_ASSET_REFERENCES];
    for (idx, dst) in borrowed.iter_mut().take(count).enumerate() {
        *dst = borrowed_view(resources, idx)?;
    }
    run(&borrowed[..count])
}

pub(super) fn param_value_to_f32(
    desc: ParameterDescriptor,
    value: ParameterValue,
) -> Result<f32, DeviceContractError> {
    desc.validate(value)?;
    Ok(match value {
        ParameterValue::Float(v) => v,
        ParameterValue::Bool(b) => {
            if b {
                1.0
            } else {
                0.0
            }
        }
        ParameterValue::Choice(c) => c as f32,
    })
}

pub(super) fn param_value_from_f32(desc: ParameterDescriptor, value: f32) -> ParameterValue {
    match desc.kind {
        ParameterKind::Float { .. } => ParameterValue::Float(value),
        ParameterKind::Bool => ParameterValue::Bool(value >= 0.5),
        ParameterKind::Choice { labels } => {
            let max_index = labels.len().saturating_sub(1);
            let idx = if value.is_finite() && value >= 0.0 {
                (value.round() as usize).min(max_index) as u32
            } else {
                0
            };
            ParameterValue::Choice(idx)
        }
    }
}

// ParameterKind is Copy and requires static labels. Keep at most 1024
// distinct tables (64 strings of <=64 bytes each) for the process lifetime.
// Identical tables share one slot, including concurrent admissions.
fn choice_labels(names: Vec<String>) -> Result<&'static [&'static str], DeviceContractError> {
    use std::sync::OnceLock;
    struct Table {
        names: Vec<String>,
        labels: OnceLock<Vec<&'static str>>,
    }
    static TABLES: [OnceLock<Table>; 1024] = [const { OnceLock::new() }; 1024];
    for entry in &TABLES {
        let table = entry.get_or_init(|| Table {
            names: names.clone(),
            labels: OnceLock::new(),
        });
        if table.names == names {
            return Ok(table
                .labels
                .get_or_init(|| table.names.iter().map(String::as_str).collect()));
        }
    }
    Err(DeviceContractError::InvalidDescriptor)
}

fn abi_param_to_descriptor(
    module: &PackageModule,
    index: u32,
    raw: &AbiParameterDescriptor,
    capabilities: u64,
) -> Result<(ParameterDescriptor, String), DeviceContractError> {
    let name = raw
        .validate()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    let id = ParameterId::new(raw.id)?;
    let label = ParameterLabel::from_dynamic(name)?;
    let flags = raw
        .parameter_flags(capabilities)
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    let (kind, default) = match flags & !(PARAM_STEREO_ONLY | PARAM_UNIT_MASK | PARAM_SETUP) {
        PARAM_CHOICE => {
            let mut labels = Vec::new();
            for choice in 0..=raw.max as u32 {
                let item = module
                    .parameter_descriptor(CHOICE_QUERY | (index << 8) | choice)
                    .map_err(|_| DeviceContractError::InvalidDescriptor)?;
                let text = item
                    .validate()
                    .map_err(|_| DeviceContractError::InvalidDescriptor)?;
                if item.id != raw.id || text.trim().is_empty() || text.chars().any(char::is_control)
                {
                    return Err(DeviceContractError::InvalidDescriptor);
                }
                labels.push(text.to_owned());
            }
            (
                ParameterKind::Choice {
                    labels: choice_labels(labels)?,
                },
                ParameterValue::Choice(raw.default_value as u32),
            )
        }
        PARAM_BOOLEAN => (
            ParameterKind::Bool,
            ParameterValue::Bool(raw.default_value == 1.),
        ),
        PARAM_CHANNEL_MODE => (
            ParameterKind::Choice {
                labels: &["stereo", "left", "right", "swap"],
            },
            ParameterValue::Choice(raw.default_value as u32),
        ),
        _ => (
            ParameterKind::Float {
                min: raw.min,
                max: raw.max,
                unit: if flags & PARAM_UNIT_MASK != 0 {
                    PARAM_UNITS
                        .get(((flags & PARAM_UNIT_MASK) >> 8) as usize)
                        .copied()
                } else if flags & PARAM_AMPLITUDE != 0 {
                    Some("linear")
                } else {
                    (flags & PARAM_HZ != 0).then_some("hz")
                },
            },
            ParameterValue::Float(raw.default_value),
        ),
    };
    let descriptor = ParameterDescriptor {
        id,
        label,
        kind,
        default,
        presentation: if flags & PARAM_LOG != 0 {
            ParameterPresentation::Logarithmic
        } else if flags & PARAM_AMPLITUDE != 0 {
            ParameterPresentation::LinearAmplitudeDecibels
        } else {
            ParameterPresentation::Linear
        },
    };
    descriptor.validate_descriptor()?;
    Ok((descriptor, name.to_owned()))
}

// Only new, wide packages use HXI1. The release identity pins the exact
// binary and therefore descriptor order. Store just the values in that order,
// recovering IDs from the admitted module. Existing HXPM bytes are unchanged.
const INDEXED_MAGIC: [u8; 4] = *b"HXI1";

/// Exact maximum raw module state bytes that fit inside one `NativeDeviceState`
/// (`MAX_NATIVE_DEVICE_STATE_BYTES`) after accounting for the `PackageIdentityEnvelope`
/// header and `HXPM` parameter-table wrapper overhead.
pub(super) fn max_wrapped_raw_state_bytes(
    identity: &PackageIdentityEnvelope,
    param_count: usize,
) -> usize {
    let envelope_header = 4
        + 1
        + 2
        + 2
        + 2
        + 4
        + 4
        + 4
        + 32
        + 1
        + identity.publisher_id.len()
        + 1
        + identity.type_id.len()
        + 4;
    let stride = if param_count > PACKAGE_ABI_MAX_PARAMS as usize {
        4
    } else {
        8
    };
    let param_table = 8usize.saturating_add(param_count.saturating_mul(stride));
    let overhead = envelope_header.saturating_add(param_table);
    hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES
        .saturating_sub(overhead)
        .min(PACKAGE_ABI_MAX_STATE_BYTES as usize)
}

pub(super) fn encode_param_wrapped_state(
    identity: &PackageIdentityEnvelope,
    params: &[(u32, f32)],
    raw_state: &[u8],
) -> Result<Vec<u8>, DeviceContractError> {
    if params.len() > PACKAGE_ABI_WIDE_PARAMS as usize
        || raw_state.len() > PACKAGE_ABI_MAX_STATE_BYTES as usize
    {
        return Err(DeviceContractError::MalformedState);
    }
    if raw_state.len() > max_wrapped_raw_state_bytes(identity, params.len()) {
        return Err(DeviceContractError::StateTooLarge);
    }
    let param_count =
        u16::try_from(params.len()).map_err(|_| DeviceContractError::MalformedState)?;
    let raw_len =
        u16::try_from(raw_state.len()).map_err(|_| DeviceContractError::MalformedState)?;
    let mut inner = Vec::with_capacity(8 + params.len() * 8 + raw_state.len());
    let indexed = params.len() > PACKAGE_ABI_MAX_PARAMS as usize;
    inner.extend_from_slice(if indexed {
        &INDEXED_MAGIC
    } else {
        &PARAM_TABLE_MAGIC
    });
    inner.extend_from_slice(&param_count.to_le_bytes());
    inner.extend_from_slice(&raw_len.to_le_bytes());
    for &(id, val) in params {
        if !indexed {
            inner.extend_from_slice(&id.to_le_bytes());
        }
        inner.extend_from_slice(&val.to_le_bytes());
    }
    inner.extend_from_slice(raw_state);
    identity.encode_with_raw_state(&inner)
}

type DecodedParamState<'a> = (PackageIdentityEnvelope, Vec<(u32, f32)>, &'a [u8]);
type ValidatedParamState<'a> = (Vec<(u32, f32)>, &'a [u8]);

pub(super) fn decode_param_wrapped_state<'a>(
    bytes: &'a [u8],
    descriptors: &[ParameterDescriptor],
) -> Result<DecodedParamState<'a>, DeviceContractError> {
    let (identity, inner) = PackageIdentityEnvelope::decode_with_raw_state(bytes)?;
    let indexed = descriptors.len() > PACKAGE_ABI_MAX_PARAMS as usize;
    let (magic, stride) = if indexed {
        (INDEXED_MAGIC, 4)
    } else {
        (PARAM_TABLE_MAGIC, 8)
    };
    if inner.len() < 8 || inner[..4] != magic {
        return Err(DeviceContractError::MalformedState);
    }
    let count = usize::from(u16::from_le_bytes([inner[4], inner[5]]));
    let raw_len = usize::from(u16::from_le_bytes([inner[6], inner[7]]));
    if count > PACKAGE_ABI_WIDE_PARAMS as usize || (indexed && count != descriptors.len()) {
        return Err(DeviceContractError::MalformedState);
    }
    if raw_len > PACKAGE_ABI_MAX_STATE_BYTES as usize {
        return Err(DeviceContractError::MalformedState);
    }
    let table_end = 8usize
        .checked_add(
            count
                .checked_mul(stride)
                .ok_or(DeviceContractError::MalformedState)?,
        )
        .ok_or(DeviceContractError::MalformedState)?;
    if table_end
        .checked_add(raw_len)
        .ok_or(DeviceContractError::MalformedState)?
        != inner.len()
    {
        return Err(DeviceContractError::MalformedState);
    }
    let mut params = Vec::with_capacity(count);
    for (i, entry) in inner[8..table_end].chunks_exact(stride).enumerate() {
        let id = if indexed {
            descriptors
                .get(i)
                .ok_or(DeviceContractError::MalformedState)?
                .id
                .value()
        } else {
            u32::from_le_bytes(
                entry[..4]
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            )
        };
        let val = f32::from_le_bytes(
            entry[stride - 4..]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        if !val.is_finite() {
            return Err(DeviceContractError::MalformedState);
        }
        params.push((id, val));
    }
    Ok((identity, params, &inner[table_end..]))
}

#[derive(Clone)]
pub(super) struct SharedPackageDefinition {
    pub(super) module: PackageModule,
    pub(super) descriptor: AbiDescriptor,
    pub(super) type_id: DeviceTypeId,
    pub(super) identity: PackageIdentityEnvelope,
    pub(super) parameters: Vec<ParameterDescriptor>,
    pub(super) stereo_only: Vec<ParameterId>,
    pub(super) setup: Vec<ParameterId>,
    pub(super) channel_mode: Option<ParameterId>,
    pub(super) parameter_names: Vec<String>,
    pub(super) default_raw_state: Vec<u8>,
}

impl SharedPackageDefinition {
    pub(super) fn load(
        dylib_path: &Path,
        publisher_id: String,
        package_sha256: [u8; 32],
        expected_kind: u32,
    ) -> Result<Self, DeviceContractError> {
        let module =
            PackageModule::load(dylib_path).map_err(|_| DeviceContractError::InvalidDescriptor)?;
        let descriptor = module.descriptor();
        let (type_id, versions) = descriptor
            .validate()
            .map_err(|_| DeviceContractError::InvalidDescriptor)?;
        if descriptor.device_kind != expected_kind {
            return Err(DeviceContractError::WrongDeviceType);
        }
        let mut parameters = Vec::with_capacity(descriptor.parameter_count as usize);
        let mut stereo_only = Vec::new();
        let mut channel_mode = None;
        let mut setup = Vec::new();
        let mut parameter_names = Vec::with_capacity(descriptor.parameter_count as usize);
        for i in 0..descriptor.parameter_count {
            let raw = module
                .parameter_descriptor(i)
                .map_err(|_| DeviceContractError::InvalidDescriptor)?;
            let (desc, name) = abi_param_to_descriptor(&module, i, &raw, descriptor.capabilities)?;
            if descriptor.capabilities & CAP_TYPED_PARAMETERS != 0
                && raw.flags == PARAM_CHANNEL_MODE
                && channel_mode.replace(desc.id).is_some()
            {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            if descriptor.capabilities & CAP_TYPED_PARAMETERS != 0
                && raw.flags & PARAM_STEREO_ONLY != 0
            {
                stereo_only.push(desc.id);
            }
            if descriptor.capabilities & CAP_TYPED_PARAMETERS != 0 && raw.flags & PARAM_SETUP != 0 {
                if expected_kind == DEVICE_KIND_AUDIO_EFFECT && !setup.is_empty() {
                    return Err(DeviceContractError::InvalidDescriptor);
                }
                setup.push(desc.id);
            }
            parameters.push(desc);
            parameter_names.push(name);
        }
        if !stereo_only.is_empty() && channel_mode.is_none() {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        hex_lattice_contract::validate_parameter_descriptors(&parameters)?;

        // Capture canonical default raw state once on control.
        let inst = module
            .create_instance(48_000)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        let default_raw_state = if (descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0 {
            let mut buf = vec![0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize];
            let len = inst
                .get_state(&mut buf)
                .map_err(|_| DeviceContractError::MalformedState)?;
            buf.truncate(len);
            buf
        } else {
            Vec::new()
        };

        let type_id_str = type_id.as_str()?.to_owned();
        let identity = PackageIdentityEnvelope {
            publisher_id,
            type_id: type_id_str,
            package_major: versions.package_major,
            package_minor: versions.package_minor,
            package_patch: versions.package_patch,
            state_version: versions.state_version,
            abi_version: versions.abi_version,
            ui_version: versions.ui_version,
            package_sha256,
        };
        if default_raw_state.len() > max_wrapped_raw_state_bytes(&identity, parameters.len()) {
            return Err(DeviceContractError::StateTooLarge);
        }

        Ok(Self {
            module,
            descriptor,
            type_id,
            identity,
            parameters,
            stereo_only,
            channel_mode,
            setup,
            parameter_names,
            default_raw_state,
        })
    }

    pub(super) fn default_param_pairs(&self) -> Vec<(u32, f32)> {
        self.parameters
            .iter()
            .map(|p| {
                let v = match p.default {
                    ParameterValue::Float(f) => f,
                    ParameterValue::Bool(b) => {
                        if b {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    ParameterValue::Choice(c) => c as f32,
                };
                (p.id.value(), v)
            })
            .collect()
    }

    pub(super) fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let payload = encode_param_wrapped_state(
            &self.identity,
            &self.default_param_pairs(),
            &self.default_raw_state,
        )?;
        NativeDeviceState::new(self.type_id, self.descriptor.state_version, payload)
    }

    pub(super) fn validate_and_decode<'a>(
        &self,
        state: &'a NativeDeviceState,
    ) -> Result<ValidatedParamState<'a>, DeviceContractError> {
        if state.type_id() != self.type_id {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != self.descriptor.state_version {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let (identity, params, raw) =
            decode_param_wrapped_state(state.payload(), &self.parameters)?;
        if self.descriptor.device_kind
            == hex_lattice_contract::package_abi::DEVICE_KIND_MIDI_PROCESSOR
            && (!raw.is_empty() || !state.asset_references().is_empty())
        {
            return Err(DeviceContractError::MalformedState);
        }
        // Refuse mismatched package generation nondestructively.
        if identity != self.identity {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        if params.len() != self.parameters.len() {
            return Err(DeviceContractError::MalformedState);
        }
        for (&(id, val), desc) in params.iter().zip(self.parameters.iter()) {
            if id != desc.id.value() {
                return Err(DeviceContractError::MalformedState);
            }
            let typed = param_value_from_f32(*desc, val);
            if param_value_to_f32(*desc, typed)? != val {
                return Err(DeviceContractError::MalformedState);
            }
        }
        Ok((params, raw))
    }

    pub(super) fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        self.read_parameter(state, parameter)?;
        if let Some(mode) = self.channel_mode
            && self.stereo_only.contains(&parameter)
        {
            return Ok(!matches!(
                self.read_parameter(state, mode)?,
                ParameterValue::Choice(1 | 2)
            ));
        }
        Ok(true)
    }

    pub(super) fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let (params, _) = self.validate_and_decode(state)?;
        self.parameters
            .iter()
            .zip(params)
            .find(|(desc, _)| desc.id == parameter)
            .map(|(desc, (_, value))| param_value_from_f32(*desc, value))
            .ok_or(DeviceContractError::UnknownParameter)
    }

    pub(super) fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let (mut params, raw_state) = self.validate_and_decode(state)?;
        let desc = self
            .parameters
            .iter()
            .find(|d| d.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        let float_val = param_value_to_f32(*desc, value)?;

        // A parameter edit has no track lease. Prepared instruments
        // keep their opaque bytes unchanged and receive the edited table at
        // setup or through the initial parameter events on the first block.
        let new_raw = if self.descriptor.capabilities
            & (CAP_STATE_PERSISTENCE | CAP_RESOURCE_PREPARE | CAP_INSTRUMENT_PREPARE)
            == CAP_STATE_PERSISTENCE
        {
            let mut inst = self
                .module
                .create_instance(48_000)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            if !raw_state.is_empty() {
                inst.set_state(raw_state)
                    .map_err(|_| DeviceContractError::MalformedState)?;
            }
            let ev = [AbiParamEvent {
                sample_offset: 0,
                parameter_id: parameter.value(),
                value: float_val,
                reserved: 0,
            }];
            let input = [[0.0f32; 2]; 1];
            let mut output = [[0.0f32; 2]; 1];
            let process_result = if (self.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0 {
                inst.process_with_resources(&input, &mut output, &ev, &[], &[])
            } else {
                inst.process(&input, &mut output, &ev, &[])
            };
            process_result.map_err(|_| DeviceContractError::InvalidParameterValue)?;

            let mut buf = vec![0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize];
            let len = inst
                .get_state(&mut buf)
                .map_err(|_| DeviceContractError::MalformedState)?;
            buf.truncate(len);
            buf
        } else {
            raw_state.to_vec()
        };

        for (id, val) in &mut params {
            if *id == parameter.value() {
                *val = float_val;
            }
        }
        let payload = encode_param_wrapped_state(&self.identity, &params, &new_raw)?;
        NativeDeviceState::new(self.type_id, self.descriptor.state_version, payload)?
            .with_host_metadata_from(state)
    }
}
