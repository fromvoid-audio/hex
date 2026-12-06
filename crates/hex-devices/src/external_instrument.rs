//! Built-in External Instrument (`hex.external_instrument`) for sending MIDI to
//! external hardware synthesizers and returning their stereo audio with declared
//! latency compensation.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: little-endian binary payload containing:
//!   - `midi_out.port_id` (`u16` length + UTF-8 bytes, `<= 128` bytes; empty = unassigned)
//!   - `midi_out.channel` (`u8`, `1..=16`)
//!   - `program_change` (`u8`: `0..=127` = `Some(v)`, `0xFF` = `None`, other values invalid)
//!   - `bank_msb` (`u8`: `0..=127` = `Some(v)`, `0xFF` = `None`, other values invalid)
//!   - `bank_lsb` (`u8`: `0..=127` = `Some(v)`, `0xFF` = `None`, other values invalid)
//!   - `audio_return.port_id` (`u16` length + UTF-8 bytes, `<= 128` bytes; empty = unassigned)
//!   - `audio_return.channel_pair` (`u8`, `0..=31`)
//!   - `gain_db` (`f32`, `-60.0..=12.0`)
//!   - `hardware_latency_ms` (`f32`, `0.0..=1000.0`)
//!   - `flags` (`u8`: bit 0 = `latency_compensation_enabled`, bits 1..=7 reserved and must be zero)
//! - Unknown versions (`0` or `> 1`), truncated/trailing bytes, invalid UTF-8/control
//!   characters, out-of-range fields, or non-zero reserved flag bits are refused
//!   explicitly without mutating or discarding project data. Saved unavailable MIDI
//!   and audio port identifiers round-trip faithfully.

use hex_dsp::Decibels;
use hex_lattice::{
    DevicePreparationContext, DeviceResources, InstrumentHistoryRetargetPreparation,
    MutableInstrumentRuntime, NativeInstrumentClock, NativeInstrumentDefinition,
    NativeInstrumentEvent, NativeInstrumentOccurrenceGain,
    NativeInstrumentRuntimeError as RuntimeError, PreparedAnalyticNote,
    PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
    StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DevicePortDescriptor, DeviceTypeId, HardwareAudioPortRef,
    HardwareMidiPortRef, MAX_DEVICE_SAMPLE_RATE, MAX_HARDWARE_LATENCY_MS,
    MAX_HARDWARE_PORT_ID_BYTES, MIN_DEVICE_SAMPLE_RATE, NativeDeviceMetadata, NativeDeviceState,
    ParameterAccess, ParameterAutomation, ParameterChangeImpact, ParameterDescriptor, ParameterId,
    ParameterKind, ParameterLabel, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterStepping,
    ParameterValue, STEREO_INSTRUMENT_PORTS, hardware_latency_frames,
};
use std::any::Any;

mod runtime;
use runtime::PreparedExternalInstrument;
pub use runtime::{ExternalInstrumentRuntime, PreparedExternalInstrumentFactory};

pub use hex_lattice_contract::EXTERNAL_INSTRUMENT_TYPE_ID;
pub const EXTERNAL_INSTRUMENT_STATE_VERSION: u32 = 1;

const MIN_GAIN_DB: f32 = -60.0;
const MAX_GAIN_DB: f32 = 12.0;
const NONE_MIDI_OPTION_BYTE: u8 = 0xFF;
const FLAG_LATENCY_COMPENSATION: u8 = 1 << 0;
const ALLOWED_FLAGS_MASK: u8 = FLAG_LATENCY_COMPENSATION;
const MAX_ACTIVE_OCCURRENCES: usize = 64;
const MAX_EVENTS_PER_BLOCK: usize = 259;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const GAIN_DB: ParameterId = ParameterId::from_static(1);
    pub const HARDWARE_LATENCY_MS: ParameterId = ParameterId::from_static(2);
    pub const LATENCY_COMPENSATION_ENABLED: ParameterId = ParameterId::from_static(3);
    pub const MIDI_CHANNEL: ParameterId = ParameterId::from_static(4);
    pub const PROGRAM_CHANGE: ParameterId = ParameterId::from_static(5);
}

