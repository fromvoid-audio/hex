//! Native device state containers, contract error taxonomy, descriptor validation, and metadata trait.

use crate::{
    CLAP_DEVICE_TYPE_ID, DeviceAssetReference, DeviceParameterSnapshot, DevicePortDescriptor,
    DeviceTypeId, HostGain, MAX_DEVICE_ASSET_REFERENCES, MAX_NATIVE_DEVICE_STATE_BYTES,
    MAX_STORED_CLAP_DEVICE_STATE_BYTES, MAX_STORED_VST3_DEVICE_STATE_BYTES, ParameterDescriptor,
    ParameterId, ParameterSemantics, ParameterValue, SIDECHAIN_STEREO_EFFECT_PORTS,
    STEREO_AUDIO_EFFECT_PORTS, VST3_DEVICE_TYPE_ID, descriptor_validation,
    validate_parameter_snapshot_for_write, validate_parameter_write,
};
use std::{fmt, sync::Arc};

#[derive(Debug, Clone)]
pub struct NativeDeviceState {
    type_id: DeviceTypeId,
    state_version: u32,
    pub(crate) payload: Arc<[u8]>,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
    pub(crate) asset_references: Option<Arc<[DeviceAssetReference]>>,
    // Process-local source provenance, never canonical or serialized state.
    pub(crate) source_approval: Option<std::num::NonZeroU64>,
    pub(crate) processing_approval: Option<std::num::NonZeroU64>,
}
impl PartialEq for NativeDeviceState {
    fn eq(&self, other: &Self) -> bool {
        self.processing_eq(other)
            && self.input_gain_millidb == other.input_gain_millidb
            && self.output_gain_millidb == other.output_gain_millidb
    }
}
impl Eq for NativeDeviceState {}
impl NativeDeviceState {
    /// Admission bound shared with the project reader before decoding bytes.
    pub fn payload_limit(type_id: DeviceTypeId) -> usize {
        if type_id == VST3_DEVICE_TYPE_ID {
            MAX_STORED_VST3_DEVICE_STATE_BYTES
        } else if type_id == CLAP_DEVICE_TYPE_ID {
            MAX_STORED_CLAP_DEVICE_STATE_BYTES
        } else if type_id == crate::DRUM_RACK_TYPE_ID {
            crate::MAX_DRUM_RACK_STATE_BYTES
        } else {
            MAX_NATIVE_DEVICE_STATE_BYTES
        }
    }

