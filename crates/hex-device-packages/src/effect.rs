//! Generic installed `.hexdevice` audio effect adapter and zero-allocation callback runtime.
use super::shared::*;
use super::*;
use hex_lattice_contract::package_abi::CAP_EFFECT_PREPARE;
use hex_lattice_contract::package_abi::PACKAGE_ABI_WIDE_PARAMS;
use hex_lattice_contract::package_abi::{AbiClockFrame, CAP_EFFECT_CLOCK};
use hex_lattice_contract::{
    ParameterAccess, ParameterAutomation, ParameterChangeImpact, ParameterModulation,
    ParameterNormalization, ParameterSemantics, ParameterSmoothing, ParameterStepping,
    package_abi::CAP_PROCESS_HISTORY,
};

/// ABI v1 exposes linear floats and optional discrete controls. The adapter splits dense event streams
/// at sample boundaries, so event-capable effects can use the same normalized
/// lane for arrangement automation and sample-rate modulation.
const EVENT_SEMANTICS: ParameterSemantics = ParameterSemantics {
    access: ParameterAccess::ReadWrite,
    normalization: ParameterNormalization::Linear,
    stepping: ParameterStepping::Continuous,
    automation: ParameterAutomation::DeviceArrangementEnvelope,
    modulation: ParameterModulation::SampleRate,
    smoothing: ParameterSmoothing::Unspecified,
    change_impact: ParameterChangeImpact::ValueOnly,
};

fn event_semantics(value: ParameterValue) -> ParameterSemantics {
    if !matches!(value, ParameterValue::Float(_)) {
        ParameterSemantics {
            normalization: ParameterNormalization::Discrete,
            stepping: if matches!(value, ParameterValue::Choice(_)) {
                ParameterStepping::Choice
            } else {
                ParameterStepping::Boolean
            },
            ..EVENT_SEMANTICS
        }
    } else {
        EVENT_SEMANTICS
    }
}

/// Generic `NativeDeviceDefinition` backed by an installed `.hexdevice` audio
/// effect package (e.g. `hex.pkg.utility`, `hex.pkg.soft_clip`).
pub struct InstalledPackageEffect {
    shared: SharedPackageDefinition,
    links: Option<LinkedControls>,
}

struct LinkedControls {
    switch: ParameterId,
    pairs: &'static [(ParameterId, ParameterId)],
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
        Ok(Self {
            shared,
            links: None,
        })
    }

    /// The host supplies pairs only after matching the complete typed bank.
    /// This applies to authored transactions, never per-sample automation.
    pub fn with_linked_controls(
        mut self,
        switch: ParameterId,
        pairs: &'static [(ParameterId, ParameterId)],
    ) -> Self {
        self.links = Some(LinkedControls { switch, pairs });
        self
    }

    pub fn capabilities(&self) -> u64 {
        self.shared.descriptor.capabilities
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

    fn auxiliary_input(&self) -> hex_lattice_contract::AuxiliaryInput {
        if self.capabilities() & CAP_STEREO_SIDECHAIN != 0 {
            hex_lattice_contract::AuxiliaryInput::Stereo
        } else {
            hex_lattice_contract::AuxiliaryInput::None
        }
    }

    fn state_version(&self) -> u32 {
        self.shared.descriptor.state_version
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        self.shared.parameter_enabled(state, parameter)
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(self.shared.parameters.clone())
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        let value = self.shared.read_parameter(state, parameter)?;
        Ok((self.capabilities() & CAP_PARAMETER_EVENTS != 0
            && !self.shared.setup.contains(&parameter))
        .then_some(event_semantics(value)))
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
        let mut next = self.shared.patch_parameter(state, parameter, value)?;
        if let Some(links) = &self.links
            && self.read_parameter(&next, links.switch)? == ParameterValue::Bool(true)
        {
            for &(left, right) in links.pairs {
                if parameter == links.switch || parameter == left {
                    let source = self.read_parameter(&next, left)?;
                    next = self.shared.patch_parameter(&next, right, source)?;
                } else if parameter == right {
                    next = self.shared.patch_parameter(&next, left, value)?;
                }
            }
        }
        Ok(next)
    }
}

