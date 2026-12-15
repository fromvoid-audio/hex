//! Multisample device registration, metadata, control-side preparation, and
//! fixed-inline runtime factory.

use super::runtime::{MidiState, MultisampleInstrumentRuntime};
use super::state::MultisampleState;
use super::{
    DESCRIPTORS, GAIN, MAX_DEVICE_ASSET_REFERENCES, MAX_INSTRUMENT_EVENTS, MAX_SAMPLE_RATE,
    MAX_VELOCITY, MAX_VOICES, MAX_ZONES, MIN_SAMPLE_RATE, MIN_VELOCITY, MULTISAMPLE_STATE_VERSION,
    MULTISAMPLE_TYPE_ID, OVERLAP_POLICY, VOICE_LIMIT, map_multisample_error, overlap_from_u8,
    overlap_to_u8,
};
use crate::multisample::{
    MAX_EVENTS_PER_BLOCK, MultisampleLimits, PreparedMultisampleMap, SelectedZones,
    ZoneOverlapPolicy, ZoneSourceKey, select_matching_zones,
};
use hex_lattice::{
    DevicePreparationContext, DeviceResourceView, DeviceResources, MutableInstrumentRuntime,
    NativeInstrumentDefinition, NativeInstrumentRuntimeLimits, PreparedAnalyticNote,
    PreparedMutableInstrumentRuntime, PreparedNativeInstrument, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use std::any::Any;

pub static MULTISAMPLE_DEFINITION: MultisampleDefinition = MultisampleDefinition;

pub struct MultisampleDefinition;

impl MultisampleDefinition {
    pub(super) fn parameter_semantics(
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        use hex_lattice_contract::{ParameterModulation, ParameterSemantics};
        match parameter {
            GAIN => Some(ParameterSemantics {
                modulation: ParameterModulation::SampleRate,
                ..crate::parameter_binding::SCALAR_ENVELOPE
            }),
            _ => None,
        }
    }
}

impl NativeDeviceMetadata for MultisampleDefinition {
    fn type_id(&self) -> DeviceTypeId {
        MULTISAMPLE_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("multisample")
    }

    fn state_version(&self) -> u32 {
        MULTISAMPLE_STATE_VERSION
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
        MultisampleState::from_native(state)?;
        match parameter {
            GAIN => Ok(Self::parameter_semantics(parameter)),
            OVERLAP_POLICY | VOICE_LIMIT => Ok(None),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        MultisampleState::empty().to_native()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let authored = MultisampleState::from_native(state)?;
        if state.state_version() == MULTISAMPLE_STATE_VERSION {
            return Ok(state.clone());
        }
        authored.to_native()?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let authored = MultisampleState::from_native(state)?;
        match parameter {
            GAIN => Ok(ParameterValue::Float(authored.gain)),
            OVERLAP_POLICY => Ok(ParameterValue::Choice(u32::from(overlap_to_u8(
                authored.overlap_policy,
            )))),
            VOICE_LIMIT => Ok(ParameterValue::Float(f32::from(authored.voice_limit))),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let index = match parameter {
            GAIN => 0,
            OVERLAP_POLICY => 1,
            VOICE_LIMIT => 2,
            _ => return Err(DeviceContractError::UnknownParameter),
        };
        DESCRIPTORS[index].validate(value)?;
        let mut authored = MultisampleState::from_native(state)?;
        match (parameter, value) {
            (GAIN, ParameterValue::Float(v)) => authored.gain = v,
            (OVERLAP_POLICY, ParameterValue::Choice(raw)) => {
                let raw_u8 =
                    u8::try_from(raw).map_err(|_| DeviceContractError::InvalidParameterValue)?;
                authored.overlap_policy = overlap_from_u8(raw_u8)?;
            }
            (VOICE_LIMIT, ParameterValue::Float(v)) => {
                let rounded = v.round();
                if !rounded.is_finite() || rounded < 1.0 || rounded > MAX_VOICES as f32 {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                authored.voice_limit = rounded as u8;
            }
            _ => return Err(DeviceContractError::InvalidParameterValue),
        }
        authored
            .validate()
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        authored.to_native()?.with_host_metadata_from(state)
    }
}

impl NativeInstrumentDefinition for MultisampleDefinition {
    fn supports_modulation_bank(&self, state: &NativeDeviceState) -> bool {
        state.type_id() == NativeDeviceMetadata::type_id(self)
    }

    fn supports_per_note_pitch(&self) -> bool {
        true
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedMultisampleInstrumentRuntime>())
    }

    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        prepare_multisample(state, context, MAX_EVENTS_PER_BLOCK)
    }

    fn prepare_instrument_with_runtime_limits(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: NativeInstrumentRuntimeLimits,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        prepare_multisample(state, context, limits.max_events_per_block)
    }
}

fn prepare_multisample(
    state: &NativeDeviceState,
    context: &DevicePreparationContext<'_>,
    max_events: usize,
) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
    if !(1..=MAX_INSTRUMENT_EVENTS).contains(&max_events)
        || !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&context.sample_rate)
    {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let authored = MultisampleState::from_native(state)?;
    if authored.zones.is_empty() {
        if !context.resources.is_empty() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        return Ok(Box::new(EmptyMultisample));
    }
    // Every declared host asset reference must exist in the borrowed inventory.
    for reference in state.asset_references() {
        let Some(view) = context.resources.slot(reference.slot) else {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        };
        if view.identity.asset != reference.asset {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
    }
    let map_limits = MultisampleLimits {
        max_zones: MAX_ZONES,
        max_voices: usize::from(authored.voice_limit),
        max_events_per_block: max_events.min(MAX_EVENTS_PER_BLOCK),
        ..MultisampleLimits::DEFAULT
    };
    let map = PreparedMultisampleMap::prepare_on_control(
        &authored.zones,
        context.resources,
        context.sample_rate,
        context.tuning,
        authored.overlap_policy,
        map_limits,
    )
    .map_err(map_multisample_error)?;

    let mut zones = [None; MAX_ZONES];
    let mut max_tail_frames = 0_u64;
    let tuning_hz = *context.tuning.frequencies();
    for (index, &spec) in authored.zones.iter().enumerate() {
        let source = map
            .source_key(index)
            .ok_or(DeviceContractError::AssetResourcesUnavailable)?;
        let root_hz = tuning_hz[usize::from(spec.root_key)];
        let detune_ratio = 2.0_f64.powf(f64::from(spec.detune_cents) / 1200.0);
        let rate_ratio = f64::from(source.sample_rate()) / f64::from(context.sample_rate);
        let root_rate_scale = (detune_ratio * rate_ratio) / root_hz;
        let release_frames =
            (f64::from(spec.release_seconds) * f64::from(context.sample_rate)).round() as u64;
        max_tail_frames = max_tail_frames.max(release_frames);
        zones[index] = Some(InlinePreparedZone {
            low_key: spec.low_key,
            high_key: spec.high_key,
            low_velocity: spec.low_velocity,
            high_velocity: spec.high_velocity,
            root_key: spec.root_key,
            gain: f64::from(spec.gain),
            release_frames,
            root_rate_scale,
            source,
        });
    }

    let steal_fade_frames = ((u64::from(context.sample_rate) + 500) / 1000).max(1);
    max_tail_frames = max_tail_frames.max(steal_fade_frames);

    let factory = PreparedMultisampleInstrumentRuntime {
        output_sample_rate: context.sample_rate,
        overlap_policy: authored.overlap_policy,
        master_gain: f64::from(authored.gain),
        voice_limit: usize::from(authored.voice_limit),
        max_events,
        max_tail_frames,
        steal_fade_frames,
        zone_count: authored.zones.len(),
        tuning_hz,
        zones,
    };
    Ok(Box::new(PreparedMultisampleInstrument(factory)))
}

struct EmptyMultisample;

impl PreparedNativeInstrument for EmptyMultisample {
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

struct PreparedMultisampleInstrument(PreparedMultisampleInstrumentRuntime);

impl PreparedNativeInstrument for PreparedMultisampleInstrument {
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
        Ok(Some(Box::new(self.0.clone())))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct InlinePreparedZone {
    pub(super) low_key: u8,
    pub(super) high_key: u8,
    pub(super) low_velocity: u8,
    pub(super) high_velocity: u8,
    pub(super) root_key: u8,
    pub(super) gain: f64,
    pub(super) release_frames: u64,
    pub(super) root_rate_scale: f64,
    pub(super) source: ZoneSourceKey,
}

impl InlinePreparedZone {
    #[inline]
    const fn contains(self, key: u8, velocity: u8) -> bool {
        key >= self.low_key
            && key <= self.high_key
            && velocity >= self.low_velocity
            && velocity <= self.high_velocity
    }
}

/// 100% inline fixed-storage factory for `hex.instrument.multisample`.
/// Holds zero PCM buffers, zero `Arc`s, and zero heap allocations.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedMultisampleInstrumentRuntime {
    pub(super) output_sample_rate: u32,
    pub(super) overlap_policy: ZoneOverlapPolicy,
    pub(super) master_gain: f64,
    pub(super) voice_limit: usize,
    pub(super) max_events: usize,
    pub(super) max_tail_frames: u64,
    pub(super) steal_fade_frames: u64,
    pub(super) zone_count: usize,
    pub(super) tuning_hz: [f64; 128],
    pub(super) zones: [Option<InlinePreparedZone>; MAX_ZONES],
}

impl PreparedMultisampleInstrumentRuntime {
    #[inline]
    pub(super) fn select_zones(&self, key: u8, velocity: u8) -> SelectedZones {
        if key > 127 || !(MIN_VELOCITY..=MAX_VELOCITY).contains(&velocity) {
            return SelectedZones::default();
        }
        select_matching_zones(self.overlap_policy, key, self.zone_count, |idx| {
            self.zones[idx]
                .filter(|z| z.contains(key, velocity))
                .map(|z| z.root_key)
        })
        .unwrap_or_default()
    }
    #[inline]
    pub(super) fn zone_step(&self, zone_index: usize, key: u8) -> f64 {
        let Some(zone) = self.zones[zone_index] else {
            return 0.0;
        };
        self.tuning_hz[usize::from(key)] * zone.root_rate_scale
    }

    pub(super) fn resources_valid(&self, resources: &dyn DeviceResources) -> bool {
        let limit = resources.len().min(MAX_DEVICE_ASSET_REFERENCES);
        for index in 0..self.zone_count {
            let Some(zone) = self.zones[index] else {
                return false;
            };
            let found = resources
                .get(index)
                .is_some_and(|view| zone.source.matches(view))
                || (0..limit)
                    .filter_map(|i| resources.get(i))
                    .any(|view| zone.source.matches(view));
            if !found {
                return false;
            }
        }
        true
    }

    pub(super) fn resolve_zone_views<'a>(
        &self,
        resources: &'a dyn DeviceResources,
    ) -> Option<[Option<DeviceResourceView<'a>>; MAX_ZONES]> {
        let mut views = [None; MAX_ZONES];
        let limit = resources.len().min(MAX_DEVICE_ASSET_REFERENCES);
        for (index, (slot, zone)) in views
            .iter_mut()
            .zip(self.zones[..self.zone_count].iter())
            .enumerate()
        {
            let zone = (*zone)?;
            let view = resources
                .get(index)
                .filter(|view| zone.source.matches(*view))
                .or_else(|| {
                    (0..limit)
                        .filter_map(|i| resources.get(i))
                        .find(|view| zone.source.matches(*view))
                })?;
            *slot = Some(view);
        }
        Some(views)
    }
}

impl PreparedMutableInstrumentRuntime for PreparedMultisampleInstrumentRuntime {
    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS[..1]
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        MultisampleDefinition::parameter_semantics(parameter)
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
        MULTISAMPLE_STATE_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<MultisampleInstrumentRuntime>()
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
        Box::new(MultisampleInstrumentRuntime {
            prepared: self.clone(),
            active: [None; MAX_VOICES],
            fading: [None; MAX_VOICES],
            midi: MidiState::default(),
            last_gain: self.master_gain as f32,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
