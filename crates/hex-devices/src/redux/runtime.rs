//! Real-time Redux processor runtime, automation fast paths, and history transfer.

use super::bindings::{BINDINGS, STATE_WORDS, Settings};
use super::definition::PreparedRedux;
use super::dsp::{ChannelState, JITTER_SEEDS, QuantizerParams, tracking_low_pass};
use hex_dsp::{BiquadCoefficients, OnePoleSmoother};
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{DeviceContractError, ParameterId};
use std::any::Any;

#[derive(Clone, Copy, Debug)]
pub struct ReduxRuntime {
    base: PreparedRedux,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    rate: OnePoleSmoother,
    jitter: OnePoleSmoother,
    bits: OnePoleSmoother,
    shape: OnePoleSmoother,
    pre_mix: OnePoleSmoother,
    post_mix: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    filter: BiquadCoefficients,
    quantizer: QuantizerParams,
    rate_ratio: f64,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl ReduxRuntime {
    pub(super) fn from_prepared(base: PreparedRedux) -> Self {
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            rate: base.rate,
            jitter: base.jitter,
            bits: base.bits,
            shape: base.shape,
            pre_mix: base.pre_mix,
            post_mix: base.post_mix,
            dry_wet: base.dry_wet,
            filter: base.filter,
            quantizer: base.quantizer,
            rate_ratio: (base.rate.value() / f64::from(base.sample_rate)).clamp(1.0e-5, 1.0),
            channels: [
                ChannelState::new(JITTER_SEEDS[0]),
                ChannelState::new(JITTER_SEEDS[1]),
            ],
            silent_frames: 0,
            history_clear: true,
        }
    }

    fn clear_history(&mut self) {
        self.channels = [
            ChannelState::new(JITTER_SEEDS[0]),
            ChannelState::new(JITTER_SEEDS[1]),
        ];
        self.history_clear = true;
    }

