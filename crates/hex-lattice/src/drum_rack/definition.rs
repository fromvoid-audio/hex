//! Drum Rack device definition, preparation, asset slot remapping, and runtime factory.

use super::delay::DrumCompensationDelay;
use super::effects::PreparedEffect;
use super::runtime::{DrumRackRuntime, PadRuntime, RoutedPadOccurrence};
use super::*;

pub(super) struct DrumRackAssetBindings {
    pub(super) outer_refs: Vec<DeviceAssetReference>,
    pub(super) per_pad_maps: Vec<Vec<(DeviceAssetSlot, DeviceAssetSlot)>>,
}

/// Zero-allocation stack view presenting one pad's expected child asset slots
/// backed by the host-retained outer `DeviceResources`.
pub(super) struct PadDeviceResources<'a> {
    pub(super) parent: &'a dyn DeviceResources,
    pub(super) mappings: &'a [(DeviceAssetSlot, DeviceAssetSlot)],
}

impl DeviceResources for PadDeviceResources<'_> {
    fn len(&self) -> usize {
        self.mappings.len()
    }

    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
        let &(outer_slot, child_slot) = self.mappings.get(index)?;
        let mut view = self.parent.slot(outer_slot)?;
        view.slot = child_slot;
        Some(view)
    }

    fn is_verified_finite(&self, index: usize) -> bool {
        let Some(&(outer_slot, _)) = self.mappings.get(index) else {
            return false;
        };
        let parent_len = self
            .parent
            .len()
            .min(hex_lattice_contract::MAX_DEVICE_ASSET_REFERENCES);
        (0..parent_len)
            .find(|&i| self.parent.get(i).is_some_and(|v| v.slot == outer_slot))
            .is_some_and(|i| self.parent.is_verified_finite(i))
    }
}

/// Native instrument definition for a bounded Drum Rack backed by an existing
/// child `NativeInstrumentRegistry`.
pub struct DrumRackDefinition<'a> {
    children: &'a NativeInstrumentRegistry<'a>,
    effects: Option<crate::NativeDeviceRegistry<'a>>,
}

impl<'a> DrumRackDefinition<'a> {
    pub fn new(children: &'a NativeInstrumentRegistry<'a>) -> Result<Self, DeviceContractError> {
        if children.definition(DRUM_RACK_TYPE_ID).is_some() {
            return Err(DeviceContractError::DuplicateDeviceType);
        }
        Ok(Self {
            children,
            effects: None,
        })
    }

    pub fn with_effects(mut self, effects: crate::NativeDeviceRegistry<'a>) -> Self {
        self.effects = Some(effects);
        self
    }

    /// Prepare a control-side multi-output Drum Rack factory whose pads are
    /// latency-aligned per native output port (`MAIN_STEREO`, and `AUX_STEREO`
    /// only when at least one active pad routes to it).
    pub fn prepare_multi_output_runtime(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
    ) -> Result<PreparedDrumRackMultiOutput, DeviceContractError> {
        let prepared = self.prepare_rack_inner(state, context, limits, true)?;
        Ok(PreparedDrumRackMultiOutput { inner: prepared })
    }

    fn prepare_rack(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        Ok(Box::new(
            self.prepare_rack_inner(state, context, limits, false)?,
        ))
    }

