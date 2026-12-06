//! Output framing, block processing, scatter helpers, and `OwnedProcessorRuntime` impl for `ReverbRuntime`.

use super::*;

impl ReverbRuntime {
    pub(in super::super) fn frame(&mut self, frame: &mut StereoFrame, dry_wet: Option<f32>) {
        self.frame_outputs(
            frame,
            AutomatedValues {
                dry_wet,
                ..AutomatedValues::default()
            },
        );
    }
    pub(in super::super) fn frame_outputs(
        &mut self,
        frame: &mut StereoFrame,
        output: AutomatedValues,
    ) {
        if self.speculative.tank_ramp_remaining != 0 {
            self.block_touched_controls = true;
            for ramp in &mut self.speculative.parameters {
                ramp.advance();
            }
            for ramp in &mut self.speculative.coefficients {
                ramp.advance();
            }
            self.speculative.tank_ramp_remaining -= 1;
        }
        let input = frame.map(|v| {
            if v.is_finite() {
                v.clamp(-16.0, 16.0)
            } else {
                0.0
            }
        });
        let freeze = output
            .freeze
            .unwrap_or_else(|| self.speculative.v(p::FREEZE));
        let cut = output.cut.unwrap_or_else(|| self.speculative.v(p::CUT));
        if input != [0.0; 2] && freeze * cut < 1.0 {
            self.speculative.active = true;
            self.speculative.silent_frames = 0;
        } else if self.speculative.active && freeze == 0.0 {
            self.speculative.silent_frames += 1;
            if self.speculative.silent_frames >= self.speculative.silence_limit {
                self.clear_speculative();
            }
        }
        if self.speculative.active {
            for (sum, v) in self.speculative.sum.iter_mut().zip(input) {
                *sum += v;
            }
            self.speculative.phase += 1;
            if self.speculative.phase == self.factor {
                self.speculative.phase = 0;
                let averaged = self.speculative.sum.map(|v| v / self.factor as f32);
                if self.inputs[0].filled {
                    self.tank::<true>(averaged, output);
                } else {
                    self.tank::<false>(averaged, output);
                }
                self.speculative.sum = [0.0; 2];
            }
        }
        let fraction = (self.speculative.phase + 1) as f32 / self.factor as f32;
        let wet = output
            .dry_wet
            .unwrap_or_else(|| self.speculative.v(p::DRY_WET))
            * 0.01;
        for c in 0..2 {
            let room = self.speculative.previous[c]
                + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
            frame[c] = ((1.0 - wet) * input[c] + wet * room).clamp(-16.0, 16.0);
        }
    }