    pub fn new(
        type_id: DeviceTypeId,
        state_version: u32,
        payload: Vec<u8>,
    ) -> Result<Self, DeviceContractError> {
        type_id.validate()?;
        if state_version == 0 {
            return Err(DeviceContractError::InvalidStateVersion);
        }
        let max_bytes = Self::payload_limit(type_id);
        if payload.len() > max_bytes {
            return Err(DeviceContractError::StateTooLarge);
        }
        Ok(Self {
            type_id,
            state_version,
            payload: Arc::from(payload),
            input_gain_millidb: 0,
            output_gain_millidb: 0,
            asset_references: None,
            source_approval: None,
            processing_approval: None,
        })
    }
    pub const fn type_id(&self) -> DeviceTypeId {
        self.type_id
    }
    pub const fn state_version(&self) -> u32 {
        self.state_version
    }
    /// Canonical slot order; empty states have no reference-list allocation.
    pub fn asset_references(&self) -> &[DeviceAssetReference] {
        self.asset_references.as_deref().unwrap_or(&[])
    }
    /// Bind host-owned project identities without changing the DSP payload.
    /// Resolution and file/resource preparation remain separate host operations.
    pub fn with_asset_references(
        mut self,
        mut references: Vec<DeviceAssetReference>,
    ) -> Result<Self, DeviceContractError> {
        if references.len() > MAX_DEVICE_ASSET_REFERENCES {
            return Err(DeviceContractError::StateTooLarge);
        }
        self.source_approval = None;
        self.processing_approval = None;
        references.sort_unstable_by_key(|reference| reference.slot);
        if references
            .windows(2)
            .any(|pair| pair[0].slot == pair[1].slot)
        {
            return Err(DeviceContractError::MalformedState);
        }
        self.asset_references = if references.is_empty() {
            None
        } else {
            Some(Arc::from(references))
        };
        Ok(self)
    }
    /// Restore host metadata after a provider reconstructs its opaque state.
    /// Explicit host binding edits use `with_asset_references` instead.
    pub fn with_host_metadata_from(mut self, source: &Self) -> Result<Self, DeviceContractError> {
        if self.type_id != source.type_id {
            return Err(DeviceContractError::WrongDeviceType);
        }
        self.input_gain_millidb = source.input_gain_millidb;
        self.output_gain_millidb = source.output_gain_millidb;
        if self.asset_references != source.asset_references {
            self.source_approval = None;
            self.processing_approval = None;
        }
        self.asset_references.clone_from(&source.asset_references);
        Ok(self)
    }
    /// Supported runtime admission remains asset-free until resource leases exist.
    /// Check the supplied state before a codec can reconstruct it without bindings.
    pub fn require_asset_free_processing(&self) -> Result<(), DeviceContractError> {
        if self.asset_references.is_some() {
            Err(DeviceContractError::AssetResourcesUnavailable)
        } else {
            Ok(())
        }
    }
    /// Host-owned input trim, independent of the device's opaque DSP payload.
    pub const fn input_gain_millidb(&self) -> i32 {
        self.input_gain_millidb
    }
    pub fn input_gain_db(&self) -> f32 {
        HostGain(self.input_gain_millidb).db()
    }
    pub fn with_input_gain_millidb(mut self, gain: i32) -> Result<Self, DeviceContractError> {
        self.input_gain_millidb = HostGain::from_millidb(gain)?.millidb();
        Ok(self)
    }
    pub fn with_input_gain_db(self, gain: f32) -> Result<Self, DeviceContractError> {
        self.with_input_gain_millidb(HostGain::from_db(gain)?.millidb())
    }
    /// Host-owned output trim, independent of the device's opaque DSP payload.
    pub const fn output_gain_millidb(&self) -> i32 {
        self.output_gain_millidb
    }
    pub fn output_gain_db(&self) -> f32 {
        HostGain(self.output_gain_millidb).db()
    }
    pub fn with_output_gain_millidb(mut self, gain: i32) -> Result<Self, DeviceContractError> {
        self.output_gain_millidb = HostGain::from_millidb(gain)?.millidb();
        Ok(self)
    }
    pub fn with_output_gain_db(self, gain: f32) -> Result<Self, DeviceContractError> {
        self.with_output_gain_millidb(HostGain::from_db(gain)?.millidb())
    }
    pub fn without_host_gains(mut self) -> Self {
        self.input_gain_millidb = 0;
        self.output_gain_millidb = 0;
        self
    }
    /// DSP configuration identity excludes independent host gain staging.
    pub fn processing_eq(&self, other: &Self) -> bool {
        self.type_id == other.type_id
            && self.state_version == other.state_version
            && (self.shares_payload_storage_with(other) || self.payload == other.payload)
            && self.asset_references == other.asset_references
    }
    /// Match shared immutable payloads on the callback. Independently
    /// allocated larger payloads require a fresh runtime handoff so callback
    /// comparison work remains bounded by the ordinary device state limit.
    pub fn processing_eq_on_callback(&self, other: &Self) -> bool {
        (self.shares_payload_storage_with(other)
            || (self.payload.len() <= MAX_NATIVE_DEVICE_STATE_BYTES
                && other.payload.len() <= MAX_NATIVE_DEVICE_STATE_BYTES))
            && self.processing_eq(other)
    }