    fn prepare_rack_inner(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
        align_per_port: bool,
    ) -> Result<PreparedDrumRack, DeviceContractError> {
        context.validate_for(state)?;
        let spec = DrumRackSpec::decode_and_migrate_state(state)?;
        let bindings = spec.compute_asset_bindings()?;

        let mut prepared_pads: Vec<PreparedPadFactory> = Vec::new();
        let mut pad_latencies: Vec<u32> = Vec::new();

        let solo = spec
            .pads
            .iter()
            .any(|pad| pad.soloed && pad.state.is_some());
        for (pad, slot_map) in spec.pads.iter().zip(bindings.per_pad_maps) {
            let effects = pad
                .effects
                .iter()
                .filter(|fx| !fx.bypassed)
                .map(|state| {
                    PreparedEffect::prepare(
                        self.effects
                            .ok_or(DeviceContractError::UnsupportedProcessingClass)?,
                        state,
                        context,
                    )
                })
                .collect::<Result<Box<[_]>, _>>()?;
            if pad.muted || (solo && !pad.soloed) {
                continue;
            }
            let Some(child_state) = &pad.state else {
                continue;
            };
            let pad_resources = PadDeviceResources {
                parent: context.resources,
                mappings: &slot_map,
            };
            let pad_context = DevicePreparationContext {
                sample_rate: context.sample_rate,
                tuning: context.tuning,
                resources: &pad_resources,
            };
            let prepared_inst = match limits {
                Some(child_limits) => self.children.prepare_instrument_with_runtime_limits(
                    child_state,
                    &pad_context,
                    child_limits,
                )?,
                None => self
                    .children
                    .prepare_instrument(child_state, &pad_context)?,
            };
            let latency = prepared_inst.algorithmic_latency_frames().unwrap_or(0);
            let mut factory = match prepared_inst.prepare_mutable_runtime()? {
                Some(factory) => factory,
                None => Box::new(super::analytic::Bank::prepare(
                    prepared_inst.as_ref(),
                    pad.play_note,
                )?),
            };
            factory.bind_fixed_pitch(pad.play_note);
            let child_latency = factory.algorithmic_latency_frames().unwrap_or(latency);
            if child_latency > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            pad_latencies.push(child_latency);
            prepared_pads.push(PreparedPadFactory {
                pad_id: pad.pad_id,
                device_id: pad.device_id,
                receive_note: pad.receive_note,
                play_note: pad.play_note,
                choke_group: pad.choke_group,
                gain: pad.gain,
                output_port: pad.output_port,
                compensation_delay_frames: 0,
                asset_slot_map: slot_map,
                factory,
                effects,
            });
        }

        let has_aux_port = prepared_pads
            .iter()
            .any(|pad| pad.output_port == NativeOutputPortId::AUX_STEREO);
        let main_port_latency = prepared_pads
            .iter()
            .zip(&pad_latencies)
            .filter(|(pad, _)| pad.output_port == NativeOutputPortId::MAIN_STEREO)
            .map(|(_, &lat)| lat)
            .max()
            .unwrap_or(0);
        let aux_port_latency = prepared_pads
            .iter()
            .zip(&pad_latencies)
            .filter(|(pad, _)| pad.output_port == NativeOutputPortId::AUX_STEREO)
            .map(|(_, &lat)| lat)
            .max()
            .unwrap_or(0);
        let rack_latency_frames = main_port_latency.max(aux_port_latency);
        if rack_latency_frames > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        for (pad, latency) in prepared_pads.iter_mut().zip(&pad_latencies) {
            let target_latency = if align_per_port {
                if pad.output_port == NativeOutputPortId::AUX_STEREO {
                    aux_port_latency
                } else {
                    main_port_latency
                }
            } else {
                rack_latency_frames
            };
            let comp = target_latency.saturating_sub(*latency);
            if comp > DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            pad.compensation_delay_frames = comp;
        }

        let port_count = if has_aux_port { 2 } else { 1 };
        let reported_main_latency = if align_per_port {
            main_port_latency
        } else {
            rack_latency_frames
        };
        let reported_aux_latency = if align_per_port {
            aux_port_latency
        } else {
            rack_latency_frames
        };
        let port_descriptors = [
            NativeOutputPortDescriptor {
                id: NativeOutputPortId::MAIN_STEREO,
                label: "main",
                layout: NativeOutputChannelLayout::Stereo,
                algorithmic_latency_frames: reported_main_latency,
            },
            NativeOutputPortDescriptor {
                id: NativeOutputPortId::AUX_STEREO,
                label: "aux",
                layout: NativeOutputChannelLayout::Stereo,
                algorithmic_latency_frames: reported_aux_latency,
            },
        ];

        let mut max_events = DRUM_RACK_MAX_EVENTS_PER_BLOCK;
        let mut max_active = DRUM_RACK_MAX_ACTIVE_OCCURRENCES;
        let mut max_tail = 0_u64;
        let mut supports_gain = true;
        let mut supports_active_ids = true;
        let mut steals_releasing = true;
        let any_active = !prepared_pads.is_empty();

        for pad in &prepared_pads {
            max_events = max_events.min(pad.factory.max_events_per_block());
            max_active = max_active.min(pad.factory.max_active_occurrences());
            let pad_tail = pad
                .factory
                .max_release_tail_frames()
                .checked_add(u64::from(pad.compensation_delay_frames))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let pad_tail = pad
                .effects
                .iter()
                .try_fold(pad_tail, |sum, fx| sum.checked_add(fx.tail))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            max_tail = max_tail.max(pad_tail);
            supports_gain &= pad.factory.supports_occurrence_gain();
            supports_active_ids &= pad.factory.supports_active_occurrence_ids();
            steals_releasing &= pad.factory.steals_releasing_voices();
        }

        if !any_active {
            supports_gain = true;
            supports_active_ids = true;
            steals_releasing = false;
        }
        if max_events == 0 || max_active == 0 {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        // Exact control-allocated runtime storage calculation matching fixed_storage_bytes().
        let pads_vec_bytes = prepared_pads
            .len()
            .checked_mul(std::mem::size_of::<PadRuntime>())
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        let chunk_events_bytes = max_events
            .checked_mul(std::mem::size_of::<NativeInstrumentEvent>())
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        let mut twin_bytes = std::mem::size_of::<DrumRackRuntime>()
            .checked_add(PadSignals::bytes(signal_capacity(&prepared_pads)))
            .and_then(|n| n.checked_add(pads_vec_bytes))
            .and_then(|sum| sum.checked_add(chunk_events_bytes))
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;

        for pad in &prepared_pads {
            let delay_bytes = usize::try_from(pad.compensation_delay_frames)
                .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?
                .checked_mul(std::mem::size_of::<StereoFrame>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let scratch_events_bytes = max_events
                .checked_mul(std::mem::size_of::<NativeInstrumentEvent>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let slot_map_bytes = pad
                .asset_slot_map
                .len()
                .checked_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            for fx in &pad.effects {
                twin_bytes = twin_bytes
                    .checked_add(fx.runtime_bytes())
                    .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            }
            twin_bytes = twin_bytes
                .checked_add(pad.factory.declared_twin_bytes())
                .and_then(|sum| sum.checked_add(delay_bytes))
                .and_then(|sum| sum.checked_add(scratch_events_bytes))
                .and_then(|sum| sum.checked_add(slot_map_bytes))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        }

        if let Some(host_limits) = limits {
            let pair_bytes = twin_bytes
                .checked_mul(2)
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            if pair_bytes > host_limits.max_pair_bytes
                || max_tail > host_limits.max_tail_frames
                || max_events > host_limits.max_events_per_block
                || max_active > host_limits.max_active_occurrences
            {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
        }

        Ok(PreparedDrumRack {
            rack_id: spec.rack_id,
            gain: spec.gain,
            sample_rate: context.sample_rate,
            rack_latency_frames,
            port_descriptors,
            port_count,
            max_events_per_block: max_events,
            max_active_occurrences: max_active,
            max_release_tail_frames: max_tail,
            declared_twin_bytes: twin_bytes,
            supports_occurrence_gain: supports_gain,
            supports_active_occurrence_ids: supports_active_ids,
            steals_releasing_voices: steals_releasing,
            pads: Arc::new(prepared_pads),
        })
    }
}

impl NativeDeviceMetadata for DrumRackDefinition<'_> {
    fn type_id(&self) -> DeviceTypeId {
        DRUM_RACK_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("drum rack")
    }

    fn state_version(&self) -> u32 {
        DRUM_RACK_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        DrumRackSpec::decode_and_migrate_state(state)?;
        if parameter == PARAM_DRUM_RACK_GAIN {
            Ok(Some(DRUM_RACK_GAIN_SEMANTICS))
        } else {
            Err(DeviceContractError::UnknownParameter)
        }
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let Some(rack_id) = NonZeroU64::new(1) else {
            return Err(DeviceContractError::InvalidId);
        };
        DrumRackSpec::empty_grid(rack_id, 36, 16)?.encode_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = DrumRackSpec::decode_and_migrate_state(state)?;
        for pad in &mut spec.pads {
            for effect in &mut pad.effects {
                effect.state = self
                    .effects
                    .ok_or(DeviceContractError::UnsupportedProcessingClass)?
                    .migrate_state(&effect.state)?;
            }
            if let Some(child) = &pad.state {
                pad.state = Some(self.children.migrate_state(child)?);
            }
        }
        spec.encode_state()?
            .with_input_gain_millidb(state.input_gain_millidb())?
            .with_output_gain_millidb(state.output_gain_millidb())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let spec = DrumRackSpec::decode_and_migrate_state(state)?;
        match parameter {
            PARAM_DRUM_RACK_GAIN => Ok(ParameterValue::Float(spec.gain)),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = DrumRackSpec::decode_and_migrate_state(state)?;
        match (parameter, value) {
            (PARAM_DRUM_RACK_GAIN, ParameterValue::Float(v))
                if v.is_finite() && (0.0..=DRUM_RACK_MAX_PAD_GAIN).contains(&v) =>
            {
                spec.gain = v;
            }
            (PARAM_DRUM_RACK_GAIN, _) => return Err(DeviceContractError::InvalidParameterValue),
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        spec.encode_state()?
            .with_input_gain_millidb(state.input_gain_millidb())?
            .with_output_gain_millidb(state.output_gain_millidb())
    }
}

impl NativeInstrumentDefinition for DrumRackDefinition<'_> {
    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedDrumRackRuntime>())
    }

    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        self.prepare_rack(state, context, None)
    }

    fn prepare_instrument_with_runtime_limits(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: NativeInstrumentRuntimeLimits,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        self.prepare_rack(state, context, Some(limits))
    }
}

struct PreparedPadFactory {
    pad_id: NonZeroU64,
    device_id: NonZeroU64,
    receive_note: u8,
    play_note: u8,
    choke_group: Option<NonZeroU8>,
    gain: f32,
    output_port: NativeOutputPortId,
    compensation_delay_frames: u32,
    asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    factory: Box<dyn PreparedMutableInstrumentRuntime>,
    effects: Box<[PreparedEffect]>,
}

/// Control-prepared multi-output Drum Rack factory exposing exact non-decorative
/// native output port descriptors (`MAIN_STEREO`, plus `AUX_STEREO` when used)
/// and creating a zero-allocation `DrumRackRuntime`.
pub struct PreparedDrumRackMultiOutput {
    inner: PreparedDrumRack,
}

impl PreparedDrumRackMultiOutput {
    pub fn output_port_descriptors(&self) -> &[NativeOutputPortDescriptor] {
        &self.inner.port_descriptors[..self.inner.port_count]
    }

