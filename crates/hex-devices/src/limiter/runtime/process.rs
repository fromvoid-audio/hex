use super::*;

impl Runtime {
    /// Borrow the exact inline owner and its committed/scratch heap storage.
    /// This control-side observation transfers no runtime or buffer ownership.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((
            std::mem::size_of::<Self>(),
            [self.primary.bytes(), self.scratch.bytes()],
        ))
    }
    pub(super) fn same_history_layout(&self, previous: &Self) -> bool {
        self.config.delay == previous.config.delay
            && self.config.mid_side == previous.config.mid_side
            && self.config.true_peak == previous.config.true_peak
            && self.primary.same_storage_layout(&previous.primary)
            && self.scratch.same_storage_layout(&previous.scratch)
    }
}
pub(super) struct BlockStats {
    pub(super) post_input_peak: f64,
    pub(super) min_attenuation: [f64; 2],
}
impl BlockStats {
    pub(super) fn new() -> Self {
        Self {
            post_input_peak: 0.0,
            min_attenuation: [1.0; 2],
        }
    }
    pub(super) fn finish(self, history: &mut History) {
        self.finish_meter(&mut history.meter);
    }
    pub(super) fn finish_meter(self, meter: &mut DynamicsMeter) {
        meter.post_input_peak = meter.post_input_peak.max(self.post_input_peak as f32);
        for (lane, attenuation) in self.min_attenuation.into_iter().enumerate() {
            meter.reduction_db[lane] = meter.reduction_db[lane].max(reduction(attenuation));
        }
    }
}
impl Runtime {
    pub(super) fn restore_controls(&mut self) {
        let base = self.scratch.controls.base();
        let changed = base != *self.scratch.controls.effective_ref();
        self.scratch.controls.reset();
        if changed {
            self.scratch.parameters = Parameters::new(base, self.config.rate);
        }
    }
    pub(super) fn process(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if !self.open {
            return;
        }
        if !self.releasing && !frames.is_empty() {
            self.restore_controls();
        }
        if !frames.is_empty()
            && self.scratch.gain == self.scratch.parameters.gain
            && self.scratch.output == self.scratch.parameters.output
            && self.scratch.first.is_idle_unity(&self.config)
            && self
                .scratch
                .final_stage
                .as_ref()
                .is_none_or(|stage| stage.is_idle_unity(&self.config))
            && (!self.config.true_peak || self.scratch.output_guard.is_idle_unity())
            && frames
                .iter()
                .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
        {
            let window = self.config.delay + 1;
            self.scratch.first.advance_silent(frames.len(), window);
            if let Some(final_stage) = &mut self.scratch.final_stage {
                final_stage.advance_silent(frames.len(), window);
            }
            if self.config.true_peak {
                self.scratch.output_guard.advance_silent(frames.len());
            }
            return;
        }
        let mut stats = BlockStats::new();
        Self::process_block_chunked(
            &self.config,
            &mut self.scratch,
            frames,
            bypassed,
            &mut stats,
        );
        stats.finish(&mut self.scratch);
    }
    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        let mut map =
            self.scratch
                .controls
                .resolve_block(&automation::BINDINGS, values, frames.len())?;
        let mut stats = BlockStats::new();
        if !frames.is_empty() && map.is_constant_block() {
            if let Some(next) =
                self.scratch
                    .controls
                    .sample(&automation::BINDINGS, &mut map, values, 0)?
            {
                if next.effective_ref() != self.scratch.controls.effective_ref() {
                    self.scratch.parameters =
                        Parameters::new(*next.effective_ref(), self.config.rate);
                }
                self.scratch.controls.install(next);
            }
            Self::process_block_chunked(
                &self.config,
                &mut self.scratch,
                frames,
                bypassed,
                &mut stats,
            );
            stats.finish(&mut self.scratch);
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.scratch
                    .controls
                    .sample(&automation::BINDINGS, &mut map, values, offset)?
            {
                if next.effective_ref() != self.scratch.controls.effective_ref() {
                    self.scratch.parameters =
                        Parameters::new(*next.effective_ref(), self.config.rate);
                }
                self.scratch.controls.install(next);
            }
            let dry = *frame;
            Self::process_frame(&self.config, &mut self.scratch, frame, &mut stats);
            if bypassed {
                *frame = dry;
            }
        }
        stats.finish(&mut self.scratch);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn process_scalar_oracle(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if !self.open {
            return;
        }
        if !self.releasing && !frames.is_empty() {
            self.restore_controls();
        }
        let mut stats = BlockStats::new();
        for frame in frames {
            let dry = *frame;
            Self::process_frame(&self.config, &mut self.scratch, frame, &mut stats);
            if bypassed {
                *frame = dry;
            }
        }
        stats.finish(&mut self.scratch);
    }

