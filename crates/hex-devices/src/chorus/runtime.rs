use super::*;

/// Bounded transactional stereo Chorus runtime owning fixed preallocated rings.
pub struct ChorusRuntime {
    pub(super) settings: ChorusSettings,
    pub(super) rate: u32,
    pub(super) tail_limit: u32,
    pub(super) ring: crate::transactional_ring::TransactionalRing<StereoFrame>,
    pub(super) primary: ChorusScalar,
    pub(super) speculative: ChorusScalar,
    pub(super) open: bool,
    pub(super) pristine: bool,
    pub(super) direct_commit: bool,
}

#[inline]
pub(super) fn catmull_rom(y0: f64, y1: f64, y2: f64, y3: f64, t: f64) -> f64 {
    let a = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let b = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c = -0.5 * y0 + 0.5 * y2;
    ((a * t + b) * t + c) * t + y1
}

#[inline(always)]
pub(super) fn read_ring_cubic(
    ring: &[StereoFrame],
    write_pos: usize,
    valid: usize,
    delay_frames: f64,
    channel: usize,
) -> f64 {
    let len = ring.len();
    let max_d = (len.saturating_sub(4)) as f64;
    let d = delay_frames.clamp(1.0, max_d);
    let base = d as usize;
    let frac = d - base as f64;
    if base >= 2 && base + 2 <= valid {
        let lag0 = base - 1;
        let i0 = if write_pos >= lag0 {
            write_pos - lag0
        } else {
            write_pos + len - lag0
        };
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return catmull_rom(
                f64::from(slice[3][channel]),
                f64::from(slice[2][channel]),
                f64::from(slice[1][channel]),
                f64::from(slice[0][channel]),
                frac,
            );
        }
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        return catmull_rom(
            f64::from(ring[i0][channel]),
            f64::from(ring[i1][channel]),
            f64::from(ring[i2][channel]),
            f64::from(ring[i3][channel]),
            frac,
        );
    }
    let sample_at = |lag: usize| -> f64 {
        if lag == 0 || lag > valid {
            return 0.0;
        }
        let idx = if write_pos >= lag {
            write_pos - lag
        } else {
            write_pos + len - lag
        };
        f64::from(ring[idx][channel])
    };
    let y0 = sample_at(base.saturating_sub(1));
    let y1 = sample_at(base);
    let y2 = sample_at(base + 1);
    let y3 = sample_at(base + 2);
    catmull_rom(y0, y1, y2, y3, frac)
}

#[derive(Clone, Copy)]
pub(super) struct FrameParams {
    pub(super) step_sin: f64,
    pub(super) step_cos: f64,
    pub(super) delay_ms: f64,
    pub(super) mod_depth_ms: f64,
    pub(super) feedback: f64,
    pub(super) width_sin: f64,
    pub(super) width_cos: f64,
    pub(super) hpf_active: bool,
    pub(super) hpf_pole: f64,
    pub(super) lpf_pole: f64,
    pub(super) dry_wet: f64,
}

