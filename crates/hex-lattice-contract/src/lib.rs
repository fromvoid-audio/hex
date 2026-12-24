//! # Purpose
//! Own neutral bounded native-device metadata, identifiers and authored state envelopes.
//! Also owns shared foreign-processing bindings and copied parameter data;
//! neither grants native custody.
//!
//! # Dependencies
//! Uses only the standard library; no DSP or other workspace dependency.
//!
//! # Does not own
//! Does not construct processors, resolve assets, schedule notes or perform storage migrations.
//! Opaque payloads and asset references require provider and host validation before processing.
mod automation_scale;
mod automation_target;
pub use automation_scale::AutomationScale;
mod descriptor_validation;
pub use descriptor_validation::validate_parameter_descriptors;
mod device_assets;
mod device_ports;
mod device_state;
pub use automation_target::DeviceAutomationTarget;
pub use device_ports::{
    DevicePortCapabilities, DevicePortDescriptor, DevicePortDirection, DevicePortId,
    DevicePortKind, MAX_DEVICE_PORT_CHANNELS, MAX_DEVICE_PORT_NAME_BYTES, MAX_DEVICE_PORTS,
    MIDI_CONTROLLED_STEREO_EFFECT_PORTS, MIDI_EFFECT_PORTS, PORT_MAIN_AUDIO_IN,
    PORT_MAIN_AUDIO_OUT, PORT_MIDI_IN, PORT_MIDI_OUT, PORT_SIDECHAIN_AUDIO_IN,
    SIDECHAIN_STEREO_EFFECT_PORTS, STEREO_AUDIO_EFFECT_PORTS, STEREO_INSTRUMENT_PORTS,
    validate_device_ports,
};
pub use device_state::{
    AuxiliaryInput, DeviceContractError, NativeDeviceMetadata, NativeDeviceState,
    validate_state_descriptors, validated_state_descriptors,
};
pub(crate) use device_state::{find_descriptor_index, validated_state_descriptors_ordered};
pub mod hardware_routing;
mod host_gain;
mod modulation_source_id;
pub mod modulator;
pub use hardware_routing::{
    EXTERNAL_AUDIO_EFFECT_TYPE_ID, EXTERNAL_INSTRUMENT_TYPE_ID, HardwareAudioPortRef,
    HardwareMidiPortRef, MAX_HARDWARE_CHANNEL_PAIR, MAX_HARDWARE_LATENCY_MS,
    MAX_HARDWARE_PORT_ID_BYTES, hardware_latency_frames, hardware_ports_alias,
    validate_hardware_port_id,
};
pub use host_gain::HostGain;
pub use modulation_source_id::{ModulationOutputId, ModulationSourceId};
mod foreign_binding;
mod foreign_parameter;
pub mod package_abi;
pub mod package_ui;
pub mod realtime_guard;
mod vst3_state_approval;
pub use device_assets::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, MAX_DEVICE_ASSET_REFERENCES,
};
pub use foreign_binding::ForeignProcessorBinding;
pub use foreign_parameter::{
    ForeignParameterPoint, MAX_FOREIGN_AUTOMATION_TARGETS, MAX_FOREIGN_PARAMETER_POINTS,
    MAX_FOREIGN_TIMING_CHANGES,
};
pub use realtime_guard::{
    RealtimeCallbackGuard, enter_realtime_callback, is_in_realtime_callback,
    realtime_drop_violations, record_realtime_drop_violation,
};
pub use vst3_state_approval::{Vst3StateAuthority, Vst3StateVerifier};
mod parameter_semantics;
#[cfg(test)]
mod snapshot_tests;
pub use parameter_semantics::*;
#[cfg(test)]
use std::sync::Arc;