    pub(in super::super) fn process(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.tail_controls_frozen && self.speculative.automation_dirty {
            // This active render has no provider automation view. Discard
            // inherited delivery state without resetting the room; a later
            // tail must freeze canonical controls, and resumed identical
            // authored values must be sampled into a fresh cache.
            self.block_touched_controls = true;
            let canonical_mode = self.settings.get(p::SMOOTH) as u32;
            if self
                .speculative
                .automated_values
                .smooth
                .is_some_and(|mode| mode != canonical_mode)
            {
                self.speculative
                    .retime_canonical_ramps(self.rate, canonical_mode);
            }
            self.speculative.automation_controls.reset();
            self.speculative.automated_values = AutomatedValues::default();
            self.speculative.automation_dirty = false;
            self.speculative.silence_limit =
                silence_deadline_frames(self.rate, self.settings.get(p::DECAY));
        }
        if !self.tail_controls_frozen && self.speculative.tank_ramp_remaining == 0 {
            if !self.speculative.active
                && self.speculative.previous == [0.0; 2]
                && self.speculative.next == [0.0; 2]
                && frames
                    .iter()
                    .all(|frame| (frame[0].to_bits() | frame[1].to_bits()) == 0)
            {
                return;
            }
            let freeze = self.speculative.v(p::FREEZE);
            let cut = self.speculative.v(p::CUT);
            let wet = self.speculative.v(p::DRY_WET) * 0.01;
            let dry_gain = 1.0 - wet;
            let can_excite = freeze * cut < 1.0;
            let can_retire = freeze == 0.0;
            if self.factor == 1 {
                if !bypassed
                    && self.speculative.active
                    && self.inputs[0].filled
                    && can_excite
                    && frames
                        .iter()
                        .all(|f| f[0].is_finite() && f[1].is_finite() && *f != [0.0; 2])
                {
                    self.process_settled_mature_block(frames, dry_gain, wet);
                    return;
                }
                for frame in frames {
                    let dry = *frame;
                    let input = frame.map(|v| {
                        if v.is_finite() {
                            v.clamp(-16.0, 16.0)
                        } else {
                            0.0
                        }
                    });
                    if input != [0.0; 2] && can_excite {
                        self.speculative.active = true;
                        self.speculative.silent_frames = 0;
                    } else if self.speculative.active && can_retire {
                        self.speculative.silent_frames += 1;
                        if self.speculative.silent_frames >= self.speculative.silence_limit {
                            self.clear_speculative();
                        }
                    }
                    if self.speculative.active {
                        if self.inputs[0].filled {
                            self.tank_settled::<true, false>(input);
                        } else {
                            self.tank_settled::<false, false>(input);
                        }
                    }
                    if bypassed {
                        *frame = dry;
                    } else {
                        for c in 0..2 {
                            let room = self.speculative.previous[c]
                                + (self.speculative.next[c] - self.speculative.previous[c]);
                            frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                        }
                    }
                }
                return;
            }
            let factor_f32 = self.factor as f32;
            let inv_factor = if self.factor.is_power_of_two() {
                Some(1.0 / factor_f32)
            } else {
                None
            };
            if !bypassed
                && self.speculative.active
                && self.inputs[0].filled
                && can_excite
                && frames
                    .iter()
                    .all(|f| f[0].is_finite() && f[1].is_finite() && *f != [0.0; 2])
            {
                self.speculative.silent_frames = 0;
                let mut ticks = 0usize;
                for frame in frames.iter_mut() {
                    let input = [frame[0].clamp(-16.0, 16.0), frame[1].clamp(-16.0, 16.0)];
                    self.speculative.sum[0] += input[0];
                    self.speculative.sum[1] += input[1];
                    self.speculative.phase += 1;
                    if self.speculative.phase == self.factor {
                        self.speculative.phase = 0;
                        let averaged = match inv_factor {
                            Some(inv) => self.speculative.sum.map(|v| v * inv),
                            None => self.speculative.sum.map(|v| v / factor_f32),
                        };
                        self.tank_settled::<true, true>(averaged);
                        self.speculative.sum = [0.0; 2];
                        ticks += 1;
                    }
                    let fraction = match inv_factor {
                        Some(inv) => (self.speculative.phase + 1) as f32 * inv,
                        None => (self.speculative.phase + 1) as f32 / factor_f32,
                    };
                    for c in 0..2 {
                        let room = self.speculative.previous[c]
                            + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
                        frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                    }
                }
                if ticks > 0 {
                    for ring in self.rings_mut() {
                        ring.record_uncleared_writes(ticks);
                    }
                }
                return;
            }
            for frame in frames {
                let dry = *frame;
                let input = frame.map(|v| {
                    if v.is_finite() {
                        v.clamp(-16.0, 16.0)
                    } else {
                        0.0
                    }
                });
                if input != [0.0; 2] && can_excite {
                    self.speculative.active = true;
                    self.speculative.silent_frames = 0;
                } else if self.speculative.active && can_retire {
                    self.speculative.silent_frames += 1;
                    if self.speculative.silent_frames >= self.speculative.silence_limit {
                        self.clear_speculative();
                    }
                }
                if self.speculative.active {
                    for (sum, v) in self.speculative.sum.iter_mut().zip(input) {
                        *sum += v;
                    }
                    self.speculative.phase += 1;
                    if self.speculative.phase == self.factor {
                        self.speculative.phase = 0;
                        let averaged = match inv_factor {
                            Some(inv) => self.speculative.sum.map(|v| v * inv),
                            None => self.speculative.sum.map(|v| v / factor_f32),
                        };
                        if self.inputs[0].filled {
                            self.tank_settled::<true, false>(averaged);
                        } else {
                            self.tank_settled::<false, false>(averaged);
                        }
                        self.speculative.sum = [0.0; 2];
                    }
                }
                if bypassed {
                    *frame = dry;
                } else {
                    let fraction = match inv_factor {
                        Some(inv) => (self.speculative.phase + 1) as f32 * inv,
                        None => (self.speculative.phase + 1) as f32 / factor_f32,
                    };
                    for c in 0..2 {
                        let room = self.speculative.previous[c]
                            + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
                        frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                    }
                }
            }
            return;
        }
        for frame in frames {
            let dry = *frame;
            if self.tail_controls_frozen {
                self.frame_outputs(frame, self.speculative.automated_values);
            } else {
                self.frame(frame, None);
            }
            if bypassed {
                *frame = dry;
            }
        }
    }
}
pub(in super::super) fn shaping_gains(low: f32, mid: f32, high: f32) -> FeedbackGains {
    let mid = mid.clamp(1e-8, 1.0);
    let envelope = mid.sqrt();
    let low = low.clamp(0.0, envelope);
    let high = high.clamp(0.0, envelope);
    let high_ratio = high / mid;
    let product = low.max(mid) * high_ratio.max(1.0);
    let normalizer = (mid.max(low).max(high) / product).min(1.0);
    (mid, low, high_ratio, normalizer)
}
pub(in super::super) fn scatter_rotations(amount: f32, stages: f32) -> Rotations {
    std::array::from_fn(|stage| {
        let weight = (stages - stage as f32).clamp(0.0, 1.0);
        (weight != 0.0).then(|| (amount * weight * std::f32::consts::FRAC_PI_4).sin_cos())
    })
}
#[inline(always)]
pub(in super::super) fn scatter(mut x: [f32; 8], rotations: Rotations) -> [f32; 8] {
    if let Some((sin, cos)) = rotations[0] {
        for base in [0, 2, 4, 6] {
            let a = x[base];
            let b = x[base + 1];
            x[base] = a * cos + b * sin;
            x[base + 1] = b * cos - a * sin;
        }
    }
    if let Some((sin, cos)) = rotations[1] {
        for (i, j) in [(0, 2), (1, 3), (4, 6), (5, 7)] {
            let a = x[i];
            let b = x[j];
            x[i] = a * cos + b * sin;
            x[j] = b * cos - a * sin;
        }
    }
    if let Some((sin, cos)) = rotations[2] {
        for i in 0..4 {
            let a = x[i];
            let b = x[i + 4];
            x[i] = a * cos + b * sin;
            x[i + 4] = b * cos - a * sin;
        }
    }
    x
}
impl OwnedProcessorRuntime for ReverbRuntime {
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        self.control_storage_bytes()
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        if self.primary.tank_ramp_remaining != 0 || self.primary.automation_dirty {
            self.speculative = self.primary;
            self.block_touched_controls = true;
        } else {
            self.speculative.copy_scalars_from(&self.primary);
            self.block_touched_controls = false;
        }
        for ring in self.rings_mut() {
            ring.begin_block();
        }
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.process(frames, false);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        for ring in self.rings_mut() {
            ring.commit();
        }
        if self.block_touched_controls {
            self.primary = self.speculative;
            self.block_touched_controls = false;
        } else {
            self.primary.copy_scalars_from(&self.speculative);
        }
        self.open = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        for ring in self.rings_mut() {
            ring.rollback();
        }
        if self.block_touched_controls {
            self.speculative = self.primary;
            self.block_touched_controls = false;
        } else {
            self.speculative.copy_scalars_from(&self.primary);
        }
        self.open = false;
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
                for ring in self.rings_mut() {
                    ring.commit();
                }
                self.primary = self.speculative;
                self.block_touched_controls = false;
                self.open = false;
            }
        }
        true
    }
    fn begin_output_tail(&mut self) {
        self.tail_controls_frozen = true;
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        automation::supports(parameter)
            && (parameter != p::DECAY || self.primary.automation_controls.admitted(0))
            && (parameter != p::FREEZE
                || self
                    .primary
                    .automation_controls
                    .admitted(automation::FREEZE_INDEX))
            && (parameter != p::SMOOTH
                || self
                    .primary
                    .automation_controls
                    .admitted(automation::SMOOTH_INDEX))
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automation(frames, automation, false)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automation(frames, automation, true)
    }
    fn reset(&mut self) {
        if self.open && !self.direct_commit {
            self.rollback_block();
        }
        self.tail_controls_frozen = false;
        for ring in self.rings_mut() {
            ring.reset();
        }
        self.primary.reset(self.rate, self.settings);
        self.speculative = self.primary;
        self.block_touched_controls = false;
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            !self.speculative.active
        } else {
            !self.primary.active
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        if self.open {
            !self.speculative.active
        } else {
            !self.primary.active
        }
    }
    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| !self.open && !p.open && p.rate == self.rate)
    }
    fn can_retarget_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(previous)
    }
    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(previous) {
            return;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        for (to, from) in self
            .inputs
            .iter_mut()
            .chain(self.lines.iter_mut())
            .chain(self.allpasses.iter_mut().flatten())
            .zip(
                old.inputs
                    .iter()
                    .chain(old.lines.iter())
                    .chain(old.allpasses.iter().flatten()),
            )
        {
            to.copy_committed_from(from);
        }
        self.inherit_scalars(&old.primary, old.settings);
    }
    fn transfer_history_from(&mut self, previous: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(previous) {
            return;
        }
        let Some(old) = previous.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) else {
            return;
        };
        for (to, from) in self
            .inputs
            .iter_mut()
            .chain(self.lines.iter_mut())
            .chain(self.allpasses.iter_mut().flatten())
            .zip(
                old.inputs
                    .iter_mut()
                    .chain(old.lines.iter_mut())
                    .chain(old.allpasses.iter_mut().flatten()),
            )
        {
            to.swap_committed_from(from);
        }
        let old_primary = old.primary;
        let old_settings = old.settings;
        self.inherit_scalars(&old_primary, old_settings);
        old.reset();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
