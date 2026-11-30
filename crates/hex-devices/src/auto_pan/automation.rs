//! Producer-independent canonical values feed the existing Auto Pan-Tremolo transitions.
//! This adapter owns no curves, clock, modulation graph or resource custody.
use super::*;

pub(super) fn supported(parameter: ParameterId) -> bool {
    let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
        return false;
    };
    parameter
        .value()
        .checked_sub(1)
        .is_some_and(|index| (index as usize) < PARAM_COUNT)
        && binding.declares_arrangement_automation()
        && binding.semantics.smoothing == hex_lattice_contract::ParameterSmoothing::DeviceManaged
        && binding.semantics.change_impact == hex_lattice_contract::ParameterChangeImpact::ValueOnly
}

impl AutoPanDefinition {
    /// Asset-free, fixed-inline constructor used by the closed storage owner.
    /// Each admitted parameter uses the original 5 ms transition, including the
    /// first available value and fallback to authored base on absent origin.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedAutoPan, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut automation_mask = 0u32;
        for parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, *parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !supported(*parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            let shift = parameter
                .value()
                .checked_sub(1)
                .filter(|shift| (*shift as usize) < PARAM_COUNT)
                .ok_or(DeviceContractError::UnknownParameter)?;
            automation_mask |= 1u32
                .checked_shl(shift)
                .ok_or(DeviceContractError::UnknownParameter)?;
        }
        let result = PreparedAutoPan {
            settings,
            sample_rate,
            automation_mask,
            ramp_frames: ((f64::from(sample_rate) * DEFAULT_RAMP_MS / 1_000.0).ceil() as u32)
                .max(1),
        };
        result.check_inline_ownership();
        Ok(result)
    }
}
impl PreparedAutoPan {
    pub(super) fn supports(&self, parameter: ParameterId) -> bool {
        supported(parameter)
            && parameter
                .value()
                .checked_sub(1)
                .and_then(|shift| 1u32.checked_shl(shift))
                .is_some_and(|bit| self.automation_mask & bit != 0)
    }
    pub(super) fn check_inline_ownership(&self) {
        let Self {
            settings,
            sample_rate,
            ramp_frames,
            automation_mask,
        } = self;
        let _: (&u32, &u32, &u32) = (sample_rate, ramp_frames, automation_mask);
        settings.check_inline();
    }
}
impl AutoPanSettings {
    fn check_inline(&self) {
        let Self {
            amount,
            rate_hz,
            right_phase_degrees,
            waveform,
            mode,
            rate_mode,
            sync_division,
            offset_degrees,
            shape,
            invert,
            stereo_mode,
            spin,
            mod_mode,
        } = self;
        let _: (&f32, &f32, &f32) = (amount, rate_hz, right_phase_degrees);
        let _: (&f32, &f32, &f32) = (offset_degrees, shape, spin);
        let _: (&Waveform, &PanMode, &RateMode, &SyncDivision) =
            (waveform, mode, rate_mode, sync_division);
        let _: (&bool, &StereoMode, &ModMode) = (invert, stereo_mode, mod_mode);
    }
}
impl AutoPanTargets {
    fn check_inline(&self) {
        let Self {
            amount,
            rate_hz,
            right_phase_degrees,
            waveform,
            mode,
            rate_mode,
            sync_division,
            offset_degrees,
            shape,
            invert,
            stereo_mode,
            spin,
            mod_mode,
        } = self;
        let _: (&f64, &f64, &f64) = (amount, rate_hz, right_phase_degrees);
        let _: (&f64, &f64, &f64) = (offset_degrees, shape, spin);
        let _: (&Waveform, &PanMode, &RateMode, &SyncDivision) =
            (waveform, mode, rate_mode, sync_division);
        let _: (&bool, &StereoMode, &ModMode) = (invert, stereo_mode, mod_mode);
    }
}
impl AutoPanDspState {
    fn check_inline(&self) {
        let Self {
            sample_rate,
            ramp_frames,
            phase_cycles,
            cycle_count,
            right_phase_cycles,
            right_cycle_count,
            amount,
            rate_hz,
            right_phase_degrees,
            offset_degrees,
            shape,
            spin,
            tremolo_mix,
            invert_mix,
            mod_mix,
            waveform_weights,
            active_ramps,
            targets,
        } = self;
        let _: (&u32, &u32, &f64, &u64) = (sample_rate, ramp_frames, phase_cycles, cycle_count);
        let _: (&f64, &u64) = (right_phase_cycles, right_cycle_count);
        let _: (
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
        ) = (amount, rate_hz, right_phase_degrees, offset_degrees);
        let _: (
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
            &hex_dsp::LinearRamp,
        ) = (shape, spin, tremolo_mix, invert_mix);
        let _: (
            &hex_dsp::LinearRamp,
            &[hex_dsp::LinearRamp; Waveform::COUNT],
            &u32,
        ) = (mod_mix, waveform_weights, active_ramps);
        targets.check_inline();
    }
}
impl AutoPanRuntime {
    pub(super) fn check_inline_ownership(&self) {
        let Self {
            base,
            controls,
            dsp,
        } = self;
        base.check_inline_ownership();
        controls.check_inline(AutoPanSettings::check_inline);
        dsp.check_inline();
    }
    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                let targets = AutoPanTargets::from(next.effective());
                // No fallible DSP derivation follows validated typed values.
                self.dsp.retarget(targets);
                self.controls.install(next);
            }
            if self.dsp.can_use_hz_phase_fast_path() {
                self.dsp.process_hz_phase_block(frames, bypassed);
                return Ok(());
            }
            let sync = self.dsp.targets.rate_mode == RateMode::Sync;
            for (offset, frame) in frames.iter_mut().enumerate() {
                let original = *frame;
                let (tempo_bpm, beat) = if sync {
                    clock_timing(clock, offset)
                } else {
                    (FALLBACK_TEMPO_BPM, None)
                };
                self.dsp.process_frame(frame, tempo_bpm, beat);
                if bypassed {
                    *frame = original;
                }
            }
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            // Sample offset 0 through the full multi-lane path so all constant lanes,
            // removed lanes, and initial control installation happen atomically.
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                lane_values[0],
            )? {
                let targets = AutoPanTargets::from(next.effective());
                self.dsp.retarget(targets);
                self.controls.install(next);
            }
            {
                let frame = &mut frames[0];
                let original = *frame;
                let (tempo_bpm, beat) = if self.dsp.targets.rate_mode == RateMode::Sync {
                    clock_timing(clock, 0)
                } else {
                    (FALLBACK_TEMPO_BPM, None)
                };
                self.dsp.process_frame(frame, tempo_bpm, beat);
                if bypassed {
                    *frame = original;
                }
            }
            if frames.len() == 1 {
                return Ok(());
            }
            let varying_binding = resolved.slot_binding_index(varying_slot);
            if varying_binding == 0 && self.dsp.can_use_hz_phase_fast_path() {
                let rate_hz = self.dsp.rate_hz.value();
                let phase_step = rate_hz / f64::from(self.dsp.sample_rate);
                let right_phase_offset = self.dsp.right_phase_degrees.value() / 360.0;
                let waveform = self.dsp.targets.waveform;
                let edge = rate_hz * EDGE_SECONDS;
                let mut phase = self.dsp.phase_cycles;
                let mut cycle = self.dsp.cycle_count;
                let mut processed_any = false;
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    let update = self.controls.update_initialized_single_varying(
                        &BINDINGS,
                        &mut resolved,
                        varying_slot,
                        lane_values[offset],
                    );
                    match update {
                        Ok(Some(_)) => {
                            self.dsp
                                .retarget_amount(f64::from(self.controls.effective_ref().amount));
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.dsp.phase_cycles = phase;
                            self.dsp.cycle_count = cycle;
                            if processed_any {
                                self.dsp.sync_right_phase_from_left(right_phase_offset);
                            }
                            return Err(err);
                        }
                    }
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
                    if !left.is_finite() || !right.is_finite() {
                        continue;
                    }
                    processed_any = true;
                    let amount = advance_masked_ramp(
                        &mut self.dsp.amount,
                        &mut self.dsp.active_ramps,
                        RAMP_AMOUNT,
                    );
                    if !bypassed && amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0
                    {
                        let (left_lfo, right_lfo) = if waveform == Waveform::Sine {
                            let left_lfo = sine_lfo(phase);
                            let right_lfo = if right_phase_offset == 0.5 {
                                1.0 - left_lfo
                            } else if right_phase_offset == 0.0 {
                                left_lfo
                            } else {
                                let (right_phase, _) = wrap_unit_phase(phase + right_phase_offset);
                                sine_lfo(right_phase)
                            };
                            (left_lfo, right_lfo)
                        } else {
                            let left_lfo = waveform.lfo_with_edge(phase, cycle, edge);
                            let (right_phase, right_carry) =
                                wrap_unit_phase(phase + right_phase_offset);
                            let right_lfo = waveform.lfo_with_edge(
                                right_phase,
                                cycle.wrapping_add(right_carry as u64),
                                edge,
                            );
                            (left_lfo, right_lfo)
                        };
                        let base_gain = 1.0 - amount;
                        frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
                        frame[1] = (right * (base_gain + amount * right_lfo)) as f32;
                    }
                    advance_phase_step(&mut phase, &mut cycle, phase_step);
                }
                self.dsp.phase_cycles = phase;
                self.dsp.cycle_count = cycle;
                if processed_any {
                    self.dsp.sync_right_phase_from_left(right_phase_offset);
                }
                return Ok(());
            }
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(binding_index) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    self.dsp
                        .retarget_single_binding(binding_index, self.controls.effective_ref());
                }
                let original = *frame;
                let (tempo_bpm, beat) = if self.dsp.targets.rate_mode == RateMode::Sync {
                    clock_timing(clock, offset)
                } else {
                    (FALLBACK_TEMPO_BPM, None)
                };
                self.dsp.process_frame(frame, tempo_bpm, beat);
                if bypassed {
                    *frame = original;
                }
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                let targets = AutoPanTargets::from(next.effective());
                // No fallible DSP derivation follows validated typed values.
                self.dsp.retarget(targets);
                self.controls.install(next);
            }
            let original = *frame;
            let (tempo_bpm, beat) = if self.dsp.targets.rate_mode == RateMode::Sync {
                clock_timing(clock, offset)
            } else {
                (FALLBACK_TEMPO_BPM, None)
            };
            self.dsp.process_frame(frame, tempo_bpm, beat);
            if bypassed {
                *frame = original;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "automation_tests.rs"]
mod tests;
