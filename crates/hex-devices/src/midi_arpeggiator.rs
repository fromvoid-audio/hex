//! Original bounded native MIDI Arpeggiator using the `hex-lattice` MIDI
//! processor and bounded future-event horizon contracts (`hex.midi.arpeggiator`).
//!
//! Arpeggiates currently held input notes using only the host's borrowed
//! [`NativeInstrumentClock`] and an owned transactional
//! [`BoundedFutureMidiQueue`] — never a second project clock or callback
//! allocation. Supports finite `style` (`up`, `down`, `up down`, `down up`,
//! `order`), musical `rate` (`1/64..=1/2`), `gate` (`1..=100%`), octave/step
//! repeats `steps` (`1..=4`) with `distance` (`-24..=+24 st`), and `retrigger`
//! (`off`/`note`). Guarantees block-partition invariance across tempo changes,
//! clean live mode edits while held, and zero stuck notes on Stop, Seek, loop
//! wrap, bypass, or queue saturation.

use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, NativeParameterAutomation,
    midi_processor::BoundedFutureMidiQueue, midi_processor::DueMidiEvent,
    midi_processor::FUTURE_MIDI_EVENT_QUEUE_CAPACITY,
    midi_processor::FUTURE_MIDI_RESERVED_NOTE_OFF_SLOTS, midi_processor::FutureMidiTime,
    midi_processor::GENERATED_OCCURRENCE_ID_BASE, midi_processor::MidiProcessorOutput,
    midi_processor::MutableMidiProcessorRuntime, midi_processor::NativeMidiProcessorDefinition,
    midi_processor::NativeMidiProcessorError, midi_processor::PreparedNativeMidiProcessor,
    midi_processor::ScheduledMidiKind, midi_processor::resolve_future_time_in_block,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

mod runtime;
use runtime::{ArpeggiatorMidiRuntime, EMPTY_HELD_ARP_NOTE};

pub const ARPEGGIATOR_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.midi.arpeggiator");
pub const ARPEGGIATOR_STATE_VERSION: u32 = 1;
pub const ARPEGGIATOR_RUNTIME_VERSION: u32 = 1;

pub const MIN_GATE_PERCENT: u8 = 1;
pub const MAX_GATE_PERCENT: u8 = 100;
pub const MIN_STEPS: u8 = 1;
pub const MAX_STEPS: u8 = 4;
pub const MIN_DISTANCE: i8 = -24;
pub const MAX_DISTANCE: i8 = 24;
pub const MAX_MIDI_NOTE: u8 = 127;

pub const ARPEGGIATOR_MAX_INPUT_EVENTS: usize = 259;
pub const ARPEGGIATOR_MAX_OUTPUT_EVENTS: usize = 259;
pub const ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES: usize = 64;
pub const ARPEGGIATOR_MAX_WORK_UNITS: usize = ARPEGGIATOR_MAX_INPUT_EVENTS * 4;
const MAX_GENERATED_STEPS_PER_BLOCK: usize = 64;
const MAX_PATTERN_CANDIDATES: usize = ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES * (MAX_STEPS as usize);

/// `[style, rate, gate_percent, steps, distance_i8 as u8, retrigger]`
const STATE_BYTES: usize = 6;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const STYLE: ParameterId = ParameterId::from_static(1);
    pub const RATE: ParameterId = ParameterId::from_static(2);
    pub const GATE: ParameterId = ParameterId::from_static(3);
    pub const STEPS: ParameterId = ParameterId::from_static(4);
    pub const DISTANCE: ParameterId = ParameterId::from_static(5);
    pub const RETRIGGER: ParameterId = ParameterId::from_static(6);
}

const STYLE_LABELS: [&str; 5] = ["up", "down", "up down", "down up", "order"];
const RATE_LABELS: [&str; 6] = ["1/64", "1/32", "1/16", "1/8", "1/4", "1/2"];
const RETRIGGER_LABELS: [&str; 2] = ["off", "note"];

