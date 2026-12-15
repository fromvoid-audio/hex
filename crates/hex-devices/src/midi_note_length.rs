//! Original bounded native MIDI Note Length processor using the `hex-lattice`
//! MIDI processor and bounded future-event horizon contracts
//! (`hex.midi.note_length`).
//!
//! Supports explicit finite `trigger` (`note on` or `note off`), timing `mode`
//! (`time` in milliseconds via performance frames, or `sync` in musical beats
//! via the host's borrowed `NativeInstrumentClock`), `gate` percentage
//! (`1..=200%`), and `retrigger` (`overlap` or same-pitch `cut`). Owns a
//! transactional [`BoundedFutureMidiQueue`] inside its primary/scratch twins so
//! generated `NoteOff`s reserve queue capacity, follow host tempo changes,
//! survive live parameter edits cleanly, and leave zero stuck notes on Stop,
//! Seek, loop wrap, or bypass.

use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, NativeParameterAutomation,
    midi_processor::BoundedFutureMidiQueue, midi_processor::DueMidiEvent,
    midi_processor::FUTURE_MIDI_EVENT_QUEUE_CAPACITY,
    midi_processor::FUTURE_MIDI_RESERVED_NOTE_OFF_SLOTS, midi_processor::FutureMidiTime,
    midi_processor::GENERATED_OCCURRENCE_ID_BASE, midi_processor::MidiProcessorOutput,
    midi_processor::MutableMidiProcessorRuntime, midi_processor::NativeMidiProcessorDefinition,
    midi_processor::NativeMidiProcessorError, midi_processor::PreparedNativeMidiProcessor,
    midi_processor::ScheduledMidiKind,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

mod runtime;
use runtime::{EMPTY_GENERATED_NOTE, EMPTY_INPUT_NOTE, NoteLengthMidiRuntime};

pub const NOTE_LENGTH_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.midi.note_length");
pub const NOTE_LENGTH_STATE_VERSION: u32 = 1;
pub const NOTE_LENGTH_RUNTIME_VERSION: u32 = 1;

pub const MIN_TIME_MS: u16 = 1;
pub const MAX_TIME_MS: u16 = 10_000;
pub const MIN_GATE_PERCENT: u8 = 1;
pub const MAX_GATE_PERCENT: u8 = 200;

pub const NOTE_LENGTH_MAX_INPUT_EVENTS: usize = 259;
pub const NOTE_LENGTH_MAX_OUTPUT_EVENTS: usize = 259;
pub const NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES: usize = 64;
pub const NOTE_LENGTH_MAX_WORK_UNITS: usize = NOTE_LENGTH_MAX_INPUT_EVENTS * 4;

/// `[trigger, mode, time_ms_le(2), sync_rate, gate_percent, retrigger]`
const STATE_BYTES: usize = 7;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const TRIGGER: ParameterId = ParameterId::from_static(1);
    pub const MODE: ParameterId = ParameterId::from_static(2);
    pub const TIME_MS: ParameterId = ParameterId::from_static(3);
    pub const SYNC_RATE: ParameterId = ParameterId::from_static(4);
    pub const GATE: ParameterId = ParameterId::from_static(5);
    pub const RETRIGGER: ParameterId = ParameterId::from_static(6);
}

const TRIGGER_LABELS: [&str; 2] = ["note on", "note off"];
const MODE_LABELS: [&str; 2] = ["time", "sync"];
const SYNC_LABELS: [&str; 8] = [
    "1/64", "1/32", "1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars",
];
const RETRIGGER_LABELS: [&str; 2] = ["overlap", "cut"];

/// Q32.32 quarter-note beat durations for each `SyncRate` choice.
const SYNC_BEATS_Q32: [u64; 8] = [
    1_u64 << 28, // 1/64 note = 1/16 quarter-note beat
    1_u64 << 29, // 1/32 note = 1/8 beat
    1_u64 << 30, // 1/16 note = 1/4 beat
    1_u64 << 31, // 1/8 note  = 1/2 beat
    1_u64 << 32, // 1/4 note  = 1 beat
    2_u64 << 32, // 1/2 note  = 2 beats
    4_u64 << 32, // 1 bar     = 4 beats
    8_u64 << 32, // 2 bars    = 8 beats
];

