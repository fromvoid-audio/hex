//! Fixed-inline Saturator DSP runtime and NativeProcessorRuntime implementation.
use super::*;

/// Zero input frames after which every history is exactly zero and output is
/// silent when no Base/Color/DC IIR stages are active: the oversampler drain,
/// which outlasts the 11-frame dry delay.
pub(super) const TAIL_FRAMES: u64 = crate::oversampling::DRAIN_FRAMES as u64;
const _: () = assert!(crate::oversampling::DRAIN_FRAMES >= LATENCY_FRAMES);

/// Closed fixed-inline DSP owner, including the last effective controls used by
/// transactional history copying. It owns no program, asset or external handle.
///
/// A direct drive or output edit arrives as a new runtime. Each fallback gain
/// ramps from the previous effective value to its new target over 5 ms, even if
/// another control is automated. Eligibility is independent of value presence;
/// authored gains keep their per-frame law. Each ramp is independent of sample
/// rate and block partition.
/// Curve changes switch immediately: clip laws are not crossfaded.
#[derive(Clone, Copy, Debug)]
pub struct SaturatorRuntime {
    pub(super) base: PreparedSaturator,
    pub(super) controls: crate::parameter_binding::Controls<SaturatorSettings, PARAM_COUNT>,
    pub(super) settings: SaturatorSettings,
    pub(super) sample_rate: u32,
    pub(super) gain_ramps: [hex_dsp::LinearRamp; 2],
    pub(super) kernel: &'static Kernel,
    pub(super) channels: [Oversampler; 2],
    /// Dry input, delayed by the oversampler latency.
    pub(super) delay: [[f64; 2]; LATENCY_FRAMES],
    pub(super) delay_index: usize,
    pub(super) pre_base: [hex_dsp::Biquad; 2],
    pub(super) post_base: [hex_dsp::Biquad; 2],
    pub(super) pre_color: [hex_dsp::Biquad; 2],
    pub(super) post_color: [hex_dsp::Biquad; 2],
    pub(super) dc_pole: f64,
    pub(super) dc_in: [f64; 2],
    pub(super) dc_out: [f64; 2],
    pub(super) ws_tag: u8,
    pub(super) silent_frames: u32,
    pub(super) tail_limit: u32,
}

const CLEAN_FULL_WET_CHUNK: usize = 256;

/// Control-allocated per-instance scratch owned by [`crate::InlineOwnedRuntime`]
/// to reuse oversampling and settled block staging buffers across audio blocks
/// without per-block stack zero-initialization or callback allocation.
pub struct SaturatorBlockScratch {
    oversample: OversampleScratch,
    left: [f32; CLEAN_FULL_WET_CHUNK],
    right: [f32; CLEAN_FULL_WET_CHUNK],
    wet_l: [f64; BLOCK_CHUNK],
    wet_r: [f64; BLOCK_CHUNK],
    dry_l: [f64; BLOCK_CHUNK],
    dry_r: [f64; BLOCK_CHUNK],
}

impl Default for SaturatorBlockScratch {
    fn default() -> Self {
        Self {
            oversample: OversampleScratch::new(),
            left: [0.0; CLEAN_FULL_WET_CHUNK],
            right: [0.0; CLEAN_FULL_WET_CHUNK],
            wet_l: [0.0; BLOCK_CHUNK],
            wet_r: [0.0; BLOCK_CHUNK],
            dry_l: [0.0; BLOCK_CHUNK],
            dry_r: [0.0; BLOCK_CHUNK],
        }
    }
}