    pub const fn declared_twin_bytes(&self) -> usize {
        self.inner.declared_twin_bytes
    }

    pub fn create_runtime(&self) -> DrumRackRuntime {
        self.inner.create_runtime_inner()
    }

    /// Construct a multi-output rack with the exact admitted track inventory.
    pub fn create_runtime_with_resources(
        &self,
        resources: &dyn DeviceResources,
    ) -> Result<DrumRackRuntime, NativeInstrumentRuntimeError> {
        self.inner.bind_runtime(resources)
    }
}

struct PreparedDrumRack {
    rack_id: NonZeroU64,
    gain: f32,
    sample_rate: u32,
    rack_latency_frames: u32,
    port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    port_count: usize,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    pads: Arc<Vec<PreparedPadFactory>>,
}

fn signal_capacity(pads: &[PreparedPadFactory]) -> usize {
    pads.iter()
        .map(|pad| pad.effects.iter().filter(|fx| fx.is_filter()).count())
        .max()
        .unwrap_or(0)
}

impl PreparedDrumRack {
    fn create_runtime_inner(&self) -> DrumRackRuntime {
        self.build_runtime(|pad| Ok::<_, std::convert::Infallible>(pad.factory.create_runtime()))
            .unwrap_or_else(|never| match never {})
    }