const DESCRIPTORS: [ParameterDescriptor; 6] = [
    ParameterDescriptor {
        id: parameter::TRIGGER,
        label: hex_lattice_contract::ParameterLabel::from_static("trigger"),
        kind: ParameterKind::Choice {
            labels: &TRIGGER_LABELS,
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::MODE,
        label: hex_lattice_contract::ParameterLabel::from_static("mode"),
        kind: ParameterKind::Choice {
            labels: &MODE_LABELS,
        },
        default: ParameterValue::Choice(1),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::TIME_MS,
        label: hex_lattice_contract::ParameterLabel::from_static("length"),
        kind: ParameterKind::Float {
            min: MIN_TIME_MS as f32,
            max: MAX_TIME_MS as f32,
            unit: Some("ms"),
        },
        default: ParameterValue::Float(250.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::SYNC_RATE,
        label: hex_lattice_contract::ParameterLabel::from_static("sync"),
        kind: ParameterKind::Choice {
            labels: &SYNC_LABELS,
        },
        default: ParameterValue::Choice(2),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::GATE,
        label: hex_lattice_contract::ParameterLabel::from_static("gate"),
        kind: ParameterKind::Float {
            min: MIN_GATE_PERCENT as f32,
            max: MAX_GATE_PERCENT as f32,
            unit: Some("%"),
        },
        default: ParameterValue::Float(100.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RETRIGGER,
        label: hex_lattice_contract::ParameterLabel::from_static("retrigger"),
        kind: ParameterKind::Choice {
            labels: &RETRIGGER_LABELS,
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
];

/// Which incoming note edge triggers the generated fixed-length note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NoteLengthTrigger {
    NoteOn = 0,
    NoteOff = 1,
}

impl NoteLengthTrigger {
    pub const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::NoteOn),
            1 => Some(Self::NoteOff),
            _ => None,
        }
    }

    pub const fn as_choice(self) -> u32 {
        self as u32
    }
}

/// Timebase domain for generated note duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NoteLengthMode {
    /// Milliseconds converted to monotonic host performance frames.
    Time = 0,
    /// Musical beat division converted via host `NativeInstrumentClock`.
    Sync = 1,
}

impl NoteLengthMode {
    pub const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Time),
            1 => Some(Self::Sync),
            _ => None,
        }
    }

    pub const fn as_choice(self) -> u32 {
        self as u32
    }
}

/// Policy when a new trigger arrives on a pitch that already has a sounding
/// generated note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NoteLengthRetrigger {
    /// Allow overlapping independent generated occurrences on the same pitch.
    Overlap = 0,
    /// Release the prior sounding generated occurrence on that pitch immediately
    /// before emitting the new onset.
    Cut = 1,
}

impl NoteLengthRetrigger {
    pub const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Overlap),
            1 => Some(Self::Cut),
            _ => None,
        }
    }

    pub const fn as_choice(self) -> u32 {
        self as u32
    }
}

/// Validated authored settings for `hex.midi.note_length`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteLengthSettings {
    pub trigger: NoteLengthTrigger,
    pub mode: NoteLengthMode,
    /// Duration in milliseconds `1..=10_000` (used when `mode == Time`).
    pub time_ms: u16,
    /// Index into `SYNC_BEATS_Q32` `0..8` (used when `mode == Sync`).
    pub sync_rate: u8,
    /// Gate percentage `1..=200`.
    pub gate_percent: u8,
    pub retrigger: NoteLengthRetrigger,
}

impl Default for NoteLengthSettings {
    fn default() -> Self {
        Self {
            trigger: NoteLengthTrigger::NoteOn,
            mode: NoteLengthMode::Sync,
            time_ms: 250,
            sync_rate: 2,
            gate_percent: 100,
            retrigger: NoteLengthRetrigger::Overlap,
        }
    }
}

