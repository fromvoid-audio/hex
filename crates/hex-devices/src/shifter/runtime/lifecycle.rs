use super::*;

impl ShifterRuntime {
    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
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
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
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
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo_micro_bpm = tempo;
                }
                if self.speculative.all_ramps_settled() {
                    self.process_steady_block(frames, bypassed);
                } else {
                    for frame in frames.iter_mut() {
                        self.process_frame(frame, None, bypassed);
                    }
                }
            } else {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
                    self.process_frame(frame, tempo, bypassed);
                }
            }
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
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
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo_micro_bpm = tempo;
                }
                self.process_frame(&mut frames[0], None, bypassed);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let effective = *self.speculative.controls.effective_ref();
                        self.speculative.retarget(effective, ramp_frames);
                    }
                    self.process_frame(frame, None, bypassed);
                }
            } else {
                let tempo0 = clock.and_then(|c| c.tempo_micro_bpm_at_offset(0));
                self.process_frame(&mut frames[0], tempo0, bypassed);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let effective = *self.speculative.controls.effective_ref();
                        self.speculative.retarget(effective, ramp_frames);
                    }
                    let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
                    self.process_frame(frame, tempo, bypassed);
                }
            }
            return Ok(());
        }
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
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
                self.process_frame(frame, None, bypassed);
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
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, bypassed);
        }
        Ok(())
    }

    pub(super) fn inherit_scalars(
        &mut self,
        old: ShifterScalar,
        old_settings: ShifterSettings,
        delay_ring_matched: bool,
    ) {
        self.pristine = false;
        let ramp_frames = self.ramp_frames();
        let self_automated = BINDINGS
            .iter()
            .any(|b| self.primary.controls.supports(&BINDINGS, b.descriptor.id));
        let old_automated = BINDINGS
            .iter()
            .any(|b| old.controls.supports(&BINDINGS, b.descriptor.id));
        let mut inherited = old;
        if !delay_ring_matched {
            inherited.delay_next = 0;
            inherited.delay_valid = 0;
            inherited.delay_frames_smooth = delay_target_frames(
                self.settings,
                self.rate,
                inherited.tempo_micro_bpm,
                self.delay_ring.len().saturating_sub(4) as f64,
            );
        }
        inherited.silent_frames = if inherited.is_quiescent() {
            self.tail_limit
        } else {
            inherited.silent_frames.min(self.tail_limit)
        };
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
        self.pitch_ring.reset_tracking(inherited.pitch_next);
        self.delay_ring.reset_tracking(inherited.delay_next);
        self.open = false;
    }
}

impl OwnedProcessorRuntime for ShifterRuntime {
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
        self.pitch_ring.begin_block(self.speculative.pitch_next);
        self.delay_ring.begin_block(self.speculative.delay_next);
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        if !self.open {
            self.begin_block();
        }
        if self.speculative.all_ramps_settled() {
            self.process_steady_block(frames, false);
            return;
        }
        for frame in frames {
            self.process_frame(frame, None, false);
        }
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
            }
            if self.speculative.all_ramps_settled() {
                self.process_steady_block(frames, false);
                return;
            }
            for frame in frames {
                self.process_frame(frame, None, false);
            }
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, false);
        }
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
            }
            if self.speculative.all_ramps_settled() {
                self.process_steady_block(frames, true);
                return;
            }
            for frame in frames {
                self.process_frame(frame, None, true);
            }
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, true);
        }
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.pitch_ring.commit();
        self.delay_ring.commit();
        self.primary = self.speculative;
        self.open = false;
        self.pristine = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.pitch_ring.rollback();
        self.delay_ring.rollback();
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
                self.pitch_ring.commit();
                self.delay_ring.commit();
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
        if let Ok(s) = ShifterScalar::new(
            self.settings,
            self.rate,
            admitted,
            self.tail_limit,
            self.delay_ring.len(),
        ) {
            self.primary = s;
            self.speculative = s;
        }
        self.pitch_ring.reset_tracking(0);
        self.delay_ring.reset_tracking(0);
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
        old.as_any().downcast_ref::<Self>().is_some_and(|old| {
            !self.open
                && !old.open
                && self.rate == old.rate
                && self.pitch_ring.len() == old.pitch_ring.len()
        })
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            let p_len = old.pitch_ring.len();
            let p_start = (old.primary.pitch_next + p_len - old.primary.pitch_valid) % p_len;
            self.pitch_ring.copy_committed_range_from(
                &old.pitch_ring,
                p_start,
                old.primary.pitch_valid,
            );
            let delay_ring_matched = self.delay_ring.len() == old.delay_ring.len();
            if delay_ring_matched {
                let d_len = old.delay_ring.len();
                let d_start = (old.primary.delay_next + d_len - old.primary.delay_valid) % d_len;
                self.delay_ring.copy_committed_range_from(
                    &old.delay_ring,
                    d_start,
                    old.primary.delay_valid,
                );
            }
            self.inherit_scalars(old.primary, old.settings, delay_ring_matched);
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
            self.pitch_ring.swap_buffers(&mut old.pitch_ring);
            let delay_ring_matched = self.delay_ring.len() == old.delay_ring.len();
            if delay_ring_matched {
                self.delay_ring.swap_buffers(&mut old.delay_ring);
            }
            self.inherit_scalars(old.primary, old.settings, delay_ring_matched);
            old.reset();
        }
    }
    fn can_fork_timing_without_signal_history_from(
        &self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.pristine
                && self.primary.pitch_valid == 0
                && self.speculative.pitch_valid == 0
                && self.primary.delay_valid == 0
                && self.speculative.delay_valid == 0
                && !self.open
                && !old.open
                && self.rate == old.rate
                && self.settings == old.settings
                && self.pitch_ring.len() == old.pitch_ring.len()
                && self.delay_ring.len() == old.delay_ring.len()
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
        scalar.pitch_valid = 0;
        scalar.delay_valid = 0;
        scalar.freq_shifter.reset();
        scalar.tone_state = [0.0; 2];
        scalar.env_level = 0.0;
        scalar.silent_frames = self.tail_limit;
        self.primary = scalar;
        self.speculative = scalar;
        self.pitch_ring.reset_tracking(scalar.pitch_next);
        self.delay_ring.reset_tracking(scalar.delay_next);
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