    #[inline(never)]
    fn run_ms_final_stage_chunk(
        final_stage: &mut Stage,
        stage_out: &mut [Sample; super::stage::CHUNK],
        stage_gains: &[[f64; 2]; super::stage::CHUNK],
        n: usize,
        config: &Config,
        parameters: &Parameters,
        att_buf: &mut [[f64; 2]; super::stage::CHUNK],
    ) {
        use super::stage::{CHUNK, StageChunkContext};
        let mut final_out = [Sample::default(); CHUNK];
        let mut final_gains = [[1.0_f64; 2]; CHUNK];
        for k in 0..n {
            let a0 = meter_factor(stage_gains[k][0]);
            let a1 = meter_factor(stage_gains[k][1]);
            stage_out[k].attenuation = [a0 as f32, a1 as f32];
            let sig = stage_out[k].signal;
            stage_out[k].signal = [sig[0] + sig[1], sig[0] - sig[1]];
        }
        final_stage.process_chunk(
            stage_out,
            StageChunkContext {
                config,
                parameters,
                n,
                link: 1.0,
                physical_guard: true,
            },
            &mut final_out,
            &mut final_gains,
        );
        for k in 0..n {
            let stored = final_out[k].attenuation;
            att_buf[k] = [
                (if stored[0] == 0.0 {
                    1.0
                } else {
                    f64::from(stored[0])
                }) * meter_factor(final_gains[k][0]),
                (if stored[1] == 0.0 {
                    1.0
                } else {
                    f64::from(stored[1])
                }) * meter_factor(final_gains[k][1]),
            ];
            stage_out[k] = final_out[k];
        }
    }

