use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GateHistory {
    pub(super) open: bool,
    pub(super) hold_elapsed: u32,
    pub(super) gain_ramp: hex_dsp::LinearRamp,
}

/// Exact inline runtime recognized by the sealed constructor's storage ledger.
#[derive(Clone, Copy)]
pub struct GateRuntime {
    pub(super) base: PreparedGate,
    pub(super) controls: crate::parameter_binding::Controls<GateSettings, PARAM_COUNT>,
    pub(super) settings: GateSettings,
    pub(super) sample_rate: u32,
    pub(super) threshold: f64,
    pub(super) return_level: f64,
    pub(super) floor_gain: f64,
    pub(super) attack_frames: u32,
    pub(super) hold_frames: u32,
    pub(super) release_frames: u32,
    pub(super) sidechain_gain_linear: f64,
    pub(super) lookahead_frames: u32,
    pub(super) open: bool,
    pub(super) hold_elapsed: u32,
    pub(super) gain_ramp: hex_dsp::LinearRamp,
    pub(super) meter: DynamicsMeter,
    pub(super) sidechain_eq: SidechainEq,
    pub(super) lookahead_pos: usize,
    pub(super) lookahead_buf: [StereoFrame; MAX_LOOKAHEAD_FRAMES],
}

impl crate::inline_owned::InlineRuntimeState for GateRuntime {
    type BlockScratch = ();

    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            settings,
            sample_rate,
            threshold,
            return_level,
            floor_gain,
            attack_frames,
            hold_frames,
            release_frames,
            sidechain_gain_linear,
            lookahead_frames,
            open,
            hold_elapsed,
            gain_ramp,
            meter,
            sidechain_eq,
            lookahead_pos,
            lookahead_buf,
        } = source;
        let len = (self.lookahead_frames.max(*lookahead_frames) as usize).min(MAX_LOOKAHEAD_FRAMES);
        self.base = *base;
        self.controls = *controls;
        self.settings = *settings;
        self.sample_rate = *sample_rate;
        self.threshold = *threshold;
        self.return_level = *return_level;
        self.floor_gain = *floor_gain;
        self.attack_frames = *attack_frames;
        self.hold_frames = *hold_frames;
        self.release_frames = *release_frames;
        self.sidechain_gain_linear = *sidechain_gain_linear;
        self.lookahead_frames = *lookahead_frames;
        self.open = *open;
        self.hold_elapsed = *hold_elapsed;
        self.gain_ramp = *gain_ramp;
        self.meter = *meter;
        self.sidechain_eq = *sidechain_eq;
        self.lookahead_pos = *lookahead_pos;
        if len > 0 {
            self.lookahead_buf[..len].copy_from_slice(&lookahead_buf[..len]);
        }
    }

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            settings: _,
            sample_rate: _,
            threshold: _,
            return_level: _,
            floor_gain: _,
            attack_frames: _,
            hold_frames: _,
            release_frames: _,
            sidechain_gain_linear: _,
            lookahead_frames: _,
            open,
            hold_elapsed,
            gain_ramp,
            meter,
            sidechain_eq,
            lookahead_pos,
            lookahead_buf,
        } = source;
        self.open = *open;
        self.hold_elapsed = *hold_elapsed;
        self.gain_ramp = *gain_ramp;
        self.meter = *meter;
        if self.settings.sidechain_eq_mode != SidechainEqMode::Off {
            self.sidechain_eq = *sidechain_eq;
        }
        let len = (self.lookahead_frames as usize).min(MAX_LOOKAHEAD_FRAMES);
        if len > 0 {
            self.lookahead_pos = *lookahead_pos;
            self.lookahead_buf[..len].copy_from_slice(&lookahead_buf[..len]);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct GateBlockMeter {
    min_gain: f64,
    post_input_peak: f32,
}

impl GateBlockMeter {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            min_gain: f64::INFINITY,
            post_input_peak: 0.0,
        }
    }

    #[inline]
    pub(super) fn finish(self, dst: &mut DynamicsMeter, bypassed: bool) {
        if bypassed || !self.min_gain.is_finite() {
            return;
        }
        let reduction = if self.min_gain >= 1.0 {
            0.0
        } else {
            hex_dsp::LinearAmplitude::new(self.min_gain.max(1e-30))
                .ok()
                .and_then(hex_dsp::LinearAmplitude::decibels)
                .map_or(80.0, |db| (-db.value()).max(0.0) as f32)
        };
        let peak_reduction = dst.reduction_db[0].max(reduction);
        dst.reduction_db = [peak_reduction; 2];
        dst.post_input_peak = dst.post_input_peak.max(self.post_input_peak);
    }
}

impl GateRuntime {
    pub(super) fn history(&self) -> GateHistory {
        GateHistory {
            open: self.open,
            hold_elapsed: self.hold_elapsed,
            gain_ramp: self.gain_ramp,
        }
    }

