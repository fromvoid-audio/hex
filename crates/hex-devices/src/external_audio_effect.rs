//! Built-in External Audio Effect (`hex.external_audio_effect`) for routing audio
//! to and from external hardware processors with declared latency compensation
//! and feedback-loop protection.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: little-endian binary payload containing:
//!   - `send.port_id` (`u16` length + UTF-8 bytes, `<= 128` bytes; empty = unassigned)
//!   - `send.channel_pair` (`u8`, `0..=31`)
//!   - `return_port.port_id` (`u16` length + UTF-8 bytes, `<= 128` bytes; empty = unassigned)
//!   - `return_port.channel_pair` (`u8`, `0..=31`)
//!   - `send_gain_db` (`f32`, `-60.0..=12.0`)
//!   - `return_gain_db` (`f32`, `-60.0..=12.0`)
//!   - `dry_wet` (`f32`, `0.0..=1.0`)
//!   - `hardware_latency_ms` (`f32`, `0.0..=1000.0`)
//!   - `flags` (`u8`: bit 0 = `latency_compensation_enabled`, bit 1 = `feedback_guard_enabled`,
//!     bits 2..=7 reserved and must be zero)
//! - Unknown versions (`0` or `> 1`), truncated/trailing bytes, invalid UTF-8/control
//!   characters, out-of-range fields, or non-zero reserved flag bits are rejected
//!   explicitly without mutating or discarding project data. Saved unavailable port
//!   identifiers round-trip faithfully.

use hex_dsp::{Decibels, OnePoleSmoother};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, HardwareAudioPortRef, MAX_DEVICE_SAMPLE_RATE,
    MAX_HARDWARE_LATENCY_MS, MAX_HARDWARE_PORT_ID_BYTES, MIN_DEVICE_SAMPLE_RATE,
    NativeDeviceMetadata, NativeDeviceState, ParameterAccess, ParameterAutomation,
    ParameterChangeImpact, ParameterDescriptor, ParameterId, ParameterKind, ParameterLabel,
    ParameterModulation, ParameterNormalization, ParameterPresentation, ParameterSemantics,
    ParameterSmoothing, ParameterStepping, ParameterValue, hardware_latency_frames,
    hardware_ports_alias,
};
use std::any::Any;

pub use hex_lattice_contract::EXTERNAL_AUDIO_EFFECT_TYPE_ID;
pub const EXTERNAL_AUDIO_EFFECT_STATE_VERSION: u32 = 1;

const MIN_GAIN_DB: f32 = -60.0;
const MAX_GAIN_DB: f32 = 12.0;
const SMOOTHING_MS: f64 = 5.0;
const FLAG_LATENCY_COMPENSATION: u8 = 1 << 0;
const FLAG_FEEDBACK_GUARD: u8 = 1 << 1;
const ALLOWED_FLAGS_MASK: u8 = FLAG_LATENCY_COMPENSATION | FLAG_FEEDBACK_GUARD;
const AUTOMATED_PARAM_COUNT: usize = 3;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const SEND_GAIN_DB: ParameterId = ParameterId::from_static(1);
    pub const RETURN_GAIN_DB: ParameterId = ParameterId::from_static(2);
    pub const DRY_WET: ParameterId = ParameterId::from_static(3);
    pub const HARDWARE_LATENCY_MS: ParameterId = ParameterId::from_static(4);
    pub const LATENCY_COMPENSATION_ENABLED: ParameterId = ParameterId::from_static(5);
    pub const FEEDBACK_GUARD_ENABLED: ParameterId = ParameterId::from_static(6);
}

/// Authored control-side state for External Audio Effect.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalAudioEffectState {
    pub send: HardwareAudioPortRef,
    pub return_port: HardwareAudioPortRef,
    pub send_gain_db: f32,
    pub return_gain_db: f32,
    pub dry_wet: f32,
    pub hardware_latency_ms: f32,
    pub latency_compensation_enabled: bool,
    pub feedback_guard_enabled: bool,
}

impl Default for ExternalAudioEffectState {
    fn default() -> Self {
        Self {
            send: HardwareAudioPortRef::unassigned(),
            return_port: HardwareAudioPortRef::unassigned(),
            send_gain_db: 0.0,
            return_gain_db: 0.0,
            dry_wet: 1.0,
            hardware_latency_ms: 0.0,
            latency_compensation_enabled: true,
            feedback_guard_enabled: true,
        }
    }
}