impl ChorusRuntime {
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((std::mem::size_of::<Self>(), self.ring.storage_bytes()?))
    }

    pub(super) fn ramp_frames(&self) -> u32 {
        hex_dsp::ramp_frames_for_ms(self.rate, RAMP_MS).unwrap_or(1)
    }

    #[inline(always)]
    pub(super) fn process_frame_with_params(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        params: FrameParams,
        samples_per_ms: f64,
        max_delay_frames: f64,
    ) {
        let s = &mut self.speculative;
        let (sin_l, cos_l) = s.osc.advance_by_step(params.step_sin, params.step_cos);

        let non_finite = !frame[0].is_finite() || !frame[1].is_finite();
        let in_l = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let in_r = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };

        let silent = in_l == 0.0 && in_r == 0.0;
        if silent && s.is_quiescent() {
            if !bypassed && non_finite {
                *frame = [0.0, 0.0];
            }
            return;
        }
        if silent {
            s.silent_frames = s.silent_frames.saturating_add(1).min(self.tail_limit);
        } else {
            s.silent_frames = 0;
        }

        let len = self.ring.len();
        let (sin_r, cos_r) = if params.width_sin == 0.0 && params.width_cos == 1.0 {
            (sin_l, cos_l)
        } else if params.width_sin == 1.0 && params.width_cos == 0.0 {
            (cos_l, -sin_l)
        } else {
            (
                sin_l * params.width_cos + cos_l * params.width_sin,
                cos_l * params.width_cos - sin_l * params.width_sin,
            )
        };
        let trig = [(sin_l, cos_l), (sin_r, cos_r)];

        let mut wet_out = [0.0_f64; 2];
        let mut to_write = [0.0_f32; 2];
        let inputs = [in_l, in_r];
        let write_pos = s.next;
        let valid = s.valid;
        for ch in 0..2 {
            let (sin_v, cos_v) = trig[ch];
            let d1_ms = (params.delay_ms + params.mod_depth_ms * sin_v).max(0.5);
            let d2_ms = (params.delay_ms + params.mod_depth_ms * cos_v).max(0.5);
            let d1 = (d1_ms * samples_per_ms).clamp(1.0, max_delay_frames);
            let d2 = (d2_ms * samples_per_ms).clamp(1.0, max_delay_frames);
            let v1 = read_ring_cubic(self.ring.scratch(), write_pos, valid, d1, ch);
            let v2 = read_ring_cubic(self.ring.scratch(), write_pos, valid, d2, ch);
            let raw = 0.5 * (v1 + v2);

            // 1-pole high-pass on wet path (state stores low-pass component).
            let lp_hpf = hex_dsp::flush_quiet(raw + params.hpf_pole * (s.hpf_state[ch] - raw));
            s.hpf_state[ch] = lp_hpf;
            let hp = if params.hpf_active { raw - lp_hpf } else { raw };

            // 1-pole analog warmth low-pass.
            let toned = if params.lpf_pole == 0.0 {
                s.warmth_state[ch] = hex_dsp::flush_quiet(hp);
                hp
            } else {
                let w = hex_dsp::flush_quiet(hp + params.lpf_pole * (s.warmth_state[ch] - hp));
                s.warmth_state[ch] = w;
                w
            };

            wet_out[ch] = toned;
            let fb_in = hex_dsp::flush_quiet(inputs[ch] + params.feedback * toned);
            to_write[ch] = crate::transactional_ring::clamp_f32_ring_sample(fb_in);
        }

        self.ring.scratch_mut()[write_pos] = to_write;
        let next = write_pos + 1;
        s.next = if next == len { 0 } else { next };
        if s.valid < len {
            s.valid += 1;
        }
        self.ring.mark_written_one();

        if silent && s.silent_frames >= self.tail_limit {
            s.valid = 0;
            s.hpf_state = [0.0; 2];
            s.warmth_state = [0.0; 2];
            s.stale_slots = true;
        }

        if bypassed {
            return;
        }
        if params.dry_wet == 0.0 {
            if non_finite {
                frame[0] = in_l as f32;
                frame[1] = in_r as f32;
            }
            return;
        }
        if params.dry_wet == 1.0 {
            frame[0] = wet_out[0] as f32;
            frame[1] = wet_out[1] as f32;
        } else {
            let dry = 1.0 - params.dry_wet;
            frame[0] = (in_l * dry + wet_out[0] * params.dry_wet) as f32;
            frame[1] = (in_r * dry + wet_out[1] * params.dry_wet) as f32;
        }
    }

    #[inline(always)]
    pub(super) fn next_frame_params(&mut self, sr: f64) -> FrameParams {
        let s = &mut self.speculative;
        let rate_hz = s.ramps[0].advance();
        let amount = s.ramps[1].advance();
        let delay_ms = s.ramps[2].advance();
        let feedback = s.ramps[3].advance().clamp(-0.75, 0.75);
        let stereo_width = s.ramps[4].advance();
        let hpf_hz = s.ramps[5].advance();
        let warmth = s.ramps[6].advance();
        let dry_wet = s.ramps[7].advance();
        let hpf_pole = s.hpf_pole_for(hpf_hz, sr);
        let lpf_pole = s.lpf_pole_for(warmth, sr);
        let (width_sin, width_cos) = s.width_rotation_for(stereo_width);
        let (step_sin, step_cos) = s.osc.step_for(rate_hz / sr);
        FrameParams {
            step_sin,
            step_cos,
            delay_ms,
            mod_depth_ms: amount * MAX_MOD_EXCURSION_MS * 0.5,
            feedback,
            width_sin,
            width_cos,
            hpf_active: hpf_hz > 20.001,
            hpf_pole,
            lpf_pole,
            dry_wet,
        }
    }

    #[inline(always)]
    pub(super) fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let sr = f64::from(self.rate);
        let samples_per_ms = sr * 1e-3;
        let max_delay_frames = (self.ring.len().saturating_sub(4)) as f64;
        let params = self.next_frame_params(sr);
        self.process_frame_with_params(frame, bypassed, params, samples_per_ms, max_delay_frames);
    }

    pub(super) fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let sr = f64::from(self.rate);
        let samples_per_ms = sr * 1e-3;
        let max_delay_frames = (self.ring.len().saturating_sub(4)) as f64;
        if self.speculative.all_ramps_settled() {
            let params = self.next_frame_params(sr);
            for frame in frames {
                self.process_frame_with_params(
                    frame,
                    bypassed,
                    params,
                    samples_per_ms,
                    max_delay_frames,
                );
            }
            return;
        }
        for frame in frames {
            let params = self.next_frame_params(sr);
            self.process_frame_with_params(
                frame,
                bypassed,
                params,
                samples_per_ms,
                max_delay_frames,
            );
        }
    }

    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        if frames.is_empty() {
            return Ok(());
        }
        let ramp_frames = self.ramp_frames();
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, 0)?
            {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let sr = f64::from(self.rate);
            let samples_per_ms = sr * 1e-3;
            let max_delay_frames = (self.ring.len().saturating_sub(4)) as f64;
            if let Some(next) = self.speculative.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                lane_values[0],
            )? {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            let params0 = self.next_frame_params(sr);
            self.process_frame_with_params(
                &mut frames[0],
                bypassed,
                params0,
                samples_per_ms,
                max_delay_frames,
            );
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self
                    .speculative
                    .controls
                    .update_initialized_single_varying(
                        &BINDINGS,
                        &mut resolved,
                        varying_slot,
                        lane_values[offset],
                    )?
                {
                    let effective = *self.speculative.controls.effective_ref();
                    let next_val = match slot_idx {
                        0 => effective.rate_hz,
                        1 => effective.amount,
                        2 => effective.delay_ms,
                        3 => effective.feedback,
                        4 => effective.stereo_width,
                        5 => effective.hpf_hz,
                        6 => effective.warmth,
                        _ => effective.dry_wet,
                    };
                    self.speculative.ramps[slot_idx].retarget(f64::from(next_val), ramp_frames);
                    self.speculative.targets = effective;
                }
                let params = self.next_frame_params(sr);
                self.process_frame_with_params(
                    frame,
                    bypassed,
                    params,
                    samples_per_ms,
                    max_delay_frames,
                );
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            self.process_frame(frame, bypassed);
        }
        Ok(())
    }

    pub(super) fn inherit_scalars(&mut self, old: ChorusScalar, old_settings: ChorusSettings) {
        self.pristine = false;
        let ramp_frames = self.ramp_frames();
        let self_automated = BINDINGS
            .iter()
            .any(|b| self.primary.controls.supports(&BINDINGS, b.descriptor.id));
        let old_automated = BINDINGS
            .iter()
            .any(|b| old.controls.supports(&BINDINGS, b.descriptor.id));
        let mut inherited = old;
        let mut controls = self.primary.controls;
        if self_automated && old_automated {
            controls.inherit(&old.controls);
        }
        inherited.controls = controls;
        if !(self_automated && old_automated) || self.settings != old_settings {
            inherited.retarget(self.settings, ramp_frames);
        }
        self.primary = inherited;
        self.speculative = inherited;
        self.ring.reset_tracking(inherited.next);
        self.open = false;
    }
}