    pub(super) fn set_history(&mut self, history: GateHistory) {
        self.open = history.open;
        self.hold_elapsed = history.hold_elapsed;
        self.gain_ramp = history.gain_ramp;
    }

    pub(super) fn target_gain(&self, open: bool) -> f64 {
        if open != self.settings.flip {
            1.0
        } else {
            self.floor_gain
        }
    }

    pub(super) fn reset_history(&mut self) {
        self.open = false;
        self.hold_elapsed = 0;
        self.gain_ramp.reset(self.target_gain(false));
        self.meter = DynamicsMeter::default();
        self.sidechain_eq.reset();
        self.lookahead_pos = 0;
        self.lookahead_buf[..self.lookahead_frames as usize].fill([0.0; 2]);
    }

    pub(super) fn start_ramp(&mut self, target: f64, frames: u32) {
        self.gain_ramp.retarget(target, frames);
    }

    #[inline]
    pub(super) fn process_frame_metered(
        &mut self,
        frame: &mut StereoFrame,
        key: StereoFrame,
        bypassed: bool,
        meter: &mut GateBlockMeter,
    ) {
        let left = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let right = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };
        let [raw_key_left, raw_key_right] = key.map(|sample| {
            if sample.is_finite() {
                f64::from(sample)
            } else {
                0.0
            }
        });
        let sc_mix = f64::from(self.settings.sidechain_mix);
        let [mut key_left, mut key_right] = if sc_mix == 1.0 {
            [raw_key_left, raw_key_right]
        } else if sc_mix == 0.0 {
            [left, right]
        } else {
            [
                left * (1.0 - sc_mix) + raw_key_left * sc_mix,
                right * (1.0 - sc_mix) + raw_key_right * sc_mix,
            ]
        };
        if self.sidechain_gain_linear != 1.0 {
            key_left *= self.sidechain_gain_linear;
            key_right *= self.sidechain_gain_linear;
        }
        if self.settings.sidechain_eq_mode != SidechainEqMode::Off {
            let filtered = self.sidechain_eq.process([key_left, key_right]);
            key_left = filtered[0];
            key_right = filtered[1];
        }
        let peak = key_left.abs().max(key_right.abs());
        if peak >= self.threshold {
            if !self.open {
                self.open = true;
                self.hold_elapsed = 0;
                self.start_ramp(self.target_gain(true), self.attack_frames);
            } else {
                self.hold_elapsed = 0;
            }
        } else if self.open {
            if peak <= self.return_level {
                // `hold_frames` is at least `MIN_HOLD_MS`, never zero.
                if self.hold_elapsed < self.hold_frames {
                    self.hold_elapsed += 1;
                } else {
                    self.open = false;
                    self.hold_elapsed = 0;
                    self.start_ramp(self.target_gain(false), self.release_frames);
                }
            } else {
                self.hold_elapsed = 0;
            }
        }
        let gain = self.gain_ramp.advance();
        if !bypassed {
            meter.min_gain = meter.min_gain.min(gain);
            meter.post_input_peak = meter.post_input_peak.max(peak as f32);
        }
        let (audio_left, audio_right) = if self.lookahead_frames > 0 {
            let delayed = self.lookahead_buf[self.lookahead_pos];
            self.lookahead_buf[self.lookahead_pos] = [left as f32, right as f32];
            self.lookahead_pos += 1;
            if self.lookahead_pos >= self.lookahead_frames as usize {
                self.lookahead_pos = 0;
            }
            (f64::from(delayed[0]), f64::from(delayed[1]))
        } else {
            (left, right)
        };
        if bypassed {
            if self.lookahead_frames > 0 {
                frame[0] = audio_left as f32;
                frame[1] = audio_right as f32;
            }
            return;
        }
        frame[0] = (audio_left * gain) as f32;
        frame[1] = (audio_right * gain) as f32;
    }

    pub(super) fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let mut meter = GateBlockMeter::new();
        let sc_mix = f64::from(self.settings.sidechain_mix);
        let simple_key = self.lookahead_frames == 0
            && self.settings.sidechain_eq_mode == SidechainEqMode::Off
            && self.sidechain_gain_linear == 1.0
            && (sc_mix == 1.0 || sc_mix == 0.0);
        if simple_key {
            const CHUNK: usize = 256;
            for chunk in frames.chunks_mut(CHUNK) {
                if self.try_process_settled_chunk(chunk, bypassed, &mut meter) {
                    continue;
                }
                for frame in chunk {
                    self.process_frame_metered(frame, *frame, bypassed, &mut meter);
                }
            }
        } else {
            for frame in frames {
                self.process_frame_metered(frame, *frame, bypassed, &mut meter);
            }
        }
        meter.finish(&mut self.meter, bypassed);
    }

    #[inline(always)]
    pub(super) fn try_process_settled_chunk(
        &mut self,
        chunk: &mut [StereoFrame],
        bypassed: bool,
        meter: &mut GateBlockMeter,
    ) -> bool {
        if !self.gain_ramp.is_settled() {
            return false;
        }
        let Some(max_abs) = scan_finite_and_max_abs(chunk.as_flattened()) else {
            return false;
        };
        let gain = self.gain_ramp.value();
        if self.open {
            if u64::from(self.hold_elapsed) + chunk.len() as u64 > u64::from(self.hold_frames) {
                return false;
            }
            let threshold = self.threshold;
            let return_level = self.return_level;
            let resets_hold = |frame: &StereoFrame| {
                let peak = f64::from(frame[0]).abs().max(f64::from(frame[1]).abs());
                peak >= threshold || peak > return_level
            };
            if let Some(last_reset) = chunk.iter().rposition(resets_hold) {
                self.hold_elapsed = (chunk.len() - 1 - last_reset) as u32;
            } else {
                self.hold_elapsed += chunk.len() as u32;
            }
        } else if f64::from(max_abs) >= self.threshold {
            return false;
        }
        if !bypassed {
            meter.min_gain = meter.min_gain.min(gain);
            meter.post_input_peak = meter.post_input_peak.max(max_abs);
            if gain != 1.0 {
                apply_constant_gain_f32(chunk.as_flattened_mut(), gain);
            }
        }
        true
    }
}