impl NoteLengthSettings {
    pub fn encode(self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        let mut payload = Vec::with_capacity(STATE_BYTES);
        payload.push(self.trigger as u8);
        payload.push(self.mode as u8);
        payload.extend_from_slice(&self.time_ms.to_le_bytes());
        payload.push(self.sync_rate);
        payload.push(self.gate_percent);
        payload.push(self.retrigger as u8);
        NativeDeviceState::new(NOTE_LENGTH_TYPE_ID, NOTE_LENGTH_STATE_VERSION, payload)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != NOTE_LENGTH_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != NOTE_LENGTH_STATE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        if !state.asset_references().is_empty() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        let payload = state.payload();
        if payload.len() != STATE_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let trigger = NoteLengthTrigger::from_choice(u32::from(payload[0]))
            .ok_or(DeviceContractError::MalformedState)?;
        let mode = NoteLengthMode::from_choice(u32::from(payload[1]))
            .ok_or(DeviceContractError::MalformedState)?;
        let time_ms = u16::from_le_bytes([payload[2], payload[3]]);
        let retrigger = NoteLengthRetrigger::from_choice(u32::from(payload[6]))
            .ok_or(DeviceContractError::MalformedState)?;
        let settings = Self {
            trigger,
            mode,
            time_ms,
            sync_rate: payload[4],
            gate_percent: payload[5],
            retrigger,
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate(self) -> Result<(), DeviceContractError> {
        if !(MIN_TIME_MS..=MAX_TIME_MS).contains(&self.time_ms)
            || usize::from(self.sync_rate) >= SYNC_BEATS_Q32.len()
            || !(MIN_GATE_PERCENT..=MAX_GATE_PERCENT).contains(&self.gate_percent)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    /// Exact Q32.32 beat duration for `Sync` mode (`>= 1`).
    pub const fn sync_duration_beats_q32(self) -> u64 {
        let base = SYNC_BEATS_Q32[self.sync_rate as usize] as u128;
        let scaled = (base * (self.gate_percent as u128)) / 100;
        if scaled == 0 { 1 } else { scaled as u64 }
    }

    /// Exact frame duration for `Time` mode at `sample_rate` (`>= 1`).
    pub const fn time_duration_frames(self, sample_rate: u32) -> u64 {
        let num = (sample_rate as u128) * (self.time_ms as u128) * (self.gate_percent as u128);
        let frames = (num + 50_000) / 100_000;
        if frames == 0 { 1 } else { frames as u64 }
    }
}

pub static NOTE_LENGTH_DEFINITION: NoteLengthMidiProcessorDefinition =
    NoteLengthMidiProcessorDefinition;

pub struct NoteLengthMidiProcessorDefinition;

impl NativeDeviceMetadata for NoteLengthMidiProcessorDefinition {
    fn type_id(&self) -> DeviceTypeId {
        NOTE_LENGTH_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("note length")
    }

    fn state_version(&self) -> u32 {
        NOTE_LENGTH_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        let _ = NoteLengthSettings::decode(state)?;
        let descriptor = DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.id == parameter)
            .copied()
            .ok_or(DeviceContractError::UnknownParameter)?;
        Ok(Some(
            crate::parameter_binding::descriptor_envelope_semantics(descriptor),
        ))
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
        Ok(Some(self.descriptors()))
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::MIDI_EFFECT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NoteLengthSettings::default().encode()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let settings = NoteLengthSettings::decode(state)?;
        settings.encode()?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let settings = NoteLengthSettings::decode(state)?;
        match parameter {
            parameter::TRIGGER => Ok(ParameterValue::Choice(settings.trigger.as_choice())),
            parameter::MODE => Ok(ParameterValue::Choice(settings.mode.as_choice())),
            parameter::TIME_MS => Ok(ParameterValue::Float(f32::from(settings.time_ms))),
            parameter::SYNC_RATE => Ok(ParameterValue::Choice(u32::from(settings.sync_rate))),
            parameter::GATE => Ok(ParameterValue::Float(f32::from(settings.gate_percent))),
            parameter::RETRIGGER => Ok(ParameterValue::Choice(settings.retrigger.as_choice())),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = NoteLengthSettings::decode(state)?;
        match (parameter, value) {
            (parameter::TRIGGER, ParameterValue::Choice(choice)) => {
                settings.trigger = NoteLengthTrigger::from_choice(choice)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
            }
            (parameter::MODE, ParameterValue::Choice(choice)) => {
                settings.mode = NoteLengthMode::from_choice(choice)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
            }
            (parameter::TIME_MS, ParameterValue::Float(v)) if v.is_finite() => {
                let r = v.round();
                if r < f32::from(MIN_TIME_MS) || r > f32::from(MAX_TIME_MS) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.time_ms = r as u16;
            }
            (parameter::SYNC_RATE, ParameterValue::Choice(choice)) => {
                if choice as usize >= SYNC_BEATS_Q32.len() {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.sync_rate = choice as u8;
            }
            (parameter::GATE, ParameterValue::Float(v)) if v.is_finite() => {
                let r = v.round();
                if r < f32::from(MIN_GATE_PERCENT) || r > f32::from(MAX_GATE_PERCENT) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.gate_percent = r as u8;
            }
            (parameter::RETRIGGER, ParameterValue::Choice(choice)) => {
                settings.retrigger = NoteLengthRetrigger::from_choice(choice)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
            }
            (
                parameter::TRIGGER
                | parameter::MODE
                | parameter::TIME_MS
                | parameter::SYNC_RATE
                | parameter::GATE
                | parameter::RETRIGGER,
                _,
            ) => return Err(DeviceContractError::InvalidParameterValue),
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        settings.encode()?.with_host_metadata_from(state)
    }
}

impl NativeMidiProcessorDefinition for NoteLengthMidiProcessorDefinition {
    fn prepare_midi_processor(
        &self,
        state: &NativeDeviceState,
        sample_rate: u32,
    ) -> Result<Box<dyn PreparedNativeMidiProcessor>, DeviceContractError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = NoteLengthSettings::decode(state)?;
        Ok(Box::new(PreparedNoteLengthMidiProcessor::new(
            settings,
            sample_rate,
        )?))
    }
}

/// Control-prepared immutable factory for `hex.midi.note_length`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedNoteLengthMidiProcessor {
    settings: NoteLengthSettings,
    sample_rate: u32,
    max_input_events: usize,
    max_output_events: usize,
    max_active_occurrences: usize,
    max_work_units: usize,
}

impl PreparedNoteLengthMidiProcessor {
    pub fn new(
        settings: NoteLengthSettings,
        sample_rate: u32,
    ) -> Result<Self, DeviceContractError> {
        Self::with_caps(
            settings,
            sample_rate,
            NOTE_LENGTH_MAX_INPUT_EVENTS,
            NOTE_LENGTH_MAX_OUTPUT_EVENTS,
            NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES,
            NOTE_LENGTH_MAX_WORK_UNITS,
        )
    }

    pub fn with_caps(
        settings: NoteLengthSettings,
        sample_rate: u32,
        max_input_events: usize,
        max_output_events: usize,
        max_active_occurrences: usize,
        max_work_units: usize,
    ) -> Result<Self, DeviceContractError> {
        settings.validate()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || max_input_events == 0
            || max_output_events == 0
            || max_active_occurrences == 0
            || max_active_occurrences > NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES
            || max_work_units == 0
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(Self {
            settings,
            sample_rate,
            max_input_events,
            max_output_events,
            max_active_occurrences,
            max_work_units,
        })
    }

    pub const fn settings(self) -> NoteLengthSettings {
        self.settings
    }

    pub(super) fn settings_at(
        self,
        automation: Option<&dyn NativeParameterAutomation>,
        offset: usize,
    ) -> NoteLengthSettings {
        let Some(values) = automation else {
            return self.settings;
        };
        let mut settings = self.settings;
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::TRIGGER, offset)
            && let Some(trigger) = NoteLengthTrigger::from_choice(choice)
        {
            settings.trigger = trigger;
        }
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::MODE, offset)
            && let Some(mode) = NoteLengthMode::from_choice(choice)
        {
            settings.mode = mode;
        }
        if let Some(ParameterValue::Float(v)) = values.value_at(parameter::TIME_MS, offset)
            && v.is_finite()
        {
            settings.time_ms =
                v.round()
                    .clamp(f32::from(MIN_TIME_MS), f32::from(MAX_TIME_MS)) as u16;
        }
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::SYNC_RATE, offset)
            && (choice as usize) < SYNC_BEATS_Q32.len()
        {
            settings.sync_rate = choice as u8;
        }
        if let Some(ParameterValue::Float(v)) = values.value_at(parameter::GATE, offset)
            && v.is_finite()
        {
            settings.gate_percent = v
                .round()
                .clamp(f32::from(MIN_GATE_PERCENT), f32::from(MAX_GATE_PERCENT))
                as u8;
        }
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::RETRIGGER, offset)
            && let Some(retrigger) = NoteLengthRetrigger::from_choice(choice)
        {
            settings.retrigger = retrigger;
        }
        settings
    }
}