impl NativeDeviceDefinition for InstalledPackageEffect {
    fn supports_transient_audition(&self) -> bool {
        self.capabilities() & hex_lattice_contract::package_abi::CAP_AUDITION != 0
    }

    fn prepare_processor(
        &self,
        _state: &NativeDeviceState,
        _context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        // The matrix alone cannot represent an installed processor.
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        Ok(self
            .parameter_semantics_for_state(state, parameter)?
            .is_some())
    }

    fn prepare_automated_runtime_instance(
        &self,
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        let processor = self
            .prepare_runtime_factory(state, context)?
            .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
        if parameters
            .iter()
            .any(|&id| !processor.supports_parameter_automation(id))
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Ok(hex_lattice::PreparedRuntimeDevice {
            matrix: StereoMatrix::identity(),
            processor: Some(processor),
        })
    }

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
        // validate_and_decode checked every ID and value in descriptor order.
        let base_values: Box<[f32]> = params.iter().map(|&(_, v)| v).collect();
        let mut descriptor = self.shared.descriptor;
        if descriptor.capabilities & CAP_EFFECT_PREPARE != 0 {
            let mut probe = self
                .shared
                .module
                .create_instance(context.sample_rate)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            descriptor.reported_latency_frames = probe
                .prepare_parameters(&base_values[..params.len()])
                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
            if descriptor.reported_latency_frames > hex_lattice::MAX_RESERVED_BYPASS_FRAMES {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
        }
        let factory = PreparedInstalledEffect {
            module: self.shared.module.clone(),
            descriptor,
            setup: self.shared.setup.first().copied(),
            sample_rate: context.sample_rate,
            initial_raw_state: raw_state.to_vec(),
            parameters: self.shared.parameters.clone(),
            base_values,
        };
        Ok(Some(PreparedProcessorFactory::Owned(Arc::new(factory))))
    }
}

struct PreparedInstalledEffect {
    setup: Option<ParameterId>,
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: Vec<u8>,
    parameters: Vec<ParameterDescriptor>,
    base_values: Box<[f32]>,
}

impl PreparedOwnedProcessorRuntime for PreparedInstalledEffect {
    fn pad_factory_heap_bytes(&self) -> Option<usize> {
        let caps = self.descriptor.capabilities;
        if caps & CAP_PROCESS_HISTORY == 0
            || caps & (CAP_STEREO_SIDECHAIN | CAP_BORROWED_RESOURCES) != 0
        {
            return None;
        }
        let params = self
            .parameters
            .capacity()
            .checked_mul(size_of::<ParameterDescriptor>())?;
        params
            .checked_add(self.initial_raw_state.capacity())?
            .checked_add(size_of_val(self.base_values.as_ref()))
    }

    fn reserved_bypass_latency_frames(&self) -> Option<u32> {
        (self.descriptor.capabilities & CAP_EFFECT_PREPARE != 0
            && self.descriptor.reported_latency_frames > 0)
            .then_some(self.descriptor.reported_latency_frames)
    }
    fn supports_power_off(&self) -> bool {
        (self.supports_smoothed_bypass() || self.reserved_bypass_latency_frames().is_some())
            && self.descriptor.capabilities & CAP_PROCESS_HISTORY != 0
    }

    fn supports_smoothed_bypass(&self) -> bool {
        self.descriptor.reported_latency_frames == 0
    }

    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        if self.setup == Some(parameter)
            || (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) == 0
        {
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

    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.parameter_automation_descriptor(parameter)
            .map(|desc| event_semantics(desc.default))
    }

    fn runtime_version(&self) -> u32 {
        self.descriptor.abi_version
    }

