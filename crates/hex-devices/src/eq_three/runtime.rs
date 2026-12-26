//! Prepared state and host trait bindings. The gentle core runs first and, in
//! the split shape, only for the high pass and output level.
use super::{
    GENTLE, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, SPLIT, STATE_WORDS,
    gentle::{self, GentleRuntime, PreparedGentle},
    lanes::Lanes,
    parameter,
    settings::{EqThreeDefinition, automation_supported, bindings, decode},
    split::{self, PreparedSplit, SplitRuntime},
};
use crate::parameter_binding::{Binding, binding};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeParameterAutomation,
    NativeProcessorRuntime, OutputTail, PreparedNativeProcessor, PreparedProcessorFactory,
    PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterSemantics,
};
use std::any::Any;

/// Whether the gentle core reads `parameter` in `shape`.
fn gentle_reads(shape: u32, parameter: ParameterId) -> bool {
    match parameter {
        parameter::HIGH_PASS | parameter::OUTPUT_GAIN => true,
        parameter::LOW | parameter::MID | parameter::HIGH | parameter::MID_FREQ => shape == GENTLE,
        _ => false,
    }
}

fn split_reads(parameter: ParameterId) -> bool {
    split::BINDINGS
        .iter()
        .any(|binding| binding.descriptor.id == parameter)
}

impl EqThreeDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedEqThree, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let shape = settings.shape;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = binding(bindings(shape), parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(shape, parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = bindings(shape)
                .iter()
                .position(|b| b.descriptor.id == parameter)
            {
                admitted[index] = true;
            }
        }
        let gentle_admitted: [bool; gentle::PARAMETERS] = std::array::from_fn(|index| {
            let id = gentle::BINDINGS[index].descriptor.id;
            gentle_reads(shape, id) && parameters.contains(&id)
        });
        let split_admitted: [bool; split::PARAMETERS] = std::array::from_fn(|index| {
            shape == SPLIT && parameters.contains(&split::BINDINGS[index].descriptor.id)
        });
        let strip = settings.gentle();
        // The split core does not run in the gentle shape, where the band
        // levels can lie outside its range.
        let bands = if shape == SPLIT {
            settings.split()
        } else {
            split::Settings::default()
        };
        Ok(PreparedEqThree {
            shape,
            sample_rate,
            admitted,
            gentle_always_runs: shape == GENTLE
                || strip.high_pass
                || strip.output_gain_db != 0.0
                || gentle_admitted.contains(&true),
            gentle: PreparedGentle::new(strip, sample_rate, gentle_admitted)?,
            split: PreparedSplit::new(bands, sample_rate, split_admitted)?,
        })
    }
}

impl NativeDeviceDefinition for EqThreeDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedEqThree>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let shape = decode(state)?.shape;
        let Ok(binding) = binding(bindings(shape), parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(automation_supported(shape, parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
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
pub struct PreparedEqThree {
    shape: u32,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    /// False when the split shape leaves the high pass and output level alone.
    gentle_always_runs: bool,
    gentle: PreparedGentle,
    split: PreparedSplit,
}

impl PreparedEqThree {
    fn supported(
        &self,
        parameter: ParameterId,
    ) -> Option<&'static Binding<super::settings::Settings>> {
        bindings(self.shape)
            .iter()
            .zip(self.admitted)
            .find(|(binding, admitted)| *admitted && binding.descriptor.id == parameter)
            .map(|(binding, _)| binding)
    }
}

impl PreparedNativeProcessor for PreparedEqThree {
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
        self.supported(parameter).map(|binding| binding.descriptor)
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supported(parameter).is_some()
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supported(parameter).map(|binding| binding.semantics)
    }
    fn runtime_version(&self) -> u32 {
        2
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<EqThreeRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        // Each core that runs settles within half a second of its own input.
        let cores = u64::from(self.gentle_always_runs) + u64::from(self.shape == SPLIT);
        OutputTail::Finite {
            max_tail_frames: cores * u64::from(self.sample_rate / 2),
        }
    }
    fn frequency_response_at_hz(&self, frequency_hz: f32) -> Option<[f32; 2]> {
        if self.shape != GENTLE || !frequency_hz.is_finite() || frequency_hz <= 0.0 {
            return None;
        }
        let magnitude = self.gentle.magnitude_at_hz(f64::from(frequency_hz)) as f32;
        Some([magnitude, magnitude])
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedEqThree {
    type Runtime = EqThreeRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        EqThreeRuntime {
            base: *self,
            gentle: self.gentle.create_runtime(),
            split: self.split.create_runtime(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EqThreeRuntime {
    base: PreparedEqThree,
    gentle: GentleRuntime,
    split: SplitRuntime,
}

impl EqThreeRuntime {
    /// A high pass or output level that was just switched off still has to glide.
    fn gentle_runs(&self) -> bool {
        self.base.gentle_always_runs || !self.gentle.all_smoothers_settled()
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if self.gentle_runs() {
            self.gentle.process_frames(frames, bypassed);
        } else {
            self.gentle.clear_history();
        }
        if self.base.shape == SPLIT {
            self.split.process_frames(frames, bypassed);
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let shape = self.base.shape;
        if values
            .parameter_ids()
            .iter()
            .any(|&id| self.base.supported(id).is_none())
        {
            return Err(DeviceContractError::UnknownParameter);
        }
        if self.gentle_runs() {
            let lanes = Lanes::new(values, |id| gentle_reads(shape, id))?;
            self.gentle.process_automated(frames, &lanes, bypassed)?;
        } else {
            self.gentle.clear_history();
        }
        if shape == SPLIT {
            let lanes = Lanes::new(values, split_reads)?;
            self.split.process_automated(frames, &lanes, bypassed)?;
        }
        Ok(())
    }

    fn compatible<'a>(&self, previous: &'a dyn NativeProcessorRuntime) -> Option<&'a Self> {
        // Another shape starts fresh, so the host fades between the two.
        previous.as_any().downcast_ref::<Self>().filter(|previous| {
            previous.base.sample_rate == self.base.sample_rate
                && previous.base.shape == self.base.shape
        })
    }
}

impl NativeProcessorRuntime for EqThreeRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supported(parameter).is_some()
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.gentle.reset();
        self.split.reset();
    }
    fn is_quiescent(&self) -> bool {
        self.gentle.is_quiescent() && self.split.is_quiescent()
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.compatible(previous).is_some()
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(previous) = self.compatible(previous) {
            self.gentle.copy_history_from(&previous.gentle);
            self.split.copy_history_from(&previous.split);
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
