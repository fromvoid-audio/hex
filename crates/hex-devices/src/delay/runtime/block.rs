//! Block-level dispatch and automation sampling for Delay (`Runtime`).
use super::*;

impl Runtime {
    pub(super) fn block_settings(&self) -> BlockSettings {
        let flags = self.speculative.controls.effective_ref().flags;
        let hq = flags.high_quality;
        BlockSettings {
            immediate: automation::ImmediateControls::default(),
            freeze: flags.freeze && !self.releasing,
            hq,
            alpha: time_alpha(self.rate, hq),
            fade_frames: self.rate.div_ceil(20),
        }
    }

    pub(super) fn restore_controls(&mut self) {
        let old = self.speculative.controls.effective();
        self.speculative.controls.reset();
        self.speculative.timing = automation::timing(&self.speculative.controls);
        let new = *self.speculative.controls.effective_ref();
        let ramp_frames = self.rate.div_ceil(100);
        self.speculative.retime_changed(
            &old,
            &new,
            automation::ImmediateControls::default(),
            ramp_frames,
        );
        if old.flags.equal_loudness != new.flags.equal_loudness {
            (self.speculative.dry_gain, self.speculative.wet_gain) =
                mix_gains(self.speculative.mix, new.flags.equal_loudness);
        }
    }

