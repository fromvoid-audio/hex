//! Generic installed `.hexdevice` audio effect adapter and zero-allocation callback runtime.
use super::shared::*;
use super::*;

/// Generic `NativeDeviceDefinition` backed by an installed `.hexdevice` audio
/// effect package (e.g. `hex.pkg.utility`, `hex.pkg.soft_clip`).
pub struct InstalledPackageEffect {
    shared: SharedPackageDefinition,
}

impl InstalledPackageEffect {
    /// Load an admitted effect package `.dylib` on control. Never call on Play.
    pub fn load_on_control(
        dylib_path: &Path,
        publisher_id: impl Into<String>,
        package_sha256: [u8; 32],
    ) -> Result<Self, DeviceContractError> {
        let shared = SharedPackageDefinition::load(
            dylib_path,
            publisher_id.into(),
            package_sha256,
            DEVICE_KIND_AUDIO_EFFECT,
        )?;
        Ok(Self { shared })
    }

    pub fn package_identity(&self) -> &PackageIdentityEnvelope {
        &self.shared.identity
    }

    pub fn parameter_names(&self) -> &[String] {
        &self.shared.parameter_names
    }

    pub fn active_module_leases(&self) -> usize {
        self.shared.module.active_lease_count()
    }
}

impl NativeDeviceMetadata for InstalledPackageEffect {
    fn type_id(&self) -> DeviceTypeId {
        self.shared.type_id
    }

    fn state_version(&self) -> u32 {
        self.shared.descriptor.state_version
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(self.shared.parameters.clone())
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.default_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(state.clone())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        self.shared.read_parameter(state, parameter)
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.patch_parameter(state, parameter, value)
    }
}

impl NativeDeviceDefinition for InstalledPackageEffect {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(StereoMatrix::identity())
    }

    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        let (params, raw_state) = self.shared.validate_and_decode(state)?;
        if !state.asset_references().is_empty()
            && (self.shared.descriptor.capabilities & CAP_BORROWED_RESOURCES) == 0
        {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        context.validate_for(state)?;
        let mut base_values = [0.0f32; PACKAGE_ABI_MAX_PARAMS as usize];
        for (idx, desc) in self.shared.parameters.iter().enumerate() {
            let val = params
                .iter()
                .find(|&&(id, _)| id == desc.id.value())
                .map(|&(_, v)| v)
                .unwrap_or(match desc.default {
                    ParameterValue::Float(v) => v,
                    ParameterValue::Bool(b) => {
                        if b {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    ParameterValue::Choice(c) => c as f32,
                });
            base_values[idx] = val;
        }
        let factory = PreparedInstalledEffect {
            module: self.shared.module.clone(),
            descriptor: self.shared.descriptor,
            sample_rate: context.sample_rate,
            initial_raw_state: raw_state.to_vec(),
            parameters: self.shared.parameters.clone(),
            base_values,
        };
        Ok(Some(PreparedProcessorFactory::Owned(Arc::new(factory))))
    }
}

struct PreparedInstalledEffect {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: Vec<u8>,
    parameters: Vec<ParameterDescriptor>,
    base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
}

impl PreparedOwnedProcessorRuntime for PreparedInstalledEffect {
    fn supports_smoothed_bypass(&self) -> bool {
        self.descriptor.reported_latency_frames == 0
    }

    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        if (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) == 0 {
            return None;
        }
        self.parameters
            .iter()
            .copied()
            .find(|desc| desc.id == parameter)
    }

    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.parameter_automation_descriptor(parameter).is_some()
    }

    fn runtime_version(&self) -> u32 {
        self.descriptor.abi_version
    }

    fn declared_pair_bytes(&self) -> usize {
        std::mem::size_of::<InstalledEffectRuntime>()
    }

    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let mut committed = self
            .module
            .create_instance(self.sample_rate)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        let mut speculative = self
            .module
            .create_instance(self.sample_rate)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        if (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0
            && !self.initial_raw_state.is_empty()
        {
            committed
                .set_state(&self.initial_raw_state)
                .map_err(|_| DeviceContractError::MalformedState)?;
            speculative
                .set_state(&self.initial_raw_state)
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        let mut baseline_state = [0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize];
        let baseline_len = self.initial_raw_state.len().min(baseline_state.len());
        baseline_state[..baseline_len].copy_from_slice(&self.initial_raw_state[..baseline_len]);
        let mut param_descriptors = [ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: "param",
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        }; PACKAGE_ABI_MAX_PARAMS as usize];
        let param_count = self.parameters.len().min(param_descriptors.len());
        param_descriptors[..param_count].copy_from_slice(&self.parameters[..param_count]);
        Ok(Box::new(InstalledEffectRuntime {
            committed,
            speculative,
            has_state_persistence: (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0,
            supports_param_events: (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) != 0,
            supports_borrowed_resources: (self.descriptor.capabilities & CAP_BORROWED_RESOURCES)
                != 0,
            param_count,
            param_descriptors,
            base_values: self.base_values,
            committed_values: self.base_values,
            speculative_values: self.base_values,
            baseline_state,
            baseline_len,
            state_scratch: [0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
            param_scratch: [AbiParamEvent {
                sample_offset: 0,
                parameter_id: 0,
                value: 0.0,
                reserved: 0,
            }; PACKAGE_ABI_MAX_PARAM_EVENTS as usize],
            audio_scratch: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            tail_frames: u64::from(self.descriptor.tail_frames),
            committed_tail_remaining: 0,
            speculative_tail_remaining: 0,
            faulted: false,
        }))
    }

    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.descriptor.tail_frames),
        }
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }
}