#[inline(always)]
pub(super) fn scan_finite_and_max_abs(samples: &[f32]) -> Option<f32> {
    const EXP_MASK: u32 = 0x7f80_0000;
    const ABS_MASK: u32 = 0x7fff_ffff;
    let mut bad = 0u32;
    let mut max0 = 0u32;
    let mut max1 = 0u32;
    let mut max2 = 0u32;
    let mut max3 = 0u32;
    let chunks = samples.chunks_exact(8);
    let remainder = chunks.remainder();
    for chunk in chunks {
        let b0 = chunk[0].to_bits();
        let b1 = chunk[1].to_bits();
        let b2 = chunk[2].to_bits();
        let b3 = chunk[3].to_bits();
        let b4 = chunk[4].to_bits();
        let b5 = chunk[5].to_bits();
        let b6 = chunk[6].to_bits();
        let b7 = chunk[7].to_bits();
        bad |= u32::from((b0 & EXP_MASK) == EXP_MASK)
            | u32::from((b1 & EXP_MASK) == EXP_MASK)
            | u32::from((b2 & EXP_MASK) == EXP_MASK)
            | u32::from((b3 & EXP_MASK) == EXP_MASK)
            | u32::from((b4 & EXP_MASK) == EXP_MASK)
            | u32::from((b5 & EXP_MASK) == EXP_MASK)
            | u32::from((b6 & EXP_MASK) == EXP_MASK)
            | u32::from((b7 & EXP_MASK) == EXP_MASK);
        max0 = max0.max((b0 & ABS_MASK).max(b4 & ABS_MASK));
        max1 = max1.max((b1 & ABS_MASK).max(b5 & ABS_MASK));
        max2 = max2.max((b2 & ABS_MASK).max(b6 & ABS_MASK));
        max3 = max3.max((b3 & ABS_MASK).max(b7 & ABS_MASK));
    }
    let mut max_bits = max0.max(max1).max(max2.max(max3));
    for &sample in remainder {
        let bits = sample.to_bits();
        bad |= u32::from((bits & EXP_MASK) == EXP_MASK);
        max_bits = max_bits.max(bits & ABS_MASK);
    }
    if bad != 0 {
        None
    } else {
        Some(f32::from_bits(max_bits))
    }
}

#[inline(always)]
pub(super) fn apply_constant_gain_f32(samples: &mut [f32], gain: f64) {
    for sample in samples {
        *sample = (f64::from(*sample) * gain) as f32;
    }
}

