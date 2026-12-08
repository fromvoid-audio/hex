//! Channel delay/noise state and `ErosionRuntime` processor implementation.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChannelState {
    ring: [f32; DELAY_RING_LEN],
    write_pos: usize,
    noise_bp: [f64; 2],
    rng: u32,
    seed: u32,
}

impl ChannelState {
    pub(super) const fn new(seed: u32) -> Self {
        Self {
            ring: [0.0; DELAY_RING_LEN],
            write_pos: 0,
            noise_bp: [0.0; 2],
            rng: seed,
            seed,
        }
    }

    fn is_clear(&self) -> bool {
        self.write_pos == 0
            && self.noise_bp == [0.0; 2]
            && self.rng == self.seed
            && self.ring.iter().all(|&s| s == 0.0)
    }

    fn next_white(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    fn next_bandpassed_noise(&mut self, bp: &BiquadCoefficients) -> f64 {
        let w = self.next_white();
        bp.process_tdf2_paired_flush(w, &mut self.noise_bp)
            .clamp(-1.0, 1.0)
    }

    fn push_and_read_delayed(&mut self, input: f32, delay_frames: f64) -> f32 {
        self.ring[self.write_pos] = input;
        let out = if !delay_frames.is_finite() || delay_frames <= 1.0e-6 {
            input
        } else {
            let clamped = delay_frames.clamp(0.0, (DELAY_RING_LEN - 4) as f64);
            let int_delay = clamped as usize;
            let frac = clamped - int_delay as f64;
            let idx0 = self.write_pos.wrapping_sub(int_delay) & DELAY_RING_MASK;
            let idx1 = idx0.wrapping_sub(1) & DELAY_RING_MASK;
            let y0 = f64::from(self.ring[idx0]);
            let y1 = f64::from(self.ring[idx1]);
            if int_delay == 0 {
                // `idx_m1 = (write_pos + 1) & mask` would read the oldest stale sample
                // `x[n - (DELAY_RING_LEN - 1)]`; linearly interpolate valid `x[n]` and `x[n-1]`.
                flush_quiet(y0 + (y1 - y0) * frac) as f32
            } else {
                let idx_m1 = idx0.wrapping_add(1) & DELAY_RING_MASK;
                let idx2 = idx1.wrapping_sub(1) & DELAY_RING_MASK;
                let ym1 = f64::from(self.ring[idx_m1]);
                let y2 = f64::from(self.ring[idx2]);
                // 4-point Catmull-Rom / cubic Hermite interpolation.
                let c0 = y0;
                let c1 = 0.5 * (y1 - ym1);
                let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
                let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
                flush_quiet(((c3 * frac + c2) * frac + c1) * frac + c0) as f32
            }
        };
        self.write_pos = (self.write_pos + 1) & DELAY_RING_MASK;
        out
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ErosionRuntime {
    pub(super) base: PreparedErosion,
    pub(super) controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    pub(super) mode: u32,
    pub(super) frequency: OnePoleSmoother,
    pub(super) width: OnePoleSmoother,
    pub(super) amount: OnePoleSmoother,
    pub(super) bandpass: BiquadCoefficients,
    pub(super) phase_inc: f64,
    pub(super) sine_phase: f64,
    pub(super) channels: [ChannelState; 2],
    pub(super) silent_frames: u32,
    pub(super) history_clear: bool,
}

impl ErosionRuntime {
    fn clear_history(&mut self) {
        self.sine_phase = 0.0;
        self.channels = [
            ChannelState::new(NOISE_SEEDS[0]),
            ChannelState::new(NOISE_SEEDS[1]),
        ];
        self.history_clear = true;
    }

    fn apply_targets(&mut self, settings: Settings) {
        self.mode = settings.mode;
        self.frequency.set_target(f64::from(settings.frequency_hz));
        self.width.set_target(f64::from(settings.width));
        self.amount.set_target(f64::from(settings.amount));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.mode = settings.mode,
            1 => self.frequency.set_target(f64::from(settings.frequency_hz)),
            2 => self.width.set_target(f64::from(settings.width)),
            _ => self.amount.set_target(f64::from(settings.amount)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.frequency.is_settled() && self.width.is_settled() && self.amount.is_settled()
    }

    #[inline(always)]
    fn advance_sine_phase(&mut self, phase_inc: f64) -> f64 {
        let phase = self.sine_phase;
        let mut next = phase + phase_inc;
        if next >= 1.0 {
            next -= 1.0;
            if next >= 1.0 {
                next -= next.floor();
            }
        }
        self.sine_phase = next;
        phase
    }

    #[inline(always)]
    fn process_frame_params<const MODE: u8, const BYPASSED: bool>(
        &mut self,
        frame: &mut StereoFrame,
        phase_inc: f64,
        swing: f64,
        bp: &BiquadCoefficients,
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

        // Advance audio-rate sine carrier continuously to keep phase deterministic,
        // but only evaluate `sin()` when sine mode is active.
        let phase = self.advance_sine_phase(phase_inc);

        let mod_pair = match MODE {
            0 => {
                let m = self.channels[0].next_bandpassed_noise(bp);
                [m, m]
            }
            1 => [
                self.channels[0].next_bandpassed_noise(bp),
                self.channels[1].next_bandpassed_noise(bp),
            ],
            _ => {
                let sine_mod = (std::f64::consts::TAU * phase).sin();
                [sine_mod, sine_mod]
            }
        };

        let delay0 = swing * (0.5 + 0.5 * mod_pair[0]);
        let delay1 = swing * (0.5 + 0.5 * mod_pair[1]);
        let out0 = self.channels[0].push_and_read_delayed(sample[0], delay0);
        let out1 = self.channels[1].push_and_read_delayed(sample[1], delay1);
        if !BYPASSED {
            *frame = [out0, out1];
        }
    }

    #[inline]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let freq_moving = !self.frequency.is_settled();
        let width_moving = !self.width.is_settled();
        let freq_hz = self.frequency.advance();
        let width = self.width.advance();
        if freq_moving {
            self.phase_inc = freq_hz / f64::from(self.base.sample_rate);
        }
        if freq_moving || width_moving {
            self.bandpass = noise_bandpass(freq_hz, width, self.base.sample_rate);
        }
        let amount = self.amount.advance();
        let phase_inc = self.phase_inc;
        let swing = amount * self.base.max_delay_frames;
        let bp = self.bandpass;
        match (self.mode, bypassed) {
            (0, false) => self.process_frame_params::<0, false>(frame, phase_inc, swing, &bp),
            (1, false) => self.process_frame_params::<1, false>(frame, phase_inc, swing, &bp),
            (_, false) => self.process_frame_params::<2, false>(frame, phase_inc, swing, &bp),
            (0, true) => self.process_frame_params::<0, true>(frame, phase_inc, swing, &bp),
            (1, true) => self.process_frame_params::<1, true>(frame, phase_inc, swing, &bp),
            (_, true) => self.process_frame_params::<2, true>(frame, phase_inc, swing, &bp),
        }
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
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
        let phase_inc = self.phase_inc;
        let swing = self.amount.value() * self.base.max_delay_frames;
        let bp = self.bandpass;
        match (self.mode, bypassed) {
            (0, false) => {
                for frame in frames {
                    self.process_frame_params::<0, false>(frame, phase_inc, swing, &bp);
                }
            }
            (1, false) => {
                for frame in frames {
                    self.process_frame_params::<1, false>(frame, phase_inc, swing, &bp);
                }
            }
            (_, false) => {
                for frame in frames {
                    self.process_frame_params::<2, false>(frame, phase_inc, swing, &bp);
                }
            }
            (0, true) => {
                for frame in frames {
                    self.process_frame_params::<0, true>(frame, phase_inc, swing, &bp);
                }
            }
            (1, true) => {
                for frame in frames {
                    self.process_frame_params::<1, true>(frame, phase_inc, swing, &bp);
                }
            }
            (_, true) => {
                for frame in frames {
                    self.process_frame_params::<2, true>(frame, phase_inc, swing, &bp);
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
            self.process_frame(&mut frames[0], bypassed);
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
                self.process_frame(frame, bypassed);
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
            self.process_frame(frame, bypassed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ErosionRuntime {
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
        self.frequency = self.base.frequency;
        self.width = self.base.width;
        self.amount = self.base.amount;
        self.bandpass = self.base.bandpass;
        self.phase_inc = self.frequency.value() / f64::from(self.base.sample_rate);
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
        self.sine_phase = previous.sine_phase;
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        self.frequency.inherit_value(&previous.frequency);
        self.width.inherit_value(&previous.width);
        self.amount.inherit_value(&previous.amount);
        self.bandpass = noise_bandpass(
            self.frequency.value(),
            self.width.value(),
            self.base.sample_rate,
        );
        self.phase_inc = self.frequency.value() / f64::from(self.base.sample_rate);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.mode = previous.mode;
            self.frequency.set_target(previous.frequency.target());
            self.width.set_target(previous.width.target());
            self.amount.set_target(previous.amount.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod interpolation_tests {
    use super::*;

    #[test]
    fn short_fractional_delay_does_not_read_stale_ring_slot() {
        let mut ch = ChannelState::new(NOISE_SEEDS[0]);
        // Write a loud sentinel at slot 0, then fill the rest of the ring with zeros
        // so that at `write_pos == DELAY_RING_LEN - 1`, `(write_pos + 1) & mask == 0`
        // still holds the 1023-sample-old sentinel `1.0`.
        let _ = ch.push_and_read_delayed(1.0, 0.0);
        for _ in 1..(DELAY_RING_LEN - 1) {
            let _ = ch.push_and_read_delayed(0.0, 0.0);
        }
        let out = ch.push_and_read_delayed(0.0, 0.5);
        assert_eq!(
            out, 0.0,
            "delay_frames in (0, 1) must not pull stale ring[(write_pos + 1) & mask]"
        );

        // And non-zero adjacent samples linearly interpolate accurately.
        let mut ch2 = ChannelState::new(NOISE_SEEDS[0]);
        let _ = ch2.push_and_read_delayed(1.0, 0.0);
        let _ = ch2.push_and_read_delayed(0.0, 0.0);
        let interp = ch2.push_and_read_delayed(0.2, 0.25);
        // x[n] = 0.2, x[n-1] = 0.0 => 0.2 + (0.0 - 0.2) * 0.25 = 0.15
        assert!((interp - 0.15).abs() < 1e-6, "got {interp}");
    }
}
