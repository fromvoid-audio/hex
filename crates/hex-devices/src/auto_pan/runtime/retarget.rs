//! LFO evaluation, parameter retargeting, and `NativeProcessorRuntime` impl for `AutoPanRuntime`.

use super::*;

impl AutoPanDspState {
    #[inline]
    pub(in super::super) fn lfo(&self, phase: f64, cycle: u64, edge: f64) -> f64 {
        // Preserve the original Sine arithmetic and avoid blending when steady.
        if self.active_ramps & RAMP_WAVEFORM_MASK == 0 {
            return self.targets.waveform.lfo_with_edge(phase, cycle, edge);
        }
        if let Some(index) = self
            .waveform_weights
            .iter()
            .position(|weight| weight.value() == 1.0)
        {
            return Waveform::ALL[index].lfo_with_edge(phase, cycle, edge);
        }
        self.waveform_weights
            .iter()
            .zip(Waveform::ALL)
            .filter(|(weight, _)| weight.value() != 0.0)
            .map(|(weight, waveform)| weight.value() * waveform.lfo_with_edge(phase, cycle, edge))
            .sum::<f64>()
            .clamp(0.0, 1.0)
    }

    pub(in super::super) fn copy_history_and_retarget(&mut self, previous: &Self) {
        self.waveform_weights = previous.waveform_weights;
        self.phase_cycles = previous.phase_cycles;
        self.cycle_count = previous.cycle_count;
        self.right_phase_cycles = previous.right_phase_cycles;
        self.right_cycle_count = previous.right_cycle_count;
        self.amount = previous.amount;
        self.rate_hz = previous.rate_hz;
        self.right_phase_degrees = previous.right_phase_degrees;
        self.offset_degrees = previous.offset_degrees;
        self.shape = previous.shape;
        self.spin = previous.spin;
        self.tremolo_mix = previous.tremolo_mix;
        self.invert_mix = previous.invert_mix;
        self.mod_mix = previous.mod_mix;
        self.active_ramps = previous.active_ramps;
        let targets = self.targets;
        self.targets = previous.targets;
        self.retarget(targets);
    }

    #[inline]
    pub(in super::super) fn retarget_amount(&mut self, amount: f64) {
        if amount != self.targets.amount {
            self.amount.retarget(amount, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_AMOUNT, self.amount.is_active());
            self.targets.amount = amount;
        }
    }