    pub fn input_gain_linear(&self) -> f32 {
        HostGain(self.input_gain_millidb).linear()
    }
    pub fn output_gain_linear(&self) -> f32 {
        HostGain(self.output_gain_millidb).linear()
    }
    /// Physical observations of this state's immutable payload handle. These
    /// counts/bytes establish neither constructor provenance nor lifetime
    /// closure. The payload Arc itself never escapes.
    pub fn payload_storage_observation(&self) -> (usize, usize, usize) {
        let Self {
            type_id: _,
            state_version: _,
            payload,
            input_gain_millidb: _,
            output_gain_millidb: _,
            asset_references: _,
            source_approval: _,
            processing_approval: _,
        } = self;
        (
            payload.len(),
            Arc::strong_count(payload),
            Arc::weak_count(payload),
        )
    }
    /// Actual shared backing identity, independently of equal state bytes.
    pub fn shares_payload_storage_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.payload, &other.payload)
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
    /// Conservative shared payload/reference backing retained by this control-side state.
    /// The inline state is charged by its enclosing owner. Arc headers/alignment are included;
    /// reference entries contain only inline identities. Shared clones may be charged repeatedly,
    /// so this is neither allocation identity nor an exclusive/closed-ownership proof.
    pub fn retained_control_metadata_bytes(&self) -> Option<usize> {
        let header = 2usize.checked_mul(std::mem::size_of::<usize>())?;
        let payload = self.payload.len().checked_add(header)?.checked_add(
            std::mem::align_of::<usize>()
                .max(std::mem::align_of::<u8>())
                .checked_sub(1)?,
        )?;
        let references = match self.asset_references.as_ref() {
            Some(references) => references
                .len()
                .checked_mul(std::mem::size_of::<DeviceAssetReference>())?
                .checked_add(header)?
                .checked_add(
                    std::mem::align_of::<usize>()
                        .max(std::mem::align_of::<DeviceAssetReference>())
                        .checked_sub(1)?,
                )?,
            None => 0,
        };
        payload.checked_add(references)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceContractError {
    InvalidId,
    InvalidStateVersion,
    StateTooLarge,
    WrongDeviceType,
    UnsupportedStateVersion,
    MalformedState,
    UnknownParameter,
    InvalidParameterValue,
    InvalidDescriptor,
    DuplicateDeviceType,
    RuntimeBudgetExceeded,
    RuntimeAllocation,
    UnsupportedProcessingClass,
    AssetResourcesUnavailable,
    ForeignProcessingUnavailable,
    ForeignProcessingFailed,
    /// The thread that ran a processor chain never gave it back.
    ProcessingStalled,
}
impl fmt::Display for DeviceContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::InvalidId => "device contract id is outside its valid range",
                Self::InvalidStateVersion => "device state version must be non-zero",
                Self::StateTooLarge => "native device state exceeds its size limit",
                Self::WrongDeviceType => "device state has the wrong type",
                Self::UnsupportedStateVersion => "device state version is unsupported",
                Self::MalformedState => "native device state is malformed",
                Self::UnknownParameter => "device parameter is unknown",
                Self::InvalidParameterValue => "device parameter value is invalid",
                Self::InvalidDescriptor => "native device parameter descriptor is invalid",
                Self::DuplicateDeviceType => "native device registry contains a duplicate type",
                Self::RuntimeBudgetExceeded =>
                    "native processor runtime exceeds its declared budget",
                Self::RuntimeAllocation => "native processor runtime allocation failed",
                Self::UnsupportedProcessingClass =>
                    "native device processing class is not admitted",
                Self::ForeignProcessingUnavailable =>
                    "foreign processing resources are unavailable for this graph",
                Self::ForeignProcessingFailed => "foreign processor exchange failed",
                Self::ProcessingStalled => "audio processing stalled",
                Self::AssetResourcesUnavailable => "native device asset resources are not prepared",
            }
        )
    }
}
impl std::error::Error for DeviceContractError {}