    #[inline(never)]
    fn process_block_chunked(
        config: &Config,
        history: &mut History,
        frames: &mut [StereoFrame],
        bypassed: bool,
        stats: &mut BlockStats,
    ) {
        use super::stage::{CHUNK, StageChunkContext, StandardLrContext};

        let parameters = history.parameters;
        let mid_side = config.mid_side;
        let true_peak = config.true_peak;
        let soft_clip = config.soft_clip;
        if !mid_side
            && !true_peak
            && !soft_clip
            && history.gain == parameters.gain
            && history.output == parameters.output
        {
            history.first.process_standard_lr_block(
                frames,
                StandardLrContext {
                    config,
                    parameters: &parameters,
                    in_gain: history.gain,
                    out_gain: history.output,
                    bypassed,
                },
                stats,
            );
            return;
        }
        let guard_link = if mid_side { 1.0 } else { parameters.link };

        let mut in_samples = [Sample::default(); CHUNK];
        let mut stage_out = [Sample::default(); CHUNK];
        let mut stage_gains = [[1.0_f64; 2]; CHUNK];
        let mut att_buf = [[1.0_f64; 2]; CHUNK];
        let mut out_gain_buf = [0.0_f64; CHUNK];

        for chunk in frames.chunks_mut(CHUNK) {
            let n = chunk.len();
            let settled_ramps =
                history.gain == parameters.gain && history.output == parameters.output;
            if settled_ramps {
                let g = history.gain;
                let mut peak = stats.post_input_peak;
                for (k, &frame) in chunk.iter().enumerate() {
                    let s0 = if frame[0].is_finite() {
                        f64::from(frame[0]) * g
                    } else {
                        0.0
                    };
                    let s1 = if frame[1].is_finite() {
                        f64::from(frame[1]) * g
                    } else {
                        0.0
                    };
                    peak = peak.max(s0.abs()).max(s1.abs());
                    let signal = if mid_side {
                        [(s0 + s1) * 0.5, (s0 - s1) * 0.5]
                    } else {
                        [s0, s1]
                    };
                    in_samples[k].signal = signal;
                }
                stats.post_input_peak = peak;
            } else {
                for (k, &frame) in chunk.iter().enumerate() {
                    let mut signal = Self::prepare_input(config, history, frame, stats);
                    out_gain_buf[k] = history.output;
                    if mid_side {
                        signal = [(signal[0] + signal[1]) * 0.5, (signal[0] - signal[1]) * 0.5];
                    }
                    in_samples[k].signal = signal;
                }
            }

            history.first.process_chunk(
                &in_samples,
                StageChunkContext {
                    config,
                    parameters: &parameters,
                    n,
                    link: parameters.link,
                    physical_guard: false,
                },
                &mut stage_out,
                &mut stage_gains,
            );

            if mid_side && let Some(final_stage) = &mut history.final_stage {
                Self::run_ms_final_stage_chunk(
                    final_stage,
                    &mut stage_out,
                    &stage_gains,
                    n,
                    config,
                    &parameters,
                    &mut att_buf,
                );
            } else {
                for k in 0..n {
                    att_buf[k] = [
                        meter_factor(stage_gains[k][0]),
                        meter_factor(stage_gains[k][1]),
                    ];
                }
            }

            if true_peak {
                for k in 0..n {
                    let (guarded_signal, guarded_attenuation) = history.output_guard.process(
                        stage_out[k].signal,
                        att_buf[k],
                        config,
                        &parameters,
                        guard_link,
                    );
                    stage_out[k].signal = guarded_signal;
                    att_buf[k] = guarded_attenuation;
                }
            }

            if soft_clip {
                let mut clipped = history.meter.clipped;
                for k in 0..n {
                    let sig = stage_out[k].signal;
                    let ratios = sig.map(|v| soft_clip_ratio(v, parameters.output_ceiling));
                    let ratios = if mid_side {
                        [ratios[0].min(ratios[1]); 2]
                    } else {
                        ratios
                    };
                    clipped |= sig[0].abs() > parameters.output_ceiling
                        || sig[1].abs() > parameters.output_ceiling;
                    stage_out[k].signal[0] = sig[0] * ratios[0];
                    stage_out[k].signal[1] = sig[1] * ratios[1];
                    att_buf[k][0] *= meter_factor(ratios[0]);
                    att_buf[k][1] *= meter_factor(ratios[1]);
                }
                history.meter.clipped = clipped;
            }

            let mut min_att0 = stats.min_attenuation[0];
            let mut min_att1 = stats.min_attenuation[1];
            if bypassed {
                for att in &att_buf[..n] {
                    min_att0 = min_att0.min(att[0]);
                    min_att1 = min_att1.min(att[1]);
                }
            } else if settled_ramps {
                let out_g = history.output;
                for (k, frame) in chunk.iter_mut().enumerate() {
                    let sig = stage_out[k].signal;
                    *frame = [(sig[0] * out_g) as f32, (sig[1] * out_g) as f32];
                    min_att0 = min_att0.min(att_buf[k][0]);
                    min_att1 = min_att1.min(att_buf[k][1]);
                }
            } else {
                for (k, frame) in chunk.iter_mut().enumerate() {
                    let sig = stage_out[k].signal;
                    let out_g = out_gain_buf[k];
                    *frame = [(sig[0] * out_g) as f32, (sig[1] * out_g) as f32];
                    min_att0 = min_att0.min(att_buf[k][0]);
                    min_att1 = min_att1.min(att_buf[k][1]);
                }
            }
            stats.min_attenuation = [min_att0, min_att1];
        }
    }
    // Keep the canonical block loop optimized while sharing exact frame laws.
    #[inline(always)]
    pub(super) fn process_frame(
        config: &Config,
        history: &mut History,
        frame: &mut StereoFrame,
        stats: &mut BlockStats,
    ) {
        let signal = Self::prepare_input(config, history, *frame, stats);
        Self::process_signal(config, history, signal, frame, stats);
    }
    /// Advance gain ramps once per device input frame and preserve the gained
    /// signal in f64. A buffered consumer may queue it before limiting while
    /// keeping the current ceiling/output controls at the output stage.
    #[inline(always)]
    pub(super) fn prepare_input(
        config: &Config,
        history: &mut History,
        frame: StereoFrame,
        stats: &mut BlockStats,
    ) -> [f64; 2] {
        let parameters = &history.parameters;
        // Compatible edits ramp input/output gain over 5 ms. A falling ceiling
        // is immediate, preserving its safety invariant on the first sample.
        // Snap within 1e-12 relative tolerance (or on ULP stall) so settled fast
        // paths deterministically re-engage after gain/ceiling edits.
        history.gain = step_gain_ramp(history.gain, parameters.gain, config.gain_ramp_inv);
        history.output = step_gain_ramp(history.output, parameters.output, config.gain_ramp_inv);
        // Output gain is never above the authored target after a downward edit.
        history.output = history.output.min(parameters.output);
        let signal = frame.map(|v| {
            if v.is_finite() {
                f64::from(v) * history.gain
            } else {
                0.0
            }
        });
        stats.post_input_peak = stats
            .post_input_peak
            .max(signal[0].abs())
            .max(signal[1].abs());
        signal
    }
    /// Limit already-gained input without advancing input/output gain ramps.
    /// The caller owns ramp timing and supplies the current output gain through
    /// history; this function preserves the existing limiting and meter laws.
    #[inline(always)]
    pub(super) fn process_signal(
        config: &Config,
        history: &mut History,
        mut signal: [f64; 2],
        frame: &mut StereoFrame,
        stats: &mut BlockStats,
    ) {
        let parameters = &history.parameters;
        if config.mid_side {
            signal = [(signal[0] + signal[1]) * 0.5, (signal[0] - signal[1]) * 0.5];
        }
        let (mut sample, first_gain) = history.first.process(
            Sample {
                signal,
                ..Sample::default()
            },
            config,
            parameters,
            parameters.link,
            false,
        );
        let mut attenuation = first_gain.map(meter_factor);
        if config.mid_side
            && let Some(final_stage) = &mut history.final_stage
        {
            // The final stage delays this exact first-stage factor together
            // with its signal; its own factor is applied only on output.
            sample.attenuation = attenuation.map(|gain| gain as f32);
            sample.signal = [
                sample.signal[0] + sample.signal[1],
                sample.signal[0] - sample.signal[1],
            ];
            let (delayed, final_gain) = final_stage.process(sample, config, parameters, 1.0, true);
            sample = delayed;
            attenuation = std::array::from_fn(|lane| {
                (if sample.attenuation[lane] == 0.0 {
                    1.0
                } else {
                    f64::from(sample.attenuation[lane])
                }) * meter_factor(final_gain[lane])
            });
        }
        if config.true_peak {
            let guard_link = if config.mid_side {
                1.0
            } else {
                parameters.link
            };
            let (guarded_signal, guarded_attenuation) = history.output_guard.process(
                sample.signal,
                attenuation,
                config,
                parameters,
                guard_link,
            );
            sample.signal = guarded_signal;
            attenuation = guarded_attenuation;
        }
        if config.soft_clip {
            let ratios = sample
                .signal
                .map(|v| soft_clip_ratio(v, parameters.output_ceiling));
            // A shared output shaper in m/s preserves encoded lane balance;
            // its common attenuation can be reported truthfully in both lanes.
            let ratios = if config.mid_side {
                [ratios[0].min(ratios[1]); 2]
            } else {
                ratios
            };
            history.meter.clipped |= sample
                .signal
                .iter()
                .any(|v| v.abs() > parameters.output_ceiling);
            for (lane, ratio) in ratios.into_iter().enumerate() {
                sample.signal[lane] *= ratio;
                attenuation[lane] *= meter_factor(ratio);
            }
        }
        *frame = sample.signal.map(|v| (v * history.output) as f32);
        for (lane, attenuation) in attenuation.into_iter().enumerate() {
            stats.min_attenuation[lane] = stats.min_attenuation[lane].min(attenuation);
        }
    }
}
impl OwnedProcessorRuntime for Runtime {
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [committed, scratch]) = self.control_storage()?;
        inline.checked_add(committed)?.checked_add(scratch)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.scratch.begin_block();
        self.open = true;
    }
    fn supports_parameter_automation(&self, id: hex_lattice_contract::ParameterId) -> bool {
        self.primary.controls.supports(&automation::BINDINGS, id)
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process(frames, false);
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automation);
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process(frames, true);
    }
    fn commit_block(&mut self) {
        if !self.direct_commit && self.open {
            self.primary
                .commit_from(&mut self.scratch, self.config.delay + 1);
            self.open = false;
        }
    }
    fn rollback_block(&mut self) {
        if !self.direct_commit && self.open {
            self.scratch
                .rollback_from(&self.primary, self.config.delay + 1);
            self.open = false;
        }
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                self.primary.copy_from(&self.scratch);
                self.scratch.first.dirty = StageDirty::default();
                if let Some(stage) = &mut self.scratch.final_stage {
                    stage.dirty = StageDirty::default();
                }
                self.open = false;
            }
        }
        true
    }
    fn begin_output_tail(&mut self) {
        self.releasing = true;
    }
    fn reset(&mut self) {
        self.releasing = false;
        self.primary.reset(self.config);
        self.scratch.reset(self.config);
        if self.direct_commit {
            self.scratch.begin_block();
            self.open = true;
        } else {
            self.open = false;
        }
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.scratch.quiet()
        } else {
            self.primary.quiet()
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        if self.open {
            self.scratch.quiet()
        } else {
            self.primary.quiet()
        }
    }
    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            !self.open
                && !old.open
                && self.config.rate == old.config.rate
                && (self.same_history_layout(old) || old.primary.quiet())
        })
    }
    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(previous) {
            return;
        }
        if let Some(old) = previous.as_any().downcast_ref::<Self>() {
            self.releasing = false;
            if self.same_history_layout(old) {
                let mut controls = self.primary.controls;
                controls.inherit(&old.primary.controls);
                self.primary.copy_from(&old.primary);
                self.primary.controls = controls;
                self.scratch.copy_from(&self.primary);
                if self.config.soft_clip != old.config.soft_clip {
                    self.primary.clear_attack();
                    self.scratch.clear_attack();
                }
            } else {
                // Admission proved that no donor audio remains queued. A new
                // layout starts with its own configuration, including both
                // histories even when this candidate was previously rendered.
                self.reset();
            }
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        let meter = if self.direct_commit {
            &mut self.scratch.meter
        } else {
            &mut self.primary.meter
        };
        let result = *meter;
        *meter = DynamicsMeter::default();
        Some(result)
    }
}

