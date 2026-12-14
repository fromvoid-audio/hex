use super::*;

/// Zero-allocation stack view presenting one Instrument Rack branch's expected
/// child asset slots backed by the host-retained outer `DeviceResources`.
pub(super) struct BranchDeviceResources<'a> {
    pub(super) parent: &'a dyn DeviceResources,
    pub(super) mappings: &'a [(DeviceAssetSlot, DeviceAssetSlot)],
}

impl DeviceResources for BranchDeviceResources<'_> {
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
        let parent_len = self.parent.len().min(MAX_DEVICE_ASSET_REFERENCES);
        (0..parent_len)
            .find(|&i| self.parent.get(i).is_some_and(|v| v.slot == outer_slot))
            .is_some_and(|i| self.parent.is_verified_finite(i))
    }
}

/// Registered native Instrument Rack definition delegating child preparation
/// directly to an existing `NativeInstrumentRegistry` (no parallel registry).
pub struct InstrumentRackDefinition<'a> {
    children: NativeInstrumentRegistry<'a>,
}

impl<'a> InstrumentRackDefinition<'a> {
    pub fn new(children: NativeInstrumentRegistry<'a>) -> Result<Self, DeviceContractError> {
        if children.definition(INSTRUMENT_RACK_TYPE_ID).is_some() {
            return Err(DeviceContractError::DuplicateDeviceType);
        }
        Ok(Self { children })
    }

    fn prepare_rack(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        context.validate_for(state)?;
        let spec = InstrumentRackSpec::decode_and_migrate_state(state)?;
        self.prepare_spec_at_depth(&spec, context, limits, 1)
    }