    pub(super) fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        bypassed: bool,
    ) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.releasing {
            self.restore_controls();
        }
        let block = self.block_settings();
        if frames.is_empty() {
            return;
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo)
        };
        if let Some(tempo) = constant_tempo {
            self.process_constant_block(frames, bypassed, block, tempo);
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.process_frame(
                frame,
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                bypassed,
                block,
            );
        }
    }

    fn process_constant_block(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        block: BlockSettings,
        tempo: u32,
    ) {
        if tempo > 0 {
            self.speculative.tempo = tempo;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = *self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        let min_time = f64::from(rate) / 1000.0;
        let clamped_times = [
            base_times[0].clamp(min_time, max_time),
            base_times[1].clamp(min_time, max_time),
        ];
        let ring_len = self.ring.len();
        let s = &mut self.speculative;
        if s.ramps_left == [0; 5] {
            if block.immediate.feedback {
                s.feedback = f64::from(targets.feedback);
            }
            if block.immediate.mix && s.mix != f64::from(targets.mix) {
                s.mix = f64::from(targets.mix);
                (s.dry_gain, s.wet_gain) = mix_gains(s.mix, targets.flags.equal_loudness);
            }
            if !block.freeze
                && s.nonzero == 0
                && !s.stale_slots
                && s.fade_left == 0
                && s.filters[0].quiet()
                && s.filters[1].quiet()
                && targets.lfo.delay == 0.0
                && targets.lfo.filter == 0.0
                && (s.valid == 0 || s.times == clamped_times)
                && frames
                    .iter()
                    .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
            {
                if s.valid == 0 {
                    s.times = clamped_times;
                    s.old_times = clamped_times;
                }
                let frequency = s.frequency.clamp(20.0, 20000.0);
                let hits_tick = s.filter_tick == 0 || (s.filter_tick as usize + frames.len()) > 16;
                if hits_tick && (frequency != s.tuned_frequency || s.width != s.tuned_width) {
                    let coeffs = BandPass::design(frequency, s.width, rate);
                    s.filters[0].set_coefficients(coeffs);
                    s.filters[1].set_coefficients(coeffs);
                    s.tuned_frequency = frequency;
                    s.tuned_width = s.width;
                }
                s.filter_tick = ((s.filter_tick as usize + frames.len()) & 15) as u32;
                let clamped_inc = lfo_inc.clamp(0.0, 0.49);
                for _ in 0..frames.len() {
                    s.lfo.advance_only_clamped(clamped_inc);
                }
                let old_next = s.next;
                s.valid = s.valid.saturating_add(frames.len()).min(ring_len);
                s.next = (s.next + frames.len()) % ring_len;
                let new_next = s.next;
                if self.ring.is_clean() {
                    self.ring.reanchor_if_clean(new_next);
                } else {
                    self.record_undo_span(old_next, frames.len());
                }
                return;
            }
            if !block.freeze
                && s.fade_left == 0
                && s.valid == ring_len
                && !s.stale_slots
                && s.nonzero > 0
                && min_time >= 2.0
            {
                if targets.lfo.delay == 0.0
                    && targets.lfo.filter == 0.0
                    && s.times == clamped_times
                    && clamped_times[0] >= 2.0
                    && clamped_times[1] >= 2.0
                    && clamped_times[0] <= max_time
                    && clamped_times[1] <= max_time
                    && s.frequency.clamp(20.0, 20000.0) == s.tuned_frequency
                    && s.width == s.tuned_width
                {
                    self.process_settled_unmodulated_block(
                        frames,
                        bypassed,
                        block.hq,
                        targets.flags.ping_pong,
                        lfo_inc,
                        clamped_times,
                    );
                    return;
                }
                if !bypassed
                    && (targets.lfo.delay != 0.0 || targets.lfo.filter != 0.0)
                    && targets.flags.smoothing == 0
                    && s.times[0] >= 2.0
                    && s.times[1] >= 2.0
                    && s.times[0] <= max_time
                    && s.times[1] <= max_time
                {
                    self.process_settled_modulated_block(
                        frames,
                        settled::ModulatedBlockParams {
                            block,
                            targets,
                            lfo_inc,
                            base_times,
                            min_time,
                            max_time,
                        },
                    );
                    return;
                }
            }
        }
        for frame in frames.iter_mut() {
            self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
        }
    }

    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&automation::BINDINGS, values, frames.len())?;
        let mut block = self.block_settings();
        block.immediate = automation::ImmediateControls {
            feedback: values.has_sample_rate_modulation(FEEDBACK),
            mix: values.has_sample_rate_modulation(DRY_WET),
        };
        if frames.is_empty() {
            return Ok(());
        }
        let flags_admitted = [11, 12, 13, 14, 25, 26]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        let mut refresh_flags = true;
        let timing_admitted = [0, 3, 4, 5, 6, 7, 8, 9, 10]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        let lfo_rate_admitted = [19, 20, 21, 22]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        // An incoming factory without timing lanes may still inherit a donor's
        // targets. Refresh once after its first installed fallback; thereafter
        // no borrowed value can change timing when it was not admitted.
        let mut refresh_timing = true;
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo)
        };
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&automation::BINDINGS, &mut resolved, values, 0)?
            {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                let ramp_frames = self.rate.div_ceil(100);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                let timing = automation::timing(&self.speculative.controls);
                self.speculative.timing = timing;
                let flags = self.speculative.controls.effective_ref().flags;
                if old.flags.equal_loudness != flags.equal_loudness {
                    (self.speculative.dry_gain, self.speculative.wet_gain) =
                        mix_gains(self.speculative.mix, flags.equal_loudness);
                }
                block.freeze = flags.freeze && !self.releasing;
                if block.hq != flags.high_quality {
                    block.hq = flags.high_quality;
                    block.alpha = time_alpha(self.rate, block.hq);
                }
            }
            if let Some(tempo) = constant_tempo {
                self.process_constant_block(frames, bypassed, block, tempo);
                return Ok(());
            }
            for (offset, frame) in frames.iter_mut().enumerate() {
                self.process_frame(
                    frame,
                    clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                    bypassed,
                    block,
                );
            }
            return Ok(());
        }
        let ramp_frames = self.rate.div_ceil(100);
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            if let Some(next) = self.speculative.controls.sample_single_varying(
                &automation::BINDINGS,
                &mut resolved,
                varying_slot,
                lane_values[0],
            )? {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                let timing = automation::timing(&self.speculative.controls);
                self.speculative.timing = timing;
                let flags = self.speculative.controls.effective_ref().flags;
                if old.flags.equal_loudness != flags.equal_loudness {
                    (self.speculative.dry_gain, self.speculative.wet_gain) =
                        mix_gains(self.speculative.mix, flags.equal_loudness);
                }
                block.freeze = flags.freeze && !self.releasing;
                if block.hq != flags.high_quality {
                    block.hq = flags.high_quality;
                    block.alpha = time_alpha(self.rate, block.hq);
                }
            }
            let varying_binding = resolved.slot_binding_index(varying_slot);
            let varying_is_timing = matches!(varying_binding, 0 | 3..=10);
            let varying_is_flags = matches!(varying_binding, 11..=14 | 25 | 26);
            let varying_is_lfo_rate = matches!(varying_binding, 19..=22);
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo = tempo;
                }
                let rate = self.rate;
                let max_time = self.max_delay_frames();
                let mut lfo_inc = lfo_increment(
                    self.speculative.controls.effective_ref().lfo,
                    rate,
                    self.speculative.tempo,
                );
                let mut base_times = timing_times(
                    self.speculative.timing,
                    rate,
                    self.speculative.tempo,
                    max_time,
                );
                self.process_frame_cached(&mut frames[0], bypassed, block, lfo_inc, base_times);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    let old = *self.speculative.controls.effective_ref();
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &automation::BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let new = *self.speculative.controls.effective_ref();
                        self.speculative
                            .retime_changed(&old, &new, block.immediate, ramp_frames);
                        if varying_is_timing {
                            self.speculative.timing =
                                automation::timing(&self.speculative.controls);
                            base_times = timing_times(
                                self.speculative.timing,
                                rate,
                                self.speculative.tempo,
                                max_time,
                            );
                        }
                        if varying_is_flags {
                            let flags = new.flags;
                            if old.flags.equal_loudness != flags.equal_loudness {
                                (self.speculative.dry_gain, self.speculative.wet_gain) =
                                    mix_gains(self.speculative.mix, flags.equal_loudness);
                            }
                            block.freeze = flags.freeze && !self.releasing;
                            if block.hq != flags.high_quality {
                                block.hq = flags.high_quality;
                                block.alpha = time_alpha(self.rate, block.hq);
                            }
                        }
                        if varying_is_lfo_rate {
                            lfo_inc = lfo_increment(new.lfo, rate, self.speculative.tempo);
                        }
                    }
                    self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
                }
                return Ok(());
            }
            self.process_frame(
                &mut frames[0],
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(0)),
                bypassed,
                block,
            );
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                let old = *self.speculative.controls.effective_ref();
                if self
                    .speculative
                    .controls
                    .update_initialized_single_varying(
                        &automation::BINDINGS,
                        &mut resolved,
                        varying_slot,
                        lane_values[offset],
                    )?
                    .is_some()
                {
                    let new = *self.speculative.controls.effective_ref();
                    self.speculative
                        .retime_changed(&old, &new, block.immediate, ramp_frames);
                    if varying_is_timing {
                        self.speculative.timing = automation::timing(&self.speculative.controls);
                    }
                    if varying_is_flags {
                        let flags = new.flags;
                        if old.flags.equal_loudness != flags.equal_loudness {
                            (self.speculative.dry_gain, self.speculative.wet_gain) =
                                mix_gains(self.speculative.mix, flags.equal_loudness);
                        }
                        block.freeze = flags.freeze && !self.releasing;
                        if block.hq != flags.high_quality {
                            block.hq = flags.high_quality;
                            block.alpha = time_alpha(self.rate, block.hq);
                        }
                    }
                }
                self.process_frame(
                    frame,
                    clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                    bypassed,
                    block,
                );
            }
            return Ok(());
        }
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo = tempo;
            }
            let rate = self.rate;
            let max_time = self.max_delay_frames();
            let mut lfo_inc = lfo_increment(
                self.speculative.controls.effective_ref().lfo,
                rate,
                self.speculative.tempo,
            );
            let mut base_times = timing_times(
                self.speculative.timing,
                rate,
                self.speculative.tempo,
                max_time,
            );
            let mut refresh_lfo = true;
            for (offset, frame) in frames.iter_mut().enumerate() {
                if let Some(next) = self.speculative.controls.sample(
                    &automation::BINDINGS,
                    &mut resolved,
                    values,
                    offset,
                )? {
                    let old = *self.speculative.controls.effective_ref();
                    let new = *next.effective_ref();
                    self.speculative.controls.install(next);
                    self.speculative
                        .retime_changed(&old, &new, block.immediate, ramp_frames);
                    if refresh_timing {
                        let timing = automation::timing(&self.speculative.controls);
                        self.speculative.timing = timing;
                        base_times = timing_times(timing, rate, self.speculative.tempo, max_time);
                        refresh_timing = timing_admitted;
                    }
                    if refresh_flags {
                        let flags = self.speculative.controls.effective_ref().flags;
                        if old.flags.equal_loudness != flags.equal_loudness {
                            (self.speculative.dry_gain, self.speculative.wet_gain) =
                                mix_gains(self.speculative.mix, flags.equal_loudness);
                        }
                        block.freeze = flags.freeze && !self.releasing;
                        if block.hq != flags.high_quality {
                            block.hq = flags.high_quality;
                            block.alpha = time_alpha(self.rate, block.hq);
                        }
                        refresh_flags = flags_admitted;
                    }
                    if refresh_lfo {
                        lfo_inc = lfo_increment(new.lfo, rate, self.speculative.tempo);
                        refresh_lfo = lfo_rate_admitted;
                    }
                }
                self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self.speculative.controls.sample(
                &automation::BINDINGS,
                &mut resolved,
                values,
                offset,
            )? {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                if refresh_timing {
                    let timing = automation::timing(&self.speculative.controls);
                    self.speculative.timing = timing;
                    refresh_timing = timing_admitted;
                }
                if refresh_flags {
                    let flags = self.speculative.controls.effective_ref().flags;
                    if old.flags.equal_loudness != flags.equal_loudness {
                        (self.speculative.dry_gain, self.speculative.wet_gain) =
                            mix_gains(self.speculative.mix, flags.equal_loudness);
                    }
                    block.freeze = flags.freeze && !self.releasing;
                    if block.hq != flags.high_quality {
                        block.hq = flags.high_quality;
                        block.alpha = time_alpha(self.rate, block.hq);
                    }
                    refresh_flags = flags_admitted;
                }
            }
            self.process_frame(
                frame,
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                bypassed,
                block,
            );
        }
        Ok(())
    }
}