#[inline(always)]
fn soft_clip_ratio(sample: f64, output_ceiling: f64) -> f64 {
    let abs = sample.abs();
    if abs == 0.0 {
        return 1.0;
    }
    let normalized = abs / output_ceiling;
    // For `normalized <= 1e-4`, `sqrt(tanh(x^2)) / x = 1 - x^4 / 6 + ...`
    // rounds to exact `1.0` in IEEE-754 `f64`. Short-circuiting here prevents
    // `normalized * normalized` from underflowing to `0.0` for ultra-small
    // residuals (`<= 1e-154`, which would otherwise report a spurious 600 dB
    // gain-reduction spike) and skips `tanh`/`sqrt` on quiet signals.
    if normalized <= 1.0e-4 {
        1.0
    } else {
        (normalized * normalized).tanh().sqrt() / normalized
    }
}

#[inline(always)]
fn step_gain_ramp(current: f64, target: f64, coeff: f64) -> f64 {
    if current == target {
        return target;
    }
    let next = current + (target - current) * coeff;
    if next == current || (target - next).abs() <= 1.0e-12 * target.abs().max(1.0) {
        target
    } else {
        next
    }
}

#[cfg(test)]
mod gain_ramp_tests {
    use super::{meter_factor, soft_clip_ratio, step_gain_ramp};