impl crate::inline_owned::InlineRuntimeState for SaturatorRuntime {
    type BlockScratch = SaturatorBlockScratch;

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            settings: _,
            sample_rate: _,
            gain_ramps,
            kernel: _,
            channels,
            delay,
            delay_index,
            pre_base,
            post_base,
            pre_color,
            post_color,
            dc_pole: _,
            dc_in,
            dc_out,
            ws_tag,
            silent_frames,
            tail_limit: _,
        } = source;
        if !self.gains_settled() || !source.gains_settled() {
            self.gain_ramps = *gain_ramps;
        }
        self.channels = *channels;
        self.delay = *delay;
        self.delay_index = *delay_index;
        if self.settings.base_active() {
            self.pre_base = *pre_base;
            self.post_base = *post_base;
        }
        if self.settings.color_active() {
            self.pre_color = *pre_color;
            self.post_color = *post_color;
        }
        if self.settings.dc_filter {
            self.dc_in = *dc_in;
            self.dc_out = *dc_out;
        }
        self.ws_tag = *ws_tag;
        self.silent_frames = *silent_frames;
    }

    #[inline]
    fn process_block_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_block_settled_with_scratch(frames, false, scratch);
    }

    #[inline]
    fn process_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_block_settled_with_scratch(frames, false, scratch);
    }

    #[inline]
    fn process_bypassed_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.finish_gain_ramp();
        self.process_block_settled_with_scratch(frames, true, scratch);
    }

    #[inline]
    fn process_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        automation: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_automated_with_scratch(frames, automation, false, scratch)
    }

    #[inline]
    fn process_bypassed_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        automation: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_automated_with_scratch(frames, automation, true, scratch)
    }
}

/// Direct-edit gain ramp frames: 5 ms at every rate, like Compressor's dry/wet.
pub(super) fn gain_ramp_frames(sample_rate: u32) -> u32 {
    hex_dsp::ramp_frames_for_ms(sample_rate, 5.0).unwrap_or(1)
}

#[derive(Clone, Copy)]
struct ShapeBlockParams {
    drive: f64,
    settings: SaturatorSettings,
    ws_tag: u8,
}

impl SaturatorRuntime {
    #[inline]
    pub(super) fn drive_gain(&self) -> f64 {
        self.gain_ramps[0].value()
    }

    #[inline]
    pub(super) fn output_gain(&self) -> f64 {
        self.gain_ramps[1].value()
    }

    #[inline]
    fn gains_settled(&self) -> bool {
        self.gain_ramps[0].is_settled() && self.gain_ramps[1].is_settled()
    }

    #[inline]
    pub(super) fn flip_ws_tag(&mut self) {
        self.ws_tag = if self.ws_tag == WS_TAG_A {
            WS_TAG_B
        } else {
            WS_TAG_A
        };
    }

    #[inline]
    fn shape_oversampled(
        stage: &mut Oversampler,
        value: f64,
        drive_gain: f64,
        kernel: &Kernel,
        settings: SaturatorSettings,
        ws_tag: u8,
    ) -> f64 {
        match settings.curve {
            SaturationCurve::AnalogClip => {
                stage.process_sample(value, drive_gain, kernel, &AnalogClip)
            }
            SaturationCurve::DigitalClip => {
                stage.process_sample(value, drive_gain, kernel, &DigitalClip)
            }
            SaturationCurve::SoftSine => stage.process_sample(value, drive_gain, kernel, &SoftSine),
            SaturationCurve::MediumCurve => {
                stage.process_sample(value, drive_gain, kernel, &MediumCurve)
            }
            SaturationCurve::HardCurve => {
                stage.process_sample(value, drive_gain, kernel, &HardCurve)
            }
            SaturationCurve::SinoidFold => {
                stage.process_sample(value, drive_gain, kernel, &SinoidFold)
            }
            SaturationCurve::BassShaper => {
                stage.process_sample(value, drive_gain, kernel, &BassShaper)
            }
            SaturationCurve::Waveshaper => {
                let shaper = Waveshaper::from_settings(settings, ws_tag);
                stage.process_sample(value, drive_gain, kernel, &shaper)
            }
        }
    }

