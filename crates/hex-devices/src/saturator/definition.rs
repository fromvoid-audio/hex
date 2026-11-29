//! Saturator device definition, filter design helpers, and prepared factory.
use super::*;

/// Built-in Saturator metadata, portable state codec and control-side processor.
pub struct SaturatorDefinition;

pub static SATURATOR_DEFINITION: SaturatorDefinition = SaturatorDefinition;

impl NativeDeviceMetadata for SaturatorDefinition {
    fn display_name(&self) -> Option<&'static str> {
        Some("saturator")
    }

    fn type_id(&self) -> DeviceTypeId {
        SATURATOR_TYPE_ID
    }

    fn state_version(&self) -> u32 {
        SATURATOR_STATE_VERSION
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
        encode(SaturatorSettings::default())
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

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_with_sample_rate_modulation(
            &BINDINGS,
            state,
            id,
            decode,
            runtime_parameter_automation_supported,
        )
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

// The current concrete direct-control path implements only these fixed
// IDs, with value-only/no-smoothing updates. Other families may explicitly
// implement structural/smoothed delivery without changing Binding metadata.
pub(super) fn runtime_parameter_automation_supported(parameter: ParameterId) -> bool {
    let implemented = parameter
        .value()
        .checked_sub(1)
        .is_some_and(|index| (index as usize) < PARAM_COUNT);
    let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
        return false;
    };
    implemented
        && binding.declares_arrangement_automation()
        && binding.semantics.normalization
            != hex_lattice_contract::ParameterNormalization::Unspecified
        && binding.semantics.stepping != hex_lattice_contract::ParameterStepping::Unspecified
        && binding.semantics.change_impact == hex_lattice_contract::ParameterChangeImpact::ValueOnly
        && binding.semantics.smoothing == hex_lattice_contract::ParameterSmoothing::None
}