/// Validate state-owned descriptors on the control side without allocating a
/// `Vec` when the definition provides [`NativeDeviceMetadata::static_descriptors_for_state`].
pub fn validate_state_descriptors<D: NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
) -> Result<(), DeviceContractError> {
    state.type_id().validate()?;
    if state.type_id() != definition.type_id() {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != definition.state_version() {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if let Some(descriptors) = definition.static_descriptors_for_state(state)? {
        descriptor_validation::validate_parameter_descriptors(descriptors)?;
        return Ok(());
    }
    let descriptors = definition.descriptors_for_state(state)?;
    descriptor_validation::validate_parameter_descriptors(&descriptors)?;
    Ok(())
}

/// Enumerate and validate state-owned descriptors on the control side. Callers
/// must use this boundary even when a definition overrides enumeration.
/// State migration/codec validation belongs to the caller; enumeration must not
/// call registry migration or construct defaults recursively.
pub fn validated_state_descriptors<D: NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
    validated_state_descriptors_ordered(definition, state).map(|(descriptors, _)| descriptors)
}

pub(crate) fn validated_state_descriptors_ordered<D: NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
) -> Result<(Vec<ParameterDescriptor>, bool), DeviceContractError> {
    state.type_id().validate()?;
    if state.type_id() != definition.type_id() {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != definition.state_version() {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if let Some(descriptors) = definition.static_descriptors_for_state(state)? {
        let strictly_ascending =
            descriptor_validation::validate_parameter_descriptors_ordered(descriptors)?;
        return Ok((descriptors.to_vec(), strictly_ascending));
    }
    let descriptors = definition.descriptors_for_state(state)?;
    let strictly_ascending =
        descriptor_validation::validate_parameter_descriptors_ordered(&descriptors)?;
    Ok((descriptors, strictly_ascending))
}

#[inline]
pub(crate) fn find_descriptor_index(
    descriptors: &[ParameterDescriptor],
    strictly_ascending: bool,
    id: ParameterId,
) -> Option<usize> {
    if strictly_ascending {
        descriptors
            .binary_search_by_key(&id, |descriptor| descriptor.id)
            .ok()
    } else {
        descriptors
            .iter()
            .position(|descriptor| descriptor.id == id)
    }
}

/// Per-definition optional auxiliary input; routing and buffer custody remain
/// host-owned. An undeclared input is never inferred from device type or state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuxiliaryInput {
    #[default]
    None,
    Stereo,
}

/// Device metadata/state operations; implementations own their codec.
pub trait NativeDeviceMetadata: Sync {
    fn type_id(&self) -> DeviceTypeId;
    /// One optional stereo key input, or none for existing single-bus devices.
    fn auxiliary_input(&self) -> AuxiliaryInput {
        AuxiliaryInput::None
    }
    /// Static typed audio, sidechain, MIDI, and auxiliary-output port declarations.
    /// Defaults to stereo audio I/O, automatically exposing a stereo sidechain
    /// input when `auxiliary_input()` declares `AuxiliaryInput::Stereo`.
    fn ports(&self) -> &'static [DevicePortDescriptor] {
        match self.auxiliary_input() {
            AuxiliaryInput::None => STEREO_AUDIO_EFFECT_PORTS,
            AuxiliaryInput::Stereo => SIDECHAIN_STEREO_EFFECT_PORTS,
        }
    }
    /// Optional lowercase presentation name. The type identifier remains the
    /// stable storage/registry identity; unnamed definitions display that ID.
    fn display_name(&self) -> Option<&'static str> {
        None
    }
    fn state_version(&self) -> u32;
    /// Static catalog descriptors; per-instance consumers use the validated
    /// state descriptor boundary instead.
    fn descriptors(&self) -> &'static [ParameterDescriptor];
    /// Owned descriptors for a current, codec-validated state. Dynamic devices
    /// may override this; consumers validate the returned list independently.
    /// This must not migrate through the registry or construct default state.
    fn descriptors_for_state(
        &self,
        _state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        Ok(self.descriptors().to_vec())
    }
    /// Optional zero-allocation fast path for definitions whose state-owned
    /// descriptors are a `'static` slice (for example `self.descriptors()` or
    /// `&[]`) after any state codec validation required by
    /// `descriptors_for_state`. Returning `Ok(None)` falls back to
    /// `descriptors_for_state`. Implementations that return `Ok(Some(slice))`
    /// must agree exactly with `descriptors_for_state(state)`.
    fn static_descriptors_for_state(
        &self,
        _state: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(None)
    }
    /// Optional current-state semantics. None is undeclared, not an inferred
    /// capability. Consumers use validated_parameter_semantics/state_parameters.
    /// A declaring provider must reject writes to read-only parameters in its
    /// patch methods; registries also enforce this before calling overrides.
    fn parameter_semantics_for_state(
        &self,
        _state: &NativeDeviceState,
        _parameter: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        Ok(None)
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError>;
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError>;
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError>;
    /// Whether a parameter is currently editable for this validated device state.
    /// This is an editor affordance only: patch validation remains authoritative,
    /// and inactive authored values may stay stored and round-trip unchanged.
    /// Definitions with no conditional controls inherit the always-enabled rule.
    /// Implementations must refuse malformed states and unknown parameters.
    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let migrated = self.migrate_state(state)?.with_host_metadata_from(state)?;
        let (descriptors, ascending) = validated_state_descriptors_ordered(self, &migrated)?;
        let index = find_descriptor_index(&descriptors, ascending, parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        let descriptor = descriptors[index];
        let value = self.read_parameter(&migrated, parameter)?;
        descriptor.validate(value)?;
        Ok(true)
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError>;

    /// Full validation precedes private patching. Devices with compound laws
    /// may override this to decode/encode once and adopt modes atomically.
    fn patch_parameters(
        &self,
        state: &NativeDeviceState,
        snapshot: &DeviceParameterSnapshot,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut candidate = self.migrate_state(state)?.with_host_metadata_from(state)?;
        validate_parameter_snapshot_for_write(self, &candidate, snapshot)?;
        for &(parameter, value) in snapshot.entries() {
            validate_parameter_write(self, &candidate, parameter, value)?;
            candidate = self
                .patch_parameter(&candidate, parameter, value)?
                .with_host_metadata_from(state)?;
        }
        Ok(candidate)
    }
}