    fn declared_pair_bytes(&self) -> usize {
        runtime_bytes(self.parameters.len())
    }

    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let mut instance = self
            .module
            .create_instance(self.sample_rate)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        if (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0
            && !self.initial_raw_state.is_empty()
        {
            instance
                .set_state(&self.initial_raw_state)
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        if self.descriptor.capabilities & CAP_EFFECT_PREPARE != 0
            && instance.prepare_parameters(&self.base_values[..self.parameters.len()])
                != Ok(self.descriptor.reported_latency_frames)
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let param_count = self.parameters.len();
        let param_descriptors = self.parameters.clone().into_boxed_slice();
        let setup = if let Some(id) = self.setup {
            let i = self
                .parameters
                .iter()
                .position(|d| d.id == id)
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            Some((id, self.base_values[i].to_bits()))
        } else {
            None
        };
        Ok(Box::new(InstalledEffectRuntime {
            instance,
            setup,
            supports_audition: self.descriptor.capabilities
                & hex_lattice_contract::package_abi::CAP_AUDITION
                != 0,
            supports_clock: self.descriptor.capabilities & CAP_EFFECT_CLOCK != 0,
            supports_sidechain: self.descriptor.capabilities & CAP_STEREO_SIDECHAIN != 0,
            supports_param_events: (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) != 0,
            supports_borrowed_resources: (self.descriptor.capabilities & CAP_BORROWED_RESOURCES)
                != 0,
            param_count,
            param_descriptors,
            base_values: self.base_values.clone(),
            committed_values: self.base_values.clone(),
            speculative_values: self.base_values.clone(),
            // Sentinel NaN forces initial base_values synchronization via AbiParamEvent on the
            // first rendered block (covering packages without CAP_STATE_PERSISTENCE too).
            applied_values: vec![f32::NAN; param_count].into_boxed_slice(),
            param_scratch: vec![
                AbiParamEvent {
                    sample_offset: 0,
                    parameter_id: 0,
                    value: 0.0,
                    reserved: 0,
                };
                param_count.max(PACKAGE_ABI_MAX_PARAM_EVENTS as usize)
            ]
            .into_boxed_slice(),
            audio_scratch: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            tail_frames: u64::from(self.descriptor.tail_frames),
            committed_tail_remaining: 0,
            speculative_tail_remaining: 0,
            rendered: false,
            faulted: false,
        }))
    }

    fn output_tail(&self) -> OutputTail {
        if self.descriptor.tail_frames == u32::MAX
            && self.descriptor.capabilities & CAP_PROCESS_HISTORY != 0
        {
            return OutputTail::Unbounded;
        }
        OutputTail::Finite {
            max_tail_frames: u64::from(self.descriptor.tail_frames),
        }
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }
}

struct InstalledEffectRuntime {
    /// Single live C ABI instance driven strictly via RT-safe `process()` and
    /// `AbiParamEvent` updates; control-only `get_state`/`set_state` are NEVER
    /// called on the audio callback thread.
    instance: PackageInstance,
    setup: Option<(ParameterId, u32)>,
    supports_audition: bool,
    supports_clock: bool,
    supports_sidechain: bool,
    supports_param_events: bool,
    supports_borrowed_resources: bool,
    param_count: usize,
    param_descriptors: Box<[ParameterDescriptor]>,
    base_values: Box<[f32]>,
    committed_values: Box<[f32]>,
    speculative_values: Box<[f32]>,
    applied_values: Box<[f32]>,
    param_scratch: Box<[AbiParamEvent]>,
    audio_scratch: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    tail_frames: u64,
    committed_tail_remaining: u64,
    speculative_tail_remaining: u64,
    rendered: bool,
    faulted: bool,
}

// Exact host allocations, constructed and reclaimed on control only. Keep the
// ordinary event buffer at 64 entries and reserve a full frame for wide banks.
fn runtime_bytes(count: usize) -> usize {
    std::mem::size_of::<InstalledEffectRuntime>()
        + count * (std::mem::size_of::<ParameterDescriptor>() + 4 * std::mem::size_of::<f32>())
        + count.max(PACKAGE_ABI_MAX_PARAM_EVENTS as usize) * std::mem::size_of::<AbiParamEvent>()
}
impl InstalledEffectRuntime {
    #[inline(never)]
    fn send_clock(&mut self, clock: Option<(&dyn NativeInstrumentClock, usize)>, len: usize) {
        let Some((clock, start)) = clock else {
            self.instance.send_clock(&[]);
            return;
        };
        let mut values = [AbiClockFrame::default(); PACKAGE_ABI_MAX_FRAMES as usize];
        for (i, sample) in values.iter_mut().take(len).enumerate() {
            let beat = clock.beat_at_offset(start + i);
            sample.beat_available = u32::from(beat.is_some());
            sample.beat_q32 = beat.unwrap_or_default();
            sample.tempo_micro_bpm = clock
                .tempo_micro_bpm_at_offset(start + i)
                .unwrap_or_default();
        }
        self.instance.send_clock(&values[..len]);
    }