impl ExternalAudioEffectState {
    /// Validate all hardware port references and numeric parameter ranges.
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        self.send.validate()?;
        self.return_port.validate()?;
        if !self.send_gain_db.is_finite()
            || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&self.send_gain_db)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if !self.return_gain_db.is_finite()
            || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&self.return_gain_db)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if !self.dry_wet.is_finite() || !(0.0..=1.0).contains(&self.dry_wet) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if !self.hardware_latency_ms.is_finite()
            || !(0.0..=MAX_HARDWARE_LATENCY_MS).contains(&self.hardware_latency_ms)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    /// True when send and return point to the same assigned hardware port and stereo pair.
    pub fn ports_alias(&self) -> bool {
        hardware_ports_alias(&self.send, &self.return_port)
    }

    /// Declared round-trip hardware latency in frames at `sample_rate`.
    ///
    /// Returns `0` when latency compensation is disabled or when send/return ports alias.
    pub fn declared_latency_frames(&self, sample_rate: u32) -> Result<u32, DeviceContractError> {
        self.validate()?;
        let frames = hardware_latency_frames(self.hardware_latency_ms, sample_rate)?;
        if self.latency_compensation_enabled && !self.ports_alias() {
            Ok(frames)
        } else {
            Ok(0)
        }
    }

    /// Encode this validated state into a version 1 [`NativeDeviceState`].
    pub fn encode_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode_state(self)
    }

    /// Decode and strictly validate a version 1 [`NativeDeviceState`].
    pub fn decode_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        decode_state(state)
    }
}

/// Encode a validated [`ExternalAudioEffectState`] into a v1 [`NativeDeviceState`].
pub fn encode_state(
    settings: &ExternalAudioEffectState,
) -> Result<NativeDeviceState, DeviceContractError> {
    settings.validate()?;
    let send_bytes = settings.send.port_id.as_bytes();
    let return_bytes = settings.return_port.port_id.as_bytes();
    let send_len =
        u16::try_from(send_bytes.len()).map_err(|_| DeviceContractError::InvalidParameterValue)?;
    let return_len = u16::try_from(return_bytes.len())
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;

    let capacity = 2 + send_bytes.len() + 1 + 2 + return_bytes.len() + 1 + 16 + 1;
    let mut payload = Vec::with_capacity(capacity);
    payload.extend_from_slice(&send_len.to_le_bytes());
    payload.extend_from_slice(send_bytes);
    payload.push(settings.send.channel_pair);
    payload.extend_from_slice(&return_len.to_le_bytes());
    payload.extend_from_slice(return_bytes);
    payload.push(settings.return_port.channel_pair);
    payload.extend_from_slice(&settings.send_gain_db.to_bits().to_le_bytes());
    payload.extend_from_slice(&settings.return_gain_db.to_bits().to_le_bytes());
    payload.extend_from_slice(&settings.dry_wet.to_bits().to_le_bytes());
    payload.extend_from_slice(&settings.hardware_latency_ms.to_bits().to_le_bytes());
    let mut flags = 0u8;
    if settings.latency_compensation_enabled {
        flags |= FLAG_LATENCY_COMPENSATION;
    }
    if settings.feedback_guard_enabled {
        flags |= FLAG_FEEDBACK_GUARD;
    }
    payload.push(flags);

    NativeDeviceState::new(
        EXTERNAL_AUDIO_EFFECT_TYPE_ID,
        EXTERNAL_AUDIO_EFFECT_STATE_VERSION,
        payload,
    )
}

/// Decode and validate a v1 [`NativeDeviceState`] for External Audio Effect.
pub fn decode_state(
    state: &NativeDeviceState,
) -> Result<ExternalAudioEffectState, DeviceContractError> {
    if state.type_id() != EXTERNAL_AUDIO_EFFECT_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != EXTERNAL_AUDIO_EFFECT_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let mut cursor = state.payload();
    let send = read_audio_port(&mut cursor)?;
    let return_port = read_audio_port(&mut cursor)?;
    let send_gain_db = read_f32(&mut cursor)?;
    let return_gain_db = read_f32(&mut cursor)?;
    let dry_wet = read_f32(&mut cursor)?;
    let hardware_latency_ms = read_f32(&mut cursor)?;
    let flags = read_u8(&mut cursor)?;
    if !cursor.is_empty() || (flags & !ALLOWED_FLAGS_MASK) != 0 {
        return Err(DeviceContractError::MalformedState);
    }
    let decoded = ExternalAudioEffectState {
        send,
        return_port,
        send_gain_db,
        return_gain_db,
        dry_wet,
        hardware_latency_ms,
        latency_compensation_enabled: (flags & FLAG_LATENCY_COMPENSATION) != 0,
        feedback_guard_enabled: (flags & FLAG_FEEDBACK_GUARD) != 0,
    };
    decoded
        .validate()
        .map_err(|_| DeviceContractError::MalformedState)?;
    Ok(decoded)
}