/// Q32.32 quarter-note beat durations per arpeggio step.
const RATE_BEATS_Q32: [u64; 6] = [
    1_u64 << 28, // 1/64 note = 1/16 quarter-note beat
    1_u64 << 29, // 1/32 note = 1/8 beat
    1_u64 << 30, // 1/16 note = 1/4 beat
    1_u64 << 31, // 1/8 note  = 1/2 beat
    1_u64 << 32, // 1/4 note  = 1 beat
    2_u64 << 32, // 1/2 note  = 2 beats
];

const DESCRIPTORS: [ParameterDescriptor; 6] = [
    ParameterDescriptor {
        id: parameter::STYLE,
        label: hex_lattice_contract::ParameterLabel::from_static("style"),
        kind: ParameterKind::Choice {
            labels: &STYLE_LABELS,
        },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RATE,
        label: hex_lattice_contract::ParameterLabel::from_static("rate"),
        kind: ParameterKind::Choice {
            labels: &RATE_LABELS,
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
        default: ParameterValue::Float(50.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::STEPS,
        label: hex_lattice_contract::ParameterLabel::from_static("steps"),
        kind: ParameterKind::Float {
            min: MIN_STEPS as f32,
            max: MAX_STEPS as f32,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::DISTANCE,
        label: hex_lattice_contract::ParameterLabel::from_static("distance"),
        kind: ParameterKind::Float {
            min: MIN_DISTANCE as f32,
            max: MAX_DISTANCE as f32,
            unit: Some("st"),
        },
        default: ParameterValue::Float(12.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: parameter::RETRIGGER,
        label: hex_lattice_contract::ParameterLabel::from_static("retrigger"),
        kind: ParameterKind::Choice {
            labels: &RETRIGGER_LABELS,
        },
        default: ParameterValue::Choice(1),
        presentation: ParameterPresentation::Linear,
    },
];

/// Traversal order over the currently held note set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArpeggiatorStyle {
    Up = 0,
    Down = 1,
    UpDown = 2,
    DownUp = 3,
    Order = 4,
}

impl ArpeggiatorStyle {
    pub const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Up),
            1 => Some(Self::Down),
            2 => Some(Self::UpDown),
            3 => Some(Self::DownUp),
            4 => Some(Self::Order),
            _ => None,
        }
    }

    pub const fn as_choice(self) -> u32 {
        self as u32
    }
}

/// Reset behavior when the held note set transitions from empty to non-empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArpeggiatorRetrigger {
    Off = 0,
    Note = 1,
}

impl ArpeggiatorRetrigger {
    pub const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Off),
            1 => Some(Self::Note),
            _ => None,
        }
    }

    pub const fn as_choice(self) -> u32 {
        self as u32
    }
}

/// Validated authored settings for `hex.midi.arpeggiator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArpeggiatorSettings {
    pub style: ArpeggiatorStyle,
    /// Index into `RATE_BEATS_Q32` (`0..6`).
    pub rate: u8,
    /// Step gate percentage (`1..=100`).
    pub gate_percent: u8,
    /// Number of transposition passes (`1..=4`).
    pub steps: u8,
    /// Semitone shift per repeat pass (`-24..=+24`).
    pub distance: i8,
    pub retrigger: ArpeggiatorRetrigger,
}

impl Default for ArpeggiatorSettings {
    fn default() -> Self {
        Self {
            style: ArpeggiatorStyle::Up,
            rate: 2,
            gate_percent: 50,
            steps: 1,
            distance: 12,
            retrigger: ArpeggiatorRetrigger::Note,
        }
    }
}

