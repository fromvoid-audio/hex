use hex_dsp::OnePoleSmoother;
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{DeviceContractError, ParameterId};
use std::any::Any;

use super::{
    MAX_ALLPASS_STAGES, SH_SEEDS, STATE_WORDS,
    channel::{ChannelState, allpass_coeff_scaled, wrap_unit_phase},
    definition::PreparedPhaserFlanger,
    parameter,
    settings::{BINDINGS, Settings},
};

#[derive(Clone, Copy, Debug)]
struct FrameParams {
    center_freq: f64,
    delay_ms: f64,
    feedback: f64,
    lfo_inc: f64,
    lfo_step_sin: f64,
    lfo_step_cos: f64,
    lfo_amount: f64,
    lfo_phase_cycles: f64,
    phase_offset_sin: f64,
    phase_offset_cos: f64,
    static_coeff: f64,
    wet_mix: f64,
    stages: usize,
    lfo_shape: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct PhaserFlangerRuntime {
    base: PreparedPhaserFlanger,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    mode: u32,
    notches: u32,
    lfo_shape: u32,
    center_freq: OnePoleSmoother,
    delay_ms: OnePoleSmoother,
    feedback: OnePoleSmoother,
    lfo_rate: OnePoleSmoother,
    lfo_amount: OnePoleSmoother,
    lfo_phase: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    lfo_inc: f64,
    lfo_phase_cycles: f64,
    phase_offset_sin: f64,
    phase_offset_cos: f64,
    static_coeff: f64,
    lfo_cycle: f64,
    // Last rendered phaser centers in Hz or delay lengths in frames.
    sweep: [f64; 2],
    lfo_osc: crate::quadrature::UnitPhasor,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl crate::inline_owned::InlineRuntimeState for PhaserFlangerRuntime {
    type BlockScratch = ();

    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            mode,
            notches,
            lfo_shape,
            center_freq,
            delay_ms,
            feedback,
            lfo_rate,
            lfo_amount,
            lfo_phase,
            dry_wet,
            lfo_inc,
            lfo_phase_cycles,
            phase_offset_sin,
            phase_offset_cos,
            static_coeff,
            lfo_cycle,
            sweep,
            lfo_osc,
            channels,
            silent_frames,
            history_clear,
        } = source;
        let skip_ring = (self.history_clear && *history_clear)
            || (self.history_clear == *history_clear
                && self.mode == 0
                && *mode == 0
                && !self.controls.supports(&BINDINGS, parameter::MODE)
                && !controls.supports(&BINDINGS, parameter::MODE));
        self.base = *base;
        self.controls = *controls;
        self.mode = *mode;
        self.notches = *notches;
        self.lfo_shape = *lfo_shape;
        self.center_freq = *center_freq;
        self.delay_ms = *delay_ms;
        self.feedback = *feedback;
        self.lfo_rate = *lfo_rate;
        self.lfo_amount = *lfo_amount;
        self.lfo_phase = *lfo_phase;
        self.dry_wet = *dry_wet;
        self.lfo_inc = *lfo_inc;
        self.lfo_phase_cycles = *lfo_phase_cycles;
        self.phase_offset_sin = *phase_offset_sin;
        self.phase_offset_cos = *phase_offset_cos;
        self.static_coeff = *static_coeff;
        self.lfo_cycle = *lfo_cycle;
        self.sweep = *sweep;
        self.lfo_osc = *lfo_osc;
        if skip_ring {
            for (dst, src) in self.channels.iter_mut().zip(channels.iter()) {
                dst.copy_non_ring_from(src);
            }
        } else {
            self.channels = *channels;
        }
        self.silent_frames = *silent_frames;
        self.history_clear = *history_clear;
    }
}

