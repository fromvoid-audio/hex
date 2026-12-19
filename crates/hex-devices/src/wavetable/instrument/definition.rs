//! `WavetableDefinition`, preparation, and inline fixed-storage runtime factory.

use super::bank::{Bank, Tables};
use super::runtime::WavetableInstrumentRuntime;
use super::state::{
    ATTACK, DEFAULT_MAX_EVENTS_PER_BLOCK, DESCRIPTORS, GAIN, INTERPOLATION, MAX_WAVETABLE_EVENTS,
    MAX_WAVETABLE_VOICES, RELEASE, TABLE_POSITION, VOICE_LIMIT, WAVETABLE_STATE_VERSION,
    WAVETABLE_TYPE_ID, WavetableState, interp_from_u8, interp_to_u8, map_wavetable_error,
};
use super::state::{OscillatorMix, TARGET_COUNT, WavetableSource};
use crate::wavetable::{
    MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, PreparedWavetableSource, WavetableInterpolation,
    WavetableLimits, step_from_frequency,
};
use hex_lattice::{
    DevicePreparationContext, DeviceResources, MutableInstrumentRuntime,
    NativeInstrumentDefinition, NativeInstrumentRuntimeLimits, PreparedAnalyticNote,
    PreparedMutableInstrumentRuntime, PreparedNativeInstrument, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_DEVICE_ASSET_REFERENCES, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use std::any::Any;

pub static WAVETABLE_DEFINITION: WavetableDefinition = WavetableDefinition;

pub struct WavetableDefinition;

pub(super) fn mix_index(id: ParameterId) -> Option<usize> {
    let index = (id.value() as usize).checked_sub(7)?;
    (index < super::state::MIX_COUNT).then_some(index)
}

impl WavetableDefinition {
    pub(super) fn parameter_semantics(
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        use hex_lattice_contract::{ParameterModulation, ParameterSemantics};
        match parameter {
            id if id == INTERPOLATION
                || mix_index(id).is_some_and(|i| {
                    matches!(
                        DESCRIPTORS[5 + i].kind,
                        hex_lattice_contract::ParameterKind::Choice { .. }
                    )
                }) =>
            {
                Some(ParameterSemantics {
                    modulation: ParameterModulation::SampleRate,
                    ..crate::parameter_binding::CHOICE_ENVELOPE
                })
            }

            id if matches!(id, TABLE_POSITION | GAIN | ATTACK | RELEASE)
                || mix_index(id).is_some() =>
            {
                Some(ParameterSemantics {
                    modulation: ParameterModulation::SampleRate,
                    ..crate::parameter_binding::SCALAR_ENVELOPE
                })
            }
            _ => None,
        }
    }
}

impl NativeDeviceMetadata for WavetableDefinition {
    fn type_id(&self) -> DeviceTypeId {
        WAVETABLE_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("wavetable")
    }

    fn state_version(&self) -> u32 {
        WAVETABLE_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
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

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        WavetableState::from_native(state)?;
        match parameter {
            TABLE_POSITION | GAIN | ATTACK | RELEASE | INTERPOLATION => {
                Ok(Self::parameter_semantics(parameter))
            }
            VOICE_LIMIT => Ok(None),
            id if mix_index(id).is_some() => Ok(Self::parameter_semantics(id)),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        WavetableState {
            source: WavetableSource::BasicShapes,
            ..WavetableState::empty()
        }
        .to_native()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let authored = WavetableState::from_native(state)?;
        if state.state_version() == WAVETABLE_STATE_VERSION {
            return Ok(state.clone());
        }
        authored.to_native()?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let authored = WavetableState::from_native(state)?;
        match parameter {
            TABLE_POSITION => Ok(ParameterValue::Float(authored.table_position)),
            GAIN => Ok(ParameterValue::Float(authored.gain)),
            ATTACK => Ok(ParameterValue::Float(authored.attack_seconds)),
            RELEASE => Ok(ParameterValue::Float(authored.release_seconds)),
            INTERPOLATION => Ok(ParameterValue::Choice(u32::from(interp_to_u8(
                authored.interpolation,
            )))),
            VOICE_LIMIT => Ok(ParameterValue::Float(f32::from(authored.voice_limit))),
            id => mix_index(id)
                .map(|i| authored.mix.value(i))
                .ok_or(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        DESCRIPTORS
            .iter()
            .find(|d| d.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?
            .validate(value)?;
        let mut authored = WavetableState::from_native(state)?;
        match (parameter, value) {
            (TABLE_POSITION, ParameterValue::Float(v)) => authored.table_position = v,
            (GAIN, ParameterValue::Float(v)) => authored.gain = v,
            (ATTACK, ParameterValue::Float(v)) => authored.attack_seconds = v,
            (RELEASE, ParameterValue::Float(v)) => authored.release_seconds = v,
            (INTERPOLATION, ParameterValue::Choice(raw)) => {
                let raw_u8 =
                    u8::try_from(raw).map_err(|_| DeviceContractError::InvalidParameterValue)?;
                authored.interpolation = interp_from_u8(raw_u8)?;
            }
            (VOICE_LIMIT, ParameterValue::Float(v)) => {
                let rounded = v.round();
                if !rounded.is_finite() || rounded < 1.0 || rounded > MAX_WAVETABLE_VOICES as f32 {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                authored.voice_limit = rounded as u8;
            }
            (id, ParameterValue::Choice(v)) => {
                authored.mix.0[mix_index(id).ok_or(DeviceContractError::UnknownParameter)?] =
                    v as f32
            }
            (id, ParameterValue::Float(v)) => {
                authored.mix.0[mix_index(id).ok_or(DeviceContractError::UnknownParameter)?] = v
            }
            _ => return Err(DeviceContractError::InvalidParameterValue),
        }
        authored
            .validate()
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        authored.to_native()?.with_host_metadata_from(state)
    }
}

impl NativeInstrumentDefinition for WavetableDefinition {
    fn supports_modulation_bank(&self, state: &NativeDeviceState) -> bool {
        state.type_id() == NativeDeviceMetadata::type_id(self)
    }

    fn supports_per_note_pitch(&self) -> bool {
        true
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedWavetableInstrumentRuntime>())
    }

    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        prepare_wavetable(state, context, DEFAULT_MAX_EVENTS_PER_BLOCK)
    }

    fn prepare_instrument_with_runtime_limits(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: NativeInstrumentRuntimeLimits,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        prepare_wavetable(state, context, limits.max_events_per_block)
    }
}

fn prepare_wavetable(
    state: &NativeDeviceState,
    context: &DevicePreparationContext<'_>,
    max_events: usize,
) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
    if !(1..=MAX_WAVETABLE_EVENTS).contains(&max_events)
        || !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&context.sample_rate)
    {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let authored = WavetableState::from_native(state)?;
    let source = match authored.source {
        WavetableSource::Empty | WavetableSource::BasicShapes if !context.resources.is_empty() => {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        WavetableSource::Empty => return Ok(Box::new(EmptyWavetable)),
        WavetableSource::BasicShapes => {
            Source::Factory(Bank::prepare().map_err(map_wavetable_error)?)
        }
        WavetableSource::Asset(slot) | WavetableSource::Sample(slot) => {
            let expected_ref = state
                .asset_references()
                .first()
                .ok_or(DeviceContractError::MalformedState)?;
            let view = context
                .resources
                .slot(slot)
                .ok_or(DeviceContractError::AssetResourcesUnavailable)?;
            if view.identity.asset != expected_ref.asset {
                return Err(DeviceContractError::AssetResourcesUnavailable);
            }
            let sample = matches!(authored.source, WavetableSource::Sample(_));
            let prepared = PreparedWavetableSource::prepare_layout(
                view,
                usize::from(authored.frame_size),
                WavetableLimits::DEFAULT,
                sample,
            )
            .map_err(map_wavetable_error)?;
            let bank = sample
                .then(Bank::prepare)
                .transpose()
                .map_err(map_wavetable_error)?;
            Source::Imported(prepared, bank)
        }
    };

    let mut phase_steps = [None; 128];
    let freqs = context.tuning.frequencies();
    for (pitch, entry) in phase_steps.iter_mut().enumerate() {
        if let Ok(step) = step_from_frequency(freqs[pitch], context.sample_rate) {
            *entry = Some(step);
        }
    }

    let attack_frames =
        (f64::from(authored.attack_seconds) * f64::from(context.sample_rate)).round() as u64;
    let release_frames =
        (f64::from(authored.release_seconds) * f64::from(context.sample_rate)).round() as u64;
    let steal_fade_frames = ((u64::from(context.sample_rate) + 500) / 1000).max(1);
    let max_tail_frames = release_frames.max(steal_fade_frames);

    let factory = PreparedWavetableInstrumentRuntime {
        source,
        mix: authored.mix,
        output_sample_rate: context.sample_rate,
        table_position: f64::from(authored.table_position),
        master_gain: f64::from(authored.gain),
        attack_frames,
        release_frames,
        steal_fade_frames,
        max_tail_frames,
        interpolation: authored.interpolation,
        voice_limit: usize::from(authored.voice_limit),
        max_events,
        phase_steps,
    };
    Ok(Box::new(PreparedWavetableInstrument(factory)))
}

struct EmptyWavetable;

impl PreparedNativeInstrument for EmptyWavetable {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn prepare_note(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        if pitch > 127 || velocity > 127 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(PreparedAnalyticNote::new(
            [0; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
            0,
            silence,
        ))
    }
}

fn silence(
    _: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
    _: u64,
    _: u64,
    _: u64,
    _: &dyn DeviceResources,
) -> StereoFrame {
    [0.0; 2]
}

struct PreparedWavetableInstrument(PreparedWavetableInstrumentRuntime);

impl PreparedNativeInstrument for PreparedWavetableInstrument {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        if pitch > 127 || velocity > 127 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }

    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(self.0)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Factory(Bank),
    Imported(PreparedWavetableSource, Option<Bank>),
}

/// 100% inline fixed-storage factory for `hex.instrument.wavetable`.
/// Owns zero PCM buffers, zero `Arc`s, and zero heap children.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedWavetableInstrumentRuntime {
    source: Source,
    pub(super) mix: OscillatorMix,
    pub(super) output_sample_rate: u32,
    pub(super) table_position: f64,
    pub(super) master_gain: f64,
    pub(super) attack_frames: u64,
    pub(super) release_frames: u64,
    pub(super) steal_fade_frames: u64,
    pub(super) max_tail_frames: u64,
    pub(super) interpolation: WavetableInterpolation,
    pub(super) voice_limit: usize,
    pub(super) max_events: usize,
    pub(super) phase_steps: [Option<u64>; 128],
}

impl PreparedWavetableInstrumentRuntime {
    #[inline]
    pub(super) fn find_resource<'a>(
        &self,
        resources: &'a dyn DeviceResources,
    ) -> Option<Tables<'a>> {
        let (source, bank) = match self.source {
            Source::Factory(bank) => return resources.is_empty().then_some(Tables::Factory(bank)),
            Source::Imported(source, bank) => (source, bank),
        };
        let key = source.key();
        let limit = resources.len().min(MAX_DEVICE_ASSET_REFERENCES);
        (0..limit)
            .filter_map(|i| resources.get(i))
            .find(|view| key.matches(*view))
            .map(|view| {
                let size = source.layout().frame_size();
                let count = source.layout().table_count();
                match bank {
                    Some(bank) => Tables::Sample(view.pcm, size, count, bank),
                    None => Tables::Imported(view.pcm, size, count),
                }
            })
    }
}

impl PreparedMutableInstrumentRuntime for PreparedWavetableInstrumentRuntime {
    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS[..TARGET_COUNT]
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        WavetableDefinition::parameter_semantics(parameter)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn supports_note_pressure(&self) -> bool {
        true
    }

    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn runtime_version(&self) -> u32 {
        WAVETABLE_STATE_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<WavetableInstrumentRuntime>()
    }

    fn max_events_per_block(&self) -> usize {
        self.max_events
    }

    fn max_active_occurrences(&self) -> usize {
        self.voice_limit
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.max_tail_frames
    }

    fn steals_releasing_voices(&self) -> bool {
        true
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(WavetableInstrumentRuntime::new(*self))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