    fn render_chunk(
        &mut self,
        chunk: &mut [StereoFrame],
        key: Option<&[StereoFrame]>,
        bypassed: bool,
        count: usize,
        clock: Option<(&dyn NativeInstrumentClock, usize)>,
        resources: &dyn DeviceResources,
    ) -> bool {
        if !bypassed {
            sanitize_non_finite_frames(chunk);
        }
        if !self.rendered {
            self.instance.snapshot_history();
            self.rendered = true;
        }
        if self.supports_clock {
            self.send_clock(clock, chunk.len());
        }
        self.observe_tail_input(chunk);
        if call_process_with_borrowed_resources(
            &mut self.instance,
            key,
            chunk,
            &mut self.audio_scratch[..chunk.len()],
            &self.param_scratch[..count],
            &[],
            self.supports_borrowed_resources.then_some(resources),
        )
        .is_err()
        {
            self.faulted = true;
            if !bypassed {
                chunk.fill([0.; 2]);
            }
            return false;
        }
        if let Some(quiet) = self.instance.is_quiet() {
            self.speculative_tail_remaining = u64::from(!quiet);
        }
        if !bypassed {
            chunk.copy_from_slice(&self.audio_scratch[..chunk.len()]);
        }
        true
    }

    fn render_automated(
        &mut self,
        frames: &mut [StereoFrame],
        key: Option<&[StereoFrame]>,
        bypassed: bool,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        if self.param_count > PACKAGE_ABI_MAX_PARAMS as usize {
            self.render_lanes::<{ PACKAGE_ABI_WIDE_PARAMS as usize }>(
                frames, key, bypassed, clock, automation, resources,
            )
        } else {
            self.render_lanes::<{ PACKAGE_ABI_MAX_PARAMS as usize }>(
                frames, key, bypassed, clock, automation, resources,
            )
        }
    }