impl NativeProcessorRuntime for GateRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.base.supports(id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn supports_detached_source_rejoin(&self) -> bool {
        true
    }
    fn process_block_with_auxiliary(
        &mut self,
        block: StereoAuxiliaryBlock<'_>,
        _clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        bypassed: bool,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        let (main, key) = block.into_parts();
        if main.is_empty() {
            return Ok(());
        }
        let mut resolved = automation
            .map(|values| self.controls.resolve_block(&BINDINGS, values, main.len()))
            .transpose()?;
        let modulates_threshold =
            automation.is_some_and(|v| v.has_sample_rate_modulation(parameter::THRESHOLD));
        let modulates_return =
            automation.is_some_and(|v| v.has_sample_rate_modulation(parameter::RETURN));
        let mut meter = GateBlockMeter::new();
        if let (Some(values), Some(resolved)) = (automation, resolved.as_mut()) {
            if resolved.is_constant_block() {
                self.apply_values(values, resolved, 0, modulates_threshold, modulates_return)?;
                for (frame, key) in main.iter_mut().zip(key) {
                    let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame, key, bypassed, &mut meter);
                }
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
                && main.len() <= 256
            {
                let mut lane_values = [None; 256];
                values.fill_values(varying_id, &mut lane_values[..main.len()])?;
                let first = lane_values[0];
                if lane_values[1..main.len()].iter().all(|&v| v == first) {
                    self.apply_single_varying_first(
                        resolved,
                        varying_slot,
                        first,
                        modulates_threshold,
                        modulates_return,
                    )?;
                    for (frame, key) in main.iter_mut().zip(key) {
                        let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                        self.process_frame_metered(frame, key, bypassed, &mut meter);
                    }
                    meter.finish(&mut self.meter, bypassed);
                    return Ok(());
                }
                self.apply_single_varying_first(
                    resolved,
                    varying_slot,
                    first,
                    modulates_threshold,
                    modulates_return,
                )?;
                let mut iter = main.iter_mut().zip(key);
                if let Some((frame0, key0)) = iter.next() {
                    let key0 = key0.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame0, key0, bypassed, &mut meter);
                }
                for (offset, (frame, key)) in iter.enumerate() {
                    self.apply_single_varying_next(
                        resolved,
                        varying_slot,
                        lane_values[offset + 1],
                        modulates_threshold,
                        modulates_return,
                    )?;
                    let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame, key, bypassed, &mut meter);
                }
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            for (offset, (frame, key)) in main.iter_mut().zip(key).enumerate() {
                self.apply_values(
                    values,
                    resolved,
                    offset,
                    modulates_threshold,
                    modulates_return,
                )?;
                let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                self.process_frame_metered(frame, key, bypassed, &mut meter);
            }
            meter.finish(&mut self.meter, bypassed);
            return Ok(());
        }
        for (frame, key) in main.iter_mut().zip(key) {
            let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
            self.process_frame_metered(frame, key, bypassed, &mut meter);
        }
        meter.finish(&mut self.meter, bypassed);
        Ok(())
    }

    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.settings = self.base.settings;
        self.threshold = self.base.threshold;
        self.return_level = self.base.return_level;
        self.floor_gain = self.base.floor_gain;
        self.attack_frames = self.base.attack_frames;
        self.hold_frames = self.base.hold_frames;
        self.release_frames = self.base.release_frames;
        self.sidechain_gain_linear = self.base.sidechain_gain_linear;
        self.sidechain_eq = SidechainEq::new(
            self.settings.sidechain_eq_mode,
            self.settings.sidechain_eq_freq_hz,
            self.settings.sidechain_eq_q,
            self.sample_rate,
        );
        self.reset_history();
    }
    fn is_quiescent(&self) -> bool {
        self.lookahead_frames == 0
            || self.lookahead_buf[..self.lookahead_frames as usize]
                .iter()
                .all(|frame| frame[0] == 0.0 && frame[1] == 0.0)
    }
    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        Some(std::mem::take(&mut self.meter))
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.sample_rate == previous.sample_rate
                    && self.lookahead_frames == previous.lookahead_frames
            })
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous.as_any().downcast_ref::<Self>().filter(|previous| {
            self.sample_rate == previous.sample_rate
                && self.lookahead_frames == previous.lookahead_frames
        }) else {
            return;
        };
        self.set_history(previous.history());
        self.meter = DynamicsMeter::default();
        if self.base.admitted.iter().any(|&v| v) && previous.base.admitted.iter().any(|&v| v) {
            self.controls.inherit(&previous.controls);
            self.settings = previous.settings;
            self.threshold = previous.threshold;
            self.return_level = previous.return_level;
            self.floor_gain = previous.floor_gain;
            self.attack_frames = previous.attack_frames;
            self.hold_frames = previous.hold_frames;
            self.release_frames = previous.release_frames;
            self.sidechain_gain_linear = previous.sidechain_gain_linear;
            self.sidechain_eq = previous.sidechain_eq;
        } else {
            let mut eq = previous.sidechain_eq;
            eq.update(
                self.settings.sidechain_eq_mode,
                self.settings.sidechain_eq_freq_hz,
                self.settings.sidechain_eq_q,
                self.sample_rate,
            );
            self.sidechain_eq = eq;
            self.retarget_envelope(previous.settings);
        }
        if self.lookahead_frames > 0 {
            let len = self.lookahead_frames as usize;
            self.lookahead_buf[..len].copy_from_slice(&previous.lookahead_buf[..len]);
            self.lookahead_pos = previous.lookahead_pos % len;
        }
    }

    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.sample_rate == previous.sample_rate
                    && self.lookahead_frames == previous.lookahead_frames
            })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