    fn migrate_spec_at_depth(
        &self,
        spec: &mut InstrumentRackSpec,
        depth: usize,
    ) -> Result<(), DeviceContractError> {
        if depth == 0 || depth > INSTRUMENT_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        for branch in &mut spec.branches {
            if let Some(child) = &branch.state {
                if child.type_id() == INSTRUMENT_RACK_TYPE_ID {
                    if depth >= INSTRUMENT_RACK_MAX_DEPTH {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    let mut nested = InstrumentRackSpec::decode_and_migrate_state(child)?;
                    self.migrate_spec_at_depth(&mut nested, depth + 1)?;
                    branch.state = Some(
                        nested
                            .encode_state()?
                            .with_input_gain_millidb(child.input_gain_millidb())?
                            .with_output_gain_millidb(child.output_gain_millidb())?,
                    );
                } else {
                    branch.state = Some(self.children.migrate_state(child)?);
                }
            }
        }
        Ok(())
    }

    fn prepare_spec_at_depth(
        &self,
        spec: &InstrumentRackSpec,
        context: &DevicePreparationContext<'_>,
        limits: Option<NativeInstrumentRuntimeLimits>,
        depth: usize,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        if depth == 0 || depth > INSTRUMENT_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let bindings = spec.compute_asset_bindings()?;
        let mut prepared_branches: [Option<PreparedBranchFactory>; INSTRUMENT_RACK_BRANCH_COUNT] =
            [None, None];
        let mut branch_latencies = [0_u32; INSTRUMENT_RACK_BRANCH_COUNT];

        for (index, (branch, slot_map)) in spec
            .branches
            .iter()
            .zip(bindings.per_branch_maps)
            .enumerate()
        {
            let Some(child_state) = &branch.state else {
                continue;
            };
            let branch_resources = BranchDeviceResources {
                parent: context.resources,
                mappings: &slot_map,
            };
            let branch_context = DevicePreparationContext {
                sample_rate: context.sample_rate,
                tuning: context.tuning,
                resources: &branch_resources,
            };
            let prepared_inst = if child_state.type_id() == INSTRUMENT_RACK_TYPE_ID {
                if depth >= INSTRUMENT_RACK_MAX_DEPTH {
                    return Err(DeviceContractError::UnsupportedProcessingClass);
                }
                let nested_spec = InstrumentRackSpec::decode_and_migrate_state(child_state)?;
                self.prepare_spec_at_depth(&nested_spec, &branch_context, limits, depth + 1)?
            } else {
                match limits {
                    Some(host_limits) => self.children.prepare_instrument_with_runtime_limits(
                        child_state,
                        &branch_context,
                        host_limits,
                    )?,
                    None => self
                        .children
                        .prepare_instrument(child_state, &branch_context)?,
                }
            };
            let factory = prepared_inst
                .prepare_mutable_runtime()?
                .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
            if branch.zone.has_fade() && !factory.supports_occurrence_gain() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            let latency = factory
                .algorithmic_latency_frames()
                .or_else(|| prepared_inst.algorithmic_latency_frames())
                .unwrap_or(0);
            branch_latencies[index] = latency;
            prepared_branches[index] = Some(PreparedBranchFactory {
                branch_id: branch.branch_id,
                device_id: branch.device_id,
                gain: branch.gain,
                bypassed: branch.bypassed,
                zone: branch.zone,
                compensation_delay_frames: 0,
                asset_slot_map: slot_map,
                factory,
            });
        }

        let active_lat_a = prepared_branches[0]
            .as_ref()
            .filter(|b| !b.bypassed)
            .map_or(0, |_| branch_latencies[0]);
        let active_lat_b = prepared_branches[1]
            .as_ref()
            .filter(|b| !b.bypassed)
            .map_or(0, |_| branch_latencies[1]);
        let rack_latency_frames = active_lat_a.max(active_lat_b);
        if rack_latency_frames > INSTRUMENT_RACK_MAX_COMPENSATION_DELAY_FRAMES {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }

        for (index, slot) in prepared_branches.iter_mut().enumerate() {
            if let Some(branch) = slot.as_mut()
                && !branch.bypassed
            {
                let comp = rack_latency_frames.saturating_sub(branch_latencies[index]);
                if comp > INSTRUMENT_RACK_MAX_COMPENSATION_DELAY_FRAMES {
                    return Err(DeviceContractError::RuntimeBudgetExceeded);
                }
                branch.compensation_delay_frames = comp;
            }
        }

        let mut max_events = INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK;
        let mut max_active = INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES;
        let mut max_tail = 0_u64;
        let mut supports_gain = true;
        let mut supports_active_ids = true;
        let mut steals_releasing = true;
        let mut any_active = false;
        let mut twin_bytes = std::mem::size_of::<InstrumentRackRuntime>();

        for branch in prepared_branches.iter().flatten() {
            if branch.bypassed {
                continue;
            }
            any_active = true;
            max_events = max_events.min(branch.factory.max_events_per_block());
            max_active = max_active.min(branch.factory.max_active_occurrences());
            let branch_tail = branch
                .factory
                .max_release_tail_frames()
                .checked_add(u64::from(branch.compensation_delay_frames))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            max_tail = max_tail.max(branch_tail);
            supports_gain &= branch.factory.supports_occurrence_gain();
            supports_active_ids &= branch.factory.supports_active_occurrence_ids();
            steals_releasing &= branch.factory.steals_releasing_voices();
            let delay_bytes = usize::try_from(branch.compensation_delay_frames)
                .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?
                .checked_mul(std::mem::size_of::<StereoFrame>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            let map_bytes = branch
                .asset_slot_map
                .len()
                .checked_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            twin_bytes = twin_bytes
                .checked_add(branch.factory.declared_twin_bytes())
                .and_then(|sum| sum.checked_add(delay_bytes))
                .and_then(|sum| sum.checked_add(map_bytes))
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        }

        if !any_active {
            supports_gain = true;
            supports_active_ids = true;
            steals_releasing = false;
        }
        if max_events == 0 || max_active == 0 {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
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

        Ok(Box::new(PreparedInstrumentRack {
            rack_id: spec.rack_id,
            overlap_policy: spec.overlap_policy,
            sample_rate: context.sample_rate,
            rack_latency_frames,
            max_events_per_block: max_events,
            max_active_occurrences: max_active,
            max_release_tail_frames: max_tail,
            declared_twin_bytes: twin_bytes,
            supports_occurrence_gain: supports_gain,
            supports_active_occurrence_ids: supports_active_ids,
            steals_releasing_voices: steals_releasing,
            branches: std::sync::Arc::new(prepared_branches),
        }))
    }
}

impl NativeDeviceMetadata for InstrumentRackDefinition<'_> {
    fn type_id(&self) -> DeviceTypeId {
        INSTRUMENT_RACK_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("instrument rack")
    }

    fn state_version(&self) -> u32 {
        INSTRUMENT_RACK_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let Some(rack_id) = NonZeroU64::new(1) else {
            return Err(DeviceContractError::InvalidId);
        };
        let Some(branch_1) = NonZeroU64::new(1) else {
            return Err(DeviceContractError::InvalidId);
        };
        let Some(branch_2) = NonZeroU64::new(2) else {
            return Err(DeviceContractError::InvalidId);
        };
        let Some(dev_1) = NonZeroU64::new(1) else {
            return Err(DeviceContractError::InvalidId);
        };
        let Some(dev_2) = NonZeroU64::new(2) else {
            return Err(DeviceContractError::InvalidId);
        };
        InstrumentRackSpec {
            rack_id,
            overlap_policy: InstrumentRackOverlapPolicy::Layer,
            branches: [
                InstrumentRackBranchSpec {
                    branch_id: branch_1,
                    device_id: dev_1,
                    gain: 1.0,
                    bypassed: false,
                    zone: InstrumentRackZone::default(),
                    state: None,
                },
                InstrumentRackBranchSpec {
                    branch_id: branch_2,
                    device_id: dev_2,
                    gain: 1.0,
                    bypassed: false,
                    zone: InstrumentRackZone::default(),
                    state: None,
                },
            ],
        }
        .encode_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = InstrumentRackSpec::decode_and_migrate_state(state)?;
        self.migrate_spec_at_depth(&mut spec, 1)?;
        spec.encode_state()?
            .with_input_gain_millidb(state.input_gain_millidb())?
            .with_output_gain_millidb(state.output_gain_millidb())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let spec = InstrumentRackSpec::decode_and_migrate_state(state)?;
        match parameter {
            PARAM_BRANCH_1_GAIN => Ok(ParameterValue::Float(spec.branches[0].gain)),
            PARAM_BRANCH_1_BYPASS => Ok(ParameterValue::Bool(spec.branches[0].bypassed)),
            PARAM_BRANCH_2_GAIN => Ok(ParameterValue::Float(spec.branches[1].gain)),
            PARAM_BRANCH_2_BYPASS => Ok(ParameterValue::Bool(spec.branches[1].bypassed)),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = InstrumentRackSpec::decode_and_migrate_state(state)?;
        match (parameter, value) {
            (PARAM_BRANCH_1_GAIN, ParameterValue::Float(v))
                if v.is_finite() && (0.0..=INSTRUMENT_RACK_MAX_BRANCH_GAIN).contains(&v) =>
            {
                spec.branches[0].gain = v;
            }
            (PARAM_BRANCH_1_BYPASS, ParameterValue::Bool(v)) => {
                spec.branches[0].bypassed = v;
            }
            (PARAM_BRANCH_2_GAIN, ParameterValue::Float(v))
                if v.is_finite() && (0.0..=INSTRUMENT_RACK_MAX_BRANCH_GAIN).contains(&v) =>
            {
                spec.branches[1].gain = v;
            }
            (PARAM_BRANCH_2_BYPASS, ParameterValue::Bool(v)) => {
                spec.branches[1].bypassed = v;
            }
            (
                PARAM_BRANCH_1_GAIN
                | PARAM_BRANCH_1_BYPASS
                | PARAM_BRANCH_2_GAIN
                | PARAM_BRANCH_2_BYPASS,
                _,
            ) => return Err(DeviceContractError::InvalidParameterValue),
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        spec.encode_state()?
            .with_input_gain_millidb(state.input_gain_millidb())?
            .with_output_gain_millidb(state.output_gain_millidb())
    }
}

impl NativeInstrumentDefinition for InstrumentRackDefinition<'_> {
    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(std::mem::size_of::<PreparedInstrumentRackRuntime>())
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

struct PreparedBranchFactory {
    branch_id: NonZeroU64,
    device_id: NonZeroU64,
    gain: f32,
    bypassed: bool,
    zone: InstrumentRackZone,
    compensation_delay_frames: u32,
    asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    factory: Box<dyn PreparedMutableInstrumentRuntime>,
}

struct PreparedInstrumentRack {
    rack_id: NonZeroU64,
    overlap_policy: InstrumentRackOverlapPolicy,
    sample_rate: u32,
    rack_latency_frames: u32,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    branches: std::sync::Arc<[Option<PreparedBranchFactory>; INSTRUMENT_RACK_BRANCH_COUNT]>,
}

impl PreparedNativeInstrument for PreparedInstrumentRack {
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
        Ok(Some(Box::new(PreparedInstrumentRackRuntime {
            rack_id: self.rack_id,
            overlap_policy: self.overlap_policy,
            sample_rate: self.sample_rate,
            rack_latency_frames: self.rack_latency_frames,
            max_events_per_block: self.max_events_per_block,
            max_active_occurrences: self.max_active_occurrences,
            max_release_tail_frames: self.max_release_tail_frames,
            declared_twin_bytes: self.declared_twin_bytes,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            steals_releasing_voices: self.steals_releasing_voices,
            branches: std::sync::Arc::clone(&self.branches),
        })))
    }
}

struct PreparedInstrumentRackRuntime {
    rack_id: NonZeroU64,
    overlap_policy: InstrumentRackOverlapPolicy,
    sample_rate: u32,
    rack_latency_frames: u32,
    max_events_per_block: usize,
    max_active_occurrences: usize,
    max_release_tail_frames: u64,
    declared_twin_bytes: usize,
    supports_occurrence_gain: bool,
    supports_active_occurrence_ids: bool,
    steals_releasing_voices: bool,
    branches: std::sync::Arc<[Option<PreparedBranchFactory>; INSTRUMENT_RACK_BRANCH_COUNT]>,
}

pub(super) struct InstrumentRackZoneRetargetProof {
    pub(super) rack_id: NonZeroU64,
    pub(super) sample_rate: u32,
}

impl PreparedInstrumentHistoryRetarget for InstrumentRackZoneRetargetProof {
    fn declared_fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl PreparedMutableInstrumentRuntime for PreparedInstrumentRackRuntime {
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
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
        INSTRUMENT_RACK_RUNTIME_VERSION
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
        let mut branch_runtimes: [Option<BranchRuntime>; INSTRUMENT_RACK_BRANCH_COUNT] =
            [None, None];
        for (index, slot) in self.branches.iter().enumerate() {
            if let Some(prepared) = slot.as_ref()
                && !prepared.bypassed
            {
                let delay = if prepared.compensation_delay_frames > 0 {
                    Some(RackCompensationDelay::new_on_control(
                        prepared.compensation_delay_frames as usize,
                    ))
                } else {
                    None
                };
                let mut asset_slot_map = Vec::with_capacity(prepared.asset_slot_map.len());
                asset_slot_map.extend_from_slice(&prepared.asset_slot_map);
                branch_runtimes[index] = Some(BranchRuntime {
                    branch_id: prepared.branch_id,
                    device_id: prepared.device_id,
                    gain: prepared.gain,
                    zone: prepared.zone,
                    compensation_delay_frames: prepared.compensation_delay_frames,
                    asset_slot_map,
                    runtime: prepared.factory.create_runtime(),
                    delay,
                    routed_occurrences: [RoutedOccurrence::EMPTY;
                        INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES],
                    routed_len: 0,
                    attenuated_count: 0,
                });
            }
        }
        Box::new(InstrumentRackRuntime {
            rack_id: self.rack_id,
            overlap_policy: self.overlap_policy,
            sample_rate: self.sample_rate,
            max_events_per_block: self.max_events_per_block,
            supports_occurrence_gain: self.supports_occurrence_gain,
            supports_active_occurrence_ids: self.supports_active_occurrence_ids,
            branches: branch_runtimes,
            branch_scratch: [[0.0; 2]; INSTRUMENT_RACK_CHUNK_FRAMES],
            scratch_dirty_len: 0,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            InstrumentRackZoneRetargetProof {
                rack_id: self.rack_id,
                sample_rate: self.sample_rate,
            },
        )))
    }
}

impl InstrumentRackRuntime {
    /// Control-side ceiling for the shared branch table, slot maps, and inline
    /// child factories (including bounded depth-2 nested Instrument Racks).
    /// PCM is owned and charged separately by the resource provider.
    pub const FACTORY_BACKING_LIMIT: usize =
        (INSTRUMENT_RACK_BRANCH_COUNT * INSTRUMENT_RACK_MAX_DEPTH) * 128 * 1024;
    pub const RETARGET_BYTES: usize = std::mem::size_of::<InstrumentRackZoneRetargetProof>();

    /// Charge the complete shared branch table conservatively to each retained rack.
    pub fn resource_factory_bytes(
        factory: &dyn PreparedMutableInstrumentRuntime,
        bound: usize,
    ) -> Option<usize> {
        let rack = factory
            .as_any()
            .downcast_ref::<PreparedInstrumentRackRuntime>()?;
        let inline = std::mem::size_of::<PreparedInstrumentRackRuntime>();
        if inline != std::mem::size_of_val(factory) || inline > bound {
            return None;
        }
        let backing = Self::backing_bytes(rack, 1)?;
        (backing <= Self::FACTORY_BACKING_LIMIT).then_some(inline + backing)
    }

    fn backing_bytes(rack: &PreparedInstrumentRackRuntime, depth: usize) -> Option<usize> {
        if depth == 0 || depth > INSTRUMENT_RACK_MAX_DEPTH {
            return None;
        }
        let arc_header = 2 * std::mem::size_of::<usize>();
        let mut bytes = arc_header.checked_add(std::mem::size_of::<
            [Option<PreparedBranchFactory>; INSTRUMENT_RACK_BRANCH_COUNT],
        >())?;
        for branch in rack.branches.iter().flatten() {
            bytes = bytes.checked_add(
                branch
                    .asset_slot_map
                    .capacity()
                    .checked_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>())?,
            )?;
            let child = branch.factory.as_ref();
            bytes = bytes.checked_add(std::mem::size_of_val(child))?;
            if let Some(nested) = child
                .as_any()
                .downcast_ref::<PreparedInstrumentRackRuntime>()
            {
                bytes = bytes.checked_add(Self::backing_bytes(nested, depth + 1)?)?;
            } else if child.resource_factory_inline_bytes() != Some(std::mem::size_of_val(child)) {
                return None;
            }
        }
        Some(bytes)
    }

    /// The rack proof owns only the target rack identity and sample rate.
    pub fn history_retarget_inline_bytes(
        factory: &dyn PreparedMutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> Option<usize> {
        let rack = factory
            .as_any()
            .downcast_ref::<PreparedInstrumentRackRuntime>()?;
        let target = proof
            .as_any()
            .downcast_ref::<InstrumentRackZoneRetargetProof>()?;
        (proof.type_id() == std::any::TypeId::of::<InstrumentRackZoneRetargetProof>()
            && std::mem::size_of_val(proof) == Self::RETARGET_BYTES
            && proof.declared_fixed_storage_bytes() == Self::RETARGET_BYTES
            && target.rack_id == rack.rack_id
            && target.sample_rate == rack.sample_rate)
            .then_some(Self::RETARGET_BYTES)
    }
}