    fn apply_targets(&mut self, settings: Settings) {
        self.rate.set_target(f64::from(settings.rate_hz));
        self.jitter.set_target(f64::from(settings.jitter));
        self.bits.set_target(f64::from(settings.bits));
        self.shape.set_target(f64::from(settings.shape));
        self.pre_mix
            .set_target(if settings.pre_filter { 1.0 } else { 0.0 });
        self.post_mix
            .set_target(if settings.post_filter { 1.0 } else { 0.0 });
        self.dry_wet.set_target(f64::from(settings.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.rate.set_target(f64::from(settings.rate_hz)),
            1 => self.jitter.set_target(f64::from(settings.jitter)),
            2 => self.bits.set_target(f64::from(settings.bits)),
            3 => self.shape.set_target(f64::from(settings.shape)),
            4 => self
                .pre_mix
                .set_target(if settings.pre_filter { 1.0 } else { 0.0 }),
            5 => self
                .post_mix
                .set_target(if settings.post_filter { 1.0 } else { 0.0 }),
            _ => self.dry_wet.set_target(f64::from(settings.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.rate.is_settled()
            && self.jitter.is_settled()
            && self.bits.is_settled()
            && self.shape.is_settled()
            && self.pre_mix.is_settled()
            && self.post_mix.is_settled()
            && self.dry_wet.is_settled()
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn process_frame_params(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        filter: &BiquadCoefficients,
        quantizer: &QuantizerParams,
        rate_ratio: f64,
        jitter: f64,
        pre_mix: f64,
        post_mix: f64,
        wet_mix: f64,
        cached_crushed: &mut [Option<f64>; 2],
        can_use_cache: bool,
    ) {
        let mut sample = *frame;
        if !sample.iter().all(|s| s.is_finite()) {
            sample = [0.0; 2];
        }
        if sample == [0.0; 2] {
            let limit = self.base.silence_frames;
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                if !self.history_clear {
                    self.clear_history();
                    *cached_crushed = [None, None];
                }
                if !bypassed {
                    *frame = sample;
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        self.history_clear = false;

        let dry0 = f64::from(sample[0]);
        let dry1 = f64::from(sample[1]);
        let wet0 = self.channels[0].process(
            dry0,
            filter,
            rate_ratio,
            jitter,
            quantizer,
            pre_mix,
            post_mix,
            &mut cached_crushed[0],
            can_use_cache,
        );
        let wet1 = self.channels[1].process(
            dry1,
            filter,
            rate_ratio,
            jitter,
            quantizer,
            pre_mix,
            post_mix,
            &mut cached_crushed[1],
            can_use_cache,
        );
        if !bypassed {
            if wet_mix == 0.0 {
                *frame = [dry0 as f32, dry1 as f32];
            } else {
                *frame = [
                    (dry0 + (wet0 - dry0) * wet_mix) as f32,
                    (dry1 + (wet1 - dry1) * wet_mix) as f32,
                ];
            }
        }
    }

    fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        cached_crushed: &mut [Option<f64>; 2],
    ) {
        let rate_moving = !self.rate.is_settled();
        let rate_hz = self.rate.advance();
        if rate_moving {
            self.filter = tracking_low_pass(rate_hz, self.base.sample_rate);
            self.rate_ratio = (rate_hz / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        }
        let jitter = self.jitter.advance();
        let quantizer_moving = !self.bits.is_settled() || !self.shape.is_settled();
        let bits = self.bits.advance();
        let shape = self.shape.advance();
        if quantizer_moving {
            self.quantizer = QuantizerParams::from_bits_shape(bits, shape);
            *cached_crushed = [None, None];
        }
        let pre_mix = self.pre_mix.advance();
        let post_mix = self.post_mix.advance();
        let wet_mix = self.dry_wet.advance();
        let rate_ratio = self.rate_ratio;
        let filter = self.filter;
        let quantizer = self.quantizer;
        self.process_frame_params(
            frame,
            bypassed,
            &filter,
            &quantizer,
            rate_ratio,
            jitter,
            pre_mix,
            post_mix,
            wet_mix,
            cached_crushed,
            !quantizer_moving,
        );
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let mut cached_crushed = [None, None];
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed, &mut cached_crushed);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let filter = self.filter;
        let quantizer = self.quantizer;
        let rate_ratio = self.rate_ratio;
        let jitter = self.jitter.value();
        let pre_mix = self.pre_mix.value();
        let post_mix = self.post_mix.value();
        let wet_mix = self.dry_wet.value();
        for frame in frames {
            self.process_frame_params(
                frame,
                bypassed,
                &filter,
                &quantizer,
                rate_ratio,
                jitter,
                pre_mix,
                post_mix,
                wet_mix,
                &mut cached_crushed,
                true,
            );
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    self.apply_targets(next.effective());
                    self.controls.install(next);
                }
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            let mut cached_crushed = [None, None];
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(&mut frames[0], bypassed, &mut cached_crushed);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                self.process_frame(frame, bypassed, &mut cached_crushed);
            }
            return Ok(());
        }
        let mut cached_crushed = [None, None];
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed, &mut cached_crushed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ReduxRuntime {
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
        self.rate = self.base.rate;
        self.jitter = self.base.jitter;
        self.bits = self.base.bits;
        self.shape = self.base.shape;
        self.pre_mix = self.base.pre_mix;
        self.post_mix = self.base.post_mix;
        self.dry_wet = self.base.dry_wet;
        self.filter = self.base.filter;
        self.quantizer = self.base.quantizer;
        self.rate_ratio = (self.rate.value() / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        self.clear_history();
        self.silent_frames = 0;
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
        self.rate.inherit_value(&previous.rate);
        self.jitter.inherit_value(&previous.jitter);
        self.bits.inherit_value(&previous.bits);
        self.shape.inherit_value(&previous.shape);
        self.pre_mix.inherit_value(&previous.pre_mix);
        self.post_mix.inherit_value(&previous.post_mix);
        self.dry_wet.inherit_value(&previous.dry_wet);
        self.filter = tracking_low_pass(self.rate.value(), self.base.sample_rate);
        self.quantizer = QuantizerParams::from_bits_shape(self.bits.value(), self.shape.value());
        self.rate_ratio = (self.rate.value() / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.rate.set_target(previous.rate.target());
            self.jitter.set_target(previous.jitter.target());
            self.bits.set_target(previous.bits.target());
            self.shape.set_target(previous.shape.target());
            self.pre_mix.set_target(previous.pre_mix.target());
            self.post_mix.set_target(previous.post_mix.target());
            self.dry_wet.set_target(previous.dry_wet.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
