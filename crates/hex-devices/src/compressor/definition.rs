//! Compressor device definition, metadata trait impls, and prepared inline factory.
use super::*;

/// Built-in Compressor metadata, portable state codec, and control-side processor.
pub struct CompressorDefinition;

pub static COMPRESSOR_DEFINITION: CompressorDefinition = CompressorDefinition;

impl NativeDeviceMetadata for CompressorDefinition {
    fn type_id(&self) -> DeviceTypeId {
        COMPRESSOR_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("compressor")
    }
    fn state_version(&self) -> u32 {
        COMPRESSOR_STATE_VERSION
    }
    fn auxiliary_input(&self) -> AuxiliaryInput {
        AuxiliaryInput::Stereo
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
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(CompressorSettings::default())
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
        let settings = decode(state)?;
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&settings))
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
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl CompressorDefinition {
    /// Closed fixed-inline factory for the same native detector, smoothing and
    /// auxiliary-input paths as the registered runtime.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedCompressor, DeviceContractError> {
        PreparedCompressor::new(state, sample_rate, parameters)
    }
}

impl NativeDeviceDefinition for CompressorDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        // The prepared factory contains only inline settings and coefficients.
        Some(crate::source_effect_arc_bytes::<PreparedCompressor>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(crate::parameter_binding::binding(&BINDINGS, id)
            .is_ok_and(|b| b.declares_arrangement_automation()))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            PreparedCompressor::new(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            PreparedCompressor::new(state, context.sample_rate, &[])?,
        )))
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        let _ = decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        let _ = decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedCompressor::new(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

/// Closed native Compressor factory with fixed inline settings.
#[derive(Clone, Copy)]
pub struct PreparedCompressor {
    pub(super) admitted: [bool; PARAM_COUNT],
    pub(super) settings: CompressorSettings,
    pub(super) sample_rate: u32,
    pub(super) attack_alpha: f64,
    pub(super) release_alpha: f64,
    pub(super) gain_alpha: f64,
    pub(super) rms_alpha: f64,
    pub(super) auto_release_alpha: f64,
    pub(super) sidechain_gain_linear: f64,
    pub(super) lookahead_frames: u32,
    pub(super) ballistics_coeffs: BallisticsCoeffs,
}

impl PreparedNativeProcessor for PreparedCompressor {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.supports(id)
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|_| self.supports(id))
            .map(|b| b.descriptor)
    }
    fn parameter_modulation_semantics(
        &self,
        id: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|binding| {
                self.supports(id)
                    && binding.semantics.modulation
                        == hex_lattice_contract::ParameterModulation::SampleRate
            })
            .map(|binding| binding.semantics)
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
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<CompressorRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.lookahead_frames)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.lookahead_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedCompressor {
    type Runtime = CompressorRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        let initial_makeup = f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        let runtime = CompressorRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            settings: self.settings,
            sample_rate: self.sample_rate,
            attack_alpha: self.attack_alpha,
            release_alpha: self.release_alpha,
            gain_alpha: self.gain_alpha,
            rms_alpha: self.rms_alpha,
            auto_release_alpha: self.auto_release_alpha,
            sidechain_gain_linear: self.sidechain_gain_linear,
            lookahead_frames: self.lookahead_frames,
            ballistics_coeffs: self.ballistics_coeffs,
            energy: [0.0; 2],
            detector_ramp: hex_dsp::LinearRamp::settled(f64::from(
                self.settings.detector == Detector::Rms,
            )),
            envelope: 0.0,
            log_envelope_db: SILENCE_FLOOR_DB,
            auto_release_env_db: 0.0,
            gain_db: initial_makeup,
            makeup_db_smoothed: initial_makeup,
            reduction_db: 0.0,
            ballistics: GainBallistics::new(),
            hold: Default::default(),
            meter: DynamicsMeter::default(),
            mix_ramp: hex_dsp::LinearRamp::settled(f64::from(self.settings.dry_wet)),
            sidechain_eq: SidechainEq::new(
                self.settings.sidechain_eq_mode,
                self.settings.sidechain_eq_freq_hz,
                self.settings.sidechain_eq_q,
                self.sample_rate,
            ),
            lookahead_pos: 0,
            lookahead_buf: [[0.0; 2]; MAX_LOOKAHEAD_FRAMES],
        };
        runtime.check_inline_ownership();
        runtime
    }
}