impl PreparedNativeMidiProcessor for PreparedNoteLengthMidiProcessor {
    fn runtime_version(&self) -> u32 {
        NOTE_LENGTH_RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<NoteLengthMidiRuntime>()
    }

    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        crate::parameter_binding::descriptor_modulation_semantics(&DESCRIPTORS, parameter)
    }

    fn max_input_events_per_block(&self) -> usize {
        self.max_input_events
    }

    fn max_output_events_per_block(&self) -> usize {
        self.max_output_events
    }

    fn max_active_occurrences(&self) -> usize {
        self.max_active_occurrences
    }

    fn max_work_units_per_block(&self) -> usize {
        self.max_work_units
    }

    fn create_runtime(
        &self,
    ) -> Result<Box<dyn MutableMidiProcessorRuntime>, NativeMidiProcessorError> {
        let queue = BoundedFutureMidiQueue::new(
            FUTURE_MIDI_EVENT_QUEUE_CAPACITY,
            FUTURE_MIDI_RESERVED_NOTE_OFF_SLOTS,
        )?;
        Ok(Box::new(NoteLengthMidiRuntime {
            config: *self,
            queue,
            next_generated_id: GENERATED_OCCURRENCE_ID_BASE,
            active_inputs: [EMPTY_INPUT_NOTE; NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES],
            active_inputs_len: 0,
            active_generated: [EMPTY_GENERATED_NOTE; NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES],
            active_generated_len: 0,
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice::{
        midi_processor::NativeMidiProcessorLimits, midi_processor::NativeMidiProcessorRuntimePair,
    };

    struct LinearClock {
        start_frame: u64,
        sample_rate: u32,
        micro_bpm: u32,
    }

    impl NativeInstrumentClock for LinearClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            let frame = self.start_frame + offset as u64;
            let num = u128::from(frame) * u128::from(self.micro_bpm) * (1_u128 << 32);
            let den = u128::from(self.sample_rate) * 60_000_000;
            Some((num / den) as u64)
        }

        fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.start_frame + offset as u64)
        }

        fn transport_is_running(&self) -> Option<bool> {
            Some(true)
        }
    }

    fn test_limits() -> NativeMidiProcessorLimits {
        NativeMidiProcessorLimits {
            max_pair_bytes: 256 * 1024,
            max_input_events_per_block: NOTE_LENGTH_MAX_INPUT_EVENTS,
            max_output_events_per_block: NOTE_LENGTH_MAX_OUTPUT_EVENTS,
            max_active_occurrences: NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES,
            max_work_units_per_block: NOTE_LENGTH_MAX_WORK_UNITS,
        }
    }

    #[test]
    fn note_length_state_codec_and_validation() {
        let default = NOTE_LENGTH_DEFINITION.default_state().unwrap();
        assert_eq!(
            NoteLengthSettings::decode(&default).unwrap(),
            NoteLengthSettings::default()
        );

        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&default, parameter::TRIGGER, ParameterValue::Choice(1))
            .unwrap();
        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&patched, parameter::MODE, ParameterValue::Choice(0))
            .unwrap();
        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&patched, parameter::TIME_MS, ParameterValue::Float(125.0))
            .unwrap();
        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&patched, parameter::SYNC_RATE, ParameterValue::Choice(4))
            .unwrap();
        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&patched, parameter::GATE, ParameterValue::Float(50.0))
            .unwrap();
        let patched = NOTE_LENGTH_DEFINITION
            .patch_parameter(&patched, parameter::RETRIGGER, ParameterValue::Choice(1))
            .unwrap();

        let decoded = NoteLengthSettings::decode(&patched).unwrap();
        assert_eq!(
            decoded,
            NoteLengthSettings {
                trigger: NoteLengthTrigger::NoteOff,
                mode: NoteLengthMode::Time,
                time_ms: 125,
                sync_rate: 4,
                gate_percent: 50,
                retrigger: NoteLengthRetrigger::Cut,
            }
        );
        // 125 ms * 50% = 62.5 ms = 3000 frames @ 48 kHz.
        assert_eq!(decoded.time_duration_frames(48_000), 3_000);
        // 1/4 note (1 beat) * 50% = 1/2 beat.
        assert_eq!(decoded.sync_duration_beats_q32(), 1_u64 << 31);

        // Reject out-of-range / NaN / malformed payloads.
        assert!(
            NOTE_LENGTH_DEFINITION
                .patch_parameter(&default, parameter::TIME_MS, ParameterValue::Float(0.0))
                .is_err()
        );
        assert!(
            NOTE_LENGTH_DEFINITION
                .patch_parameter(&default, parameter::GATE, ParameterValue::Float(201.0))
                .is_err()
        );
        assert!(
            NOTE_LENGTH_DEFINITION
                .patch_parameter(&default, parameter::GATE, ParameterValue::Float(f32::NAN))
                .is_err()
        );
        assert!(
            NOTE_LENGTH_DEFINITION
                .patch_parameter(&default, parameter::SYNC_RATE, ParameterValue::Choice(8))
                .is_err()
        );
        let malformed = NativeDeviceState::new(NOTE_LENGTH_TYPE_ID, 1, vec![0, 1]).unwrap();
        assert_eq!(
            NoteLengthSettings::decode(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn retrigger_cut_and_note_off_trigger_preserve_occurrence_custody() {
        let cut_settings = NoteLengthSettings {
            trigger: NoteLengthTrigger::NoteOn,
            mode: NoteLengthMode::Time,
            time_ms: 10, // 480 frames @ 48 kHz
            gate_percent: 100,
            retrigger: NoteLengthRetrigger::Cut,
            ..Default::default()
        };
        let prep = PreparedNoteLengthMidiProcessor::new(cut_settings, 48_000).unwrap();
        let mut pair = NativeMidiProcessorRuntimePair::new(&prep, test_limits()).unwrap();
        let mut out_buf = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 16];

        let clock0 = LinearClock {
            start_frame: 0,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        // Two same-pitch C4 notes at offset 0 and offset 100 -> second cuts the first!
        let batch = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 100,
                occurrence_id: 2,
                pitch: 60,
                velocity: 90,
            },
        ];
        pair.begin_block();
        let n = pair
            .process_block(&batch, 256, &mut out_buf, Some(&clock0))
            .unwrap();
        pair.commit_block();
        assert_eq!(n, 3);
        assert!(matches!(
            out_buf[0],
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id,
                pitch: 60,
                velocity: 100
            } if occurrence_id == GENERATED_OCCURRENCE_ID_BASE
        ));
        // At offset 100, Cut releases first generated occurrence BEFORE emitting second!
        assert!(matches!(
            out_buf[1],
            NativeInstrumentEvent::NoteOff {
                frame_offset: 100,
                occurrence_id
            } if occurrence_id == GENERATED_OCCURRENCE_ID_BASE
        ));
        assert!(matches!(
            out_buf[2],
            NativeInstrumentEvent::NoteOn {
                frame_offset: 100,
                occurrence_id,
                pitch: 60,
                velocity: 90
            } if occurrence_id == GENERATED_OCCURRENCE_ID_BASE + 1
        ));

        // Second note finishes at frame 100 + 480 = 580 -> block [256..640) emits NoteOff at offset 324.
        let clock1 = LinearClock {
            start_frame: 256,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        pair.begin_block();
        let n2 = pair
            .process_block(
                &[
                    NativeInstrumentEvent::NoteOff {
                        frame_offset: 0,
                        occurrence_id: 1,
                    },
                    NativeInstrumentEvent::NoteOff {
                        frame_offset: 10,
                        occurrence_id: 2,
                    },
                ],
                384,
                &mut out_buf,
                Some(&clock1),
            )
            .unwrap();
        pair.commit_block();
        assert_eq!(n2, 1);
        assert!(matches!(
            out_buf[0],
            NativeInstrumentEvent::NoteOff {
                frame_offset: 324,
                occurrence_id
            } if occurrence_id == GENERATED_OCCURRENCE_ID_BASE + 1
        ));
        assert!(pair.committed_is_quiescent());
    }

    #[test]
    fn interleaved_drain_preserves_cut_mode_partition_invariance_and_capacity() {
        // 10 ms * 10% gate = 1 ms = 48 frames @ 48 kHz, Cut mode, active cap = 2.
        let settings = NoteLengthSettings {
            trigger: NoteLengthTrigger::NoteOn,
            mode: NoteLengthMode::Time,
            time_ms: 10,
            sync_rate: 4,
            gate_percent: 10,
            retrigger: NoteLengthRetrigger::Cut,
        };
        let prepared = PreparedNoteLengthMidiProcessor::with_caps(
            settings,
            48_000,
            NOTE_LENGTH_MAX_INPUT_EVENTS,
            NOTE_LENGTH_MAX_OUTPUT_EVENTS,
            2,
            NOTE_LENGTH_MAX_WORK_UNITS,
        )
        .unwrap();
        let mut whole = NativeMidiProcessorRuntimePair::new(&prepared, test_limits()).unwrap();
        let mut split = NativeMidiProcessorRuntimePair::new(&prepared, test_limits()).unwrap();

        // Three sequential same-pitch notes at frames 0, 100, 200; each 48-frame note
        // expires BEFORE the next arrives (at 48, 148, 248).
        let input = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 10,
                occurrence_id: 1,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 100,
                occurrence_id: 2,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 110,
                occurrence_id: 2,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 200,
                occurrence_id: 3,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 210,
                occurrence_id: 3,
            },
        ];

        let mut out_whole = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 32];
        let clock_whole = LinearClock {
            start_frame: 0,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        whole.begin_block();
        let nw = whole
            .process_block(&input, 256, &mut out_whole, Some(&clock_whole))
            .unwrap();
        whole.commit_block();
        assert_eq!(nw, 6);

        let mut split_events = Vec::new();
        let mut out_half = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 32];
        let half1 = &input[..4];
        let half2 = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 72,
                occurrence_id: 3,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 82,
                occurrence_id: 3,
            },
        ];
        split.begin_block();
        let n1 = split
            .process_block(half1, 128, &mut out_half, Some(&clock_whole))
            .unwrap();
        split.commit_block();
        split_events.extend_from_slice(&out_half[..n1]);

        let clock_half2 = LinearClock {
            start_frame: 128,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        split.begin_block();
        let n2 = split
            .process_block(&half2, 128, &mut out_half, Some(&clock_half2))
            .unwrap();
        split.commit_block();
        for ev in &out_half[..n2] {
            let shifted = match *ev {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => NativeInstrumentEvent::NoteOn {
                    frame_offset: frame_offset + 128,
                    occurrence_id,
                    pitch,
                    velocity,
                },
                NativeInstrumentEvent::NoteOff {
                    frame_offset,
                    occurrence_id,
                } => NativeInstrumentEvent::NoteOff {
                    frame_offset: frame_offset + 128,
                    occurrence_id,
                },
                other => other,
            };
            split_events.push(shifted);
        }

        assert_eq!(&out_whole[..nw], split_events.as_slice());
        assert!(whole.committed_is_quiescent());
        assert!(split.committed_is_quiescent());
    }

    #[test]
    fn history_copy_rejects_mismatched_sample_rate() {
        let p48 =
            PreparedNoteLengthMidiProcessor::new(NoteLengthSettings::default(), 48_000).unwrap();
        let p44 =
            PreparedNoteLengthMidiProcessor::new(NoteLengthSettings::default(), 44_100).unwrap();
        let rt48 = p48.create_runtime().unwrap();
        let rt48_same = p48.create_runtime().unwrap();
        let rt44 = p44.create_runtime().unwrap();
        assert!(rt48_same.can_copy_history_from(rt48.as_ref()));
        assert!(!rt44.can_copy_history_from(rt48.as_ref()));
    }
}
