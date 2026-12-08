//! Settled/automated block dispatch, frame rendering, and `NativeProcessorRuntime` impl for `SaturatorRuntime`.

use super::*;

impl SaturatorRuntime {
    #[inline]
    fn try_advance_quiescent_silent(&mut self, frames: &[StereoFrame]) -> bool {
        if frames.is_empty() {
            return true;
        }
        if self.is_quiescent()
            && frames
                .iter()
                .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
        {
            self.delay_index = (self.delay_index + frames.len()) % LATENCY_FRAMES;
            self.silent_frames = self
                .silent_frames
                .saturating_add(frames.len().min(u32::MAX as usize) as u32)
                .min(self.tail_limit);
            return true;
        }
        false
    }

    pub(super) fn process_block_settled(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if self.try_advance_quiescent_silent(frames) {
            return;
        }
        let mut scratch = SaturatorBlockScratch::default();
        self.process_block_settled_with_scratch(frames, bypassed, &mut scratch);
    }

    pub(super) fn process_block_settled_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        scratch: &mut SaturatorBlockScratch,
    ) {
        if self.try_advance_quiescent_silent(frames) {
            return;
        }
        if !bypassed && !self.gains_settled() {
            for frame in frames {
                self.render_frame(frame, false);
            }
            return;
        }
        let settings = self.settings;
        let wet = f64::from(settings.dry_wet);
        let has_iir_tail = settings.has_active_filters() || settings.dc_filter;
        if !bypassed && !has_iir_tail && wet == 1.0 {
            self.process_block_settled_clean_full_wet(frames, scratch);
            return;
        }
        let dry_mix = 1.0 - wet;
        let drive = self.drive_gain();
        let output_gain = self.output_gain();
        let soft_clip_out = settings.soft_clip_out;
        for chunk in frames.chunks_mut(BLOCK_CHUNK) {
            let n = chunk.len();
            let near_iir_flush =
                has_iir_tail && self.silent_frames.saturating_add(n as u32) >= self.tail_limit;
            if near_iir_flush || !chunk.iter().all(|f| f[0].is_finite() && f[1].is_finite()) {
                for frame in chunk {
                    self.render_frame(frame, bypassed);
                }
                continue;
            }
            self.process_chunk_core(chunk, drive, settings, scratch);
            if bypassed {
                continue;
            }
            let wet_l = &scratch.wet_l[..n];
            let wet_r = &scratch.wet_r[..n];
            let dry_l = &scratch.dry_l[..n];
            let dry_r = &scratch.dry_r[..n];
            if wet == 0.0 {
                for i in 0..n {
                    chunk[i][0] = dry_l[i] as f32;
                    chunk[i][1] = dry_r[i] as f32;
                }
            } else if wet == 1.0 {
                for i in 0..n {
                    let mut l = wet_l[i] * output_gain;
                    let mut r = wet_r[i] * output_gain;
                    if soft_clip_out {
                        l = soft_clip(l);
                        r = soft_clip(r);
                    }
                    chunk[i][0] = l as f32;
                    chunk[i][1] = r as f32;
                }
            } else {
                for i in 0..n {
                    let mut l = wet_l[i] * output_gain;
                    let mut r = wet_r[i] * output_gain;
                    if soft_clip_out {
                        l = soft_clip(l);
                        r = soft_clip(r);
                    }
                    chunk[i][0] = (dry_l[i] * dry_mix + l * wet) as f32;
                    chunk[i][1] = (dry_r[i] * dry_mix + r * wet) as f32;
                }
            }
        }
    }

    pub(super) fn process_automated_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
        scratch: &mut SaturatorBlockScratch,
    ) -> Result<(), DeviceContractError> {
        if bypassed {
            self.finish_gain_ramp();
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        if resolved.is_constant_block() {
            self.apply_automation(values, &mut resolved, 0)?;
            if bypassed {
                self.finish_gain_ramp();
            }
            self.process_block_settled_with_scratch(frames, bypassed, scratch);
            return Ok(());
        }
        if !bypassed
            && let Some((_, param_id)) = resolved.single_varying_lane()
            && (param_id == parameter::DRY_WET || param_id == parameter::OUTPUT)
        {
            self.process_post_shaper_automated_block(
                frames,
                values,
                &mut resolved,
                param_id,
                scratch,
            )?;
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.apply_automation(values, &mut resolved, offset)?;
            if bypassed {
                self.finish_gain_ramp();
            }
            self.render_frame(frame, bypassed);
        }
        Ok(())
    }

    fn process_post_shaper_automated_block(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        resolved: &mut crate::parameter_binding::Resolved<PARAM_COUNT>,
        param_id: ParameterId,
        scratch: &mut SaturatorBlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.apply_automation(values, resolved, 0)?;
        let is_output = param_id == parameter::OUTPUT;
        let can_fast = self.gains_settled() && (!is_output || self.controls.has_value(1));
        if !can_fast {
            self.render_frame(&mut frames[0], false);
            for (idx, frame) in frames.iter_mut().enumerate().skip(1) {
                self.apply_automation(values, resolved, idx)?;
                self.render_frame(frame, false);
            }
            return Ok(());
        }

        let settings = self.settings;
        let drive = self.drive_gain();
        let static_output_gain = self.output_gain();
        let static_wet = f64::from(settings.dry_wet);
        let static_dry_mix = 1.0 - static_wet;
        let soft_clip_out = settings.soft_clip_out;
        let has_iir_tail = settings.has_active_filters() || settings.dc_filter;
        let binding_idx = if is_output { 1 } else { 2 };

        let mut lane_vals = [0.0_f64; BLOCK_CHUNK];
        let mut fast_synced = true;

        let mut chunk_start = 0_usize;
        for chunk in frames.chunks_mut(BLOCK_CHUNK) {
            let n = chunk.len();
            let near_iir_flush =
                has_iir_tail && self.silent_frames.saturating_add(n as u32) >= self.tail_limit;
            let all_finite = chunk.iter().all(|f| f[0].is_finite() && f[1].is_finite());

            let mut chunk_ok = !near_iir_flush && all_finite && self.gains_settled();
            if chunk_ok {
                for (i, dst) in lane_vals[..n].iter_mut().enumerate() {
                    let Some(val) = values.value_at(param_id, chunk_start + i) else {
                        chunk_ok = false;
                        break;
                    };
                    if BINDINGS[binding_idx].descriptor.validate(val).is_err() {
                        chunk_ok = false;
                        break;
                    }
                    let ParameterValue::Float(v) = val else {
                        chunk_ok = false;
                        break;
                    };
                    if is_output {
                        let Ok(gain) = amplitude_from_db(v) else {
                            chunk_ok = false;
                            break;
                        };
                        *dst = gain;
                    } else {
                        *dst = f64::from(v);
                    }
                }
            }

            if !chunk_ok {
                if !fast_synced && chunk_start > 0 {
                    self.apply_automation(values, resolved, chunk_start - 1)?;
                    fast_synced = true;
                }
                for (j, frame) in chunk.iter_mut().enumerate() {
                    let offset = chunk_start + j;
                    if offset > 0 {
                        self.apply_automation(values, resolved, offset)?;
                    }
                    self.render_frame(frame, false);
                }
                chunk_start += n;
                continue;
            }

            self.process_chunk_core(chunk, drive, settings, scratch);
            let wet_l = &scratch.wet_l[..n];
            let wet_r = &scratch.wet_r[..n];
            let dry_l = &scratch.dry_l[..n];
            let dry_r = &scratch.dry_r[..n];
            if is_output {
                if static_wet == 0.0 {
                    for i in 0..n {
                        chunk[i][0] = dry_l[i] as f32;
                        chunk[i][1] = dry_r[i] as f32;
                    }
                } else if static_wet == 1.0 {
                    for i in 0..n {
                        let gain = lane_vals[i];
                        let mut l = wet_l[i] * gain;
                        let mut r = wet_r[i] * gain;
                        if soft_clip_out {
                            l = soft_clip(l);
                            r = soft_clip(r);
                        }
                        chunk[i][0] = l as f32;
                        chunk[i][1] = r as f32;
                    }
                } else {
                    for i in 0..n {
                        let gain = lane_vals[i];
                        let mut l = wet_l[i] * gain;
                        let mut r = wet_r[i] * gain;
                        if soft_clip_out {
                            l = soft_clip(l);
                            r = soft_clip(r);
                        }
                        chunk[i][0] = (dry_l[i] * static_dry_mix + l * static_wet) as f32;
                        chunk[i][1] = (dry_r[i] * static_dry_mix + r * static_wet) as f32;
                    }
                }
            } else {
                for i in 0..n {
                    let wet = lane_vals[i];
                    let mut l = wet_l[i] * static_output_gain;
                    let mut r = wet_r[i] * static_output_gain;
                    if soft_clip_out {
                        l = soft_clip(l);
                        r = soft_clip(r);
                    }
                    chunk[i][0] = if wet == 0.0 {
                        dry_l[i]
                    } else if wet == 1.0 {
                        l
                    } else {
                        dry_l[i] * (1.0 - wet) + l * wet
                    } as f32;
                    chunk[i][1] = if wet == 0.0 {
                        dry_r[i]
                    } else if wet == 1.0 {
                        r
                    } else {
                        dry_r[i] * (1.0 - wet) + r * wet
                    } as f32;
                }
            }
            fast_synced = false;
            chunk_start += n;
        }

        if !fast_synced {
            self.apply_automation(values, resolved, frames.len() - 1)?;
        }
        Ok(())
    }

    /// Renders one frame and advances every history. Bypassed frames keep
    /// their input; an active direct-edit ramp advances only when audible.
    pub(super) fn render_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        if !bypassed {
            self.advance_gain_ramp();
        }
        let settings = self.settings;
        let wet = f64::from(settings.dry_wet);
        let input = frame.map(|sample| {
            if sample.is_finite() {
                f64::from(sample)
            } else {
                0.0
            }
        });
        let silent_input = input[0] == 0.0 && input[1] == 0.0;
        if silent_input {
            if self.silent_frames >= self.tail_limit && self.is_quiescent() {
                self.delay_index = (self.delay_index + 1) % LATENCY_FRAMES;
                if !bypassed {
                    *frame = [0.0; 2];
                }
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(1).min(self.tail_limit);
        } else {
            self.silent_frames = 0;
        }
        let drive_gain = self.drive_gain();
        let output_gain = self.output_gain();
        let base_active = settings.base_active();
        let color_active = settings.color_active();
        let mut processed = [0.0; 2];
        for channel in 0..2 {
            let mut sample = input[channel];
            if base_active {
                sample = self.pre_base[channel].process_paired_flush(sample);
            }
            if color_active {
                sample = self.pre_color[channel].process_paired_flush(sample);
            }
            let mut shaped = Self::shape_oversampled(
                &mut self.channels[channel],
                sample,
                drive_gain,
                self.kernel,
                settings,
                self.ws_tag,
            );
            if color_active {
                shaped = self.post_color[channel].process_paired_flush(shaped);
            }
            if base_active {
                shaped = self.post_base[channel].process_paired_flush(shaped);
            }
            if settings.dc_filter {
                let out = hex_dsp::flush_quiet(
                    shaped - self.dc_in[channel] + self.dc_pole * self.dc_out[channel],
                );
                self.dc_in[channel] = hex_dsp::flush_quiet(shaped);
                self.dc_out[channel] = out;
                shaped = out;
            }
            let mut out = shaped * output_gain;
            if settings.soft_clip_out {
                out = soft_clip(out);
            }
            processed[channel] = out;
        }
        let dry = std::mem::replace(&mut self.delay[self.delay_index], input);
        self.delay_index = (self.delay_index + 1) % LATENCY_FRAMES;
        if silent_input && self.silent_frames >= self.tail_limit {
            self.clear_history();
        }
        if bypassed {
            return;
        }
        for channel in 0..2 {
            frame[channel] = if wet == 0.0 {
                dry[channel]
            } else if wet == 1.0 {
                processed[channel]
            } else {
                dry[channel] * (1.0 - wet) + processed[channel] * wet
            } as f32;
        }
    }

    pub(super) fn clear_history(&mut self) {
        self.channels = [Oversampler::default(); 2];
        self.delay = [[0.0; 2]; LATENCY_FRAMES];
        self.delay_index = 0;
        for filter in &mut self.pre_base {
            filter.reset();
        }
        for filter in &mut self.post_base {
            filter.reset();
        }
        for filter in &mut self.pre_color {
            filter.reset();
        }
        for filter in &mut self.post_color {
            filter.reset();
        }
        self.dc_in = [0.0; 2];
        self.dc_out = [0.0; 2];
    }

    /// Advance each fallback gain independently; eligibility alone never
    /// suppresses a direct edit. Authored values retain their per-frame law.
    #[inline]
    pub(super) fn advance_gain_ramp(&mut self) {
        if self.gains_settled() {
            return;
        }
        for (index, ramp) in self.gain_ramps.iter_mut().enumerate() {
            if ramp.is_settled() || self.controls.has_value(index) {
                continue;
            }
            ramp.advance_by_remaining();
        }
    }

    /// Bypass is already a discontinuity; resume from exact fallback targets.
    pub(super) fn finish_gain_ramp(&mut self) {
        if self.gains_settled() {
            return;
        }
        for (index, (ramp, target)) in self
            .gain_ramps
            .iter_mut()
            .zip([self.base.drive_gain, self.base.output_gain])
            .enumerate()
        {
            if ramp.is_active() {
                if !self.controls.has_value(index) {
                    ramp.reset(target);
                } else {
                    ramp.reset(ramp.value());
                }
            }
        }
    }

    pub(super) fn sync_filter_coefficients(&mut self) -> Result<(), DeviceContractError> {
        let (pre_base, post_base) = base_filter_pair(self.sample_rate, self.settings.base_db)?;
        let (pre_color, post_color) = color_filter_pair(self.sample_rate, self.settings)?;
        for channel in 0..2 {
            self.pre_base[channel].set_coefficients(pre_base);
            self.post_base[channel].set_coefficients(post_base);
            if !self.settings.base_active() {
                self.pre_base[channel].reset();
                self.post_base[channel].reset();
            }
            self.pre_color[channel].set_coefficients(pre_color);
            self.post_color[channel].set_coefficients(post_color);
            if !self.settings.color_active() {
                self.pre_color[channel].reset();
                self.post_color[channel].reset();
            }
        }
        if !self.settings.dc_filter {
            self.dc_in = [0.0; 2];
            self.dc_out = [0.0; 2];
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for SaturatorRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        let mut scratch = SaturatorBlockScratch::default();
        self.process_automated_with_scratch(frames, values, false, &mut scratch)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        let mut scratch = SaturatorBlockScratch::default();
        self.process_automated_with_scratch(frames, values, true, &mut scratch)
    }

    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_settled(frames, false);
    }

    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.finish_gain_ramp();
        self.process_block_settled(frames, true);
    }

    fn reset(&mut self) {
        self.controls.reset();
        self.settings = self.base.settings;
        self.gain_ramps = [
            hex_dsp::LinearRamp::settled(self.base.drive_gain),
            hex_dsp::LinearRamp::settled(self.base.output_gain),
        ];
        self.pre_base = [hex_dsp::Biquad::new(self.base.pre_base); 2];
        self.post_base = [hex_dsp::Biquad::new(self.base.post_base); 2];
        self.pre_color = [hex_dsp::Biquad::new(self.base.pre_color); 2];
        self.post_color = [hex_dsp::Biquad::new(self.base.post_color); 2];
        self.ws_tag = WS_TAG_A;
        self.silent_frames = self.tail_limit;
        self.clear_history();
    }

    fn is_quiescent(&self) -> bool {
        self.channels.iter().all(Oversampler::is_quiescent)
            && self.delay.iter().flatten().all(|v| *v == 0.0)
            && self.pre_base.iter().all(|b| b.is_quiet())
            && self.post_base.iter().all(|b| b.is_quiet())
            && self.pre_color.iter().all(|b| b.is_quiet())
            && self.post_color.iter().all(|b| b.is_quiet())
            && self.dc_in.iter().all(|v| *v == 0.0)
            && self.dc_out.iter().all(|v| *v == 0.0)
    }

    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.sample_rate == previous.sample_rate)
    }

    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| self.sample_rate == previous.sample_rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.delay = previous.delay;
        self.delay_index = previous.delay_index;
        self.pre_base = previous.pre_base;
        self.post_base = previous.post_base;
        self.pre_color = previous.pre_color;
        self.post_color = previous.post_color;
        self.dc_in = previous.dc_in;
        self.dc_out = previous.dc_out;
        self.ws_tag = previous.ws_tag;
        self.silent_frames = previous.silent_frames.min(self.tail_limit);
        if self.base.automation_mask != 0 && previous.base.automation_mask != 0 {
            self.controls.inherit(&previous.controls);
            self.settings = previous.settings;
        }
        if self.settings.waveshaper_differs(previous.settings) {
            self.flip_ws_tag();
        }
        let _ = self.sync_filter_coefficients();
        let frames = gain_ramp_frames(self.sample_rate);
        for (index, (target, old_target, parameter)) in [
            (
                self.base.drive_gain,
                previous.base.drive_gain,
                parameter::DRIVE,
            ),
            (
                self.base.output_gain,
                previous.base.output_gain,
                parameter::OUTPUT,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut ramp = previous.gain_ramps[index];
            if ramp.value() == target {
                ramp.reset(target);
            } else if target == old_target
                && (self.base.supports(parameter) || !previous.controls.has_value(index))
            {
                // Transactional twins retain each in-flight trajectory.
            } else {
                ramp.retarget(target, frames);
            }
            self.gain_ramps[index] = ramp;
        }
    }

    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.sample_rate == previous.sample_rate)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