    #[inline(never)]
    fn render_lanes<const N: usize>(
        &mut self,
        frames: &mut [StereoFrame],
        key: Option<&[StereoFrame]>,
        bypassed: bool,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        if !self.supports_param_events {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        // Validate all declared lane IDs and build a fixed stack slot table once.
        let lane_ids = automation.parameter_ids();
        let mut active_slots = [0usize; N];
        let mut active_count = 0usize;
        let mut lane_present = [false; N];
        for &id in lane_ids {
            let slot = self
                .param_index(id)
                .ok_or(DeviceContractError::UnknownParameter)?;
            if !lane_present[slot] {
                lane_present[slot] = true;
                active_slots[active_count] = slot;
                active_count += 1;
            }
        }
        if frames.is_empty() {
            return Ok(());
        }
        // Pre-validate automated sample values so errors never partially mutate PCM.
        for sample_offset in 0..frames.len() {
            for &slot in &active_slots[..active_count] {
                let desc = self.param_descriptors[slot];
                if let Some(val) = automation.value_at(desc.id, sample_offset) {
                    let _ = param_value_to_f32(desc, val)?;
                }
            }
        }
        if self.faulted {
            if !bypassed {
                frames.fill([0.0; 2]);
            }
            return Ok(());
        }

        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        let mut seg_start = 0usize;
        let mut pending_count = 0usize;

        // Restore any unautomated parameter whose applied value drifted from base_values once at sample 0.
        for (slot, &is_automated) in lane_present.iter().enumerate().take(self.param_count) {
            if !is_automated && !self.is_setup(slot) {
                let target = self.base_values[slot];
                self.speculative_values[slot] = target;
                if target.to_bits() != self.applied_values[slot].to_bits()
                    && pending_count < self.param_scratch.len()
                {
                    self.applied_values[slot] = target;
                    self.param_scratch[pending_count] = AbiParamEvent {
                        sample_offset: 0,
                        parameter_id: self.param_descriptors[slot].id.value(),
                        value: target,
                        reserved: 0,
                    };
                    pending_count += 1;
                }
            }
        }

        // Single pass per sample over only the active automated slots (no double inner loop).
        let mut sample_changes = [(0usize, 0.0f32); N];
        for sample_offset in 0..frames.len() {
            let mut changes_at_sample = 0usize;
            for &slot in &active_slots[..active_count] {
                let desc = self.param_descriptors[slot];
                let target = match automation.value_at(desc.id, sample_offset) {
                    Some(val) => param_value_to_f32(desc, val)?,
                    None => self.base_values[slot],
                };
                self.speculative_values[slot] = target;
                if target.to_bits() != self.applied_values[slot].to_bits() {
                    sample_changes[changes_at_sample] = (slot, target);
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
                if !self.render_chunk(
                    &mut frames[seg_start..sample_offset],
                    key.map(|k| &k[seg_start..sample_offset]),
                    bypassed,
                    pending_count,
                    clock.map(|c| (c, seg_start)),
                    resources,
                ) {
                    if !bypassed {
                        frames[seg_start..].fill([0.; 2]);
                    }
                    return Ok(());
                }
                seg_start = sample_offset;
                pending_count = 0;
            }
            let local_offset = (sample_offset - seg_start) as u32;
            for &(slot, target) in &sample_changes[..changes_at_sample] {
                if pending_count < self.param_scratch.len() {
                    self.applied_values[slot] = target;
                    self.param_scratch[pending_count] = AbiParamEvent {
                        sample_offset: local_offset,
                        parameter_id: self.param_descriptors[slot].id.value(),
                        value: target,
                        reserved: 0,
                    };
                    pending_count += 1;
                }
            }
        }
        // Flush trailing segment.
        if seg_start < frames.len() {
            self.render_chunk(
                &mut frames[seg_start..],
                key.map(|k| &k[seg_start..]),
                bypassed,
                pending_count,
                clock.map(|c| (c, seg_start)),
                resources,
            );
        }
        Ok(())
    }

    fn render_plain(
        &mut self,
        frames: &mut [StereoFrame],
        key: Option<&[StereoFrame]>,
        bypassed: bool,
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        if frames.is_empty() {
            return;
        }
        if self.faulted {
            if !bypassed {
                frames.fill([0.0; 2]);
            }
            return;
        }
        // Restore authored base parameters via RT parameter events whenever the
        // live C instance differs from base_values (e.g. after automation or reset).
        let mut pending_count = 0usize;
        for slot in 0..self.param_count {
            let target = self.base_values[slot];
            self.speculative_values[slot] = target;
            if self.supports_param_events
                && !self.is_setup(slot)
                && self.applied_values[slot].to_bits() != target.to_bits()
                && pending_count < self.param_scratch.len()
            {
                self.applied_values[slot] = target;
                self.param_scratch[pending_count] = AbiParamEvent {
                    sample_offset: 0,
                    parameter_id: self.param_descriptors[slot].id.value(),
                    value: target,
                    reserved: 0,
                };
                pending_count += 1;
            }
        }
        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        let mut offset = 0usize;
        while offset < frames.len() {
            let end = (offset + max_chunk).min(frames.len());
            if !self.render_chunk(
                &mut frames[offset..end],
                key.map(|k| &k[offset..end]),
                bypassed,
                if offset == 0 { pending_count } else { 0 },
                clock.map(|c| (c, offset)),
                resources,
            ) {
                if !bypassed {
                    frames[offset..].fill([0.; 2]);
                }
                return;
            }
            offset = end;
        }
    }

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

    fn is_setup(&self, slot: usize) -> bool {
        self.setup
            .is_some_and(|(id, _)| self.param_descriptors[slot].id == id)
    }

    fn param_index(&self, id: ParameterId) -> Option<usize> {
        if self.setup.is_some_and(|(parameter, _)| parameter == id) {
            return None;
        }
        self.param_descriptors[..self.param_count]
            .iter()
            .position(|desc| desc.id == id)
    }
}

impl hex_lattice::NativeProcessorAudition for InstalledEffectRuntime {
    fn can_select(&self, selection: hex_lattice::ProcessorAuditionSelection) -> bool {
        !self.faulted
            && !self.rendered
            && self.instance.can_audition(selection.index, selection.lane) == Some(true)
    }

    fn requested_selection(&self) -> Option<hex_lattice::ProcessorAuditionSelection> {
        self.transient_audition_requested_selection()
    }

    fn select(&mut self, selection: Option<hex_lattice::ProcessorAuditionSelection>) {
        self.instance
            .select_audition(selection.map(|s| (s.index, s.lane)));
    }

    fn cancel_immediately(&mut self) {
        self.instance.cancel_audition();
    }
}

impl OwnedProcessorRuntime for InstalledEffectRuntime {
    fn transient_audition(&mut self) -> Option<&mut dyn hex_lattice::NativeProcessorAudition> {
        if self.faulted || self.rendered || !self.supports_audition {
            return None;
        }
        Some(self)
    }

    fn transient_audition_requested_selection(
        &self,
    ) -> Option<hex_lattice::ProcessorAuditionSelection> {
        if self.faulted {
            return None;
        }
        let (index, lane) = self.instance.requested_audition()?;
        Some(hex_lattice::ProcessorAuditionSelection { index, lane })
    }

    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports_param_events && self.param_index(parameter).is_some()
    }

    fn process_block_with_auxiliary(
        &mut self,
        block: hex_lattice::StereoAuxiliaryBlock<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        bypassed: bool,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        if !self.supports_sidechain {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let (frames, key) = block.into_parts();
        if let Some(lanes) = automation {
            self.render_automated(frames, Some(key), bypassed, clock, lanes, resources)
        } else {
            self.render_plain(frames, Some(key), bypassed, clock, resources);
            Ok(())
        }
    }

    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.render_automated(frames, None, false, clock, automation, resources)
    }

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        Some(runtime_bytes(self.param_count))
    }