impl PhaserFlangerRuntime {
    pub(super) fn from_prepared(base: PreparedPhaserFlanger) -> Self {
        let sr = f64::from(base.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let lfo_phase_cycles = base.lfo_phase.value() * (1.0 / 360.0);
        let (phase_offset_sin, phase_offset_cos) =
            (std::f64::consts::TAU * lfo_phase_cycles).sin_cos();
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            mode: base.settings.mode,
            notches: base.settings.notches,
            lfo_shape: base.settings.lfo_shape,
            center_freq: base.center_freq,
            delay_ms: base.delay_ms,
            feedback: base.feedback,
            lfo_rate: base.lfo_rate,
            lfo_amount: base.lfo_amount,
            lfo_phase: base.lfo_phase,
            dry_wet: base.dry_wet,
            lfo_inc: base.lfo_rate.value() / sr,
            lfo_phase_cycles,
            phase_offset_sin,
            phase_offset_cos,
            static_coeff: allpass_coeff_scaled(base.center_freq.value(), pi_over_sr, max_freq),
            lfo_cycle: 0.0,
            sweep: [0.; 2],
            lfo_osc: crate::quadrature::UnitPhasor::zero(),
            channels: [
                ChannelState::new(SH_SEEDS[0]),
                ChannelState::new(SH_SEEDS[1]),
            ],
            silent_frames: 0,
            history_clear: true,
        }
    }

    fn clear_history(&mut self) {
        self.lfo_cycle = 0.0;
        self.sweep = [0.; 2];
        self.lfo_osc.reset();
        self.channels = [
            ChannelState::new(SH_SEEDS[0]),
            ChannelState::new(SH_SEEDS[1]),
        ];
        self.history_clear = true;
    }