/// Maximum opaque state for providers without a dedicated bound.
pub const MAX_NATIVE_DEVICE_STATE_BYTES: usize = 4_096;
/// A complete MIDI map can hold 128 bounded native leaves, plus names,
/// mappings, host gains and asset slot tables. Never used for a single leaf.
pub const MAX_DRUM_RACK_STATE_BYTES: usize = 128 * (MAX_NATIVE_DEVICE_STATE_BYTES + 512);
pub const DRUM_RACK_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rack.drum");
/// Maximum VST3 envelope in historical project formats and portable presets.
pub const MAX_VST3_DEVICE_STATE_BYTES: usize = 512 * 1024;
/// Maximum complete VST3 envelope retained by the current project model.
pub const MAX_STORED_VST3_DEVICE_STATE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum complete CLAP envelope retained by the current project model.
pub const MAX_STORED_CLAP_DEVICE_STATE_BYTES: usize = MAX_STORED_VST3_DEVICE_STATE_BYTES;
pub const VST3_DEVICE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.vst3");
pub const CLAP_DEVICE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.clap");
pub const MAX_DEVICE_TYPE_ID_BYTES: usize = 128;
/// Device-owned IDs exclude zero and the two host gain identifiers.
/// Devices deriving IDs from stable object identities must use checked
/// arithmetic and refuse exhaustion instead of wrapping/reusing an ID.
pub const MAX_PARAMETER_ID: u32 = u32::MAX - 2;
pub const MAX_NATIVE_DEVICE_TYPES: usize = 256;
pub const MAX_PARAMETERS_PER_DEVICE: usize = 640;
pub const MAX_PARAMETER_SNAPSHOT_ENTRIES: usize = 64;

/// Control-side atomic edits. Unused slots are canonical and cannot be supplied
/// by callers; the callback consumes prepared device laws, never this payload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceParameterSnapshot {
    entries: [(ParameterId, ParameterValue); MAX_PARAMETER_SNAPSHOT_ENTRIES],
    count: u8,
}