impl ArpeggiatorSettings {
    pub fn encode(self) -> Result<NativeDeviceState, DeviceContractError> {
        self.validate()?;
        let payload = vec![
            self.style as u8,
            self.rate,
            self.gate_percent,
            self.steps,
            self.distance as u8,
            self.retrigger as u8,
        ];
        NativeDeviceState::new(ARPEGGIATOR_TYPE_ID, ARPEGGIATOR_STATE_VERSION, payload)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != ARPEGGIATOR_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != ARPEGGIATOR_STATE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        if !state.asset_references().is_empty() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        let payload = state.payload();
        if payload.len() != STATE_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let style = ArpeggiatorStyle::from_choice(u32::from(payload[0]))
            .ok_or(DeviceContractError::MalformedState)?;
        let retrigger = ArpeggiatorRetrigger::from_choice(u32::from(payload[5]))
            .ok_or(DeviceContractError::MalformedState)?;
        let settings = Self {
            style,
            rate: payload[1],
            gate_percent: payload[2],
            steps: payload[3],
            distance: payload[4] as i8,
            retrigger,
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate(self) -> Result<(), DeviceContractError> {
        if usize::from(self.rate) >= RATE_BEATS_Q32.len()
            || !(MIN_GATE_PERCENT..=MAX_GATE_PERCENT).contains(&self.gate_percent)
            || !(MIN_STEPS..=MAX_STEPS).contains(&self.steps)
            || !(MIN_DISTANCE..=MAX_DISTANCE).contains(&self.distance)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    pub const fn step_beats_q32(self) -> u64 {
        RATE_BEATS_Q32[self.rate as usize]
    }

    pub const fn gate_beats_q32(self) -> u64 {
        let step = self.step_beats_q32() as u128;
        let scaled = (step * (self.gate_percent as u128)) / 100;
        if scaled == 0 { 1 } else { scaled as u64 }
    }
}

pub static ARPEGGIATOR_DEFINITION: ArpeggiatorMidiProcessorDefinition =
    ArpeggiatorMidiProcessorDefinition;

pub struct ArpeggiatorMidiProcessorDefinition;

impl NativeDeviceMetadata for ArpeggiatorMidiProcessorDefinition {
    fn type_id(&self) -> DeviceTypeId {
        ARPEGGIATOR_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("arpeggiator")
    }

    fn state_version(&self) -> u32 {
        ARPEGGIATOR_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        let _ = ArpeggiatorSettings::decode(state)?;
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
        ArpeggiatorSettings::default().encode()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let settings = ArpeggiatorSettings::decode(state)?;
        settings.encode()?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let settings = ArpeggiatorSettings::decode(state)?;
        match parameter {
            parameter::STYLE => Ok(ParameterValue::Choice(settings.style.as_choice())),
            parameter::RATE => Ok(ParameterValue::Choice(u32::from(settings.rate))),
            parameter::GATE => Ok(ParameterValue::Float(f32::from(settings.gate_percent))),
            parameter::STEPS => Ok(ParameterValue::Float(f32::from(settings.steps))),
            parameter::DISTANCE => Ok(ParameterValue::Float(f32::from(settings.distance))),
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
        let mut settings = ArpeggiatorSettings::decode(state)?;
        match (parameter, value) {
            (parameter::STYLE, ParameterValue::Choice(choice)) => {
                settings.style = ArpeggiatorStyle::from_choice(choice)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
            }
            (parameter::RATE, ParameterValue::Choice(choice)) => {
                if choice as usize >= RATE_BEATS_Q32.len() {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.rate = choice as u8;
            }
            (parameter::GATE, ParameterValue::Float(v)) if v.is_finite() => {
                let r = v.round();
                if r < f32::from(MIN_GATE_PERCENT) || r > f32::from(MAX_GATE_PERCENT) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.gate_percent = r as u8;
            }
            (parameter::STEPS, ParameterValue::Float(v)) if v.is_finite() => {
                let r = v.round();
                if r < f32::from(MIN_STEPS) || r > f32::from(MAX_STEPS) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.steps = r as u8;
            }
            (parameter::DISTANCE, ParameterValue::Float(v)) if v.is_finite() => {
                let r = v.round();
                if r < f32::from(MIN_DISTANCE) || r > f32::from(MAX_DISTANCE) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                settings.distance = r as i8;
            }
            (parameter::RETRIGGER, ParameterValue::Choice(choice)) => {
                settings.retrigger = ArpeggiatorRetrigger::from_choice(choice)
                    .ok_or(DeviceContractError::InvalidParameterValue)?;
            }
            (
                parameter::STYLE
                | parameter::RATE
                | parameter::GATE
                | parameter::STEPS
                | parameter::DISTANCE
                | parameter::RETRIGGER,
                _,
            ) => return Err(DeviceContractError::InvalidParameterValue),
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        settings.encode()?.with_host_metadata_from(state)
    }
}

impl NativeMidiProcessorDefinition for ArpeggiatorMidiProcessorDefinition {
    fn prepare_midi_processor(
        &self,
        state: &NativeDeviceState,
        sample_rate: u32,
    ) -> Result<Box<dyn PreparedNativeMidiProcessor>, DeviceContractError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = ArpeggiatorSettings::decode(state)?;
        Ok(Box::new(PreparedArpeggiatorMidiProcessor::new(
            settings,
            sample_rate,
        )?))
    }
}

/// Control-prepared immutable factory for `hex.midi.arpeggiator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedArpeggiatorMidiProcessor {
    settings: ArpeggiatorSettings,
    sample_rate: u32,
    max_input_events: usize,
    max_output_events: usize,
    max_active_occurrences: usize,
    max_work_units: usize,
}

impl PreparedArpeggiatorMidiProcessor {
    pub fn new(
        settings: ArpeggiatorSettings,
        sample_rate: u32,
    ) -> Result<Self, DeviceContractError> {
        Self::with_caps(
            settings,
            sample_rate,
            ARPEGGIATOR_MAX_INPUT_EVENTS,
            ARPEGGIATOR_MAX_OUTPUT_EVENTS,
            ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES,
            ARPEGGIATOR_MAX_WORK_UNITS,
        )
    }

    pub fn with_caps(
        settings: ArpeggiatorSettings,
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
            || max_active_occurrences > ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES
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

    pub const fn settings(self) -> ArpeggiatorSettings {
        self.settings
    }

    pub(super) fn settings_at(
        self,
        automation: Option<&dyn NativeParameterAutomation>,
        offset: usize,
    ) -> ArpeggiatorSettings {
        let Some(values) = automation else {
            return self.settings;
        };
        let mut settings = self.settings;
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::STYLE, offset)
            && let Some(style) = ArpeggiatorStyle::from_choice(choice)
        {
            settings.style = style;
        }
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::RATE, offset)
            && (choice as usize) < RATE_BEATS_Q32.len()
        {
            settings.rate = choice as u8;
        }
        if let Some(ParameterValue::Float(v)) = values.value_at(parameter::GATE, offset)
            && v.is_finite()
        {
            settings.gate_percent = v
                .round()
                .clamp(f32::from(MIN_GATE_PERCENT), f32::from(MAX_GATE_PERCENT))
                as u8;
        }
        if let Some(ParameterValue::Float(v)) = values.value_at(parameter::STEPS, offset)
            && v.is_finite()
        {
            settings.steps = v.round().clamp(f32::from(MIN_STEPS), f32::from(MAX_STEPS)) as u8;
        }
        if let Some(ParameterValue::Float(v)) = values.value_at(parameter::DISTANCE, offset)
            && v.is_finite()
        {
            settings.distance =
                v.round()
                    .clamp(f32::from(MIN_DISTANCE), f32::from(MAX_DISTANCE)) as i8;
        }
        if let Some(ParameterValue::Choice(choice)) = values.value_at(parameter::RETRIGGER, offset)
            && let Some(retrigger) = ArpeggiatorRetrigger::from_choice(choice)
        {
            settings.retrigger = retrigger;
        }
        settings
    }
}

impl PreparedNativeMidiProcessor for PreparedArpeggiatorMidiProcessor {
    fn runtime_version(&self) -> u32 {
        ARPEGGIATOR_RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<ArpeggiatorMidiRuntime>()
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
        Ok(Box::new(ArpeggiatorMidiRuntime {
            config: *self,
            queue,
            next_generated_id: GENERATED_OCCURRENCE_ID_BASE,
            next_order_seq: 1,
            next_step_beat: None,
            step_index: 0,
            held: [EMPTY_HELD_ARP_NOTE; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES],
            held_len: 0,
            active_generated: [0; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES],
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
            max_input_events_per_block: ARPEGGIATOR_MAX_INPUT_EVENTS,
            max_output_events_per_block: ARPEGGIATOR_MAX_OUTPUT_EVENTS,
            max_active_occurrences: ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES,
            max_work_units_per_block: ARPEGGIATOR_MAX_WORK_UNITS,
        }
    }

    #[test]
    fn arpeggiator_state_codec_and_validation() {
        let default = ARPEGGIATOR_DEFINITION.default_state().unwrap();
        assert_eq!(
            ArpeggiatorSettings::decode(&default).unwrap(),
            ArpeggiatorSettings::default()
        );

        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&default, parameter::STYLE, ParameterValue::Choice(2))
            .unwrap();
        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&patched, parameter::RATE, ParameterValue::Choice(0))
            .unwrap();
        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&patched, parameter::GATE, ParameterValue::Float(75.0))
            .unwrap();
        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&patched, parameter::STEPS, ParameterValue::Float(2.0))
            .unwrap();
        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&patched, parameter::DISTANCE, ParameterValue::Float(-12.0))
            .unwrap();
        let patched = ARPEGGIATOR_DEFINITION
            .patch_parameter(&patched, parameter::RETRIGGER, ParameterValue::Choice(0))
            .unwrap();

        let decoded = ArpeggiatorSettings::decode(&patched).unwrap();
        assert_eq!(
            decoded,
            ArpeggiatorSettings {
                style: ArpeggiatorStyle::UpDown,
                rate: 0,
                gate_percent: 75,
                steps: 2,
                distance: -12,
                retrigger: ArpeggiatorRetrigger::Off,
            }
        );

        assert!(
            ARPEGGIATOR_DEFINITION
                .patch_parameter(&default, parameter::GATE, ParameterValue::Float(101.0))
                .is_err()
        );
        assert!(
            ARPEGGIATOR_DEFINITION
                .patch_parameter(&default, parameter::STEPS, ParameterValue::Float(5.0))
                .is_err()
        );
        assert!(
            ARPEGGIATOR_DEFINITION
                .patch_parameter(&default, parameter::DISTANCE, ParameterValue::Float(25.0))
                .is_err()
        );
        assert!(
            ARPEGGIATOR_DEFINITION
                .patch_parameter(&default, parameter::STYLE, ParameterValue::Choice(5))
                .is_err()
        );
        let malformed = NativeDeviceState::new(ARPEGGIATOR_TYPE_ID, 1, vec![0, 1]).unwrap();
        assert_eq!(
            ArpeggiatorSettings::decode(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn arpeggiator_styles_octave_steps_and_100_percent_gate_note_off_priority() {
        // 1/64 note = 1/16 beat = 1500 frames @ 120 BPM / 48 kHz.
        // Gate = 100% -> NoteOff for step 0 lands at exact same frame (1500) as step 1 NoteOn,
        // and NoteOff MUST precede NoteOn!
        let settings = ArpeggiatorSettings {
            style: ArpeggiatorStyle::UpDown,
            rate: 0,
            gate_percent: 100,
            steps: 1,
            distance: 12,
            retrigger: ArpeggiatorRetrigger::Note,
        };
        let prep = PreparedArpeggiatorMidiProcessor::new(settings, 48_000).unwrap();
        let mut pair = NativeMidiProcessorRuntimePair::new(&prep, test_limits()).unwrap();
        let mut out_buf = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 64];

        // Hold C4, E4, G4 for 4 steps (6000 frames) -> UpDown produces 60, 64, 67, 64.
        let chord_on = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 67,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 2,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 3,
                pitch: 64,
                velocity: 100,
            },
        ];
        let clock0 = LinearClock {
            start_frame: 0,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        pair.begin_block();
        let n = pair
            .process_block(&chord_on, 5_900, &mut out_buf, Some(&clock0))
            .unwrap();
        pair.commit_block();

        let pitches: Vec<u8> = out_buf[..n]
            .iter()
            .filter_map(|e| match *e {
                NativeInstrumentEvent::NoteOn { pitch, .. } => Some(pitch),
                _ => None,
            })
            .collect();
        assert_eq!(pitches, vec![60, 64, 67, 64]);

        // Verify NoteOff strictly precedes NoteOn at offset 1500!
        let at_1500: Vec<_> = out_buf[..n]
            .iter()
            .copied()
            .filter(|e| e.frame_offset() == 1_500)
            .collect();
        assert_eq!(at_1500.len(), 2);
        assert!(matches!(at_1500[0], NativeInstrumentEvent::NoteOff { .. }));
        assert!(matches!(
            at_1500[1],
            NativeInstrumentEvent::NoteOn { pitch: 64, .. }
        ));

        // Release chord at frame 6000 -> step 3 NoteOff drains cleanly -> quiescent!
        let chord_off = [
            NativeInstrumentEvent::NoteOff {
                frame_offset: 100,
                occurrence_id: 1,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 100,
                occurrence_id: 2,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 100,
                occurrence_id: 3,
            },
        ];
        let clock1 = LinearClock {
            start_frame: 5_900,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        pair.begin_block();
        let n_off = pair
            .process_block(&chord_off, 256, &mut out_buf, Some(&clock1))
            .unwrap();
        pair.commit_block();
        assert_eq!(n_off, 1);
        assert!(matches!(
            out_buf[0],
            NativeInstrumentEvent::NoteOff {
                frame_offset: 100,
                ..
            }
        ));
        assert!(pair.committed_is_quiescent());
    }

    #[test]
    fn interleaved_drain_respects_active_cap_and_same_frame_gate_keeps_note_on_first() {
        // Part 1 (H13): With active_cap = 2 and gate 50%, 4 steps inside one block
        // must drain expired NoteOffs before triggering later steps instead of
        // hitting a false ActiveOccurrenceCapacityExceeded refusal.
        let settings = ArpeggiatorSettings {
            style: ArpeggiatorStyle::Up,
            rate: 0, // 1/32 -> 1/8 beat = 3000 frames @ 120 BPM, 48 kHz
            gate_percent: 50,
            steps: 1,
            distance: 0,
            retrigger: ArpeggiatorRetrigger::Note,
        };
        let prepared = PreparedArpeggiatorMidiProcessor::with_caps(
            settings,
            48_000,
            ARPEGGIATOR_MAX_INPUT_EVENTS,
            ARPEGGIATOR_MAX_OUTPUT_EVENTS,
            2,
            ARPEGGIATOR_MAX_WORK_UNITS,
        )
        .unwrap();
        let mut pair = NativeMidiProcessorRuntimePair::new(&prepared, test_limits()).unwrap();
        let clock = LinearClock {
            start_frame: 0,
            sample_rate: 48_000,
            micro_bpm: 120_000_000,
        };
        let note_in = [NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }];
        let mut out_buf = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 32];
        pair.begin_block();
        let n = pair
            .process_block(&note_in, 12_000, &mut out_buf, Some(&clock))
            .unwrap();
        pair.commit_block();
        assert_eq!(n, 16); // 8 steps * (NoteOn + NoteOff)

        // Part 2 (H14): Extreme fast tempo + 1% gate collapses NoteOn & NoteOff onto
        // the exact same frame_offset -> NoteOn MUST strictly precede its paired NoteOff.
        let short_gate = ArpeggiatorSettings {
            style: ArpeggiatorStyle::Up,
            rate: 0,
            gate_percent: 1,
            steps: 1,
            distance: 0,
            retrigger: ArpeggiatorRetrigger::Note,
        };
        let prepared_short = PreparedArpeggiatorMidiProcessor::new(short_gate, 8_000).unwrap();
        let mut pair_short =
            NativeMidiProcessorRuntimePair::new(&prepared_short, test_limits()).unwrap();
        // 1/32 step at 999 BPM, 8 kHz: step ~60.06 frames, 1% gate ~0.60 frames ->
        // step 1's NoteOn (60.06) and NoteOff (60.66) both resolve to frame offset 61!
        let fast_clock = LinearClock {
            start_frame: 0,
            sample_rate: 8_000,
            micro_bpm: 999_000_000,
        };
        let single_in = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 40,
                occurrence_id: 1,
            },
        ];
        pair_short.begin_block();
        let ns = pair_short
            .process_block(&single_in, 45, &mut out_buf, Some(&fast_clock))
            .unwrap();
        pair_short.commit_block();
        assert_eq!(ns, 4);
        // Step 1's NoteOn and NoteOff land on the exact same frame offset (61):
        // NoteOn MUST strictly precede its paired NoteOff!
        let (on_off, on_id) = match out_buf[2] {
            NativeInstrumentEvent::NoteOn {
                frame_offset,
                occurrence_id,
                ..
            } => (frame_offset, occurrence_id),
            other => panic!("expected NoteOn before same-frame NoteOff, got {other:?}"),
        };
        let (off_off, off_id) = match out_buf[3] {
            NativeInstrumentEvent::NoteOff {
                frame_offset,
                occurrence_id,
            } => (frame_offset, occurrence_id),
            other => panic!("expected paired NoteOff second, got {other:?}"),
        };
        assert_eq!(on_off, off_off);
        assert_eq!(on_id, off_id);
        assert!(pair_short.committed_is_quiescent());
    }

    #[test]
    fn stationary_clock_preserves_causality_and_same_frame_note_off_cancellation() {
        struct StationaryClock(u64);
        impl NativeInstrumentClock for StationaryClock {
            fn beat_at_offset(&self, _frame_offset: usize) -> Option<u64> {
                Some(self.0)
            }
            fn performance_frame_at_offset(&self, frame_offset: usize) -> Option<u64> {
                Some(frame_offset as u64)
            }
            fn transport_is_running(&self) -> Option<bool> {
                Some(false)
            }
        }

        let clock = StationaryClock(10_u64 << 32);
        let prepared =
            PreparedArpeggiatorMidiProcessor::new(ArpeggiatorSettings::default(), 48_000).unwrap();
        let mut out_buf = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 16];

        // 1. Trigger NoteOn at frame_offset 10 on stationary clock: generated NoteOn MUST
        // land at frame_offset 10 (never frame 0 before the triggering NoteOn).
        let mut pair = NativeMidiProcessorRuntimePair::new(&prepared, test_limits()).unwrap();
        let trigger = [NativeInstrumentEvent::NoteOn {
            frame_offset: 10,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }];
        pair.begin_block();
        let n = pair
            .process_block(&trigger, 64, &mut out_buf, Some(&clock))
            .unwrap();
        pair.commit_block();
        assert_eq!(n, 1);
        assert!(matches!(
            out_buf[0],
            NativeInstrumentEvent::NoteOn {
                frame_offset: 10,
                pitch: 60,
                velocity: 100,
                ..
            }
        ));

        // 2. Same-frame NoteOn(10) + NoteOff(10) on stationary clock must cancel cleanly
        // without emitting a phantom step at frame 0 or frame 10.
        let mut pair_cancel =
            NativeMidiProcessorRuntimePair::new(&prepared, test_limits()).unwrap();
        let cancelled = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 10,
                occurrence_id: 2,
                pitch: 64,
                velocity: 90,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 10,
                occurrence_id: 2,
            },
        ];
        pair_cancel.begin_block();
        let n_cancel = pair_cancel
            .process_block(&cancelled, 64, &mut out_buf, Some(&clock))
            .unwrap();
        pair_cancel.commit_block();
        assert_eq!(n_cancel, 0);
        assert!(pair_cancel.committed_is_quiescent());
    }

    #[test]
    fn history_copy_rejects_mismatched_sample_rate() {
        let p48 =
            PreparedArpeggiatorMidiProcessor::new(ArpeggiatorSettings::default(), 48_000).unwrap();
        let p44 =
            PreparedArpeggiatorMidiProcessor::new(ArpeggiatorSettings::default(), 44_100).unwrap();
        let rt48 = p48.create_runtime().unwrap();
        let rt48_same = p48.create_runtime().unwrap();
        let rt44 = p44.create_runtime().unwrap();
        assert!(rt48_same.can_copy_history_from(rt48.as_ref()));
        assert!(!rt44.can_copy_history_from(rt48.as_ref()));
    }
}