    fn apply_targets(&mut self, settings: Settings) {
        self.mode = settings.mode;
        self.notches = settings.notches;
        self.lfo_shape = settings.lfo_shape;
        self.center_freq
            .set_target(f64::from(settings.center_freq_hz));
        self.delay_ms.set_target(f64::from(settings.delay_ms));
        self.feedback.set_target(f64::from(settings.feedback));
        self.lfo_rate.set_target(f64::from(settings.lfo_rate_hz));
        self.lfo_amount.set_target(f64::from(settings.lfo_amount));
        self.lfo_phase.set_target(f64::from(settings.lfo_phase_deg));
        self.dry_wet.set_target(f64::from(settings.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.mode = settings.mode,
            1 => self.notches = settings.notches,
            2 => self
                .center_freq
                .set_target(f64::from(settings.center_freq_hz)),
            3 => self.delay_ms.set_target(f64::from(settings.delay_ms)),
            4 => self.feedback.set_target(f64::from(settings.feedback)),
            5 => self.lfo_rate.set_target(f64::from(settings.lfo_rate_hz)),
            6 => self.lfo_amount.set_target(f64::from(settings.lfo_amount)),
            7 => self.lfo_shape = settings.lfo_shape,
            8 => self.lfo_phase.set_target(f64::from(settings.lfo_phase_deg)),
            _ => self.dry_wet.set_target(f64::from(settings.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.center_freq.is_settled()
            && self.delay_ms.is_settled()
            && self.feedback.is_settled()
            && self.lfo_rate.is_settled()
            && self.lfo_amount.is_settled()
            && self.lfo_phase.is_settled()
            && self.dry_wet.is_settled()
    }

    #[inline(always)]
    fn eval_stereo_lfo(
        &mut self,
        base_phase: f64,
        osc_sin: f64,
        osc_cos: f64,
        p: &FrameParams,
    ) -> [f64; 2] {
        let p0 = wrap_unit_phase(base_phase);
        let p1 = wrap_unit_phase(base_phase + p.lfo_phase_cycles);
        if p.lfo_amount == 0.0 {
            self.channels[0].advance_sh(p0);
            self.channels[1].advance_sh(p1);
            return [0.0, 0.0];
        }
        if p.lfo_shape == 0 {
            self.channels[0].advance_sh(p0);
            self.channels[1].advance_sh(p1);
            if p.lfo_phase_cycles == 0.0 {
                return [osc_sin, osc_sin];
            }
            let s1 = osc_sin * p.phase_offset_cos + osc_cos * p.phase_offset_sin;
            return [osc_sin, s1];
        }
        if p.lfo_phase_cycles == 0.0 && p.lfo_shape < 4 {
            let v = self.channels[0].eval_lfo_wrapped(p0, p.lfo_shape);
            self.channels[1].advance_sh(p1);
            return [v, v];
        }
        [
            self.channels[0].eval_lfo_wrapped(p0, p.lfo_shape),
            self.channels[1].eval_lfo_wrapped(p1, p.lfo_shape),
        ]
    }

    #[inline(always)]
    fn process_frame_params<const MODE: u8, const BYPASSED: bool>(
        &mut self,
        frame: &mut StereoFrame,
        p: &FrameParams,
        pi_over_sr: f64,
        max_freq: f64,
        ms_to_frames: f64,
    ) {
        let sample = [
            if frame[0].is_finite() { frame[0] } else { 0.0 },
            if frame[1].is_finite() { frame[1] } else { 0.0 },
        ];
        if sample == [0.0; 2] {
            let limit = self.base.silence_frames;
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                if !self.history_clear {
                    self.clear_history();
                }
                if !BYPASSED {
                    *frame = sample;
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        self.history_clear = false;

        let base_phase = self.lfo_cycle;
        let mut next_cycle = base_phase + p.lfo_inc;
        if next_cycle >= 1.0 {
            next_cycle -= 1.0;
            if next_cycle >= 1.0 {
                next_cycle -= next_cycle.floor();
            }
        }
        self.lfo_cycle = next_cycle;
        let (osc_sin, osc_cos) = self.lfo_osc.advance_by_step(p.lfo_step_sin, p.lfo_step_cos);

        let lfo = self.eval_stereo_lfo(base_phase, osc_sin, osc_cos, p);
        let dry0 = f64::from(sample[0]);
        let dry1 = f64::from(sample[1]);

        let (wet0, wet1) = match MODE {
            0 => {
                // Phaser: LFO sweeps center frequency up to +/- 2.5 octaves.
                let (c0, c1) = if p.lfo_amount == 0.0 {
                    self.sweep = [p.center_freq; 2];
                    (p.static_coeff, p.static_coeff)
                } else {
                    let oct_ln2 = p.lfo_amount * (2.5 * std::f64::consts::LN_2);
                    let f0 = p.center_freq * (lfo[0] * oct_ln2).exp();
                    let c0 = allpass_coeff_scaled(f0, pi_over_sr, max_freq);
                    let (f1, c1) = if lfo[1] == lfo[0] {
                        (f0, c0)
                    } else {
                        let f1 = p.center_freq * (lfo[1] * oct_ln2).exp();
                        (f1, allpass_coeff_scaled(f1, pi_over_sr, max_freq))
                    };
                    self.sweep = [f0, f1];
                    (c0, c1)
                };
                (
                    self.channels[0].process_phaser(dry0, p.stages, c0, p.feedback),
                    self.channels[1].process_phaser(dry1, p.stages, c1, p.feedback),
                )
            }
            1 => {
                // Flanger: short modulated delay line with bipolar feedback.
                let depth = 0.85 * p.lfo_amount;
                let d0 = (p.delay_ms * (1.0 + depth * lfo[0])).max(0.05) * ms_to_frames;
                let d1 = if lfo[1] == lfo[0] {
                    d0
                } else {
                    (p.delay_ms * (1.0 + depth * lfo[1])).max(0.05) * ms_to_frames
                };
                self.sweep = [d0, d1];
                (
                    self.channels[0].process_delay_mode(dry0, d0, p.feedback),
                    self.channels[1].process_delay_mode(dry1, d1, p.feedback),
                )
            }
            _ => {
                // Doubler: longer stereo delay without feedback.
                let base_ms = p.delay_ms + 10.0;
                let depth = 4.0 * p.lfo_amount;
                let d0 = (base_ms + depth * lfo[0]).max(1.0) * ms_to_frames;
                let d1 = if lfo[1] == lfo[0] {
                    d0
                } else {
                    (base_ms + depth * lfo[1]).max(1.0) * ms_to_frames
                };
                self.sweep = [d0, d1];
                (
                    self.channels[0].process_delay_mode(dry0, d0, 0.0),
                    self.channels[1].process_delay_mode(dry1, d1, 0.0),
                )
            }
        };

        if !BYPASSED {
            if p.wet_mix == 0.0 {
                *frame = [dry0 as f32, dry1 as f32];
            } else {
                *frame = [
                    (dry0 + (wet0 - dry0) * p.wet_mix) as f32,
                    (dry1 + (wet1 - dry1) * p.wet_mix) as f32,
                ];
            }
        }
    }

    #[inline]
    fn current_frame_params(&mut self) -> FrameParams {
        let (lfo_step_sin, lfo_step_cos) = self.lfo_osc.step_for(self.lfo_inc);
        FrameParams {
            center_freq: self.center_freq.value(),
            delay_ms: self.delay_ms.value(),
            feedback: self.feedback.value(),
            lfo_inc: self.lfo_inc,
            lfo_step_sin,
            lfo_step_cos,
            lfo_amount: self.lfo_amount.value(),
            lfo_phase_cycles: self.lfo_phase_cycles,
            phase_offset_sin: self.phase_offset_sin,
            phase_offset_cos: self.phase_offset_cos,
            static_coeff: self.static_coeff,
            wet_mix: self.dry_wet.value(),
            stages: ((self.notches as usize + 1) * 2).clamp(2, MAX_ALLPASS_STAGES),
            lfo_shape: self.lfo_shape,
        }
    }

    #[inline]
    fn advance_frame_params(&mut self, sr: f64, pi_over_sr: f64, max_freq: f64) -> FrameParams {
        let cf_moving = !self.center_freq.is_settled();
        let center_freq = self.center_freq.advance();
        if cf_moving {
            self.static_coeff = allpass_coeff_scaled(center_freq, pi_over_sr, max_freq);
        }
        let delay_ms = self.delay_ms.advance();
        let feedback = self.feedback.advance();
        let rate_moving = !self.lfo_rate.is_settled();
        let lfo_rate = self.lfo_rate.advance();
        if rate_moving {
            self.lfo_inc = lfo_rate / sr;
        }
        let (lfo_step_sin, lfo_step_cos) = self.lfo_osc.step_for(self.lfo_inc);
        let lfo_amount = self.lfo_amount.advance();
        let phase_moving = !self.lfo_phase.is_settled();
        let lfo_phase_deg = self.lfo_phase.advance();
        if phase_moving {
            self.lfo_phase_cycles = lfo_phase_deg * (1.0 / 360.0);
            let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
            self.phase_offset_sin = s;
            self.phase_offset_cos = c;
        }
        let wet_mix = self.dry_wet.advance();
        FrameParams {
            center_freq,
            delay_ms,
            feedback,
            lfo_inc: self.lfo_inc,
            lfo_step_sin,
            lfo_step_cos,
            lfo_amount,
            lfo_phase_cycles: self.lfo_phase_cycles,
            phase_offset_sin: self.phase_offset_sin,
            phase_offset_cos: self.phase_offset_cos,
            static_coeff: self.static_coeff,
            wet_mix,
            stages: ((self.notches as usize + 1) * 2).clamp(2, MAX_ALLPASS_STAGES),
            lfo_shape: self.lfo_shape,
        }
    }

    #[inline]
    fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        sr: f64,
        pi_over_sr: f64,
        max_freq: f64,
        ms_to_frames: f64,
    ) {
        let p = self.advance_frame_params(sr, pi_over_sr, max_freq);
        match (self.mode, bypassed) {
            (0, false) => {
                self.process_frame_params::<0, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (1, false) => {
                self.process_frame_params::<1, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (_, false) => {
                self.process_frame_params::<2, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (0, true) => {
                self.process_frame_params::<0, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (1, true) => {
                self.process_frame_params::<1, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (_, true) => {
                self.process_frame_params::<2, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
        }
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let sr = f64::from(self.base.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let ms_to_frames = 0.001 * sr;
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let p = self.current_frame_params();
        match (self.mode, bypassed) {
            (0, false) => {
                for frame in frames {
                    self.process_frame_params::<0, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (1, false) => {
                for frame in frames {
                    self.process_frame_params::<1, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (_, false) => {
                for frame in frames {
                    self.process_frame_params::<2, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (0, true) => {
                for frame in frames {
                    self.process_frame_params::<0, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (1, true) => {
                for frame in frames {
                    self.process_frame_params::<1, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (_, true) => {
                for frame in frames {
                    self.process_frame_params::<2, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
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
        let sr = f64::from(self.base.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let ms_to_frames = 0.001 * sr;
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
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(
                &mut frames[0],
                bypassed,
                sr,
                pi_over_sr,
                max_freq,
                ms_to_frames,
            );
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
                self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for PhaserFlangerRuntime {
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
        self.mode = self.base.settings.mode;
        self.notches = self.base.settings.notches;
        self.lfo_shape = self.base.settings.lfo_shape;
        self.center_freq = self.base.center_freq;
        self.delay_ms = self.base.delay_ms;
        self.feedback = self.base.feedback;
        self.lfo_rate = self.base.lfo_rate;
        self.lfo_amount = self.base.lfo_amount;
        self.lfo_phase = self.base.lfo_phase;
        self.dry_wet = self.base.dry_wet;
        let sr = f64::from(self.base.sample_rate);
        self.lfo_inc = self.lfo_rate.value() / sr;
        self.lfo_phase_cycles = self.lfo_phase.value() * (1.0 / 360.0);
        let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
        self.phase_offset_sin = s;
        self.phase_offset_cos = c;
        self.static_coeff = allpass_coeff_scaled(
            self.center_freq.value(),
            std::f64::consts::PI / sr,
            0.45 * sr,
        );
        self.clear_history();
        self.silent_frames = 0;
    }
    fn publish_meters(&mut self, meter: Option<&hex_lattice::DeviceMeter>) {
        let Some(meter) = meter else { return };
        let rate = f64::from(self.base.sample_rate);
        if self.history_clear {
            meter.observe_stereo_sweep([0.; 2], 0);
        } else if self.mode == 0 {
            let centers = self.sweep.map(|hz| hz.clamp(20., rate * 0.45) as f32);
            meter.observe_stereo_sweep(centers, (self.notches + 1) as u8);
        } else {
            meter.observe_stereo_sweep(
                self.sweep.map(|frames| {
                    (rate / frames.clamp(1., (super::DELAY_RING_LEN - 4) as f64)) as f32
                }),
                0,
            );
        }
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
        self.lfo_cycle = previous.lfo_cycle;
        self.sweep = previous.sweep;
        self.lfo_osc = previous.lfo_osc;
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        self.center_freq.inherit_value(&previous.center_freq);
        self.delay_ms.inherit_value(&previous.delay_ms);
        self.feedback.inherit_value(&previous.feedback);
        self.lfo_rate.inherit_value(&previous.lfo_rate);
        self.lfo_amount.inherit_value(&previous.lfo_amount);
        self.lfo_phase.inherit_value(&previous.lfo_phase);
        self.dry_wet.inherit_value(&previous.dry_wet);
        let sr = f64::from(self.base.sample_rate);
        self.lfo_inc = self.lfo_rate.value() / sr;
        self.lfo_phase_cycles = self.lfo_phase.value() * (1.0 / 360.0);
        let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
        self.phase_offset_sin = s;
        self.phase_offset_cos = c;
        self.static_coeff = allpass_coeff_scaled(
            self.center_freq.value(),
            std::f64::consts::PI / sr,
            0.45 * sr,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.mode = previous.mode;
            self.notches = previous.notches;
            self.lfo_shape = previous.lfo_shape;
            self.center_freq.set_target(previous.center_freq.target());
            self.delay_ms.set_target(previous.delay_ms.target());
            self.feedback.set_target(previous.feedback.target());
            self.lfo_rate.set_target(previous.lfo_rate.target());
            self.lfo_amount.set_target(previous.lfo_amount.target());
            self.lfo_phase.set_target(previous.lfo_phase.target());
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