impl DeviceParameterSnapshot {
    pub fn new(entries: &[(ParameterId, ParameterValue)]) -> Result<Self, DeviceContractError> {
        if entries.is_empty() || entries.len() > MAX_PARAMETER_SNAPSHOT_ENTRIES {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut snapshot = Self {
            entries: [(ParameterId::from_static(1), ParameterValue::Float(0.0));
                MAX_PARAMETER_SNAPSHOT_ENTRIES],
            count: entries.len() as u8,
        };
        for (index, &(id, value)) in entries.iter().enumerate() {
            id.validate()?;
            if entries[..index].iter().any(|entry| entry.0 == id)
                || matches!(value, ParameterValue::Float(value) if !value.is_finite())
            {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            snapshot.entries[index] = (id, value);
        }
        Ok(snapshot)
    }

    pub fn entries(&self) -> &[(ParameterId, ParameterValue)] {
        &self.entries[..usize::from(self.count)]
    }

    pub fn same_parameters(&self, other: &Self) -> bool {
        self.count == other.count
            && self
                .entries()
                .iter()
                .zip(other.entries())
                .all(|(a, b)| a.0 == b.0)
    }

    pub fn validate(&self, descriptors: &[ParameterDescriptor]) -> Result<(), DeviceContractError> {
        for &(id, value) in self.entries() {
            descriptors
                .iter()
                .find(|descriptor| descriptor.id == id)
                .ok_or(DeviceContractError::UnknownParameter)?
                .validate(value)?;
        }
        Ok(())
    }
}
/// Minimum sample rate (Hz) supported across native Hex devices and the C package ABI.
pub const MIN_DEVICE_SAMPLE_RATE: u32 = 8_000;
/// Maximum sample rate (Hz) supported by built-in DSP algorithms (whose fixed delay
/// rings and filter tables are bounded to 192 kHz).
pub const MAX_DEVICE_SAMPLE_RATE: u32 = 192_000;
/// Maximum sample rate (Hz) permitted across the external C package ABI wire contract.
pub const MAX_PACKAGE_ABI_SAMPLE_RATE: u32 = 384_000;

/// Returns whether `sample_rate` is within the built-in device range
/// (`MIN_DEVICE_SAMPLE_RATE..=MAX_DEVICE_SAMPLE_RATE`).
#[inline]
pub const fn is_supported_device_sample_rate(sample_rate: u32) -> bool {
    sample_rate >= MIN_DEVICE_SAMPLE_RATE && sample_rate <= MAX_DEVICE_SAMPLE_RATE
}

/// Returns whether `sample_rate` is within the C package ABI wire range
/// (`MIN_DEVICE_SAMPLE_RATE..=MAX_PACKAGE_ABI_SAMPLE_RATE`).
#[inline]
pub const fn is_supported_package_abi_sample_rate(sample_rate: u32) -> bool {
    sample_rate >= MIN_DEVICE_SAMPLE_RATE && sample_rate <= MAX_PACKAGE_ABI_SAMPLE_RATE
}

/// Maximum UTF-8 bytes in a parameter label, unit or choice label.
pub const MAX_PARAMETER_LABEL_BYTES: usize = 128;
/// Maximum alternatives exposed by one native parameter selector.
pub const MAX_PARAMETER_CHOICES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceTypeId {
    bytes: [u8; MAX_DEVICE_TYPE_ID_BYTES],
    length: u8,
    valid: bool,
}
impl DeviceTypeId {
    pub fn new(value: &str) -> Result<Self, DeviceContractError> {
        if !Self::is_valid(value) {
            return Err(DeviceContractError::InvalidId);
        }
        let mut bytes = [0; MAX_DEVICE_TYPE_ID_BYTES];
        bytes[..value.len()].copy_from_slice(value.as_bytes());
        Ok(Self {
            bytes,
            length: value.len() as u8,
            valid: true,
        })
    }
    /// Static built-in identifier; validates character and dot rules at compile
    /// time via [`Self::is_valid`]. Invalid inputs produce an invalid ID whose
    /// [`Self::as_str`] and [`Self::validate`] return [`DeviceContractError::InvalidId`].
    pub const fn from_static(value: &str) -> Self {
        let source = value.as_bytes();
        let valid = Self::is_valid(value);
        let mut bytes = [0; MAX_DEVICE_TYPE_ID_BYTES];
        let mut index = 0;
        while valid && index < source.len() {
            bytes[index] = source[index];
            index += 1;
        }
        Self {
            bytes,
            length: if valid { source.len() as u8 } else { 0 },
            valid,
        }
    }
    pub fn as_str(&self) -> Result<&str, DeviceContractError> {
        if !self.valid {
            return Err(DeviceContractError::InvalidId);
        }
        std::str::from_utf8(&self.bytes[..usize::from(self.length)])
            .map_err(|_| DeviceContractError::InvalidId)
    }
    pub fn validate(self) -> Result<(), DeviceContractError> {
        Self::is_valid(self.as_str()?)
            .then_some(())
            .ok_or(DeviceContractError::InvalidId)
    }
    const fn is_valid(value: &str) -> bool {
        let bytes = value.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_DEVICE_TYPE_ID_BYTES {
            return false;
        }
        if bytes[0] == b'.' || bytes[bytes.len() - 1] == b'.' {
            return false;
        }
        let mut has_dot = false;
        let mut prev_dot = false;
        let mut i = 0;
        while i < bytes.len() {
            let byte = bytes[i];
            let allowed = byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'_' | b'-');
            if !allowed {
                return false;
            }
            if byte == b'.' {
                if prev_dot {
                    return false;
                }
                has_dot = true;
                prev_dot = true;
            } else {
                prev_dot = false;
            }
            i += 1;
        }
        has_dot
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParameterId(u32);
impl ParameterId {
    pub const fn new(value: u32) -> Result<Self, DeviceContractError> {
        if value == 0 || value > MAX_PARAMETER_ID {
            Err(DeviceContractError::InvalidId)
        } else {
            Ok(Self(value))
        }
    }
    /// Const constructor for statically declared built-in parameter identifiers.
    pub const fn from_static(value: u32) -> Self {
        Self(value)
    }
    pub const fn value(self) -> u32 {
        self.0
    }
    pub const fn validate(self) -> Result<(), DeviceContractError> {
        if self.0 == 0 || self.0 > MAX_PARAMETER_ID {
            Err(DeviceContractError::InvalidId)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParameterValue {
    Float(f32),
    Bool(bool),
    Choice(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParameterKind {
    Float {
        min: f32,
        max: f32,
        /// Unit of the canonical value and range, before any presentation mapping.
        unit: Option<&'static str>,
    },
    Bool,
    Choice {
        labels: &'static [&'static str],
    },
}

/// How a parameter's canonical value is presented to generic controls.
/// A bent automation segment follows that same control travel via [`AutomationScale`].
/// Straight ramps retain their normalized interpolation. The canonical
/// parameter domain and unit are always declared by [`ParameterKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParameterPresentation {
    /// Display and edit the canonical value directly.
    #[default]
    Linear,
    /// Canonical positive values are edited and presented on a logarithmic scale.
    Logarithmic,
    /// Canonical values are linear amplitudes presented and entered in dB.
    LinearAmplitudeDecibels,
}

/// Display label for a [`ParameterDescriptor`].
///
/// Built-in devices construct zero-cost static labels via [`ParameterLabel::from_static`],
/// while dynamically loaded external device packages store validated UTF-8 labels inline
/// up to [`MAX_PARAMETER_LABEL_BYTES`] without heap allocation so [`ParameterDescriptor`]
/// remains `Copy` and realtime-safe.
#[derive(Clone, Copy)]
pub struct ParameterLabel(ParameterLabelInner);

#[derive(Clone, Copy)]
enum ParameterLabelInner {
    Static(&'static str),
    Inline {
        bytes: [u8; MAX_PARAMETER_LABEL_BYTES],
        len: u8,
    },
}

impl ParameterLabel {
    /// Construct a static compile-time label.
    #[inline]
    pub const fn from_static(label: &'static str) -> Self {
        Self(ParameterLabelInner::Static(label))
    }

    /// Construct a validated inline dynamic label (up to [`MAX_PARAMETER_LABEL_BYTES`]).
    pub fn from_dynamic(label: &str) -> Result<Self, DeviceContractError> {
        if !valid_parameter_text(label) {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let mut bytes = [0u8; MAX_PARAMETER_LABEL_BYTES];
        bytes[..label.len()].copy_from_slice(label.as_bytes());
        Ok(Self(ParameterLabelInner::Inline {
            bytes,
            len: label.len() as u8,
        }))
    }

    /// Borrow the label text as a string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            ParameterLabelInner::Static(s) => s,
            ParameterLabelInner::Inline { bytes, len } => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).unwrap_or("")
            }
        }
    }
}

impl std::ops::Deref for ParameterLabel {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for ParameterLabel {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<&'static str> for ParameterLabel {
    #[inline]
    fn from(value: &'static str) -> Self {
        Self::from_static(value)
    }
}

impl PartialEq for ParameterLabel {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for ParameterLabel {}

impl PartialEq<str> for ParameterLabel {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for ParameterLabel {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<ParameterLabel> for &str {
    #[inline]
    fn eq(&self, other: &ParameterLabel) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<String> for ParameterLabel {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<ParameterLabel> for String {
    #[inline]
    fn eq(&self, other: &ParameterLabel) -> bool {
        self.as_str() == other.as_str()
    }
}

impl std::hash::Hash for ParameterLabel {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl std::fmt::Display for ParameterLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::fmt::Debug for ParameterLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParameterDescriptor {
    pub id: ParameterId,
    pub label: ParameterLabel,
    pub kind: ParameterKind,
    pub default: ParameterValue,
    pub presentation: ParameterPresentation,
}
impl ParameterDescriptor {
    pub fn validate_descriptor(self) -> Result<(), DeviceContractError> {
        self.id.validate()?;
        if !valid_parameter_text(self.label.as_str()) {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        if self.presentation == ParameterPresentation::LinearAmplitudeDecibels
            && !matches!(self.kind, ParameterKind::Float { min, max, .. } if min >= 0.0 && max > min)
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        if self.presentation == ParameterPresentation::Logarithmic
            && !matches!(self.kind, ParameterKind::Float { min, max, .. } if min > 0.0 && max > min)
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        match self.kind {
            ParameterKind::Float { min, max, unit }
                if !min.is_finite()
                    || !max.is_finite()
                    || min > max
                    || unit.is_some_and(|value| !valid_parameter_text(value)) =>
            {
                Err(DeviceContractError::InvalidDescriptor)
            }
            ParameterKind::Choice { labels }
                if labels.is_empty()
                    || labels.len() > MAX_PARAMETER_CHOICES
                    || labels.iter().any(|label| !valid_parameter_text(label)) =>
            {
                Err(DeviceContractError::InvalidDescriptor)
            }
            _ => self.validate(self.default),
        }
    }
    pub fn validate(self, value: ParameterValue) -> Result<(), DeviceContractError> {
        let valid = match (self.kind, value, self.default) {
            (ParameterKind::Float { min, max, .. }, ParameterValue::Float(v), _) => {
                v.is_finite() && v >= min && v <= max
            }
            (ParameterKind::Bool, ParameterValue::Bool(_), _) => true,
            (ParameterKind::Choice { labels }, ParameterValue::Choice(v), _) => {
                !labels.is_empty() && (v as usize) < labels.len()
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(DeviceContractError::InvalidParameterValue)
        }
    }
}

// Metadata visible text and selector work must still
// satisfy the shared display contract before either registry admits a device.
fn valid_parameter_text(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_PARAMETER_LABEL_BYTES {
        return false;
    }
    for &byte in value.as_bytes() {
        if byte >= 0x80 {
            return !value
                .chars()
                .any(|character| character.is_uppercase() || character.is_control());
        }
        if byte.is_ascii_uppercase() || byte.is_ascii_control() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const AVAILABILITY_TYPE: DeviceTypeId = DeviceTypeId::from_static("test.availability");
    const AVAILABILITY_PARAMETER: ParameterId = ParameterId::from_static(1);
    const AVAILABILITY_DESCRIPTORS: &[ParameterDescriptor] = &[ParameterDescriptor {
        id: AVAILABILITY_PARAMETER,
        label: crate::ParameterLabel::from_static("level"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(0.5),
        presentation: ParameterPresentation::Linear,
    }];
    const MODE_TYPE: DeviceTypeId = DeviceTypeId::from_static("test.mode");
    const MODE_PARAMETER: ParameterId = ParameterId::from_static(1);
    const CONDITIONAL_PARAMETER: ParameterId = ParameterId::from_static(2);
    const MODE_DESCRIPTORS: &[ParameterDescriptor] = &[
        ParameterDescriptor {
            id: MODE_PARAMETER,
            label: crate::ParameterLabel::from_static("mode"),
            kind: ParameterKind::Choice {
                labels: &["off", "on"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: CONDITIONAL_PARAMETER,
            label: crate::ParameterLabel::from_static("amount"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
    ];

    struct AlwaysEnabledDefinition;
    struct ModeConditionalDefinition;

    impl NativeDeviceMetadata for AlwaysEnabledDefinition {
        fn type_id(&self) -> DeviceTypeId {
            AVAILABILITY_TYPE
        }

        fn state_version(&self) -> u32 {
            1
        }

        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            AVAILABILITY_DESCRIPTORS
        }

        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(AVAILABILITY_TYPE, 1, vec![])
        }

        fn migrate_state(
            &self,
            state: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            if state.type_id() != AVAILABILITY_TYPE {
                return Err(DeviceContractError::WrongDeviceType);
            }
            if state.state_version() != 1 {
                return Err(DeviceContractError::UnsupportedStateVersion);
            }
            if !state.payload().is_empty() {
                return Err(DeviceContractError::MalformedState);
            }
            Ok(state.clone())
        }

        fn read_parameter(
            &self,
            _: &NativeDeviceState,
            parameter: ParameterId,
        ) -> Result<ParameterValue, DeviceContractError> {
            if parameter == AVAILABILITY_PARAMETER {
                Ok(ParameterValue::Float(0.5))
            } else {
                Err(DeviceContractError::UnknownParameter)
            }
        }

        fn patch_parameter(
            &self,
            state: &NativeDeviceState,
            parameter: ParameterId,
            value: ParameterValue,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            let descriptor = AVAILABILITY_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.id == parameter)
                .ok_or(DeviceContractError::UnknownParameter)?;
            descriptor.validate(value)?;
            self.migrate_state(state)
        }
    }

    impl NativeDeviceMetadata for ModeConditionalDefinition {
        fn type_id(&self) -> DeviceTypeId {
            MODE_TYPE
        }

        fn state_version(&self) -> u32 {
            1
        }

        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            MODE_DESCRIPTORS
        }

        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(MODE_TYPE, 1, vec![0])
        }

        fn migrate_state(
            &self,
            state: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            if state.type_id() != MODE_TYPE {
                return Err(DeviceContractError::WrongDeviceType);
            }
            if state.state_version() != 1 {
                return Err(DeviceContractError::UnsupportedStateVersion);
            }
            if state.payload().len() != 1 || state.payload()[0] > 1 {
                return Err(DeviceContractError::MalformedState);
            }
            Ok(state.clone())
        }

        fn read_parameter(
            &self,
            state: &NativeDeviceState,
            parameter: ParameterId,
        ) -> Result<ParameterValue, DeviceContractError> {
            self.migrate_state(state)?;
            match parameter {
                MODE_PARAMETER => Ok(ParameterValue::Choice(u32::from(state.payload()[0]))),
                CONDITIONAL_PARAMETER => Ok(ParameterValue::Float(0.5)),
                _ => Err(DeviceContractError::UnknownParameter),
            }
        }

        fn parameter_enabled(
            &self,
            state: &NativeDeviceState,
            parameter: ParameterId,
        ) -> Result<bool, DeviceContractError> {
            let migrated = self.migrate_state(state)?;
            let descriptor = MODE_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.id == parameter)
                .ok_or(DeviceContractError::UnknownParameter)?;
            descriptor.validate(self.read_parameter(&migrated, parameter)?)?;
            Ok(parameter != CONDITIONAL_PARAMETER || migrated.payload()[0] == 1)
        }

        fn patch_parameter(
            &self,
            state: &NativeDeviceState,
            parameter: ParameterId,
            value: ParameterValue,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            let descriptor = MODE_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.id == parameter)
                .ok_or(DeviceContractError::UnknownParameter)?;
            descriptor.validate(value)?;
            self.migrate_state(state)
        }
    }

    #[test]
    fn state_metadata_quote_retains_shared_odd_payload_and_reference_backing() {
        let state = NativeDeviceState::new(AVAILABILITY_TYPE, 1, vec![7; 3]).unwrap();
        let clone = state.clone();
        assert_eq!(
            state.retained_control_metadata_bytes(),
            clone.retained_control_metadata_bytes()
        );
        let alignment = std::mem::align_of::<usize>();
        let minimum = (3 + 2 * std::mem::size_of::<usize>()).next_multiple_of(alignment);
        assert!(state.retained_control_metadata_bytes().unwrap() >= minimum);
        let bound = state
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(2).unwrap(),
            }])
            .unwrap();
        assert!(
            bound.retained_control_metadata_bytes().unwrap()
                >= clone.retained_control_metadata_bytes().unwrap()
                    + std::mem::size_of::<DeviceAssetReference>()
                    + 2 * std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn metadata_defaults_valid_parameters_to_enabled_and_validates_state() {
        let definition = AlwaysEnabledDefinition;
        let state = definition.default_state().unwrap();
        assert!(
            definition
                .parameter_enabled(&state, AVAILABILITY_PARAMETER)
                .unwrap()
        );
        assert_eq!(
            definition.parameter_enabled(&state, ParameterId::from_static(2)),
            Err(DeviceContractError::UnknownParameter)
        );
        let malformed = NativeDeviceState::new(AVAILABILITY_TYPE, 1, vec![0]).unwrap();
        assert_eq!(
            definition.parameter_enabled(&malformed, AVAILABILITY_PARAMETER),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn independent_metadata_can_disable_a_parameter_from_its_current_state() {
        let definition = ModeConditionalDefinition;
        let off = definition.default_state().unwrap();
        let on = NativeDeviceState::new(MODE_TYPE, 1, vec![1]).unwrap();
        assert!(
            !definition
                .parameter_enabled(&off, CONDITIONAL_PARAMETER)
                .unwrap()
        );
        assert!(
            definition
                .parameter_enabled(&on, CONDITIONAL_PARAMETER)
                .unwrap()
        );
        assert!(definition.parameter_enabled(&off, MODE_PARAMETER).unwrap());
    }

    #[test]
    fn parameter_ids_preserve_the_full_device_domain_and_refuse_host_ids() {
        for value in [1, 65_535, 65_536, MAX_PARAMETER_ID] {
            assert_eq!(ParameterId::new(value).unwrap().value(), value);
            assert!(ParameterId::from_static(value).validate().is_ok());
        }
        for value in [0, u32::MAX - 1, u32::MAX] {
            assert!(ParameterId::new(value).is_err());
            assert!(ParameterId::from_static(value).validate().is_err());
        }
    }

    #[test]
    fn namespaced_ids_state_versions_and_payloads_are_bounded() {
        assert!(DeviceTypeId::new("hex.utility").is_ok());
        for bad in [
            "",
            "utility",
            ".vendor.device",
            "vendor.device.",
            "vendor..device",
            "Vendor.device",
            "vendor.device/other",
        ] {
            assert!(
                DeviceTypeId::new(bad).is_err(),
                "accepted invalid id {bad:?}"
            );
        }
        assert!(DeviceTypeId::from_static("Bad.ID").validate().is_err());
        let id = DeviceTypeId::new("hex.utility").unwrap();
        assert!(NativeDeviceState::new(id, 0, vec![]).is_err());
        assert!(NativeDeviceState::new(id, 1, vec![0; MAX_NATIVE_DEVICE_STATE_BYTES + 1]).is_err());
        let state = NativeDeviceState::new(id, 1, vec![1, 2]).unwrap();
        let clone = state.clone();
        assert!(Arc::ptr_eq(&state.payload, &clone.payload));
    }

    #[test]
    fn callback_compares_large_vst3_state_only_when_it_shares_payload() {
        let make_state =
            |len| NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![42; len]).unwrap();
        let large = make_state(150_545);
        let independent = make_state(150_545);
        assert!(large.processing_eq(&independent));
        assert!(large.processing_eq_on_callback(&large.clone()));
        assert!(!large.processing_eq_on_callback(&independent));
        assert!(make_state(64).processing_eq_on_callback(&make_state(64)));
    }

    #[test]
    fn vst3_envelopes_have_a_separate_bounded_size() {
        let max = MAX_STORED_VST3_DEVICE_STATE_BYTES;
        let state = NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![255; max]).unwrap();
        assert_eq!(state.payload().len(), max);
        assert_eq!(
            NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![0; max + 1]),
            Err(DeviceContractError::StateTooLarge),
        );
    }

    #[test]
    fn descriptor_text_and_choices_are_bounded_lowercase_display_metadata() {
        let descriptor = ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: ParameterLabel::from_static("level"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        };
        let limit_text: &'static str =
            Box::leak("é".repeat(MAX_PARAMETER_LABEL_BYTES / 2).into_boxed_str());
        let oversized: &'static str =
            Box::leak("x".repeat(MAX_PARAMETER_LABEL_BYTES + 1).into_boxed_str());
        for text in ["", "Öutput", "line\nbreak", "null\0label", oversized] {
            assert_eq!(
                ParameterDescriptor {
                    label: ParameterLabel::from_static(text),
                    ..descriptor
                }
                .validate_descriptor(),
                Err(DeviceContractError::InvalidDescriptor),
                "label {text:?}"
            );
            assert_eq!(
                ParameterLabel::from_dynamic(text),
                Err(DeviceContractError::InvalidDescriptor),
                "dynamic label {text:?}"
            );
            assert_eq!(
                ParameterDescriptor {
                    kind: ParameterKind::Float {
                        min: 0.0,
                        max: 1.0,
                        unit: Some(text)
                    },
                    ..descriptor
                }
                .validate_descriptor(),
                Err(DeviceContractError::InvalidDescriptor),
                "unit {text:?}"
            );
            assert_eq!(
                ParameterDescriptor {
                    kind: ParameterKind::Choice {
                        labels: Box::leak(vec![text].into_boxed_slice())
                    },
                    default: ParameterValue::Choice(0),
                    ..descriptor
                }
                .validate_descriptor(),
                Err(DeviceContractError::InvalidDescriptor),
                "choice {text:?}"
            );
        }
        assert!(
            ParameterDescriptor {
                label: ParameterLabel::from_static(limit_text),
                kind: ParameterKind::Float {
                    min: 0.0,
                    max: 1.0,
                    unit: Some(limit_text)
                },
                ..descriptor
            }
            .validate_descriptor()
            .is_ok()
        );
        let dynamic_limit = ParameterLabel::from_dynamic(limit_text).unwrap();
        assert_eq!(dynamic_limit, limit_text);
        assert_eq!(dynamic_limit, ParameterLabel::from_static(limit_text));
        assert!(
            ParameterDescriptor {
                label: dynamic_limit,
                ..descriptor
            }
            .validate_descriptor()
            .is_ok()
        );
        let choices: &'static [&'static str] =
            Box::leak(vec![limit_text; MAX_PARAMETER_CHOICES].into_boxed_slice());
        assert!(
            ParameterDescriptor {
                kind: ParameterKind::Choice { labels: choices },
                default: ParameterValue::Choice((MAX_PARAMETER_CHOICES - 1) as u32),
                ..descriptor
            }
            .validate_descriptor()
            .is_ok()
        );
        let excessive: &'static [&'static str] =
            Box::leak(vec!["choice"; MAX_PARAMETER_CHOICES + 1].into_boxed_slice());
        assert_eq!(
            ParameterDescriptor {
                kind: ParameterKind::Choice { labels: excessive },
                default: ParameterValue::Choice(0),
                ..descriptor
            }
            .validate_descriptor(),
            Err(DeviceContractError::InvalidDescriptor)
        );
    }

    #[test]
    fn descriptors_reject_bad_ranges_defaults_choices_and_case() {
        let id = ParameterId::new(1).unwrap();
        let good = ParameterDescriptor {
            id,
            label: ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: Some("linear"),
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Linear,
        };
        assert!(good.validate_descriptor().is_ok());
        assert!(
            ParameterDescriptor {
                kind: ParameterKind::Float {
                    min: f32::NAN,
                    max: 1.0,
                    unit: None
                },
                ..good
            }
            .validate_descriptor()
            .is_err()
        );

        assert!(
            ParameterDescriptor {
                presentation: ParameterPresentation::LinearAmplitudeDecibels,
                ..good
            }
            .validate_descriptor()
            .is_ok()
        );
        assert!(
            ParameterDescriptor {
                kind: ParameterKind::Float {
                    min: -0.1,
                    max: 2.0,
                    unit: Some("db"),
                },
                presentation: ParameterPresentation::LinearAmplitudeDecibels,
                ..good
            }
            .validate_descriptor()
            .is_err()
        );
        assert!(
            ParameterDescriptor {
                kind: ParameterKind::Bool,
                presentation: ParameterPresentation::LinearAmplitudeDecibels,
                ..good
            }
            .validate_descriptor()
            .is_err()
        );
        assert!(
            ParameterDescriptor {
                default: ParameterValue::Float(3.0),
                ..good
            }
            .validate_descriptor()
            .is_err()
        );
        assert!(
            ParameterDescriptor {
                label: ParameterLabel::from_static("Gain"),
                ..good
            }
            .validate_descriptor()
            .is_err()
        );
        assert!(
            ParameterDescriptor {
                kind: ParameterKind::Choice {
                    labels: &["a", "b"]
                },
                default: ParameterValue::Choice(2),
                ..good
            }
            .validate_descriptor()
            .is_err()
        );
    }

    #[test]
    fn parameter_text_fast_path_matches_unicode_rules() {
        assert!(valid_parameter_text("gain"));
        assert!(valid_parameter_text("osc 1 fine (st)"));
        assert!(valid_parameter_text("café µs"));
        assert!(!valid_parameter_text(""));
        assert!(!valid_parameter_text("Gain"));
        assert!(!valid_parameter_text("gain\n"));
        assert!(!valid_parameter_text("gain\x7f"));
        assert!(!valid_parameter_text("cafÉ"));
        assert!(!valid_parameter_text("café\u{0085}"));
    }

    #[test]
    fn sample_rate_contract_bounds_are_consistent() {
        assert!(!is_supported_device_sample_rate(MIN_DEVICE_SAMPLE_RATE - 1));
        assert!(is_supported_device_sample_rate(MIN_DEVICE_SAMPLE_RATE));
        assert!(is_supported_device_sample_rate(MAX_DEVICE_SAMPLE_RATE));
        assert!(!is_supported_device_sample_rate(MAX_DEVICE_SAMPLE_RATE + 1));
        assert!(!is_supported_package_abi_sample_rate(
            MIN_DEVICE_SAMPLE_RATE - 1
        ));
        assert!(is_supported_package_abi_sample_rate(MIN_DEVICE_SAMPLE_RATE));
        assert!(is_supported_package_abi_sample_rate(MAX_DEVICE_SAMPLE_RATE));
        assert!(is_supported_package_abi_sample_rate(
            MAX_PACKAGE_ABI_SAMPLE_RATE
        ));
        assert!(!is_supported_package_abi_sample_rate(
            MAX_PACKAGE_ABI_SAMPLE_RATE + 1
        ));
    }
}