fn read_u8(cursor: &mut &[u8]) -> Result<u8, DeviceContractError> {
    let (&byte, rest) = cursor
        .split_first()
        .ok_or(DeviceContractError::MalformedState)?;
    *cursor = rest;
    Ok(byte)
}

fn read_u16(cursor: &mut &[u8]) -> Result<u16, DeviceContractError> {
    if cursor.len() < 2 {
        return Err(DeviceContractError::MalformedState);
    }
    let (head, rest) = cursor.split_at(2);
    *cursor = rest;
    Ok(u16::from_le_bytes([head[0], head[1]]))
}

fn read_f32(cursor: &mut &[u8]) -> Result<f32, DeviceContractError> {
    if cursor.len() < 4 {
        return Err(DeviceContractError::MalformedState);
    }
    let (head, rest) = cursor.split_at(4);
    *cursor = rest;
    Ok(f32::from_bits(u32::from_le_bytes([
        head[0], head[1], head[2], head[3],
    ])))
}

fn read_audio_port(cursor: &mut &[u8]) -> Result<HardwareAudioPortRef, DeviceContractError> {
    let len = usize::from(read_u16(cursor)?);
    if len > MAX_HARDWARE_PORT_ID_BYTES || cursor.len() < len {
        return Err(DeviceContractError::MalformedState);
    }
    let (bytes, rest) = cursor.split_at(len);
    *cursor = rest;
    let port_id = std::str::from_utf8(bytes)
        .map_err(|_| DeviceContractError::MalformedState)?
        .to_owned();
    let channel_pair = read_u8(cursor)?;
    HardwareAudioPortRef::new(port_id, channel_pair)
        .map_err(|_| DeviceContractError::MalformedState)
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const STRUCTURAL_FLOAT_SEMANTICS: ParameterSemantics = ParameterSemantics {
    access: ParameterAccess::ReadWrite,
    normalization: ParameterNormalization::Linear,
    stepping: ParameterStepping::Continuous,
    automation: ParameterAutomation::Unsupported,
    modulation: ParameterModulation::Unsupported,
    smoothing: ParameterSmoothing::None,
    change_impact: ParameterChangeImpact::Structural,
};

const STRUCTURAL_BOOL_SEMANTICS: ParameterSemantics = ParameterSemantics {
    access: ParameterAccess::ReadWrite,
    normalization: ParameterNormalization::Discrete,
    stepping: ParameterStepping::Boolean,
    automation: ParameterAutomation::Unsupported,
    modulation: ParameterModulation::Unsupported,
    smoothing: ParameterSmoothing::None,
    change_impact: ParameterChangeImpact::Structural,
};

const fn float_desc(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}

const fn bool_desc(id: ParameterId, label: &'static str, default: bool) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: ParameterLabel::from_static(label),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(default),
        presentation: ParameterPresentation::Linear,
    }
}

const DESCRIPTORS: &[ParameterDescriptor] = &[
    float_desc(
        parameter::SEND_GAIN_DB,
        "send gain",
        MIN_GAIN_DB,
        MAX_GAIN_DB,
        0.0,
        Some("db"),
    ),
    float_desc(
        parameter::RETURN_GAIN_DB,
        "return gain",
        MIN_GAIN_DB,
        MAX_GAIN_DB,
        0.0,
        Some("db"),
    ),
    float_desc(parameter::DRY_WET, "dry/wet", 0.0, 1.0, 1.0, None),
    float_desc(
        parameter::HARDWARE_LATENCY_MS,
        "hardware latency",
        0.0,
        MAX_HARDWARE_LATENCY_MS,
        0.0,
        Some("ms"),
    ),
    bool_desc(
        parameter::LATENCY_COMPENSATION_ENABLED,
        "latency compensation",
        true,
    ),
    bool_desc(parameter::FEEDBACK_GUARD_ENABLED, "feedback guard", true),
];

/// Compact `Copy` subset of parameters modulated/automated on the audio thread.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AudioControls {
    send_gain_db: f32,
    return_gain_db: f32,
    dry_wet: f32,
}

const AUDIO_BINDINGS: [crate::parameter_binding::Binding<AudioControls>; AUTOMATED_PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[0],
        SCALAR_SEMANTICS,
        |c| c.send_gain_db,
        |c, v| c.send_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[1],
        SCALAR_SEMANTICS,
        |c| c.return_gain_db,
        |c, v| c.return_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[2],
        SCALAR_SEMANTICS,
        |c| c.dry_wet,
        |c, v| c.dry_wet = v,
    ),
];