/// Authored control-side state for External Instrument.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalInstrumentState {
    pub midi_out: HardwareMidiPortRef,
    pub program_change: Option<u8>,
    pub bank_msb: Option<u8>,
    pub bank_lsb: Option<u8>,
    pub audio_return: HardwareAudioPortRef,
    pub gain_db: f32,
    pub hardware_latency_ms: f32,
    pub latency_compensation_enabled: bool,
}

impl Default for ExternalInstrumentState {
    fn default() -> Self {
        Self {
            midi_out: HardwareMidiPortRef::unassigned(),
            program_change: None,
            bank_msb: None,
            bank_lsb: None,
            audio_return: HardwareAudioPortRef::unassigned(),
            gain_db: 0.0,
            hardware_latency_ms: 0.0,
            latency_compensation_enabled: true,
        }
    }
}

impl ExternalInstrumentState {
    /// Validate all MIDI/audio port references, optional MIDI program/bank values, and ranges.
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        self.midi_out.validate()?;
        self.audio_return.validate()?;
        for option in [self.program_change, self.bank_msb, self.bank_lsb] {
            if let Some(value) = option
                && value > 127
            {
                return Err(DeviceContractError::InvalidParameterValue);
            }
        }
        if !self.gain_db.is_finite() || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&self.gain_db) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if !self.hardware_latency_ms.is_finite()
            || !(0.0..=MAX_HARDWARE_LATENCY_MS).contains(&self.hardware_latency_ms)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    /// Declared hardware latency in frames at `sample_rate` (`0` when compensation is off).
    pub fn declared_latency_frames(&self, sample_rate: u32) -> Result<u32, DeviceContractError> {
        self.validate()?;
        let frames = hardware_latency_frames(self.hardware_latency_ms, sample_rate)?;
        if self.latency_compensation_enabled {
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

/// Encode a validated [`ExternalInstrumentState`] into a v1 [`NativeDeviceState`].
pub fn encode_state(
    settings: &ExternalInstrumentState,
) -> Result<NativeDeviceState, DeviceContractError> {
    settings.validate()?;
    let midi_bytes = settings.midi_out.port_id.as_bytes();
    let audio_bytes = settings.audio_return.port_id.as_bytes();
    let midi_len =
        u16::try_from(midi_bytes.len()).map_err(|_| DeviceContractError::InvalidParameterValue)?;
    let audio_len =
        u16::try_from(audio_bytes.len()).map_err(|_| DeviceContractError::InvalidParameterValue)?;

    let capacity = 2 + midi_bytes.len() + 1 + 3 + 2 + audio_bytes.len() + 1 + 8 + 1;
    let mut payload = Vec::with_capacity(capacity);
    payload.extend_from_slice(&midi_len.to_le_bytes());
    payload.extend_from_slice(midi_bytes);
    payload.push(settings.midi_out.channel);
    payload.push(settings.program_change.unwrap_or(NONE_MIDI_OPTION_BYTE));
    payload.push(settings.bank_msb.unwrap_or(NONE_MIDI_OPTION_BYTE));
    payload.push(settings.bank_lsb.unwrap_or(NONE_MIDI_OPTION_BYTE));
    payload.extend_from_slice(&audio_len.to_le_bytes());
    payload.extend_from_slice(audio_bytes);
    payload.push(settings.audio_return.channel_pair);
    payload.extend_from_slice(&settings.gain_db.to_bits().to_le_bytes());
    payload.extend_from_slice(&settings.hardware_latency_ms.to_bits().to_le_bytes());
    let flags = if settings.latency_compensation_enabled {
        FLAG_LATENCY_COMPENSATION
    } else {
        0
    };
    payload.push(flags);

    NativeDeviceState::new(
        EXTERNAL_INSTRUMENT_TYPE_ID,
        EXTERNAL_INSTRUMENT_STATE_VERSION,
        payload,
    )
}

/// Decode and strictly validate a v1 [`NativeDeviceState`] for External Instrument.
pub fn decode_state(
    state: &NativeDeviceState,
) -> Result<ExternalInstrumentState, DeviceContractError> {
    if state.type_id() != EXTERNAL_INSTRUMENT_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != EXTERNAL_INSTRUMENT_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let mut cursor = state.payload();
    let midi_port_id = read_port_id(&mut cursor)?;
    let midi_channel = read_u8(&mut cursor)?;
    let midi_out = HardwareMidiPortRef::new(midi_port_id, midi_channel)
        .map_err(|_| DeviceContractError::MalformedState)?;
    let program_change = read_optional_midi_byte(&mut cursor)?;
    let bank_msb = read_optional_midi_byte(&mut cursor)?;
    let bank_lsb = read_optional_midi_byte(&mut cursor)?;
    let audio_port_id = read_port_id(&mut cursor)?;
    let audio_channel_pair = read_u8(&mut cursor)?;
    let audio_return = HardwareAudioPortRef::new(audio_port_id, audio_channel_pair)
        .map_err(|_| DeviceContractError::MalformedState)?;
    let gain_db = read_f32(&mut cursor)?;
    let hardware_latency_ms = read_f32(&mut cursor)?;
    let flags = read_u8(&mut cursor)?;
    if !cursor.is_empty() || (flags & !ALLOWED_FLAGS_MASK) != 0 {
        return Err(DeviceContractError::MalformedState);
    }
    let decoded = ExternalInstrumentState {
        midi_out,
        program_change,
        bank_msb,
        bank_lsb,
        audio_return,
        gain_db,
        hardware_latency_ms,
        latency_compensation_enabled: (flags & FLAG_LATENCY_COMPENSATION) != 0,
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

fn read_port_id(cursor: &mut &[u8]) -> Result<String, DeviceContractError> {
    let len = usize::from(read_u16(cursor)?);
    if len > MAX_HARDWARE_PORT_ID_BYTES || cursor.len() < len {
        return Err(DeviceContractError::MalformedState);
    }
    let (bytes, rest) = cursor.split_at(len);
    *cursor = rest;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| DeviceContractError::MalformedState)
}

fn read_optional_midi_byte(cursor: &mut &[u8]) -> Result<Option<u8>, DeviceContractError> {
    let byte = read_u8(cursor)?;
    if byte == NONE_MIDI_OPTION_BYTE {
        Ok(None)
    } else if byte <= 127 {
        Ok(Some(byte))
    } else {
        Err(DeviceContractError::MalformedState)
    }
}

const DESCRIPTORS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: parameter::GAIN_DB,
        label: ParameterLabel::from_static("gain"),
        kind: ParameterKind::Float {
            min: MIN_GAIN_DB,
            max: MAX_GAIN_DB,
            unit: Some("db"),
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::HARDWARE_LATENCY_MS,
        label: ParameterLabel::from_static("hardware latency"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: MAX_HARDWARE_LATENCY_MS,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::LATENCY_COMPENSATION_ENABLED,
        label: ParameterLabel::from_static("latency compensation"),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(true),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::MIDI_CHANNEL,
        label: ParameterLabel::from_static("midi channel"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: 16.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::PROGRAM_CHANGE,
        label: ParameterLabel::from_static("program change"),
        kind: ParameterKind::Float {
            min: -1.0,
            max: 127.0,
            unit: None,
        },
        default: ParameterValue::Float(-1.0),
        presentation: ParameterPresentation::Linear,
    },
];

const GAIN_SEMANTICS: ParameterSemantics = ParameterSemantics {
    access: ParameterAccess::ReadWrite,
    normalization: ParameterNormalization::Linear,
    stepping: ParameterStepping::Continuous,
    automation: ParameterAutomation::Unsupported,
    modulation: ParameterModulation::Unsupported,
    smoothing: ParameterSmoothing::None,
    change_impact: ParameterChangeImpact::ValueOnly,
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

const INTEGER_STEP_SEMANTICS: ParameterSemantics = ParameterSemantics {
    access: ParameterAccess::ReadWrite,
    normalization: ParameterNormalization::Linear,
    stepping: ParameterStepping::Increment(1.0),
    automation: ParameterAutomation::Unsupported,
    modulation: ParameterModulation::Unsupported,
    smoothing: ParameterSmoothing::None,
    change_impact: ParameterChangeImpact::Structural,
};

fn semantics_for_parameter(id: ParameterId) -> Result<ParameterSemantics, DeviceContractError> {
    match id {
        parameter::GAIN_DB => Ok(GAIN_SEMANTICS),
        parameter::HARDWARE_LATENCY_MS => Ok(STRUCTURAL_FLOAT_SEMANTICS),
        parameter::LATENCY_COMPENSATION_ENABLED => Ok(STRUCTURAL_BOOL_SEMANTICS),
        parameter::MIDI_CHANNEL | parameter::PROGRAM_CHANGE => Ok(INTEGER_STEP_SEMANTICS),
        _ => Err(DeviceContractError::UnknownParameter),
    }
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

pub struct ExternalInstrumentDefinition;
pub static EXTERNAL_INSTRUMENT_DEFINITION: ExternalInstrumentDefinition =
    ExternalInstrumentDefinition;

impl NativeDeviceMetadata for ExternalInstrumentDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EXTERNAL_INSTRUMENT_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("external instrument")
    }
    fn state_version(&self) -> u32 {
        EXTERNAL_INSTRUMENT_STATE_VERSION
    }
    fn ports(&self) -> &'static [DevicePortDescriptor] {
        STEREO_INSTRUMENT_PORTS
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
        encode_state(&ExternalInstrumentState::default())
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
            parameter::GAIN_DB => Ok(ParameterValue::Float(decoded.gain_db)),
            parameter::HARDWARE_LATENCY_MS => {
                Ok(ParameterValue::Float(decoded.hardware_latency_ms))
            }
            parameter::LATENCY_COMPENSATION_ENABLED => {
                Ok(ParameterValue::Bool(decoded.latency_compensation_enabled))
            }
            parameter::MIDI_CHANNEL => {
                Ok(ParameterValue::Float(f32::from(decoded.midi_out.channel)))
            }
            parameter::PROGRAM_CHANGE => Ok(ParameterValue::Float(
                decoded.program_change.map_or(-1.0, f32::from),
            )),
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
            (parameter::GAIN_DB, ParameterValue::Float(v)) => decoded.gain_db = v,
            (parameter::HARDWARE_LATENCY_MS, ParameterValue::Float(v)) => {
                decoded.hardware_latency_ms = v
            }
            (parameter::LATENCY_COMPENSATION_ENABLED, ParameterValue::Bool(v)) => {
                decoded.latency_compensation_enabled = v
            }
            (parameter::MIDI_CHANNEL, ParameterValue::Float(v)) => {
                if !v.is_finite() || v.fract() != 0.0 || !(1.0..=16.0).contains(&v) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                decoded.midi_out.channel = v as u8;
            }
            (parameter::PROGRAM_CHANGE, ParameterValue::Float(v)) => {
                if !v.is_finite() || v.fract() != 0.0 || !(-1.0..=127.0).contains(&v) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                decoded.program_change = if v < 0.0 { None } else { Some(v as u8) };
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

impl NativeInstrumentDefinition for ExternalInstrumentDefinition {
    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedExternalInstrumentFactory>())
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let factory = PreparedExternalInstrumentFactory::prepare(state, context.sample_rate)?;
        Ok(Box::new(PreparedExternalInstrument { factory }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_instrument_codec_round_trips_and_preserves_unavailable_ports() {
        let authored = ExternalInstrumentState {
            midi_out: HardwareMidiPortRef::new("coremidi:offline-synth-a", 7).unwrap(),
            program_change: Some(42),
            bank_msb: Some(1),
            bank_lsb: Some(12),
            audio_return: HardwareAudioPortRef::new("coreaudio:offline-in-78", 3).unwrap(),
            gain_db: 3.0,
            hardware_latency_ms: 8.5,
            latency_compensation_enabled: true,
        };
        let encoded = encode_state(&authored).unwrap();
        let decoded = decode_state(&encoded).unwrap();
        assert_eq!(decoded, authored);

        // Patching parameters preserves saved unavailable MIDI & audio port IDs and bank values.
        let patched = EXTERNAL_INSTRUMENT_DEFINITION
            .patch_parameter(
                &encoded,
                parameter::PROGRAM_CHANGE,
                ParameterValue::Float(-1.0),
            )
            .unwrap();
        let after_patch = decode_state(&patched).unwrap();
        assert_eq!(after_patch.midi_out, authored.midi_out);
        assert_eq!(after_patch.audio_return, authored.audio_return);
        assert_eq!(after_patch.bank_msb, Some(1));
        assert_eq!(after_patch.bank_lsb, Some(12));
        assert_eq!(after_patch.program_change, None);
    }

    #[test]
    fn external_instrument_codec_refuses_malformed_and_future_states() {
        let default = EXTERNAL_INSTRUMENT_DEFINITION.default_state().unwrap();

        let future =
            NativeDeviceState::new(EXTERNAL_INSTRUMENT_TYPE_ID, 2, default.payload().to_vec())
                .unwrap();
        assert_eq!(
            decode_state(&future),
            Err(DeviceContractError::UnsupportedStateVersion)
        );

        let truncated = NativeDeviceState::new(
            EXTERNAL_INSTRUMENT_TYPE_ID,
            1,
            default.payload()[..default.payload().len() - 1].to_vec(),
        )
        .unwrap();
        assert_eq!(
            decode_state(&truncated),
            Err(DeviceContractError::MalformedState)
        );

        let mut trailing = default.payload().to_vec();
        trailing.push(0);
        let trailing_state =
            NativeDeviceState::new(EXTERNAL_INSTRUMENT_TYPE_ID, 1, trailing).unwrap();
        assert_eq!(
            decode_state(&trailing_state),
            Err(DeviceContractError::MalformedState)
        );

        // Out-of-range program change byte (128..=254)
        let mut bad_pc = default.payload().to_vec();
        bad_pc[3] = 200;
        let bad_pc_state = NativeDeviceState::new(EXTERNAL_INSTRUMENT_TYPE_ID, 1, bad_pc).unwrap();
        assert_eq!(
            decode_state(&bad_pc_state),
            Err(DeviceContractError::MalformedState)
        );

        // Non-integer midi channel patch rejected
        assert_eq!(
            EXTERNAL_INSTRUMENT_DEFINITION.patch_parameter(
                &default,
                parameter::MIDI_CHANNEL,
                ParameterValue::Float(2.5),
            ),
            Err(DeviceContractError::InvalidParameterValue)
        );
    }

    #[test]
    fn external_instrument_latency_and_hardware_return_scaling() {
        let authored = ExternalInstrumentState {
            midi_out: HardwareMidiPortRef::new("coremidi:synth", 2).unwrap(),
            program_change: Some(5),
            bank_msb: None,
            bank_lsb: None,
            audio_return: HardwareAudioPortRef::new("coreaudio:in-12", 0).unwrap(),
            gain_db: 6.0,
            hardware_latency_ms: 5.0,
            latency_compensation_enabled: true,
        };
        let state = encode_state(&authored).unwrap();
        let factory = PreparedExternalInstrumentFactory::prepare(&state, 48_000).unwrap();
        assert_eq!(factory.declared_latency_frames(), 240);
        assert_eq!(factory.algorithmic_latency_frames(), Some(240));

        let mut rt = factory.create_external_runtime();
        // Additive contract: unassigned/None hardware return preserves prior frames untouched.
        let mut out = [[1.0_f32, 1.0_f32]; 2];
        rt.process_with_hardware_return(&[], &mut out, None);
        assert_eq!(out, [[1.0, 1.0], [1.0, 1.0]]);

        let ret = [[0.25_f32, -0.5_f32], [f32::NAN, 0.1_f32]];
        out.fill([0.0, 0.0]);
        rt.process_with_hardware_return(&[], &mut out, Some(&ret));
        let expected_gain = db_to_linear(6.0) as f32;
        assert!((out[0][0] - 0.25 * expected_gain).abs() < 1e-5);
        assert!((out[0][1] + 0.5 * expected_gain).abs() < 1e-5);
        assert_eq!(out[1][0], 0.0);
        assert!((out[1][1] - 0.1 * expected_gain).abs() < 1e-5);

        // Active hardware return mixes additively into pre-existing buffer contents.
        let mut mixed = [[0.5_f32, -0.25_f32]; 2];
        rt.process_with_hardware_return(&[], &mut mixed, Some(&ret));
        assert!((mixed[0][0] - (0.5 + 0.25 * expected_gain)).abs() < 1e-5);
        assert!((mixed[0][1] - (-0.25 - 0.5 * expected_gain)).abs() < 1e-5);
        assert!((mixed[1][0] - 0.5).abs() < 1e-5);
        assert!((mixed[1][1] - (-0.25 + 0.1 * expected_gain)).abs() < 1e-5);

        let no_comp = ExternalInstrumentState {
            latency_compensation_enabled: false,
            ..authored
        };
        assert_eq!(no_comp.declared_latency_frames(48_000), Ok(0));
    }
}