    fn begin_block(&mut self) {
        self.rollback_block();
    }

    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        self.render_plain(frames, None, false, None, resources);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.render_plain(frames, None, false, clock, resources);
    }

    fn commit_block(&mut self) {
        if self.rendered {
            self.instance.finish_block(true);
        }
        self.rendered = false;
        self.committed_values
            .copy_from_slice(&self.speculative_values);
        self.committed_tail_remaining = self.speculative_tail_remaining;
    }

    fn rollback_block(&mut self) {
        if self.rendered {
            if !self.instance.finish_block(false) {
                self.instance.restore_history();
            }
            self.rendered = false;
        }
        self.speculative_values
            .copy_from_slice(&self.committed_values);
        self.speculative_tail_remaining = self.committed_tail_remaining;
    }

    fn reset(&mut self) {
        self.rendered = false;
        if !self.faulted {
            self.instance.request_reset();
        }
        self.applied_values.fill(f32::NAN);
        // Do not un-latch a genuinely faulted C instance on RT reset; only
        // control-side recreation may replace a faulted native module instance.
        self.committed_tail_remaining = 0;
        self.speculative_tail_remaining = 0;
        self.committed_values.copy_from_slice(&self.base_values);
        self.speculative_values.copy_from_slice(&self.base_values);
    }

    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        !self.faulted
            && previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
                self.setup == old.setup
                    && !old.faulted
                    && !old.rendered
                    && self.instance.can_copy_history(&old.instance)
            })
    }

    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if self.can_inherit_from(previous)
            && let Some(old) = previous.as_any().downcast_ref::<Self>()
        {
            self.instance.copy_history(&old.instance);
            self.applied_values.copy_from_slice(&old.applied_values);
            self.committed_tail_remaining = old.committed_tail_remaining;
            self.speculative_tail_remaining = old.committed_tail_remaining;
            self.rendered = false;
        }
    }

    fn take_dynamics_meter(&mut self) -> Option<hex_lattice::DynamicsMeter> {
        if self.faulted {
            return None;
        }
        let meter = self.instance.take_dynamics_meter()?;
        Some(hex_lattice::DynamicsMeter {
            reduction_db: meter.reduction_db,
            post_input_peak: meter.post_input_peak,
            clipped: meter.clipped == 1,
        })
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

#[inline]
fn sanitize_non_finite_frames(frames: &mut [StereoFrame]) {
    for frame in frames.iter_mut() {
        if !frame[0].is_finite() {
            frame[0] = 0.0;
        }
        if !frame[1].is_finite() {
            frame[1] = 0.0;
        }
    }
}