    // Recreate the same slot mapping used at preparation for each twin.
    // If any child refuses its inventory, drop the partial rack on control.
    fn bind_runtime(
        &self,
        resources: &dyn DeviceResources,
    ) -> Result<DrumRackRuntime, NativeInstrumentRuntimeError> {
        let runtime = self.build_runtime(|pad| {
            pad.factory
                .create_runtime_with_resources(&PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                })
        })?;
        runtime.validate_effects()?;
        Ok(runtime)
    }

    fn build_runtime<E>(
        &self,
        mut child: impl FnMut(&PreparedPadFactory) -> Result<Box<dyn MutableInstrumentRuntime>, E>,
    ) -> Result<DrumRackRuntime, E> {
        let mut pads = Vec::with_capacity(self.pads.len());
        let mut note_to_pad = [None; 128];

        for (index, prepared) in self.pads.iter().enumerate() {
            let delay = if prepared.compensation_delay_frames > 0 {
                Some(DrumCompensationDelay::new_on_control(
                    prepared.compensation_delay_frames as usize,
                ))
            } else {
                None
            };
            let mut asset_slot_map = Vec::with_capacity(prepared.asset_slot_map.len());
            asset_slot_map.extend_from_slice(&prepared.asset_slot_map);
            let event_scratch = vec![
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 1,
                };
                self.max_events_per_block
            ];
            let port_index = if prepared.output_port == NativeOutputPortId::AUX_STEREO {
                1
            } else {
                0
            };
            note_to_pad[usize::from(prepared.receive_note)] = Some(index as u8);
            pads.push(PadRuntime {
                pad_id: prepared.pad_id,
                device_id: prepared.device_id,
                receive_note: prepared.receive_note,
                play_note: prepared.play_note,
                choke_group: prepared.choke_group,
                gain: prepared.gain,
                output_port: prepared.output_port,
                port_index,
                compensation_delay_frames: prepared.compensation_delay_frames,
                asset_slot_map,
                runtime: child(prepared)?,
                effects: prepared
                    .effects
                    .iter()
                    .map(PreparedEffect::create)
                    .collect(),
                delay,
                event_scratch,
                event_len: 0,
            });
        }

