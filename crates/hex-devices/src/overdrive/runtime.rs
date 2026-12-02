//! Inline fixed-storage Overdrive runtime state, block/frame DSP execution,
//! history inheritance, and `NativeProcessorRuntime` implementation.
use super::*;

/// Fixed-inline Overdrive history audited by the sealed storage owner.
#[derive(Clone, Copy)]
pub struct OverdriveRuntime {
    pub(super) base_targets: [f64; 6],
    pub(super) controls: crate::parameter_binding::Controls<Settings, 6>,
    pub(super) ramps: [hex_dsp::LinearRamp; 6],
    pub(super) rate: u32,
    pub(super) channels: [Channel; 2],
    pub(super) envelope: [f64; 2],
    pub(super) attack: f64,
    pub(super) release: f64,
    pub(super) dc_pole: f64,
    pub(super) kernel: &'static Kernel,
    /// Dry left/right and input band peak, delayed by the oversampler latency.
    pub(super) delay: [[f64; 3]; LATENCY_FRAMES],
    pub(super) delay_index: usize,
    pub(super) silent_frames: u32,
}

/// Control-allocated per-instance scratch owned by [`crate::InlineOwnedRuntime`]
/// to reuse oversampling and settled block staging buffers across audio blocks
/// without per-block stack zero-initialization or callback allocation.
pub struct OverdriveBlockScratch {
    oversample: OversampleScratch,
    band_l: [f32; SETTLED_BLOCK_CHUNK],
    band_r: [f32; SETTLED_BLOCK_CHUNK],
    dry_lr: [StereoFrame; SETTLED_BLOCK_CHUNK],
    delayed_peak: [f64; SETTLED_BLOCK_CHUNK],
}

impl Default for OverdriveBlockScratch {
    fn default() -> Self {
        Self {
            oversample: OversampleScratch::new(),
            band_l: [0.0; SETTLED_BLOCK_CHUNK],
            band_r: [0.0; SETTLED_BLOCK_CHUNK],
            dry_lr: [[0.0; 2]; SETTLED_BLOCK_CHUNK],
            delayed_peak: [0.0; SETTLED_BLOCK_CHUNK],
        }
    }
}

impl crate::inline_owned::InlineRuntimeState for OverdriveRuntime {
    type BlockScratch = OverdriveBlockScratch;

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base_targets: _,
            controls: _,
            ramps,
            rate: _,
            channels,
            envelope,
            attack: _,
            release: _,
            dc_pole: _,
            kernel: _,
            delay,
            delay_index,
            silent_frames,
        } = source;
        if self.ramps.iter().any(|r| !r.is_settled()) || ramps.iter().any(|r| !r.is_settled()) {
            self.ramps = *ramps;
        }
        self.channels = *channels;
        self.envelope = *envelope;
        self.delay = *delay;
        self.delay_index = *delay_index;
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

impl OverdriveRuntime {
    #[inline]
    pub(super) fn ramps_settled(&self) -> bool {
        self.ramps.iter().all(|r| r.is_settled())
    }

    #[inline]
    pub(super) fn pre_shaper_ramps_settled(&self) -> bool {
        self.ramps[..4].iter().all(|r| r.is_settled())
    }

