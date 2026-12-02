use super::*;

/// Registered native stereo Shifter definition.
pub struct ShifterDefinition;
pub static SHIFTER_DEFINITION: ShifterDefinition = ShifterDefinition;

impl ShifterDefinition {
    /// Prepare the owned factory without allocating signal rings on control.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedShifter, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; PARAM_COUNT];
        for &id in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, id)?;
            binding.semantics.validate(binding.descriptor)?;
            let slot = parameter_slot(id).ok_or(DeviceContractError::UnknownParameter)?;
            admitted[slot] = true;
        }
        Ok(PreparedShifter {
            settings,
            rate: sample_rate,
            admitted,
        })
    }
}

impl NativeDeviceMetadata for ShifterDefinition {
    fn type_id(&self) -> DeviceTypeId {
        SHIFTER_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("shifter")
    }
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::MIDI_CONTROLLED_STEREO_EFFECT_PORTS
    }
    fn state_version(&self) -> u32 {
        SHIFTER_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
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
        id: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(ShifterSettings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
}

impl NativeDeviceDefinition for ShifterDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedShifter>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(parameter_slot(id).is_some())
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        let factory = Self::prepare_owned(state, context.sample_rate, parameters)?;
        Ok(PreparedRuntimeDevice {
            matrix: StereoMatrix::identity(),
            processor: Some(PreparedProcessorFactory::Owned(Arc::new(factory))),
        })
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(PreparedProcessorFactory::Owned(Arc::new(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        ))))
    }
}

/// Control-prepared Shifter factory with bounded inline parameters.
#[derive(Clone, Copy, Debug)]
pub struct PreparedShifter {
    pub(super) settings: ShifterSettings,
    pub(super) rate: u32,
    pub(super) admitted: [bool; PARAM_COUNT],
}

impl PreparedShifter {
    pub(super) fn pitch_ring_len(&self) -> usize {
        ((f64::from(self.rate) * PITCH_RING_SECONDS).ceil() as usize) + PITCH_RING_GUARD
    }

    pub(super) fn delay_capable(&self) -> bool {
        let delay_slots = [
            parameter::DELAY_ENABLED,
            parameter::DELAY_SYNC,
            parameter::DELAY_TIME_MS,
            parameter::DELAY_DIVISION,
            parameter::FEEDBACK,
        ];
        self.settings.delay_enabled
            || delay_slots
                .into_iter()
                .any(|id| parameter_slot(id).is_some_and(|i| self.admitted[i]))
    }

    pub(super) fn delay_ring_len(&self) -> usize {
        if self.delay_capable() {
            (self.rate as usize) * DELAY_RING_SECONDS + DELAY_RING_GUARD
        } else {
            DELAY_STUB_FRAMES
        }
    }

    pub(super) fn tail_limit(&self) -> u32 {
        let secs = if self.delay_capable() {
            TAIL_SECONDS_DELAY
        } else {
            TAIL_SECONDS_BASE
        };
        self.rate.saturating_mul(secs)
    }
}

static SHIFTER_DRIVE_NORM: std::sync::OnceLock<f64> = std::sync::OnceLock::new();

#[inline]
pub(super) fn shifter_drive_norm() -> f64 {
    *SHIFTER_DRIVE_NORM.get_or_init(|| 2.0_f64.tanh())
}

impl PreparedOwnedProcessorRuntime for PreparedShifter {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        parameter_slot(id).is_some_and(|i| self.admitted[i])
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        self.supports_parameter_automation(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn parameter_modulation_semantics(
        &self,
        id: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.supports_parameter_automation(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_pair_bytes(&self) -> usize {
        std::mem::size_of::<ShifterRuntime>()
            + (self.pitch_ring_len() + self.delay_ring_len())
                * 2
                * std::mem::size_of::<StereoFrame>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let _ = shifter_drive_norm();
        let alloc_ring = |len: usize| -> Result<Vec<StereoFrame>, DeviceContractError> {
            let mut ring = Vec::new();
            ring.try_reserve_exact(len)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            ring.resize(len, [0.0; 2]);
            Ok(ring)
        };
        let pitch_len = self.pitch_ring_len();
        let delay_len = self.delay_ring_len();
        let scalar = ShifterScalar::new(
            self.settings,
            self.rate,
            self.admitted,
            self.tail_limit(),
            delay_len,
        )?;
        let runtime = ShifterRuntime {
            settings: self.settings,
            rate: self.rate,
            tail_limit: self.tail_limit(),
            pitch_committed: alloc_ring(pitch_len)?,
            pitch_scratch: alloc_ring(pitch_len)?,
            delay_committed: alloc_ring(delay_len)?,
            delay_scratch: alloc_ring(delay_len)?,
            primary: scalar,
            speculative: scalar,
            pitch_dirty_start: 0,
            pitch_dirty_len: 0,
            delay_dirty_start: 0,
            delay_dirty_len: 0,
            open: false,
            pristine: true,
            direct_commit: false,
        };
        if runtime.fixed_storage_pair_bytes() != Some(self.declared_pair_bytes()) {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.tail_limit()),
        }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
}

#[inline]
pub(super) fn compute_delay_alpha(sr: f64) -> f64 {
    1.0 - (-1.0 / (sr * 0.010)).exp()
}

#[inline]
pub(super) fn compute_env_pole(rate: u32, ms: f32) -> f64 {
    hex_dsp::one_pole_pole(rate, f64::from(ms) * 0.001).unwrap_or(0.0)
}