        let chunk_events = vec![
            NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            };
            self.max_events_per_block
        ];

        Ok(DrumRackRuntime {
            effects_available: pads
                .iter()
                .flat_map(|p| p.effects.iter())
                .all(|fx| fx.available()),
            signals: PadSignals::new(signal_capacity(&self.pads)),
            rack_id: self.rack_id,
            gain: self.gain,
            last_gain: self.gain,
            sample_rate: self.sample_rate,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            pads,
            note_to_pad,
            routed: [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            routed_len: 0,
            chunk_events,
            pad_scratch: [[0.0; 2]; DRUM_RACK_CHUNK_FRAMES],
            scratch_dirty_len: 0,
        })
    }
}

impl PreparedNativeInstrument for PreparedDrumRack {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.rack_latency_frames)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedDrumRackRuntime {
            rack_id: self.rack_id,
            gain: self.gain,
            sample_rate: self.sample_rate,
            rack_latency_frames: self.rack_latency_frames,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            max_active_occurrences: self.max_active_occurrences,
            max_release_tail_frames: self.max_release_tail_frames,
            declared_twin_bytes: self.declared_twin_bytes,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            steals_releasing_voices: self.steals_releasing_voices,
            pads: Arc::clone(&self.pads),
        })))
    }
}

struct PreparedDrumRackRuntime {
    rack_id: NonZeroU64,
    gain: f32,
    sample_rate: u32,
    rack_latency_frames: u32,
    port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    port_count: usize,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    pads: Arc<Vec<PreparedPadFactory>>,
}

pub(super) struct DrumRackRetargetProof {
    pub(super) rack_id: NonZeroU64,
    pub(super) sample_rate: u32,
}

impl DrumRackRuntime {
    /// Control-side ceiling for the shared pad table, mappings and child factories.
    /// PCM is owned and charged separately by the resource provider.
    pub const FACTORY_BACKING_LIMIT: usize = DRUM_RACK_MAX_PADS * 128 * 1024;
    pub const RETARGET_BYTES: usize = size_of::<DrumRackRetargetProof>();

