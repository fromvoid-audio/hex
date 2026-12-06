//! Per-frame, block-level, and automated processing kernels for `FilterRuntime`.

use super::*;

impl FilterRuntime {
    #[inline]
    pub(super) fn detector_peak(&self, input: [f32; 2]) -> f64 {
        let l = f64::from(input[0]);
        let r = f64::from(input[1]);
        let raw = match self.base.env_key_routing {
            0 => l.abs().max(r.abs()),  // stereo linked
            1 => l.abs(),               // left
            2 => r.abs(),               // right
            3 => (0.5 * (l + r)).abs(), // mid
            4 => (0.5 * (l - r)).abs(), // side
            _ => l.abs().max(r.abs()),
        };
        raw.min(1.0)
    }

    #[inline]
    pub(super) fn lfo_step_for_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
    ) -> f64 {
        if !self.base.lfo_sync {
            return self.phase_step;
        }
        let bpm = clock
            .and_then(|c| c.tempo_micro_bpm_at_offset(offset))
            .map(|u| f64::from(u) / 1_000_000.0)
            .filter(|b| b.is_finite() && *b >= 20.0 && *b <= 999.0)
            .unwrap_or(DEFAULT_BPM);
        let beats_per_sec = bpm / 60.0;
        let hz = beats_per_sec / self.base.lfo_sync_beats.max(1e-6);
        hz / f64::from(self.base.rate)
    }

    #[inline(always)]
    pub(super) fn advance_lfo_phases(&mut self, step_l: f64) {
        let next_l = self.phase_l + step_l;
        if next_l >= 1.0 {
            self.sh_value[0] = next_xorshift64(&mut self.sh_rng[0]);
        }
        self.phase_l = wrap_unit_nonneg(next_l);

        if self.base.lfo_spin_mode {
            let step_r = step_l * (1.0 + self.lfo_spin_ratio);
            let next_r = self.phase_r + step_r;
            if next_r >= 1.0 {
                self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
            }
            self.phase_r = wrap_unit_nonneg(next_r);
        } else {
            let prev_r = wrap_unit_signed(self.phase_l - step_l + self.phase_offset);
            let cur_r = wrap_unit_nonneg(self.phase_l + self.phase_offset);
            if cur_r < prev_r {
                self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
            }
            self.phase_r = cur_r;
        }
    }

    #[inline(never)]
    fn process_quiescent_silent_block(
        &mut self,
        frames: &[StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> bool {
        if !frames
            .iter()
            .all(|f| f[0].to_bits() == 0 && f[1].to_bits() == 0)
        {
            return false;
        }
        let step_l = if !self.base.lfo_sync {
            self.phase_step
        } else if let Some(clock) = clock {
            let Some(u) = clock.constant_tempo_micro_bpm(0, frames.len()) else {
                return false;
            };
            let bpm = f64::from(u) / 1_000_000.0;
            let bpm = if bpm.is_finite() && (20.0..=999.0).contains(&bpm) {
                bpm
            } else {
                DEFAULT_BPM
            };
            (bpm / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate)
        } else {
            (DEFAULT_BPM / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate)
        };
        self.advance_lfo_phases_n(step_l, frames.len());
        true
    }

    #[inline(always)]
    fn eval_stereo_mod_oct(&mut self, envelope: f64) -> [f64; 2] {
        let (lfo0, lfo1) = if self.lfo_depth == 0.0 {
            (0.0, 0.0)
        } else if self.base.is_sample_and_hold {
            (
                self.sh_value[0] * self.lfo_depth,
                self.sh_value[1] * self.lfo_depth,
            )
        } else if let Some(osc) = self.base.oscillator {
            let w0 = osc.lfo(self.phase_l);
            let l0 = (2.0 * w0 - 1.0) * self.lfo_depth;
            let l1 = if self.phase_r == self.phase_l {
                l0
            } else {
                (2.0 * osc.lfo(self.phase_r) - 1.0) * self.lfo_depth
            };
            (l0, l1)
        } else {
            (0.0, 0.0)
        };
        [
            self.modulation[0].advance_toward(envelope + lfo0),
            self.modulation[1].advance_toward(envelope + lfo1),
        ]
    }

    #[inline(always)]
    fn process_frame_with_cache<const MODE_KIND: u8, const BYPASSED: bool>(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        cache: &StaticModeCache,
    ) {
        if self.ramp != 0 {
            self.frame = self
                .frame
                .interpolate(self.target_frame, 1.0 / f64::from(self.ramp));
            self.ramp -= 1;
        }
        let step_l = self.lfo_step_for_clock(clock, offset);
        let input = [
            if frame[0].is_finite() { frame[0] } else { 0.0 },
            if frame[1].is_finite() { frame[1] } else { 0.0 },
        ];
        let limit = max_tail_frames_u32(self.base.rate);
        let silent_input = input == [0.0; 2];
        if silent_input {
            if self.silent_frames >= limit {
                self.advance_lfo_phases(step_l);
                if !BYPASSED {
                    *frame = [0.0; 2];
                }
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                self.clear_history();
                self.advance_lfo_phases(step_l);
                if !BYPASSED {
                    *frame = [0.0; 2];
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        // Envelope follower with explicit peak-hold window before release.
        let peak = self.detector_peak(input);
        if peak > self.env_level {
            self.env_level =
                flush_quiet(self.env_level + (peak - self.env_level) * self.env_attack_coeff);
            self.env_hold_remaining = self.env_hold_frames;
        } else if self.env_hold_remaining > 0 {
            self.env_hold_remaining -= 1;
        } else {
            self.env_level =
                flush_quiet(self.env_level + (peak - self.env_level) * self.env_release_coeff);
        }
        let envelope = f64::from(self.env_level as f32) * self.envelope_depth;

        let fade_frames = self.base.rate.div_ceil(200).max(1);
        let remaining = limit.saturating_sub(self.silent_frames);
        let tail_gain = if silent_input && remaining < fade_frames {
            f64::from(remaining) / f64::from(fade_frames)
        } else {
            1.0
        };

        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let sample_rate = f64::from(self.base.rate);
        let mod_oct = self.eval_stereo_mod_oct(envelope);
        let dry0 = f64::from(input[0]);
        let dry1 = f64::from(input[1]);
        let driven0 = apply_circuit_drive(dry0, self.base.circuit, self.drive_lin);
        let driven1 = apply_circuit_drive(dry1, self.base.circuit, self.drive_lin);

        let modulated_cutoff = |m: f64| -> f64 {
            let scaled = if m == 0.0 {
                cache.base_cutoff
            } else {
                cache.base_cutoff * (m * std::f64::consts::LN_2).exp()
            };
            scaled.clamp(20.0, cache.max_freq)
        };

        let (proc0, proc1) = match MODE_KIND {
            // 0: Modes 0..=5 (TPT SVF core: LP, HP, BP, Notch, Morph, DJ)
            0 => {
                let c0 = if mod_oct[0].abs() > 1e-6 {
                    self.frame
                        .with_cutoff_offset(mod_oct[0], self.base.rate)
                        .with_full_wet()
                } else {
                    self.modulation[0].reset(0.0);
                    self.frame.with_full_wet()
                };
                let c1 = if mod_oct[1].abs() > 1e-6 {
                    if mod_oct[1] == mod_oct[0] {
                        c0
                    } else {
                        self.frame
                            .with_cutoff_offset(mod_oct[1], self.base.rate)
                            .with_full_wet()
                    }
                } else {
                    self.modulation[1].reset(0.0);
                    self.frame.with_full_wet()
                };
                let w0 = self.lane[0].process(driven0, c0);
                let w1 = self.lane[1].process(driven1, c1);
                (
                    dry0 * dry_mix + w0 * mix_norm,
                    dry1 * dry_mix + w1 * mix_norm,
                )
            }
            // 1: Mode 6 (Notch + Low-Pass dual stage)
            1 => {
                let c0 = if mod_oct[0].abs() > 1e-6 {
                    self.frame
                        .with_cutoff_offset(mod_oct[0], self.base.rate)
                        .with_full_wet()
                } else {
                    self.modulation[0].reset(0.0);
                    self.frame.with_full_wet()
                };
                let c1 = if mod_oct[1].abs() > 1e-6 {
                    if mod_oct[1] == mod_oct[0] {
                        c0
                    } else {
                        self.frame
                            .with_cutoff_offset(mod_oct[1], self.base.rate)
                            .with_full_wet()
                    }
                } else {
                    self.modulation[1].reset(0.0);
                    self.frame.with_full_wet()
                };
                let notched0 = self.lane[0].process(driven0, c0);
                let notched1 = self.lane[1].process(driven1, c1);
                let lp_g0 = if mod_oct[0] == 0.0 {
                    cache.lp_g
                } else {
                    let lp_cutoff = (modulated_cutoff(mod_oct[0])
                        * (1.25 + 2.75 * cache.morph_norm))
                        .clamp(20.0, cache.max_freq);
                    (lp_cutoff * cache.pi_over_sr).tan()
                };
                let lp_g1 = if mod_oct[1] == mod_oct[0] {
                    lp_g0
                } else if mod_oct[1] == 0.0 {
                    cache.lp_g
                } else {
                    let lp_cutoff = (modulated_cutoff(mod_oct[1])
                        * (1.25 + 2.75 * cache.morph_norm))
                        .clamp(20.0, cache.max_freq);
                    (lp_cutoff * cache.pi_over_sr).tan()
                };
                let lp0 = self.secondary_lp[0]
                    .process_outputs(notched0, lp_g0, cache.lp_k)
                    .low;
                let lp1 = self.secondary_lp[1]
                    .process_outputs(notched1, lp_g1, cache.lp_k)
                    .low;
                (
                    dry0 * dry_mix + lp0 * mix_norm,
                    dry1 * dry_mix + lp1 * mix_norm,
                )
            }
            // 2: Mode 7 (Inline feedback Comb filter)
            2 => {
                let d0_f = if mod_oct[0] == 0.0 {
                    cache.comb_static_delay
                } else {
                    (sample_rate / modulated_cutoff(mod_oct[0]).max(96.0))
                        .clamp(2.0, (MAX_COMB_DELAY - 2) as f64)
                };
                let d1_f = if mod_oct[1] == mod_oct[0] {
                    d0_f
                } else if mod_oct[1] == 0.0 {
                    cache.comb_static_delay
                } else {
                    (sample_rate / modulated_cutoff(mod_oct[1]).max(96.0))
                        .clamp(2.0, (MAX_COMB_DELAY - 2) as f64)
                };
                let fb_pol = cache.comb_polarity * cache.comb_feedback;
                let w = self.comb_write;
                let d0 = d0_f as usize;
                let frac0 = d0_f - d0 as f64;
                let idx0_l = w.wrapping_sub(d0) & MAX_COMB_MASK;
                let idx1_l = idx0_l.wrapping_sub(1) & MAX_COMB_MASK;
                let del0 = f64::from(self.comb_buf[0][idx0_l]) * (1.0 - frac0)
                    + f64::from(self.comb_buf[0][idx1_l]) * frac0;
                let y0 = flush_quiet(driven0 + fb_pol * del0);
                self.comb_buf[0][w] = y0.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;

                let d1 = d1_f as usize;
                let frac1 = d1_f - d1 as f64;
                let idx0_r = w.wrapping_sub(d1) & MAX_COMB_MASK;
                let idx1_r = idx0_r.wrapping_sub(1) & MAX_COMB_MASK;
                let del1 = f64::from(self.comb_buf[1][idx0_r]) * (1.0 - frac1)
                    + f64::from(self.comb_buf[1][idx1_r]) * frac1;
                let y1 = flush_quiet(driven1 + fb_pol * del1);
                self.comb_buf[1][w] = y1.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
                (
                    dry0 * dry_mix + y0 * mix_norm,
                    dry1 * dry_mix + y1 * mix_norm,
                )
            }
            // 3: Mode 8 (Resampling zero-order-hold)
            3 => {
                let s0 = if mod_oct[0] == 0.0 {
                    cache.resample_static_step
                } else {
                    (modulated_cutoff(mod_oct[0]) / sample_rate).clamp(0.0005, 1.0)
                };
                let s1 = if mod_oct[1] == mod_oct[0] {
                    s0
                } else if mod_oct[1] == 0.0 {
                    cache.resample_static_step
                } else {
                    (modulated_cutoff(mod_oct[1]) / sample_rate).clamp(0.0005, 1.0)
                };
                self.resample_phase[0] += s0;
                if self.resample_phase[0] >= 1.0 {
                    self.resample_phase[0] = wrap_unit_nonneg(self.resample_phase[0]);
                    self.resample_hold[0] = driven0;
                }
                self.resample_phase[1] += s1;
                if self.resample_phase[1] >= 1.0 {
                    self.resample_phase[1] = wrap_unit_nonneg(self.resample_phase[1]);
                    self.resample_hold[1] = driven1;
                }
                (
                    dry0 * dry_mix + self.resample_hold[0] * mix_norm,
                    dry1 * dry_mix + self.resample_hold[1] * mix_norm,
                )
            }
            // 4: Mode 9 (Vowel 3-formant parallel SVF resonator bank)
            4 => {
                let compute_vowel_g = |m: f64| -> [f64; 3] {
                    if m == 0.0 {
                        cache.vowel_g
                    } else {
                        let formants = vowel_formants_hz(cache.morph_norm, modulated_cutoff(m));
                        [
                            (formants[0].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                            (formants[1].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                            (formants[2].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                        ]
                    }
                };
                let g0 = compute_vowel_g(mod_oct[0]);
                let g1 = if mod_oct[1] == mod_oct[0] {
                    g0
                } else {
                    compute_vowel_g(mod_oct[1])
                };
                let k = cache.vowel_k;
                let s0 = self.vowel_banks[0][0]
                    .process_outputs(driven0, g0[0], k)
                    .band
                    + self.vowel_banks[0][1]
                        .process_outputs(driven0, g0[1], k)
                        .band
                        * 0.75
                    + self.vowel_banks[0][2]
                        .process_outputs(driven0, g0[2], k)
                        .band
                        * 0.5;
                let s1 = self.vowel_banks[1][0]
                    .process_outputs(driven1, g1[0], k)
                    .band
                    + self.vowel_banks[1][1]
                        .process_outputs(driven1, g1[1], k)
                        .band
                        * 0.75
                    + self.vowel_banks[1][2]
                        .process_outputs(driven1, g1[2], k)
                        .band
                        * 0.5;
                (
                    dry0 * dry_mix + s0 * mix_norm,
                    dry1 * dry_mix + s1 * mix_norm,
                )
            }
            _ => (dry0, dry1),
        };

        let out0 = (proc0 * tail_gain).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
        let out1 = (proc1 * tail_gain).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
        if !BYPASSED {
            *frame = [out0, out1];
        }
        self.comb_write = (self.comb_write + 1) & MAX_COMB_MASK;

        let mode_quiet = match MODE_KIND {
            0 => self.lane.into_iter().all(SvfFilter::is_quiet),
            1 => {
                self.lane.into_iter().all(SvfFilter::is_quiet)
                    && self.secondary_lp.into_iter().all(SvfSection::is_clear)
            }
            3 => self.resample_hold.iter().all(|&v| v == 0.0),
            4 => self
                .vowel_banks
                .iter()
                .flatten()
                .all(|section| section.is_clear()),
            _ => false,
        };
        if silent_input
            && mode_quiet
            && self.env_level == 0.0
            && self.env_hold_remaining == 0
            && out0 == 0.0
            && out1 == 0.0
        {
            self.clear_history();
            self.silent_frames = limit;
        }
        self.advance_lfo_phases(step_l);
    }

    #[inline]
    fn dispatch_frame(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        cache: &StaticModeCache,
        bypassed: bool,
    ) {
        match (ModeKind::from_mode(self.base.mode), bypassed) {
            (ModeKind::Svf, false) => {
                self.process_frame_with_cache::<0, false>(frame, clock, offset, cache)
            }
            (ModeKind::NotchLp, false) => {
                self.process_frame_with_cache::<1, false>(frame, clock, offset, cache)
            }
            (ModeKind::Comb, false) => {
                self.process_frame_with_cache::<2, false>(frame, clock, offset, cache)
            }
            (ModeKind::Resample, false) => {
                self.process_frame_with_cache::<3, false>(frame, clock, offset, cache)
            }
            (ModeKind::Vowel, false) => {
                self.process_frame_with_cache::<4, false>(frame, clock, offset, cache)
            }
            (ModeKind::Bypass, false) => {
                self.process_frame_with_cache::<5, false>(frame, clock, offset, cache)
            }
            (ModeKind::Svf, true) => {
                self.process_frame_with_cache::<0, true>(frame, clock, offset, cache)
            }
            (ModeKind::NotchLp, true) => {
                self.process_frame_with_cache::<1, true>(frame, clock, offset, cache)
            }
            (ModeKind::Comb, true) => {
                self.process_frame_with_cache::<2, true>(frame, clock, offset, cache)
            }
            (ModeKind::Resample, true) => {
                self.process_frame_with_cache::<3, true>(frame, clock, offset, cache)
            }
            (ModeKind::Vowel, true) => {
                self.process_frame_with_cache::<4, true>(frame, clock, offset, cache)
            }
            (ModeKind::Bypass, true) => {
                self.process_frame_with_cache::<5, true>(frame, clock, offset, cache)
            }
        }
    }

    pub(super) fn process_frames(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
    ) {
        let mut scratch = FilterBlockScratch::default();
        self.process_frames_with_scratch(frames, clock, bypassed, &mut scratch);
    }

    pub(super) fn process_frames_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
        scratch: &mut FilterBlockScratch,
    ) {
        if frames.is_empty() {
            return;
        }
        if self.ramp == 0
            && self.silent_frames >= max_tail_frames_u32(self.base.rate)
            && self.process_quiescent_silent_block(frames, clock)
        {
            return;
        }
        let sample_rate = f64::from(self.base.rate);
        let cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        if self.ramp == 0
            && self.lfo_depth == 0.0
            && let Some(step_l) = self.constant_lfo_step_for_block(clock, frames.len())
            && frames
                .iter()
                .all(|f| f[0].is_finite() && f[1].is_finite() && (f[0] != 0.0 || f[1] != 0.0))
        {
            if self.envelope_depth == 0.0
                && self.modulation[0].value() == 0.0
                && self.modulation[1].value() == 0.0
            {
                self.process_settled_unmodulated_block(frames, &cache, step_l, bypassed, scratch);
                return;
            }
            if self.modulation[0] == self.modulation[1]
                && self.process_settled_env_modulated_block(frames, &cache, step_l, bypassed)
            {
                return;
            }
        }
        match (ModeKind::from_mode(self.base.mode), bypassed) {
            (ModeKind::Svf, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<0, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::NotchLp, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<1, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Comb, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<2, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Resample, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<3, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Vowel, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<4, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Bypass, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<5, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Svf, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<0, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::NotchLp, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<1, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Comb, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<2, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Resample, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<3, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Vowel, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<4, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Bypass, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<5, true>(frame, clock, offset, &cache);
                }
            }
        }
    }

    #[cfg(test)]
    pub(in crate::filter) fn process_frames_scalar_oracle(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
    ) {
        if frames.is_empty() {
            return;
        }
        let sample_rate = f64::from(self.base.rate);
        let cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.dispatch_frame(frame, None, offset, &cache, bypassed);
        }
    }

    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut scratch = FilterBlockScratch::default();
        self.process_automated_with_scratch(frames, clock, values, bypassed, &mut scratch)
    }

    pub(super) fn process_automated_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
        scratch: &mut FilterBlockScratch,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        let sr_cutoff = values.has_sample_rate_modulation(DESCRIPTORS[CUTOFF].id);
        let sr_resonance = values.has_sample_rate_modulation(DESCRIPTORS[RESONANCE].id);
        let sr_morph = values.has_sample_rate_modulation(DESCRIPTORS[MORPH].id);
        let sr_mix = values.has_sample_rate_modulation(DESCRIPTORS[MIX].id);
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
            }
            self.process_frames_with_scratch(frames, clock, bypassed, scratch);
            return Ok(());
        }
        let sample_rate = f64::from(self.base.rate);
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
                    let old = self.controls.effective();
                    let next_effective = next.effective();
                    let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                        || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                        || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                        || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                    self.retarget_from_settings(next_effective, old, immediate_frame)?;
                    self.controls.install(next);
                }
                self.process_frames_with_scratch(frames, clock, bypassed, scratch);
                return Ok(());
            }
            let sr_frame_mask = u8::from(sr_cutoff)
                | (u8::from(sr_resonance) << 1)
                | (u8::from(sr_morph) << 2)
                | (u8::from(sr_mix) << 3);
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
            }
            let mut cache = StaticModeCache::from_settings(
                self.controls.effective_ref(),
                sample_rate,
                self.base.mode,
            );
            self.dispatch_frame(&mut frames[0], clock, 0, &cache, bypassed);
            let cache_depends_on_slot =
                self.base.mode >= 6 && matches!(varying_slot, CUTOFF | RESONANCE | MORPH);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.retarget_single_slot(slot_idx, effective, sr_frame_mask)?;
                    if cache_depends_on_slot {
                        cache =
                            StaticModeCache::from_settings(&effective, sample_rate, self.base.mode);
                    }
                }
                self.dispatch_frame(frame, clock, offset, &cache, bypassed);
            }
            return Ok(());
        }
        let mut cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
                cache =
                    StaticModeCache::from_settings(&next_effective, sample_rate, self.base.mode);
            }
            self.dispatch_frame(frame, clock, offset, &cache, bypassed);
        }
        Ok(())
    }
}