    #[test]
    fn gain_ramp_snaps_to_exact_target_without_ulp_stall() {
        let coeff = 1.0 - (-1.0_f64 / (0.005 * 48_000.0)).exp();
        let mut gain = 1.0_f64;
        for _ in 0..10_000 {
            gain = step_gain_ramp(gain, 2.0, coeff);
        }
        assert_eq!(gain, 2.0);
    }

    #[test]
    fn soft_clip_ratio_never_underflows_on_ultra_small_residuals() {
        // Without the small-argument guard, `(1e-160)^2` underflows to `0.0`,
        // yielding ratio `0.0` and a spurious 600 dB gain-reduction spike.
        for residual in [0.0, 1.0e-300, 1.0e-160, 1.0e-154, 1.0e-5, 1.0e-4] {
            let ratio = soft_clip_ratio(residual, 1.0);
            assert_eq!(ratio, 1.0, "residual={residual:e}");
            let mf = meter_factor(ratio);
            assert_eq!(mf, 1.0, "residual={residual:e}");
            assert_eq!(-20.0 * mf.log10(), 0.0, "residual={residual:e}");
        }
        // Continuity right above the threshold.
        let just_above = soft_clip_ratio(1.0001e-4, 1.0);
        assert!((just_above - 1.0).abs() < 1.0e-15);
    }
}