    /// Charge the complete shared table conservatively to each retained rack.
    /// Only known analytic banks and explicitly inline child factories qualify.
    pub fn resource_factory_bytes(
        factory: &dyn PreparedMutableInstrumentRuntime,
        bound: usize,
    ) -> Option<usize> {
        let rack = factory.as_any().downcast_ref::<PreparedDrumRackRuntime>()?;
        let inline = size_of::<PreparedDrumRackRuntime>();
        if inline != size_of_val(factory) || inline > bound {
            return None;
        }
        let arc_header = 2 * size_of::<usize>();
        let mut bytes = arc_header + size_of::<Vec<PreparedPadFactory>>();
        bytes = bytes.checked_add(
            rack.pads
                .capacity()
                .checked_mul(size_of::<PreparedPadFactory>())?,
        )?;
        for pad in rack.pads.iter() {
            bytes = bytes.checked_add(pad.asset_slot_map.capacity().checked_mul(size_of::<(
                DeviceAssetSlot,
                DeviceAssetSlot,
            )>(
            ))?)?;
            bytes = bytes.checked_add(size_of_val(pad.effects.as_ref()))?;
            for fx in &pad.effects {
                bytes = bytes.checked_add(fx.factory_bytes)?;
            }
            let child = pad.factory.as_ref();
            bytes = bytes.checked_add(size_of_val(child))?;
            if let Some(bank) = child.as_any().downcast_ref::<super::analytic::Bank>() {
                bytes = bytes
                    .checked_add(arc_header)?
                    .checked_add(size_of_val(bank.notes.as_ref()))?;
            } else if child.resource_factory_inline_bytes() != Some(size_of_val(child)) {
                return None;
            }
        }
        (bytes <= Self::FACTORY_BACKING_LIMIT).then_some(inline + bytes)
    }

    /// The rack proof owns only the target rack identity and sample rate.
    pub fn history_retarget_inline_bytes(
        factory: &dyn PreparedMutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> Option<usize> {
        let rack = factory.as_any().downcast_ref::<PreparedDrumRackRuntime>()?;
        let target = proof.as_any().downcast_ref::<DrumRackRetargetProof>()?;
        (proof.type_id() == std::any::TypeId::of::<DrumRackRetargetProof>()
            && size_of_val(proof) == Self::RETARGET_BYTES
            && proof.declared_fixed_storage_bytes() == Self::RETARGET_BYTES
            && target.rack_id == rack.rack_id
            && target.sample_rate == rack.sample_rate)
            .then_some(Self::RETARGET_BYTES)
    }
}

impl PreparedInstrumentHistoryRetarget for DrumRackRetargetProof {
    fn declared_fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) const DRUM_RACK_GAIN_SEMANTICS: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        access: hex_lattice_contract::ParameterAccess::ReadWrite,
        normalization: hex_lattice_contract::ParameterNormalization::Linear,
        stepping: hex_lattice_contract::ParameterStepping::Continuous,
        automation: hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::None,
        change_impact: hex_lattice_contract::ParameterChangeImpact::ValueOnly,
    };

impl PreparedDrumRackRuntime {
    fn prepared(&self) -> PreparedDrumRack {
        PreparedDrumRack {
            rack_id: self.rack_id,
            gain: self.gain,
            sample_rate: self.sample_rate,
            rack_latency_frames: self.rack_latency_frames,
            port_descriptors: self.port_descriptors,
            port_count: self.port_count,
            max_events_per_block: self.max_events_per_block,
            max_active_occurrences: self.max_active_occurrences,
            max_release_tail_frames: self.max_release_tail_frames,
            declared_twin_bytes: self.declared_twin_bytes,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            steals_releasing_voices: self.steals_releasing_voices,
            pads: Arc::clone(&self.pads),
        }
    }
}

impl PreparedMutableInstrumentRuntime for PreparedDrumRackRuntime {
    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        (parameter == PARAM_DRUM_RACK_GAIN).then_some(DRUM_RACK_GAIN_SEMANTICS)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        self.supports_active_occurrence_ids
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.supports_occurrence_gain
    }

    fn steals_releasing_voices(&self) -> bool {
        self.steals_releasing_voices
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.rack_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        DRUM_RACK_RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        self.declared_twin_bytes
    }

    fn max_events_per_block(&self) -> usize {
        self.max_events_per_block
    }

    fn max_active_occurrences(&self) -> usize {
        self.max_active_occurrences
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.max_release_tail_frames
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(self.prepared().create_runtime_inner())
    }

    fn create_runtime_with_resources(
        &self,
        resources: &dyn DeviceResources,
    ) -> Result<Box<dyn MutableInstrumentRuntime>, NativeInstrumentRuntimeError> {
        Ok(Box::new(self.prepared().bind_runtime(resources)?))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            DrumRackRetargetProof {
                rack_id: self.rack_id,
                sample_rate: self.sample_rate,
            },
        )))
    }
}
