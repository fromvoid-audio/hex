use super::{
    MAX_TAIL_SECONDS, MULTIBAND_DYNAMICS_STATE_VERSION, MULTIBAND_DYNAMICS_TYPE_ID,
    RMS_WINDOW_SECONDS, SMOOTHING_MS, STATE_WORDS,
    crossover::{CrossoverChannelState, Lr4Crossover},
    dynamics::{BandDetectorState, db_to_linear},
    runtime::MultibandDynamicsRuntime,
    settings::{BINDINGS, DESCRIPTORS, Settings, automation_supported, decode, encode},
};
use hex_dsp::OnePoleSmoother;
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterSemantics, ParameterValue,
};

pub struct MultibandDynamicsDefinition;
pub static MULTIBAND_DYNAMICS_DEFINITION: MultibandDynamicsDefinition = MultibandDynamicsDefinition;

impl NativeDeviceMetadata for MultibandDynamicsDefinition {
    fn type_id(&self) -> DeviceTypeId {
        MULTIBAND_DYNAMICS_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("multiband dynamics")
    }
    fn state_version(&self) -> u32 {
        MULTIBAND_DYNAMICS_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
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
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl MultibandDynamicsDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedMultibandDynamics, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = BINDINGS.iter().position(|b| b.descriptor.id == parameter) {
                admitted[index] = true;
            }
        }
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let make_smoother = |initial: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(initial, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let freq_low = make_smoother(f64::from(settings.freq_low_hz))?;
        let freq_high = make_smoother(f64::from(settings.freq_high_hz))?;
        let amount = make_smoother(f64::from(settings.amount))?;
        let output_gain = make_smoother(db_to_linear(f64::from(settings.output_gain_db)))?;
        let band_gains = [
            make_smoother(db_to_linear(f64::from(settings.bands[0].gain_db)))?,
            make_smoother(db_to_linear(f64::from(settings.bands[1].gain_db)))?,
            make_smoother(db_to_linear(f64::from(settings.bands[2].gain_db)))?,
        ];
        let crossover = Lr4Crossover::compute(
            f64::from(settings.freq_low_hz),
            f64::from(settings.freq_high_hz),
            sample_rate,
        );
        let rms_coeff = (-1.0 / (RMS_WINDOW_SECONDS * f64::from(sample_rate))).exp();
        let max_tail_frames = u64::from(sample_rate) * u64::from(MAX_TAIL_SECONDS);
        Ok(PreparedMultibandDynamics {
            settings,
            sample_rate,
            switch_frames: hex_dsp::ramp_frames_for_ms(sample_rate, SMOOTHING_MS)
                .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            admitted,
            freq_low,
            freq_high,
            amount,
            output_gain,
            band_gains,
            crossover,
            rms_coeff,
            max_tail_frames,
        })
    }
}

impl NativeDeviceDefinition for MultibandDynamicsDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedMultibandDynamics>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(automation_supported(id))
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
            processor: Some(PreparedProcessorFactory::Owned(std::sync::Arc::new(
                factory,
            ))),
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
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedMultibandDynamics {
    pub(super) settings: Settings,
    pub(super) sample_rate: u32,
    pub(super) switch_frames: u32,
    pub(super) admitted: [bool; STATE_WORDS],
    pub(super) freq_low: OnePoleSmoother,
    pub(super) freq_high: OnePoleSmoother,
    pub(super) amount: OnePoleSmoother,
    pub(super) output_gain: OnePoleSmoother,
    pub(super) band_gains: [OnePoleSmoother; 3],
    pub(super) crossover: Lr4Crossover,
    pub(super) rms_coeff: f64,
    pub(super) max_tail_frames: u64,
}

impl PreparedMultibandDynamics {
    pub(super) fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedMultibandDynamics {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<MultibandDynamicsRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: self.max_tail_frames,
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedMultibandDynamics {
    type Runtime = MultibandDynamicsRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        MultibandDynamicsRuntime::from_prepared(
            *self,
            [CrossoverChannelState::default(); 2],
            [BandDetectorState::default(); 3],
        )
    }
}