impl NativeDeviceDefinition for SaturatorDefinition {
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(runtime_parameter_automation_supported(parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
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
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

pub(super) fn amplitude_from_db(db: f32) -> Result<f64, DeviceContractError> {
    hex_dsp::Decibels::new(f64::from(db))
        .and_then(hex_dsp::Decibels::linear_amplitude)
        .map(hex_dsp::LinearAmplitude::value)
        .map_err(|_| DeviceContractError::InvalidParameterValue)
}

pub(super) fn base_filter_pair(
    sample_rate: u32,
    base_db: f32,
) -> Result<(hex_dsp::BiquadCoefficients, hex_dsp::BiquadCoefficients), DeviceContractError> {
    if base_db == 0.0 {
        return Ok((
            hex_dsp::BiquadCoefficients::IDENTITY,
            hex_dsp::BiquadCoefficients::IDENTITY,
        ));
    }
    let sr = f64::from(sample_rate);
    let freq = BASE_SHELF_HZ.min(sr * 0.45);
    let pre = hex_dsp::BiquadCoefficients::low_shelf_q(freq, sr, FRAC_1_SQRT_2, f64::from(base_db))
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
    let post =
        hex_dsp::BiquadCoefficients::low_shelf_q(freq, sr, FRAC_1_SQRT_2, -f64::from(base_db))
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
    Ok((pre, post))
}

pub(super) fn color_filter_pair(
    sample_rate: u32,
    settings: SaturatorSettings,
) -> Result<(hex_dsp::BiquadCoefficients, hex_dsp::BiquadCoefficients), DeviceContractError> {
    if !settings.color_active() {
        return Ok((
            hex_dsp::BiquadCoefficients::IDENTITY,
            hex_dsp::BiquadCoefficients::IDENTITY,
        ));
    }
    let sr = f64::from(sample_rate);
    let freq = f64::from(settings.color_freq_hz).clamp(30.0, sr * 0.45);
    let q = 0.5 * 8.0_f64.powf(f64::from(settings.color_width));
    let depth = f64::from(settings.color_depth_db);
    let pre = hex_dsp::BiquadCoefficients::peaking(freq, sr, q, depth)
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
    let post = hex_dsp::BiquadCoefficients::peaking(freq, sr, q, -depth)
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
    Ok((pre, post))
}

pub(super) fn dc_blocker_pole(sample_rate: u32) -> f64 {
    hex_dsp::frequency_pole(DC_BLOCKER_HZ, f64::from(sample_rate)).unwrap_or(0.998)
}

pub(super) fn tail_limit_frames(
    sample_rate: u32,
    settings: SaturatorSettings,
    automation_mask: u32,
) -> u32 {
    if settings.has_active_filters()
        || settings.dc_filter
        || (automation_mask & FILTER_AUTOMATION_MASK) != 0
    {
        sample_rate.saturating_mul(2)
    } else {
        TAIL_FRAMES as u32
    }
}

/// Closed control-prepared Saturator factory. All fields are fixed inline;
/// canonical envelope backing stays in the host's existing program owner.
#[derive(Clone, Copy, Debug)]
pub struct PreparedSaturator {
    pub(super) automation_mask: u32,
    pub(super) settings: SaturatorSettings,
    pub(super) sample_rate: u32,
    pub(super) drive_gain: f64,
    pub(super) output_gain: f64,
    pub(super) pre_base: hex_dsp::BiquadCoefficients,
    pub(super) post_base: hex_dsp::BiquadCoefficients,
    pub(super) pre_color: hex_dsp::BiquadCoefficients,
    pub(super) post_color: hex_dsp::BiquadCoefficients,
    pub(super) dc_pole: f64,
    pub(super) tail_limit: u32,
}

impl PreparedNativeProcessor for PreparedSaturator {
    fn supports_latency_aligned_bypass(&self) -> bool {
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
            .then(|| DESCRIPTORS.iter().find(|d| d.id == parameter).copied())
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        if !self.supports_parameter_automation(parameter) {
            return None;
        }
        let binding = crate::parameter_binding::binding(&BINDINGS, parameter).ok()?;
        Some(hex_lattice_contract::ParameterSemantics {
            modulation: hex_lattice_contract::ParameterModulation::SampleRate,
            ..binding.semantics
        })
    }

    fn runtime_version(&self) -> u32 {
        2
    }

    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<SaturatorRuntime>()
    }

    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(LATENCY_FRAMES as u32)
    }

    fn output_tail(&self) -> OutputTail {
        // Oversampler histories, dry delay, and any active Base/Color/DC IIR
        // stages drain and flush within this exact bound.
        OutputTail::Finite {
            max_tail_frames: u64::from(self.tail_limit),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedSaturator {
    type Runtime = SaturatorRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        self.check_inline_ownership();
        let runtime = SaturatorRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(
                self.settings,
                std::array::from_fn(|index| self.automation_mask & (1u32 << index) != 0),
            ),
            settings: self.settings,
            sample_rate: self.sample_rate,
            gain_ramps: [
                hex_dsp::LinearRamp::settled(self.drive_gain),
                hex_dsp::LinearRamp::settled(self.output_gain),
            ],
            kernel: Kernel::shared(),
            channels: [Oversampler::default(); 2],
            delay: [[0.0; 2]; LATENCY_FRAMES],
            delay_index: 0,
            pre_base: [hex_dsp::Biquad::new(self.pre_base); 2],
            post_base: [hex_dsp::Biquad::new(self.post_base); 2],
            pre_color: [hex_dsp::Biquad::new(self.pre_color); 2],
            post_color: [hex_dsp::Biquad::new(self.post_color); 2],
            dc_pole: self.dc_pole,
            dc_in: [0.0; 2],
            dc_out: [0.0; 2],
            ws_tag: WS_TAG_A,
            silent_frames: self.tail_limit,
            tail_limit: self.tail_limit,
        };
        runtime.check_inline_ownership();
        runtime
    }
}