fn semantics_for_parameter(id: ParameterId) -> Result<ParameterSemantics, DeviceContractError> {
    match id {
        parameter::SEND_GAIN_DB | parameter::RETURN_GAIN_DB | parameter::DRY_WET => {
            Ok(SCALAR_SEMANTICS)
        }
        parameter::HARDWARE_LATENCY_MS => Ok(STRUCTURAL_FLOAT_SEMANTICS),
        parameter::LATENCY_COMPENSATION_ENABLED | parameter::FEEDBACK_GUARD_ENABLED => {
            Ok(STRUCTURAL_BOOL_SEMANTICS)
        }
        _ => Err(DeviceContractError::UnknownParameter),
    }
}

fn automation_supported(id: ParameterId) -> bool {
    matches!(
        id,
        parameter::SEND_GAIN_DB | parameter::RETURN_GAIN_DB | parameter::DRY_WET
    )
}

#[inline]
fn db_to_linear(db: f32) -> f64 {
    if !db.is_finite() || db <= MIN_GAIN_DB {
        return 0.0;
    }
    Decibels::new(f64::from(db.clamp(MIN_GAIN_DB, MAX_GAIN_DB)))
        .and_then(Decibels::linear_amplitude)
        .map_or(0.0, hex_dsp::LinearAmplitude::value)
}

#[inline]
fn sanitize_sample(sample: f32) -> f64 {
    if sample.is_finite() {
        f64::from(sample)
    } else {
        0.0
    }
}

pub struct ExternalAudioEffectDefinition;
pub static EXTERNAL_AUDIO_EFFECT_DEFINITION: ExternalAudioEffectDefinition =
    ExternalAudioEffectDefinition;

impl ExternalAudioEffectDefinition {
    /// Prepare a control-owned immutable factory for External Audio Effect.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedExternalAudioEffect, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_DEVICE_SAMPLE_RATE..=MAX_DEVICE_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let decoded = decode_state(state)?;
        let declared_latency_frames = decoded.declared_latency_frames(sample_rate)?;
        let mut admitted = [false; AUTOMATED_PARAM_COUNT];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&AUDIO_BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = AUDIO_BINDINGS
                .iter()
                .position(|b| b.descriptor.id == parameter)
            {
                admitted[index] = true;
            }
        }
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let make_smoother = |initial: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(initial, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let controls = AudioControls {
            send_gain_db: decoded.send_gain_db,
            return_gain_db: decoded.return_gain_db,
            dry_wet: decoded.dry_wet,
        };
        let send_gain_linear = db_to_linear(decoded.send_gain_db);
        let return_gain_linear = db_to_linear(decoded.return_gain_db);
        let ports_alias = decoded.ports_alias();
        let feedback_guarded = decoded.feedback_guard_enabled && ports_alias;
        let hardware_assigned = decoded.send.is_assigned() && decoded.return_port.is_assigned();
        Ok(PreparedExternalAudioEffect {
            controls,
            sample_rate,
            declared_latency_frames,
            admitted,
            feedback_guarded,
            hardware_assigned,
            send_gain: make_smoother(send_gain_linear)?,
            return_gain: make_smoother(return_gain_linear)?,
            dry_wet: make_smoother(f64::from(decoded.dry_wet))?,
        })
    }
}