impl OwnedProcessorRuntime for ChorusRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.primary.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [a, b]) = self.control_storage()?;
        inline.checked_add(a)?.checked_add(b)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.ring.begin_block(self.speculative.next);
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block(frames, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.ring.commit();
        self.primary = self.speculative;
        self.open = false;
        self.pristine = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.ring.rollback();
        self.speculative = self.primary;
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
                self.ring.commit();
                self.primary = self.speculative;
                self.open = false;
                self.pristine = false;
            }
        }
        true
    }
    fn reset(&mut self) {
        self.pristine = false;
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        let mut s = ChorusScalar::new(self.settings, self.rate, admitted, self.tail_limit);
        s.stale_slots = true;
        self.primary = s;
        self.speculative = s;
        self.ring.reset_tracking(0);
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.speculative.is_quiescent()
        } else {
            self.primary.is_quiescent()
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative.is_quiescent()
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| !self.open && !old.open && self.rate == old.rate)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            let len = old.ring.len();
            let start = (old.primary.next + len - old.primary.valid) % len;
            self.ring
                .copy_committed_range_from(&old.ring, start, old.primary.valid);
            self.inherit_scalars(old.primary, old.settings);
            self.primary.stale_slots = true;
            self.speculative.stale_slots = true;
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
            self.ring.swap_buffers(&mut old.ring);
            self.inherit_scalars(old.primary, old.settings);
            old.reset();
        }
    }
    fn can_fork_timing_without_signal_history_from(
        &self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.pristine
                && self.primary.valid == 0
                && self.speculative.valid == 0
                && !self.open
                && !old.open
                && self.rate == old.rate
                && self.settings == old.settings
                && self.ring.len() == old.ring.len()
        })
    }
    fn fork_timing_without_signal_history_from(
        &mut self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        if !self.can_fork_timing_without_signal_history_from(previous) {
            return false;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let mut controls = self.primary.controls;
        controls.inherit(&old.primary.controls);
        let mut scalar = old.primary;
        scalar.controls = controls;
        scalar.valid = 0;
        scalar.hpf_state = [0.0; 2];
        scalar.warmth_state = [0.0; 2];
        scalar.silent_frames = self.tail_limit;
        self.primary = scalar;
        self.speculative = scalar;
        self.ring.reset_tracking(scalar.next);
        self.pristine = false;
        true
    }
    fn can_split_tail_input_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_fork_timing_without_signal_history_from(previous)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