    #[inline(always)]
    fn update_silent_frames_chunk(&mut self, chunk: &[StereoFrame], limit: u32) {
        if let Some(last_nz) = chunk.iter().rposition(|f| *f != [0.0; 2]) {
            self.silent_frames = ((chunk.len() - 1 - last_nz) as u32).min(limit);
        } else {
            self.silent_frames = self
                .silent_frames
                .saturating_add(chunk.len() as u32)
                .min(limit);
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn process_chunk_pre_and_shape(
        &mut self,
        chunk: &[StereoFrame],
        hp: f64,
        lp: f64,
        drive: f64,
        band_l: &mut [f32],
        band_r: &mut [f32],
        dry_lr: &mut [StereoFrame],
        delayed_peak: &mut [f64],
        oversample_scratch: &mut OversampleScratch,
    ) {
        let n = chunk.len();
        let limit = self.rate * 4;
        self.update_silent_frames_chunk(chunk, limit);
        let kernel = self.kernel;
        let [left_ch, right_ch] = &mut self.channels;
        let mut h0 = [left_ch.high[0], right_ch.high[0]];
        let mut h1 = [left_ch.high[1], right_ch.high[1]];
        let mut l0 = [left_ch.low[0], right_ch.low[0]];
        let mut l1 = [left_ch.low[1], right_ch.low[1]];
        run_overdrive_pre_band_stereo(
            chunk,
            hp,
            lp,
            &mut h0,
            &mut h1,
            &mut l0,
            &mut l1,
            &mut self.delay,
            &mut self.delay_index,
            band_l,
            band_r,
            dry_lr,
            delayed_peak,
        );
        left_ch.high = [h0[0], h1[0]];
        right_ch.high = [h0[1], h1[1]];
        left_ch.low = [l0[0], l1[0]];
        right_ch.low = [l0[1], l1[1]];
        let shaper = *AsymmetricPedal::shared();
        Oversampler::process_stereo_block_with_scratch(
            &mut left_ch.oversampler,
            &mut right_ch.oversampler,
            &mut band_l[..n],
            &mut band_r[..n],
            drive,
            kernel,
            &shaper,
            oversample_scratch,
        );
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_chunk_core(
        &mut self,
        chunk: &[StereoFrame],
        hp: f64,
        lp: f64,
        drive: f64,
        tone: f64,
        wet_l: &mut [f64; BLOCK_CHUNK],
        wet_r: &mut [f64; BLOCK_CHUNK],
        dry_l: &mut [f64; BLOCK_CHUNK],
        dry_r: &mut [f64; BLOCK_CHUNK],
        restore_out: &mut [f64; BLOCK_CHUNK],
        compute_restore: bool,
        scratch: &mut OverdriveBlockScratch,
    ) {
        let n = chunk.len();
        self.process_chunk_pre_and_shape(
            chunk,
            hp,
            lp,
            drive,
            &mut scratch.band_l[..BLOCK_CHUNK],
            &mut scratch.band_r[..BLOCK_CHUNK],
            &mut scratch.dry_lr[..BLOCK_CHUNK],
            &mut scratch.delayed_peak[..BLOCK_CHUNK],
            &mut scratch.oversample,
        );
        for i in 0..n {
            dry_l[i] = f64::from(scratch.dry_lr[i][0]);
            dry_r[i] = f64::from(scratch.dry_lr[i][1]);
        }
        let dc_pole = self.dc_pole;
        let attack = self.attack;
        let release = self.release;
        let [left_ch, right_ch] = &mut self.channels;
        let mut dc_in = [left_ch.dc_in, right_ch.dc_in];
        let mut dc_out = [left_ch.dc_out, right_ch.dc_out];
        let mut tone_state = [left_ch.tone, right_ch.tone];
        run_overdrive_post_stereo_buffered(
            n,
            &scratch.band_l,
            &scratch.band_r,
            &scratch.delayed_peak,
            dc_pole,
            tone,
            attack,
            release,
            compute_restore,
            &mut dc_in,
            &mut dc_out,
            &mut tone_state,
            &mut self.envelope,
            wet_l,
            wet_r,
            restore_out,
        );
        left_ch.dc_in = dc_in[0];
        right_ch.dc_in = dc_in[1];
        left_ch.dc_out = dc_out[0];
        right_ch.dc_out = dc_out[1];
        left_ch.tone = tone_state[0];
        right_ch.tone = tone_state[1];
    }

    pub(super) fn process_block_settled(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let mut scratch = OverdriveBlockScratch::default();
        self.process_block_settled_with_scratch(frames, bypassed, &mut scratch);
    }

    pub(super) fn process_block_settled_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        scratch: &mut OverdriveBlockScratch,
    ) {
        let limit = self.rate * 4;
        if self.silent_frames >= limit
            && self.ramps_settled()
            && frames
                .iter()
                .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
        {
            return;
        }
        if !self.ramps_settled() {
            for frame in frames {
                let original = *frame;
                self.frame(frame);
                if bypassed {
                    *frame = original;
                }
            }
            return;
        }
        let [hp, lp, drive, tone, dynamics, mix] = self.ramps.map(hex_dsp::LinearRamp::target);
        let dry_mix = 1.0 - mix;
        for chunk in frames.chunks_mut(SETTLED_BLOCK_CHUNK) {
            let n = chunk.len();
            let near_flush = self.silent_frames.saturating_add(n as u32) >= limit;
            if near_flush || !samples_all_finite(chunk.as_flattened()) {
                for frame in chunk {
                    let original = *frame;
                    self.frame(frame);
                    if bypassed {
                        *frame = original;
                    }
                }
                continue;
            }
            self.process_chunk_pre_and_shape(
                chunk,
                hp,
                lp,
                drive,
                &mut scratch.band_l,
                &mut scratch.band_r,
                &mut scratch.dry_lr,
                &mut scratch.delayed_peak,
                &mut scratch.oversample,
            );
            let dc_pole = self.dc_pole;
            let attack = self.attack;
            let release = self.release;
            let [left_ch, right_ch] = &mut self.channels;
            let mut dc_in = [left_ch.dc_in, right_ch.dc_in];
            let mut dc_out = [left_ch.dc_out, right_ch.dc_out];
            let mut tone_state = [left_ch.tone, right_ch.tone];
            if bypassed {
                run_overdrive_post_stereo_settled::<0>(
                    chunk,
                    &scratch.band_l,
                    &scratch.band_r,
                    &scratch.dry_lr,
                    &scratch.delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else if mix == 0.0 {
                run_overdrive_post_stereo_settled::<1>(
                    chunk,
                    &scratch.band_l,
                    &scratch.band_r,
                    &scratch.dry_lr,
                    &scratch.delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else if dynamics == 0.0 {
                run_overdrive_post_stereo_settled::<2>(
                    chunk,
                    &scratch.band_l,
                    &scratch.band_r,
                    &scratch.dry_lr,
                    &scratch.delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else {
                run_overdrive_post_stereo_settled::<3>(
                    chunk,
                    &scratch.band_l,
                    &scratch.band_r,
                    &scratch.dry_lr,
                    &scratch.delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            }
            left_ch.dc_in = dc_in[0];
            right_ch.dc_in = dc_in[1];
            left_ch.dc_out = dc_out[0];
            right_ch.dc_out = dc_out[1];
            left_ch.tone = tone_state[0];
            right_ch.tone = tone_state[1];
        }
    }

    fn clear_history(&mut self) {
        self.channels = [Channel::default(); 2];
        self.envelope = [0.0; 2];
        self.delay = [[0.0; 3]; LATENCY_FRAMES];
        self.delay_index = 0;
    }

    pub(super) fn frame(&mut self, frame: &mut StereoFrame) {
        let mut current = [0.0; 6];
        for (slot, ramp) in current.iter_mut().zip(&mut self.ramps) {
            *slot = ramp.advance();
        }
        // Sanitize non-finite input to 0.0 before it enters recursive histories,
        // while still advancing the 11-frame dry delay so latency alignment never slips.
        let sanitized = frame.map(|s| if s.is_finite() { s } else { 0.0 });
        if sanitized == [0.0; 2] {
            let limit = self.rate * 4;
            if self.silent_frames >= limit {
                *frame = [0.0; 2];
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            // Explicit finite-tail guarantee, including all envelope/interpolator history.
            if self.silent_frames == limit {
                self.clear_history();
                *frame = [0.0; 2];
                return;
            }
        } else {
            self.silent_frames = 0;
        }
        let [hp, lp, drive, tone, dynamics, mix] = current;
        let input = sanitized.map(f64::from);
        let mut wet = [0.0; 2];
        let mut input_peak = 0.0_f64;
        let dc_pole = self.dc_pole;
        for (i, channel) in self.channels.iter_mut().enumerate() {
            let band = channel.band(input[i], hp, lp);
            input_peak = input_peak.max(band.abs());
            wet[i] = channel.distort(band, drive, self.kernel, dc_pole, tone);
        }
        // Align the dry path and the envelope's input peak with the wet path.
        let [dry_left, dry_right, band_peak] = std::mem::replace(
            &mut self.delay[self.delay_index],
            [input[0], input[1], input_peak],
        );
        self.delay_index = (self.delay_index + 1) % LATENCY_FRAMES;
        let dry = [dry_left, dry_right];
        let wet_peak = wet[0].abs().max(wet[1].abs());
        for (envelope, peak) in self.envelope.iter_mut().zip([band_peak, wet_peak]) {
            let p = if peak > *envelope {
                self.attack
            } else {
                self.release
            };
            *envelope = quiet(peak + p * (*envelope - peak));
        }
        let restore = if self.envelope[1] > hex_dsp::QUIET_FLOOR {
            (self.envelope[0] / self.envelope[1]).clamp(0.0, 4.0)
        } else {
            1.0
        };
        let gain = 1.0 + dynamics * (restore - 1.0);
        // Keep the zero-mix endpoint bit-exact (delayed by the declared
        // latency) while still advancing histories.
        for i in 0..2 {
            frame[i] = if mix == 0.0 {
                dry[i] as f32
            } else {
                (dry[i] * (1.0 - mix) + wet[i] * gain * mix) as f32
            };
        }
    }
}

impl NativeProcessorRuntime for OverdriveRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_block_settled(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_settled(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.clear_history();
        self.ramps = self.base_targets.map(hex_dsp::LinearRamp::settled);
        self.silent_frames = self.rate * 4;
    }
    fn is_quiescent(&self) -> bool {
        self.channels.iter().all(|c| {
            c.high == [0.0; 2]
                && c.low == [0.0; 2]
                && c.oversampler.is_quiescent()
                && c.dc_in == 0.0
                && c.dc_out == 0.0
                && c.tone == 0.0
        }) && self.envelope == [0.0; 2]
            && self.delay.iter().flatten().all(|v| *v == 0.0)
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| p.rate == self.rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|p| p.rate == self.rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.envelope = previous.envelope;
        self.delay = previous.delay;
        self.delay_index = previous.delay_index;
        self.silent_frames = previous.silent_frames;
        let mut targets = self.base_targets;
        if BINDINGS
            .iter()
            .any(|b| self.controls.supports(&BINDINGS, b.descriptor.id))
            && BINDINGS
                .iter()
                .any(|b| previous.controls.supports(&BINDINGS, b.descriptor.id))
        {
            self.controls.inherit(&previous.controls);
            targets = previous.ramps.map(hex_dsp::LinearRamp::target);
        }
        self.ramps = previous.ramps;
        if targets
            .iter()
            .zip(&previous.ramps)
            .any(|(&target, ramp)| target != ramp.target())
        {
            let frames = (self.rate / 200).max(1);
            for (ramp, target) in self.ramps.iter_mut().zip(targets) {
                ramp.retarget(target, frames);
            }
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