impl NativeDeviceMetadata for ExternalAudioEffectDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EXTERNAL_AUDIO_EFFECT_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("external audio effect")
    }
    fn state_version(&self) -> u32 {
        EXTERNAL_AUDIO_EFFECT_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        decode_state(state)?;
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode_state(&ExternalAudioEffectState::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode_state(&decode_state(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let decoded = decode_state(state)?;
        match id {
            parameter::SEND_GAIN_DB => Ok(ParameterValue::Float(decoded.send_gain_db)),
            parameter::RETURN_GAIN_DB => Ok(ParameterValue::Float(decoded.return_gain_db)),
            parameter::DRY_WET => Ok(ParameterValue::Float(decoded.dry_wet)),
            parameter::HARDWARE_LATENCY_MS => {
                Ok(ParameterValue::Float(decoded.hardware_latency_ms))
            }
            parameter::LATENCY_COMPENSATION_ENABLED => {
                Ok(ParameterValue::Bool(decoded.latency_compensation_enabled))
            }
            parameter::FEEDBACK_GUARD_ENABLED => {
                Ok(ParameterValue::Bool(decoded.feedback_guard_enabled))
            }
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut decoded = decode_state(state)?;
        let descriptor = DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.id == id)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(value)?;
        match (id, value) {
            (parameter::SEND_GAIN_DB, ParameterValue::Float(v)) => decoded.send_gain_db = v,
            (parameter::RETURN_GAIN_DB, ParameterValue::Float(v)) => decoded.return_gain_db = v,
            (parameter::DRY_WET, ParameterValue::Float(v)) => decoded.dry_wet = v,
            (parameter::HARDWARE_LATENCY_MS, ParameterValue::Float(v)) => {
                decoded.hardware_latency_ms = v
            }
            (parameter::LATENCY_COMPENSATION_ENABLED, ParameterValue::Bool(v)) => {
                decoded.latency_compensation_enabled = v
            }
            (parameter::FEEDBACK_GUARD_ENABLED, ParameterValue::Bool(v)) => {
                decoded.feedback_guard_enabled = v
            }
            _ => return Err(DeviceContractError::InvalidParameterValue),
        }
        encode_state(&decoded)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        decode_state(state)?;
        Ok(Some(semantics_for_parameter(id)?))
    }
}

impl NativeDeviceDefinition for ExternalAudioEffectDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedExternalAudioEffect>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode_state(state)?;
        Ok(automation_supported(parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode_state(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode_state(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

/// Control-prepared immutable factory for External Audio Effect.
#[derive(Clone, Copy, Debug)]
pub struct PreparedExternalAudioEffect {
    controls: AudioControls,
    sample_rate: u32,
    declared_latency_frames: u32,
    admitted: [bool; AUTOMATED_PARAM_COUNT],
    feedback_guarded: bool,
    hardware_assigned: bool,
    send_gain: OnePoleSmoother,
    return_gain: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
}

impl PreparedExternalAudioEffect {
    /// Declared latency in frames (`0` when compensation is off or ports alias).
    pub const fn declared_latency_frames(&self) -> u32 {
        self.declared_latency_frames
    }

    /// Declared algorithmic tail in frames (always `0`).
    pub const fn declared_tail_frames(&self) -> u64 {
        0
    }

    /// True when feedback guard is engaged due to aliased send/return hardware ports.
    pub const fn feedback_guarded(&self) -> bool {
        self.feedback_guarded
    }

    /// Construct a standalone real-time runtime directly on the control side.
    pub fn create_external_runtime(&self) -> ExternalAudioEffectRuntime {
        ExternalAudioEffectRuntime::from_prepared(*self)
    }

    fn supports(&self, parameter: ParameterId) -> bool {
        AUDIO_BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedExternalAudioEffect {
    type Runtime = ExternalAudioEffectRuntime;

    fn create_inline_runtime(&self) -> Self::Runtime {
        ExternalAudioEffectRuntime::from_prepared(*self)
    }
}

impl PreparedNativeProcessor for PreparedExternalAudioEffect {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&AUDIO_BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&AUDIO_BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<ExternalAudioEffectRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(ExternalAudioEffectRuntime::from_prepared(*self))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.declared_latency_frames)
    }
}

/// Zero-allocation, `Copy` audio-thread runtime for External Audio Effect.
#[derive(Clone, Copy, Debug)]
pub struct ExternalAudioEffectRuntime {
    base: PreparedExternalAudioEffect,
    controls: crate::parameter_binding::Controls<AudioControls, AUTOMATED_PARAM_COUNT>,
    send_gain: OnePoleSmoother,
    return_gain: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
}

impl ExternalAudioEffectRuntime {
    fn from_prepared(base: PreparedExternalAudioEffect) -> Self {
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.controls, base.admitted),
            send_gain: base.send_gain,
            return_gain: base.return_gain,
            dry_wet: base.dry_wet,
        }
    }

    fn apply_targets(&mut self, controls: AudioControls) {
        self.send_gain
            .set_target(db_to_linear(controls.send_gain_db));
        self.return_gain
            .set_target(db_to_linear(controls.return_gain_db));
        self.dry_wet.set_target(f64::from(controls.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, controls: AudioControls) {
        match slot {
            0 => self
                .send_gain
                .set_target(db_to_linear(controls.send_gain_db)),
            1 => self
                .return_gain
                .set_target(db_to_linear(controls.return_gain_db)),
            _ => self.dry_wet.set_target(f64::from(controls.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.send_gain.is_settled() && self.return_gain.is_settled() && self.dry_wet.is_settled()
    }

    /// Process a stereo block with an optional hardware return buffer and optional
    /// send capture buffer. Zero heap allocations.
    ///
    /// Fails closed (dry signal scaled by `1.0 - dry_wet`, zeroed send output,
    /// zero unsafe feedback) whenever `feedback_guarded` is active, hardware ports
    /// are unassigned, or `hardware_return` is `None`.
    pub fn process_with_hardware_return(
        &mut self,
        frames: &mut [StereoFrame],
        hardware_return: Option<&[StereoFrame]>,
        mut send_out: Option<&mut [StereoFrame]>,
    ) {
        let can_route_hardware =
            !self.base.feedback_guarded && self.base.hardware_assigned && hardware_return.is_some();
        if !can_route_hardware {
            if let Some(send_buf) = send_out.as_deref_mut() {
                let len = send_buf.len().min(frames.len());
                send_buf[..len].fill([0.0, 0.0]);
            }
            self.process_frames(frames, false);
            return;
        }
        let Some(ret_buf) = hardware_return else {
            self.process_frames(frames, false);
            return;
        };
        for (index, frame) in frames.iter_mut().enumerate() {
            let send_gain = self.send_gain.advance();
            let return_gain = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            let dry_mix = 1.0 - wet_mix;

            let dry0 = sanitize_sample(frame[0]);
            let dry1 = sanitize_sample(frame[1]);

            if let Some(send_slot) = send_out.as_deref_mut().and_then(|buf| buf.get_mut(index)) {
                let s0 = dry0 * send_gain;
                let s1 = dry1 * send_gain;
                *send_slot = [
                    if s0.is_finite() { s0 as f32 } else { 0.0 },
                    if s1.is_finite() { s1 as f32 } else { 0.0 },
                ];
            }

            let ret_frame = ret_buf.get(index).copied().unwrap_or([0.0, 0.0]);
            let wet0 = sanitize_sample(ret_frame[0]) * return_gain;
            let wet1 = sanitize_sample(ret_frame[1]) * return_gain;

            let out0 = dry0 * dry_mix + wet0 * wet_mix;
            let out1 = dry1 * dry_mix + wet1 * wet_mix;
            *frame = [
                if out0.is_finite() { out0 as f32 } else { 0.0 },
                if out1.is_finite() { out1 as f32 } else { 0.0 },
            ];
        }
    }

    #[inline]
    fn process_fail_closed_frame(frame: &mut StereoFrame, dry_mix: f64, bypassed: bool) {
        if bypassed {
            return;
        }
        let dry0 = sanitize_sample(frame[0]);
        let dry1 = sanitize_sample(frame[1]);
        let out0 = dry0 * dry_mix;
        let out1 = dry1 * dry_mix;
        *frame = [
            if out0.is_finite() { out0 as f32 } else { 0.0 },
            if out1.is_finite() { out1 as f32 } else { 0.0 },
        ];
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            for frame in frames {
                let _ = self.send_gain.advance();
                let _ = self.return_gain.advance();
                let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
                Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
            }
            return;
        }
        if bypassed {
            return;
        }
        let dry_mix = 1.0 - self.dry_wet.value().clamp(0.0, 1.0);
        for frame in frames {
            Self::process_fail_closed_frame(frame, dry_mix, false);
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&AUDIO_BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self
                .controls
                .sample(&AUDIO_BINDINGS, &mut resolved, values, 0)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &AUDIO_BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    self.apply_targets(next.effective());
                    self.controls.install(next);
                }
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            if let Some(next) = self.controls.sample_single_varying(
                &AUDIO_BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            let _ = self.send_gain.advance();
            let _ = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            Self::process_fail_closed_frame(&mut frames[0], 1.0 - wet_mix, bypassed);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &AUDIO_BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                let _ = self.send_gain.advance();
                let _ = self.return_gain.advance();
                let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
                Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.controls
                    .sample(&AUDIO_BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            let _ = self.send_gain.advance();
            let _ = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ExternalAudioEffectRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.send_gain = self.base.send_gain;
        self.return_gain = self.base.return_gain;
        self.dry_wet = self.base.dry_wet;
    }
    fn is_quiescent(&self) -> bool {
        true
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                previous.base.sample_rate == self.base.sample_rate
                    && previous.base.declared_latency_frames == self.base.declared_latency_frames
            })
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous.as_any().downcast_ref::<Self>().filter(|previous| {
            previous.base.sample_rate == self.base.sample_rate
                && previous.base.declared_latency_frames == self.base.declared_latency_frames
        }) else {
            return;
        };
        self.send_gain.inherit_value(&previous.send_gain);
        self.return_gain.inherit_value(&previous.return_gain);
        self.dry_wet.inherit_value(&previous.dry_wet);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.send_gain.set_target(previous.send_gain.target());
            self.return_gain.set_target(previous.return_gain.target());
            self.dry_wet.set_target(previous.dry_wet.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_audio_effect_codec_round_trips_and_preserves_unavailable_ports() {
        let authored = ExternalAudioEffectState {
            send: HardwareAudioPortRef::new("coreaudio:offline-out-34", 1).unwrap(),
            return_port: HardwareAudioPortRef::new("coreaudio:offline-in-56", 2).unwrap(),
            send_gain_db: -3.5,
            return_gain_db: 2.25,
            dry_wet: 0.65,
            hardware_latency_ms: 12.5,
            latency_compensation_enabled: true,
            feedback_guard_enabled: true,
        };
        let encoded = encode_state(&authored).unwrap();
        let decoded = decode_state(&encoded).unwrap();
        assert_eq!(decoded, authored);

        // Patching parameters preserves saved unavailable port IDs untouched.
        let patched = EXTERNAL_AUDIO_EFFECT_DEFINITION
            .patch_parameter(&encoded, parameter::DRY_WET, ParameterValue::Float(0.25))
            .unwrap();
        let after_patch = decode_state(&patched).unwrap();
        assert_eq!(after_patch.send, authored.send);
        assert_eq!(after_patch.return_port, authored.return_port);
        assert_eq!(after_patch.dry_wet, 0.25);
    }

    #[test]
    fn external_audio_effect_codec_refuses_malformed_and_unknown_versions() {
        let default = EXTERNAL_AUDIO_EFFECT_DEFINITION.default_state().unwrap();

        let future =
            NativeDeviceState::new(EXTERNAL_AUDIO_EFFECT_TYPE_ID, 2, default.payload().to_vec())
                .unwrap();
        assert_eq!(
            decode_state(&future),
            Err(DeviceContractError::UnsupportedStateVersion)
        );

        let wrong_type = NativeDeviceState::new(
            DeviceTypeId::from_static("hex.utility"),
            1,
            default.payload().to_vec(),
        )
        .unwrap();
        assert_eq!(
            decode_state(&wrong_type),
            Err(DeviceContractError::WrongDeviceType)
        );

        // Truncated payload
        let truncated = NativeDeviceState::new(
            EXTERNAL_AUDIO_EFFECT_TYPE_ID,
            1,
            default.payload()[..default.payload().len() - 1].to_vec(),
        )
        .unwrap();
        assert_eq!(
            decode_state(&truncated),
            Err(DeviceContractError::MalformedState)
        );

        // Trailing bytes
        let mut trailing = default.payload().to_vec();
        trailing.push(0);
        let trailing_state =
            NativeDeviceState::new(EXTERNAL_AUDIO_EFFECT_TYPE_ID, 1, trailing).unwrap();
        assert_eq!(
            decode_state(&trailing_state),
            Err(DeviceContractError::MalformedState)
        );

        // Reserved flag bit set
        let mut bad_flags = default.payload().to_vec();
        let last = bad_flags.len() - 1;
        bad_flags[last] = 0x80;
        let bad_flags_state =
            NativeDeviceState::new(EXTERNAL_AUDIO_EFFECT_TYPE_ID, 1, bad_flags).unwrap();
        assert_eq!(
            decode_state(&bad_flags_state),
            Err(DeviceContractError::MalformedState)
        );

        // Invalid UTF-8 in port ID
        let mut bad_utf8 = Vec::new();
        bad_utf8.extend_from_slice(&2u16.to_le_bytes());
        bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
        bad_utf8.push(0);
        bad_utf8.extend_from_slice(&0u16.to_le_bytes());
        bad_utf8.push(0);
        bad_utf8.extend_from_slice(&0.0f32.to_bits().to_le_bytes());
        bad_utf8.extend_from_slice(&0.0f32.to_bits().to_le_bytes());
        bad_utf8.extend_from_slice(&1.0f32.to_bits().to_le_bytes());
        bad_utf8.extend_from_slice(&0.0f32.to_bits().to_le_bytes());
        bad_utf8.push(ALLOWED_FLAGS_MASK);
        let bad_utf8_state =
            NativeDeviceState::new(EXTERNAL_AUDIO_EFFECT_TYPE_ID, 1, bad_utf8).unwrap();
        assert_eq!(
            decode_state(&bad_utf8_state),
            Err(DeviceContractError::MalformedState)
        );

        // NaN dry/wet
        let mut nan_payload = default.payload().to_vec();
        let dry_wet_offset = nan_payload.len() - 1 - 8;
        nan_payload[dry_wet_offset..dry_wet_offset + 4]
            .copy_from_slice(&f32::NAN.to_bits().to_le_bytes());
        let nan_state =
            NativeDeviceState::new(EXTERNAL_AUDIO_EFFECT_TYPE_ID, 1, nan_payload).unwrap();
        assert_eq!(
            decode_state(&nan_state),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn external_audio_effect_latency_and_feedback_guard_behavior() {
        let distinct = ExternalAudioEffectState {
            send: HardwareAudioPortRef::new("coreaudio:iface", 0).unwrap(),
            return_port: HardwareAudioPortRef::new("coreaudio:iface", 1).unwrap(),
            send_gain_db: 0.0,
            return_gain_db: 6.0,
            dry_wet: 0.5,
            hardware_latency_ms: 10.0,
            latency_compensation_enabled: true,
            feedback_guard_enabled: true,
        };
        let encoded = encode_state(&distinct).unwrap();
        let prepared = ExternalAudioEffectDefinition::prepare_owned(&encoded, 48_000, &[]).unwrap();
        assert_eq!(prepared.declared_latency_frames(), 480);
        assert_eq!(prepared.algorithmic_latency_frames(), Some(480));
        assert_eq!(prepared.declared_tail_frames(), 0);
        assert!(!prepared.feedback_guarded());

        // Hardware return supplied -> mixes dry * 0.5 + wet * 0.5 * return_gain.
        let mut rt = prepared.create_external_runtime();
        let mut frames = [[0.4_f32, -0.4_f32], [f32::NAN, f32::INFINITY]];
        let ret = [[0.2_f32, 0.1_f32], [0.5_f32, f32::NAN]];
        let mut send_buf = [[0.0_f32; 2]; 2];
        rt.process_with_hardware_return(&mut frames, Some(&ret), Some(&mut send_buf));
        let ret_gain = db_to_linear(6.0) as f32;
        assert!((send_buf[0][0] - 0.4).abs() < 1e-6);
        assert!((send_buf[0][1] + 0.4).abs() < 1e-6);
        assert_eq!(send_buf[1], [0.0, 0.0]);
        assert!((frames[0][0] - (0.4 * 0.5 + 0.2 * ret_gain * 0.5)).abs() < 1e-5);
        assert!((frames[0][1] - (-0.4 * 0.5 + 0.1 * ret_gain * 0.5)).abs() < 1e-5);
        assert!((frames[1][0] - (0.5 * ret_gain * 0.5)).abs() < 1e-5);
        assert_eq!(frames[1][1], 0.0);

        // Unavailable return buffer -> fails closed to dry * (1 - dry_wet), zeroes send.
        let mut offline_frames = [[0.6_f32, -0.2_f32]];
        let mut offline_send = [[9.0_f32, 9.0_f32]];
        rt.process_with_hardware_return(&mut offline_frames, None, Some(&mut offline_send));
        assert_eq!(offline_send[0], [0.0, 0.0]);
        assert!((offline_frames[0][0] - 0.3).abs() < 1e-6);
        assert!((offline_frames[0][1] + 0.1).abs() < 1e-6);

        // Aliased send/return ports -> feedback guard engages and latency drops to 0.
        let aliased = ExternalAudioEffectState {
            return_port: distinct.send.clone(),
            ..distinct
        };
        let aliased_state = encode_state(&aliased).unwrap();
        let aliased_prepared =
            ExternalAudioEffectDefinition::prepare_owned(&aliased_state, 48_000, &[]).unwrap();
        assert_eq!(aliased_prepared.declared_latency_frames(), 0);
        assert!(aliased_prepared.feedback_guarded());
        let mut aliased_rt = aliased_prepared.create_external_runtime();
        let mut loop_frames = [[0.8_f32, -0.8_f32]];
        let mut loop_send = [[1.0_f32, 1.0_f32]];
        let loop_ret = [[1.0_f32, 1.0_f32]];
        aliased_rt.process_with_hardware_return(
            &mut loop_frames,
            Some(&loop_ret),
            Some(&mut loop_send),
        );
        assert_eq!(loop_send[0], [0.0, 0.0]);
        assert!((loop_frames[0][0] - 0.4).abs() < 1e-6);
        assert!((loop_frames[0][1] + 0.4).abs() < 1e-6);

        // Disabling latency compensation reports 0 frames.
        let no_comp = ExternalAudioEffectState {
            latency_compensation_enabled: false,
            ..decode_state(&encoded).unwrap()
        };
        assert_eq!(no_comp.declared_latency_frames(48_000), Ok(0));
    }
}