    #[inline]
    pub(in super::super) fn retarget_single_binding(
        &mut self,
        binding_index: usize,
        settings: &AutoPanSettings,
    ) {
        match binding_index {
            0 => self.retarget_amount(f64::from(settings.amount)),
            1 => {
                let rate_hz = f64::from(settings.rate_hz);
                if rate_hz != self.targets.rate_hz {
                    self.rate_hz.retarget(rate_hz, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_RATE_HZ,
                        self.rate_hz.is_active(),
                    );
                    self.targets.rate_hz = rate_hz;
                }
            }
            2 => {
                let right_phase_degrees =
                    normalize_degrees(f64::from(settings.right_phase_degrees));
                if right_phase_degrees != self.targets.right_phase_degrees {
                    let from = normalize_degrees(self.right_phase_degrees.value());
                    self.right_phase_degrees.reset(from);
                    let delta = shortest_degrees(from, right_phase_degrees);
                    self.right_phase_degrees
                        .retarget(from + delta, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_RIGHT_PHASE,
                        self.right_phase_degrees.is_active(),
                    );
                    self.targets.right_phase_degrees = right_phase_degrees;
                }
            }
            3 => {
                if settings.waveform != self.targets.waveform {
                    for (index, weight) in self.waveform_weights.iter_mut().enumerate() {
                        weight.retarget(
                            f64::from(index == settings.waveform as usize),
                            self.ramp_frames,
                        );
                        update_ramp_bit(
                            &mut self.active_ramps,
                            1u32 << (RAMP_WAVEFORM_SHIFT + index as u32),
                            weight.is_active(),
                        );
                    }
                    self.targets.waveform = settings.waveform;
                }
            }
            4 => {
                if settings.mode != self.targets.mode {
                    self.tremolo_mix.retarget(
                        f64::from(settings.mode == PanMode::Tremolo),
                        self.ramp_frames,
                    );
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_TREMOLO_MIX,
                        self.tremolo_mix.is_active(),
                    );
                    self.targets.mode = settings.mode;
                }
            }
            5 => self.targets.rate_mode = settings.rate_mode,
            6 => self.targets.sync_division = settings.sync_division,
            7 => {
                let offset_degrees = normalize_degrees(f64::from(settings.offset_degrees));
                if offset_degrees != self.targets.offset_degrees {
                    let from = normalize_degrees(self.offset_degrees.value());
                    self.offset_degrees.reset(from);
                    let delta = shortest_degrees(from, offset_degrees);
                    self.offset_degrees.retarget(from + delta, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_OFFSET,
                        self.offset_degrees.is_active(),
                    );
                    self.targets.offset_degrees = offset_degrees;
                }
            }
            8 => {
                let shape = f64::from(settings.shape);
                if shape != self.targets.shape {
                    self.shape.retarget(shape, self.ramp_frames);
                    update_ramp_bit(&mut self.active_ramps, RAMP_SHAPE, self.shape.is_active());
                    self.targets.shape = shape;
                }
            }
            9 => {
                if settings.invert != self.targets.invert {
                    self.invert_mix
                        .retarget(f64::from(settings.invert), self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_INVERT_MIX,
                        self.invert_mix.is_active(),
                    );
                    self.targets.invert = settings.invert;
                }
            }
            10 => self.targets.stereo_mode = settings.stereo_mode,
            11 => {
                let spin = f64::from(settings.spin);
                if spin != self.targets.spin {
                    self.spin.retarget(spin, self.ramp_frames);
                    update_ramp_bit(&mut self.active_ramps, RAMP_SPIN, self.spin.is_active());
                    self.targets.spin = spin;
                }
            }
            12 => {
                if settings.mod_mode != self.targets.mod_mode {
                    self.mod_mix.retarget(
                        f64::from(settings.mod_mode == ModMode::Modulate),
                        self.ramp_frames,
                    );
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_MOD_MIX,
                        self.mod_mix.is_active(),
                    );
                    self.targets.mod_mode = settings.mod_mode;
                }
            }
            _ => self.retarget(AutoPanTargets::from(*settings)),
        }
    }

    // Values were validated by the typed binding before reaching this infallible
    // DSP-only transition. Held values never restart an in-flight ramp.
    pub(in super::super) fn retarget(&mut self, targets: AutoPanTargets) {
        if targets.waveform != self.targets.waveform {
            for (index, weight) in self.waveform_weights.iter_mut().enumerate() {
                weight.retarget(
                    f64::from(index == targets.waveform as usize),
                    self.ramp_frames,
                );
                update_ramp_bit(
                    &mut self.active_ramps,
                    1u32 << (RAMP_WAVEFORM_SHIFT + index as u32),
                    weight.is_active(),
                );
            }
        }
        if targets.amount != self.targets.amount {
            self.amount.retarget(targets.amount, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_AMOUNT, self.amount.is_active());
        }
        if targets.rate_hz != self.targets.rate_hz {
            self.rate_hz.retarget(targets.rate_hz, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_RATE_HZ,
                self.rate_hz.is_active(),
            );
        }
        if targets.right_phase_degrees != self.targets.right_phase_degrees {
            let from = normalize_degrees(self.right_phase_degrees.value());
            // Start in the same wrapped coordinates used to choose the shortest arc.
            self.right_phase_degrees.reset(from);
            let delta = shortest_degrees(from, targets.right_phase_degrees);
            self.right_phase_degrees
                .retarget(from + delta, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_RIGHT_PHASE,
                self.right_phase_degrees.is_active(),
            );
        }
        if targets.offset_degrees != self.targets.offset_degrees {
            let from = normalize_degrees(self.offset_degrees.value());
            self.offset_degrees.reset(from);
            let delta = shortest_degrees(from, targets.offset_degrees);
            self.offset_degrees.retarget(from + delta, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_OFFSET,
                self.offset_degrees.is_active(),
            );
        }
        if targets.shape != self.targets.shape {
            self.shape.retarget(targets.shape, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_SHAPE, self.shape.is_active());
        }
        if targets.spin != self.targets.spin {
            self.spin.retarget(targets.spin, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_SPIN, self.spin.is_active());
        }
        if targets.mode != self.targets.mode {
            self.tremolo_mix.retarget(
                f64::from(targets.mode == PanMode::Tremolo),
                self.ramp_frames,
            );
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_TREMOLO_MIX,
                self.tremolo_mix.is_active(),
            );
        }
        if targets.invert != self.targets.invert {
            self.invert_mix
                .retarget(f64::from(targets.invert), self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_INVERT_MIX,
                self.invert_mix.is_active(),
            );
        }
        if targets.mod_mode != self.targets.mod_mode {
            self.mod_mix.retarget(
                f64::from(targets.mod_mode == ModMode::Modulate),
                self.ramp_frames,
            );
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_MOD_MIX,
                self.mod_mix.is_active(),
            );
        }
        self.targets = targets;
    }
}

impl NativeProcessorRuntime for AutoPanRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automated);

    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_with_clock(frames, None, resources);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        if self.dsp.can_use_hz_phase_fast_path() {
            self.dsp.process_hz_phase_block(frames, false);
            return;
        }
        let sync = self.dsp.targets.rate_mode == RateMode::Sync;
        for (offset, frame) in frames.iter_mut().enumerate() {
            let (tempo_bpm, beat) = if sync {
                clock_timing(clock, offset)
            } else {
                (FALLBACK_TEMPO_BPM, None)
            };
            self.dsp.process_frame(frame, tempo_bpm, beat);
        }
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_bypassed_block_with_clock(frames, None, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        if self.dsp.can_use_hz_phase_fast_path() {
            self.dsp.process_hz_phase_block(frames, true);
            return;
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
            *frame = original;
        }
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.dsp.targets = AutoPanTargets::from(self.base.settings);
        self.dsp.reset_history();
    }
    fn is_quiescent(&self) -> bool {
        true
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
        else {
            return;
        };
        if self.base.automation_mask != 0 {
            self.controls.inherit(&previous.controls);
            // Keep the candidate base/admission, but continue the actual effective
            // target and in-flight ramps until the next producer sample.
            self.dsp.targets = previous.dsp.targets;
        }
        self.dsp.copy_history_and_retarget(&previous.dsp);
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