    #[inline]
    fn shape_stereo_block(
        channels: &mut [Oversampler; 2],
        left: &mut [f32],
        right: &mut [f32],
        kernel: &Kernel,
        params: ShapeBlockParams,
        oversample_scratch: &mut OversampleScratch,
    ) {
        let ShapeBlockParams {
            drive,
            settings,
            ws_tag,
        } = params;
        let [left_stage, right_stage] = channels;
        match settings.curve {
            SaturationCurve::AnalogClip => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &AnalogClip,
                oversample_scratch,
            ),
            SaturationCurve::DigitalClip => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &DigitalClip,
                oversample_scratch,
            ),
            SaturationCurve::SoftSine => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &SoftSine,
                oversample_scratch,
            ),
            SaturationCurve::MediumCurve => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &MediumCurve,
                oversample_scratch,
            ),
            SaturationCurve::HardCurve => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &HardCurve,
                oversample_scratch,
            ),
            SaturationCurve::SinoidFold => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &SinoidFold,
                oversample_scratch,
            ),
            SaturationCurve::BassShaper => Oversampler::process_stereo_block_with_scratch(
                left_stage,
                right_stage,
                left,
                right,
                drive,
                kernel,
                &BassShaper,
                oversample_scratch,
            ),
            SaturationCurve::Waveshaper => {
                let shaper = Waveshaper::from_settings(settings, ws_tag);
                Oversampler::process_stereo_block_with_scratch(
                    left_stage,
                    right_stage,
                    left,
                    right,
                    drive,
                    kernel,
                    &shaper,
                    oversample_scratch,
                );
            }
        }
    }

    /// Runs pre-filters, delay-line capture, 8x SIMD oversampling, and
    /// post-filters (Color/Base/DC) for a finite chunk of length `<= BLOCK_CHUNK`
    /// where `silent_frames + n < tail_limit` (or no filter tail flush can occur).
    #[inline(always)]
    fn process_chunk_core(
        &mut self,
        chunk: &[StereoFrame],
        drive: f64,
        settings: SaturatorSettings,
        scratch: &mut SaturatorBlockScratch,
    ) {
        let n = chunk.len();
        let base_active = settings.base_active();
        let color_active = settings.color_active();
        let dc_filter = settings.dc_filter;
        let dc_pole = self.dc_pole;
        let kernel = self.kernel;
        let ws_tag = self.ws_tag;

        let left = &mut scratch.left[..n];
        let right = &mut scratch.right[..n];
        let dry_l = &mut scratch.dry_l[..n];
        let dry_r = &mut scratch.dry_r[..n];
        for i in 0..n {
            let in_l_f32 = chunk[i][0];
            let in_r_f32 = chunk[i][1];
            let in_l = f64::from(in_l_f32);
            let in_r = f64::from(in_r_f32);
            if in_l == 0.0 && in_r == 0.0 {
                self.silent_frames = self.silent_frames.saturating_add(1).min(self.tail_limit);
            } else {
                self.silent_frames = 0;
            }
            let dry = std::mem::replace(&mut self.delay[self.delay_index], [in_l, in_r]);
            let next_delay = self.delay_index + 1;
            self.delay_index = if next_delay == LATENCY_FRAMES {
                0
            } else {
                next_delay
            };
            dry_l[i] = dry[0];
            dry_r[i] = dry[1];

            if base_active || color_active {
                let mut sl = in_l;
                let mut sr = in_r;
                if base_active {
                    sl = self.pre_base[0].process_paired_flush(sl);
                    sr = self.pre_base[1].process_paired_flush(sr);
                }
                if color_active {
                    sl = self.pre_color[0].process_paired_flush(sl);
                    sr = self.pre_color[1].process_paired_flush(sr);
                }
                left[i] = sl as f32;
                right[i] = sr as f32;
            } else {
                left[i] = in_l_f32;
                right[i] = in_r_f32;
            }
        }

        Self::shape_stereo_block(
            &mut self.channels,
            left,
            right,
            kernel,
            ShapeBlockParams {
                drive,
                settings,
                ws_tag,
            },
            &mut scratch.oversample,
        );

        let wet_l = &mut scratch.wet_l[..n];
        let wet_r = &mut scratch.wet_r[..n];
        if color_active || base_active || dc_filter {
            for i in 0..n {
                let mut sl = f64::from(left[i]);
                let mut sr = f64::from(right[i]);
                if color_active {
                    sl = self.post_color[0].process_paired_flush(sl);
                    sr = self.post_color[1].process_paired_flush(sr);
                }
                if base_active {
                    sl = self.post_base[0].process_paired_flush(sl);
                    sr = self.post_base[1].process_paired_flush(sr);
                }
                if dc_filter {
                    let out_l = hex_dsp::flush_quiet(sl - self.dc_in[0] + dc_pole * self.dc_out[0]);
                    self.dc_in[0] = hex_dsp::flush_quiet(sl);
                    self.dc_out[0] = out_l;
                    sl = out_l;

                    let out_r = hex_dsp::flush_quiet(sr - self.dc_in[1] + dc_pole * self.dc_out[1]);
                    self.dc_in[1] = hex_dsp::flush_quiet(sr);
                    self.dc_out[1] = out_r;
                    sr = out_r;
                }
                wet_l[i] = sl;
                wet_r[i] = sr;
            }
        } else {
            for i in 0..n {
                wet_l[i] = f64::from(left[i]);
                wet_r[i] = f64::from(right[i]);
            }
        }
    }

    /// Fast 256-frame settled path for full-wet clean curves (`wet == 1.0`,
    /// `!bypassed`, no active Base/Color/DC IIR stages). Reuses the control-owned
    /// `SaturatorBlockScratch` without per-block stack zeroing, updates `self.delay`
    /// from only the final `LATENCY_FRAMES` (11) inputs, and skips intermediate
    /// `[f64; 64]` dry/wet staging buffers.
    #[inline(never)]
    fn process_block_settled_clean_full_wet(
        &mut self,
        frames: &mut [StereoFrame],
        scratch: &mut SaturatorBlockScratch,
    ) {
        let settings = self.settings;
        let drive = self.drive_gain();
        let output_gain = self.output_gain();
        let soft_clip_out = settings.soft_clip_out;
        let kernel = self.kernel;
        let ws_tag = self.ws_tag;

        for chunk in frames.chunks_mut(CLEAN_FULL_WET_CHUNK) {
            let n = chunk.len();
            if !chunk.iter().all(|f| f[0].is_finite() && f[1].is_finite()) {
                for frame in chunk {
                    self.render_frame(frame, false);
                }
                continue;
            }
            if let Some(last_nz) = chunk.iter().rposition(|f| f[0] != 0.0 || f[1] != 0.0) {
                self.silent_frames = ((n - 1 - last_nz) as u32).min(self.tail_limit);
            } else {
                self.silent_frames = self
                    .silent_frames
                    .saturating_add(n as u32)
                    .min(self.tail_limit);
            }
            let start_copy = n.saturating_sub(LATENCY_FRAMES);
            let mut idx = (self.delay_index + start_copy) % LATENCY_FRAMES;
            for frame in &chunk[start_copy..] {
                self.delay[idx] = [f64::from(frame[0]), f64::from(frame[1])];
                idx += 1;
                if idx == LATENCY_FRAMES {
                    idx = 0;
                }
            }
            self.delay_index = idx;

            let left = &mut scratch.left[..n];
            let right = &mut scratch.right[..n];
            for ((dst_l, dst_r), frame) in left.iter_mut().zip(right.iter_mut()).zip(chunk.iter()) {
                *dst_l = frame[0];
                *dst_r = frame[1];
            }

            Self::shape_stereo_block(
                &mut self.channels,
                left,
                right,
                kernel,
                ShapeBlockParams {
                    drive,
                    settings,
                    ws_tag,
                },
                &mut scratch.oversample,
            );

            if !soft_clip_out && output_gain == 1.0 {
                for (frame, (&l, &r)) in chunk.iter_mut().zip(left.iter().zip(right.iter())) {
                    frame[0] = l;
                    frame[1] = r;
                }
            } else if !soft_clip_out {
                for (frame, (&l, &r)) in chunk.iter_mut().zip(left.iter().zip(right.iter())) {
                    frame[0] = (f64::from(l) * output_gain) as f32;
                    frame[1] = (f64::from(r) * output_gain) as f32;
                }
            } else {
                for (frame, (&l, &r)) in chunk.iter_mut().zip(left.iter().zip(right.iter())) {
                    frame[0] = soft_clip(f64::from(l) * output_gain) as f32;
                    frame[1] = soft_clip(f64::from(r) * output_gain) as f32;
                }
            }
        }
    }

    fn process_block_settled(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let mut scratch = SaturatorBlockScratch::default();
        self.process_block_settled_with_scratch(frames, bypassed, &mut scratch);
    }

    fn process_block_settled_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        scratch: &mut SaturatorBlockScratch,
    ) {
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

    fn process_automated_with_scratch(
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
    fn render_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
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

    fn clear_history(&mut self) {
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
    fn advance_gain_ramp(&mut self) {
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
    fn finish_gain_ramp(&mut self) {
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

    fn sync_filter_coefficients(&mut self) -> Result<(), DeviceContractError> {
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
