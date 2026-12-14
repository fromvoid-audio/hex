//! Prepared EQ Three state, steady/bypassed runtime processing, and host trait bindings.

use super::{
    MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, SMOOTHING_MS, STATE_WORDS,
    crossover::{CrossoverPair, band_linear_gain},
    kernels::{
        ChannelState, STEADY_CHUNK_FRAMES, frames_all_safe_nonzero, process_frame_split,
        run_chunk_crossover_spec,
    },
    settings::{BINDINGS, EqThreeDefinition, Settings, automation_supported, decode},
};
use hex_dsp::{BiquadCoefficients, OnePoleSmoother, flush_quiet};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterSemantics,
};
use std::any::Any;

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
        let gain_smoothers = [
            make_smoother(band_linear_gain(settings.gain_low_db, settings.kill_low))?,
            make_smoother(band_linear_gain(settings.gain_mid_db, settings.kill_mid))?,
            make_smoother(band_linear_gain(settings.gain_high_db, settings.kill_high))?,
        ];
        let freq_low_smoother = make_smoother(f64::from(settings.freq_low_hz))?;
        let freq_high_smoother = make_smoother(f64::from(settings.freq_high_hz))?;
        let q_48 = [
            BiquadCoefficients::butterworth_section_q(2, 0).unwrap_or(0.541_196_100_146),
            BiquadCoefficients::butterworth_section_q(2, 1).unwrap_or(1.306_562_964_876),
        ];
        let crossover = CrossoverPair::compute(
            f64::from(settings.freq_low_hz),
            f64::from(settings.freq_high_hz),
            settings.slope != 0,
            sample_rate,
            q_48,
        );
        Ok(PreparedEqThree {
            settings,
            sample_rate,
            admitted,
            gain_smoothers,
            freq_low_smoother,
            freq_high_smoother,
            q_48,
            crossover,
            silence_frames: sample_rate / 2,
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
        decode(state)?;
        let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(automation_supported(parameter))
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
    pub(super) settings: Settings,
    pub(super) sample_rate: u32,
    pub(super) admitted: [bool; STATE_WORDS],
    pub(super) gain_smoothers: [OnePoleSmoother; 3],
    pub(super) freq_low_smoother: OnePoleSmoother,
    pub(super) freq_high_smoother: OnePoleSmoother,
    pub(super) q_48: [f64; 2],
    pub(super) crossover: CrossoverPair,
    pub(super) silence_frames: u32,
}

impl PreparedEqThree {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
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
        size_of::<EqThreeRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.silence_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedEqThree {
    type Runtime = EqThreeRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        EqThreeRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            gains: self.gain_smoothers,
            freq_low: self.freq_low_smoother,
            freq_high: self.freq_high_smoother,
            slope_48: self.settings.slope != 0,
            crossover: self.crossover,
            channels: [ChannelState::default(); 2],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EqThreeRuntime {
    pub(super) base: PreparedEqThree,
    pub(super) controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    pub(super) gains: [OnePoleSmoother; 3],
    pub(super) freq_low: OnePoleSmoother,
    pub(super) freq_high: OnePoleSmoother,
    pub(super) slope_48: bool,
    pub(super) crossover: CrossoverPair,
    pub(super) channels: [ChannelState; 2],
    pub(super) silent_frames: u32,
    pub(super) history_clear: bool,
}

impl EqThreeRuntime {
    pub(super) fn apply_targets(&mut self, settings: Settings) {
        self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low));
        self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid));
        self.gains[2].set_target(band_linear_gain(settings.gain_high_db, settings.kill_high));
        self.freq_low.set_target(f64::from(settings.freq_low_hz));
        self.freq_high.set_target(f64::from(settings.freq_high_hz));
        let next_slope = settings.slope != 0;
        if next_slope != self.slope_48 {
            self.slope_48 = next_slope;
            self.crossover = CrossoverPair::compute(
                self.freq_low.value(),
                self.freq_high.value(),
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
    }

    pub(super) fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 | 3 => {
                self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low))
            }
            1 | 4 => {
                self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid))
            }
            2 | 5 => self.gains[2]
                .set_target(band_linear_gain(settings.gain_high_db, settings.kill_high)),
            6 => self.freq_low.set_target(f64::from(settings.freq_low_hz)),
            7 => self.freq_high.set_target(f64::from(settings.freq_high_hz)),
            _ => {
                let next_slope = settings.slope != 0;
                if next_slope != self.slope_48 {
                    self.slope_48 = next_slope;
                    self.crossover = CrossoverPair::compute(
                        self.freq_low.value(),
                        self.freq_high.value(),
                        self.slope_48,
                        self.base.sample_rate,
                        self.base.q_48,
                    );
                }
            }
        }
    }

    pub(super) fn all_smoothers_settled(&self) -> bool {
        self.gains[0].is_settled()
            && self.gains[1].is_settled()
            && self.gains[2].is_settled()
            && self.freq_low.is_settled()
            && self.freq_high.is_settled()
    }

    #[inline]
    pub(super) fn advance_parameters(&mut self) -> [f64; 3] {
        let gains = [
            self.gains[0].advance(),
            self.gains[1].advance(),
            self.gains[2].advance(),
        ];
        if !self.freq_low.is_settled() || !self.freq_high.is_settled() {
            let fl = self.freq_low.advance();
            let fh = self.freq_high.advance();
            self.crossover.update_frequencies(
                fl,
                fh,
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
        gains
    }

    #[inline]
    pub(super) fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let gains = self.advance_parameters();
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => process_frame_split::<false, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, false) => process_frame_split::<true, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (false, true) => process_frame_split::<false, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, true) => process_frame_split::<true, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
        }
    }

    pub(super) fn process_steady_finite_nonzero<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        gains: [f64; 3],
    ) {
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let g0 = gains[0];
        let g1 = gains[1];
        let g2 = gains[2];
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            if run_chunk_crossover_spec::<SLOPE_48>(
                chunk,
                &mut low_buf,
                &mut upper_buf,
                &mut mid_buf,
                &mut self.channels,
                &self.crossover,
            ) {
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                for frame in chunk.iter_mut() {
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
        }
    }

    pub(super) fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let gains = [
            self.gains[0].value(),
            self.gains[1].value(),
            self.gains[2].value(),
        ];
        if frames_all_safe_nonzero(frames) {
            match (self.slope_48, bypassed) {
                (false, false) => self.process_steady_finite_nonzero::<false, false>(frames, gains),
                (true, false) => self.process_steady_finite_nonzero::<true, false>(frames, gains),
                (false, true) => self.process_steady_finite_nonzero::<false, true>(frames, gains),
                (true, true) => self.process_steady_finite_nonzero::<true, true>(frames, gains),
            }
            return;
        }
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => {
                for frame in frames {
                    process_frame_split::<false, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, false) => {
                for frame in frames {
                    process_frame_split::<true, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (false, true) => {
                for frame in frames {
                    process_frame_split::<false, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, true) => {
                for frame in frames {
                    process_frame_split::<true, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
        }
    }
}

impl NativeProcessorRuntime for EqThreeRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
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
        self.controls.reset();
        self.gains = self.base.gain_smoothers;
        self.freq_low = self.base.freq_low_smoother;
        self.freq_high = self.base.freq_high_smoother;
        self.slope_48 = self.base.settings.slope != 0;
        self.crossover = self.base.crossover;
        self.channels = [ChannelState::default(); 2];
        self.silent_frames = 0;
        self.history_clear = true;
    }
    fn is_quiescent(&self) -> bool {
        self.history_clear || self.channels.iter().all(ChannelState::is_clear)
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| previous.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| previous.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
            dst.inherit_value(src);
        }
        self.freq_low.inherit_value(&previous.freq_low);
        self.freq_high.inherit_value(&previous.freq_high);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.slope_48 = previous.slope_48;
            for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
                dst.set_target(src.target());
            }
            self.freq_low.set_target(previous.freq_low.target());
            self.freq_high.set_target(previous.freq_high.target());
        }
        self.crossover = CrossoverPair::compute(
            self.freq_low.value(),
            self.freq_high.value(),
            self.slope_48,
            self.base.sample_rate,
            self.base.q_48,
        );
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