struct InstalledEffectRuntime {
    committed: PackageInstance,
    speculative: PackageInstance,
    has_state_persistence: bool,
    supports_param_events: bool,
    supports_borrowed_resources: bool,
    param_count: usize,
    param_descriptors: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    committed_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    speculative_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    baseline_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    baseline_len: usize,
    state_scratch: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    param_scratch: [AbiParamEvent; PACKAGE_ABI_MAX_PARAM_EVENTS as usize],
    audio_scratch: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    tail_frames: u64,
    committed_tail_remaining: u64,
    speculative_tail_remaining: u64,
    faulted: bool,
}

impl InstalledEffectRuntime {
    fn observe_tail_input(&mut self, frames: &[StereoFrame]) {
        if self.tail_frames == 0 {
            return;
        }
        for &[l, r] in frames {
            if l != 0.0 || r != 0.0 {
                self.speculative_tail_remaining = self.tail_frames;
            } else {
                self.speculative_tail_remaining = self.speculative_tail_remaining.saturating_sub(1);
            }
        }
    }
    fn sync_instance(
        has_state: bool,
        src: &PackageInstance,
        dst: &mut PackageInstance,
        scratch: &mut [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    ) {
        if has_state && let Ok(len) = src.get_state(scratch) {
            let _ = dst.set_state(&scratch[..len]);
        }
    }

    fn param_index(&self, id: ParameterId) -> Option<usize> {
        self.param_descriptors[..self.param_count]
            .iter()
            .position(|desc| desc.id == id)
    }
}

impl OwnedProcessorRuntime for InstalledEffectRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports_param_events && self.param_index(parameter).is_some()
    }

    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        if !self.supports_param_events {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        // Validate all declared lane IDs before mutating any state or audio.
        let lane_ids = automation.parameter_ids();
        for &id in lane_ids {
            if self.param_index(id).is_none() {
                return Err(DeviceContractError::UnknownParameter);
            }
        }
        if frames.is_empty() {
            return Ok(());
        }
        // Pre-validate every automated sample value so errors never partially mutate PCM.
        for sample_offset in 0..frames.len() {
            for &id in lane_ids {
                if let Some(val) = automation.value_at(id, sample_offset)
                    && let Some(slot) = self.param_index(id)
                {
                    let _ = param_value_to_f32(self.param_descriptors[slot], val)?;
                }
            }
        }
        if self.faulted {
            frames.fill([0.0; 2]);
            return Ok(());
        }

        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        let mut seg_start = 0usize;
        let mut pending_count = 0usize;
        for sample_offset in 0..frames.len() {
            // Count how many parameter changes occur at this sample offset.
            let mut changes_at_sample = 0usize;
            for slot in 0..self.param_count {
                let desc = self.param_descriptors[slot];
                let target = match automation.value_at(desc.id, sample_offset) {
                    Some(val) => param_value_to_f32(desc, val)?,
                    None => self.base_values[slot],
                };
                if target.to_bits() != self.speculative_values[slot].to_bits() {
                    changes_at_sample += 1;
                }
            }
            // Split sub-block cleanly whenever adding events would exceed the fixed
            // C ABI event queue or frame bound — zero drops, zero allocations.
            let chunk_len = sample_offset - seg_start;
            if chunk_len > 0
                && (chunk_len >= max_chunk
                    || pending_count + changes_at_sample > self.param_scratch.len())
            {
                let chunk = &mut frames[seg_start..sample_offset];
                self.observe_tail_input(chunk);
                if call_process_with_borrowed_resources(
                    &mut self.speculative,
                    self.supports_borrowed_resources,
                    chunk,
                    &mut self.audio_scratch[..chunk.len()],
                    &self.param_scratch[..pending_count],
                    &[],
                    resources,
                )
                .is_err()
                {
                    self.faulted = true;
                    frames[seg_start..].fill([0.0; 2]);
                    return Ok(());
                }
                chunk.copy_from_slice(&self.audio_scratch[..chunk.len()]);
                seg_start = sample_offset;
                pending_count = 0;
            }
            let local_offset = (sample_offset - seg_start) as u32;
            for slot in 0..self.param_count {
                let desc = self.param_descriptors[slot];
                let target = match automation.value_at(desc.id, sample_offset) {
                    Some(val) => param_value_to_f32(desc, val)?,
                    None => self.base_values[slot],
                };
                if target.to_bits() != self.speculative_values[slot].to_bits() {
                    self.speculative_values[slot] = target;
                    if pending_count < self.param_scratch.len() {
                        self.param_scratch[pending_count] = AbiParamEvent {
                            sample_offset: local_offset,
                            parameter_id: desc.id.value(),
                            value: target,
                            reserved: 0,
                        };
                        pending_count += 1;
                    }
                }
            }
        }
        // Flush trailing segment.
        if seg_start < frames.len() {
            let chunk = &mut frames[seg_start..];
            self.observe_tail_input(chunk);
            if call_process_with_borrowed_resources(
                &mut self.speculative,
                self.supports_borrowed_resources,
                chunk,
                &mut self.audio_scratch[..chunk.len()],
                &self.param_scratch[..pending_count],
                &[],
                resources,
            )
            .is_err()
            {
                self.faulted = true;
                chunk.fill([0.0; 2]);
                return Ok(());
            }
            chunk.copy_from_slice(&self.audio_scratch[..chunk.len()]);
        }
        Ok(())
    }

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn begin_block(&mut self) {
        self.speculative_values = self.committed_values;
        self.speculative_tail_remaining = self.committed_tail_remaining;
        Self::sync_instance(
            self.has_state_persistence,
            &self.committed,
            &mut self.speculative,
            &mut self.state_scratch,
        );
    }

    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        if self.faulted {
            frames.fill([0.0; 2]);
            return;
        }
        // Restore authored base parameters if a prior automated block left a different effective value.
        let mut pending_count = 0usize;
        for slot in 0..self.param_count {
            if self.speculative_values[slot].to_bits() != self.base_values[slot].to_bits() {
                self.speculative_values[slot] = self.base_values[slot];
                if pending_count < self.param_scratch.len() {
                    self.param_scratch[pending_count] = AbiParamEvent {
                        sample_offset: 0,
                        parameter_id: self.param_descriptors[slot].id.value(),
                        value: self.base_values[slot],
                        reserved: 0,
                    };
                    pending_count += 1;
                }
            }
        }
        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        for (chunk_idx, chunk) in frames.chunks_mut(max_chunk).enumerate() {
            let len = chunk.len();
            self.observe_tail_input(chunk);
            let events = if chunk_idx == 0 {
                &self.param_scratch[..pending_count]
            } else {
                &[]
            };
            if call_process_with_borrowed_resources(
                &mut self.speculative,
                self.supports_borrowed_resources,
                chunk,
                &mut self.audio_scratch[..len],
                events,
                &[],
                resources,
            )
            .is_err()
            {
                self.faulted = true;
                chunk.fill([0.0; 2]);
                return;
            }
            chunk.copy_from_slice(&self.audio_scratch[..len]);
        }
    }

    fn commit_block(&mut self) {
        self.committed_values = self.speculative_values;
        self.committed_tail_remaining = self.speculative_tail_remaining;
        Self::sync_instance(
            self.has_state_persistence,
            &self.speculative,
            &mut self.committed,
            &mut self.state_scratch,
        );
    }

    fn rollback_block(&mut self) {
        self.speculative_values = self.committed_values;
        self.speculative_tail_remaining = self.committed_tail_remaining;
        Self::sync_instance(
            self.has_state_persistence,
            &self.committed,
            &mut self.speculative,
            &mut self.state_scratch,
        );
    }

    fn reset(&mut self) {
        self.faulted = false;
        self.committed_tail_remaining = 0;
        self.speculative_tail_remaining = 0;
        self.committed_values = self.base_values;
        self.speculative_values = self.base_values;
        if self.has_state_persistence && self.baseline_len > 0 {
            let _ = self
                .committed
                .set_state(&self.baseline_state[..self.baseline_len]);
            let _ = self
                .speculative
                .set_state(&self.baseline_state[..self.baseline_len]);
        }
    }

    fn committed_is_quiescent(&self) -> bool {
        self.faulted || self.committed_tail_remaining == 0
    }

    fn speculative_is_quiescent(&self) -> bool {
        self.faulted || self.speculative_tail_remaining == 0
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
