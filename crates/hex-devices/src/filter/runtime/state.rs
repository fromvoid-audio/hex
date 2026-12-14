//! Runtime lifecycle, transactional state copying, parameter retargeting, and
//! `NativeProcessorRuntime` implementation for `FilterRuntime`.

use super::*;

impl crate::inline_owned::InlineRuntimeState for FilterRuntime {
    type BlockScratch = FilterBlockScratch;

    #[inline]
    fn process_block_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, None, false, scratch);
    }

    #[inline]
    fn process_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, clock, false, scratch);
    }

    #[inline]
    fn process_bypassed_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, clock, true, scratch);
    }

    #[inline]
    fn process_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _resources: &dyn DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_automated_with_scratch(frames, clock, automation, false, scratch)
    }

    #[inline]
    fn process_bypassed_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _resources: &dyn DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_automated_with_scratch(frames, clock, automation, true, scratch)
    }

    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            static_cache,
            mode,
            circuit,
            oscillator,
            is_sample_and_hold,
            lfo_sync,
            lfo_sync_beats,
            lfo_spin_mode,
            env_key_routing,
            target_frame,
            frame,
            ramp,
            drive_lin,
            phase_step,
            phase_offset,
            lfo_global_offset,
            lfo_spin_ratio,
            lfo_depth,
            envelope_depth,
            lane,
            secondary_lp,
            vowel_banks,
            comb_buf,
            comb_write,
            resample_hold,
            resample_phase,
            env_attack_bits,
            env_attack_coeff,
            env_release_bits,
            env_release_coeff,
            env_hold_frames,
            env_hold_remaining,
            env_level,
            phase_l,
            phase_r,
            sh_rng,
            sh_value,
            modulation,
            silent_frames,
        } = source;
        let limit = max_tail_frames_u32(self.base.rate);
        let copy_comb = matches!(ModeKind::from_mode(self.mode), ModeKind::Comb)
            || matches!(ModeKind::from_mode(*mode), ModeKind::Comb)
            || self.silent_frames >= limit
            || *silent_frames >= limit;
        self.base = *base;
        self.controls = *controls;
        self.static_cache = *static_cache;
        self.mode = *mode;
        self.circuit = *circuit;
        self.oscillator = *oscillator;
        self.is_sample_and_hold = *is_sample_and_hold;
        self.lfo_sync = *lfo_sync;
        self.lfo_sync_beats = *lfo_sync_beats;
        self.lfo_spin_mode = *lfo_spin_mode;
        self.env_key_routing = *env_key_routing;
        self.target_frame = *target_frame;
        self.frame = *frame;
        self.ramp = *ramp;
        self.drive_lin = *drive_lin;
        self.phase_step = *phase_step;
        self.phase_offset = *phase_offset;
        self.lfo_global_offset = *lfo_global_offset;
        self.lfo_spin_ratio = *lfo_spin_ratio;
        self.lfo_depth = *lfo_depth;
        self.envelope_depth = *envelope_depth;
        self.lane = *lane;
        self.secondary_lp = *secondary_lp;
        self.vowel_banks = *vowel_banks;
        if copy_comb {
            self.comb_buf = *comb_buf;
        }
        self.comb_write = *comb_write;
        self.resample_hold = *resample_hold;
        self.resample_phase = *resample_phase;
        self.env_attack_bits = *env_attack_bits;
        self.env_attack_coeff = *env_attack_coeff;
        self.env_release_bits = *env_release_bits;
        self.env_release_coeff = *env_release_coeff;
        self.env_hold_frames = *env_hold_frames;
        self.env_hold_remaining = *env_hold_remaining;
        self.env_level = *env_level;
        self.phase_l = *phase_l;
        self.phase_r = *phase_r;
        self.sh_rng = *sh_rng;
        self.sh_value = *sh_value;
        self.modulation = *modulation;
        self.silent_frames = *silent_frames;
    }

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            static_cache: _,
            mode: _,
            circuit: _,
            oscillator: _,
            is_sample_and_hold: _,
            lfo_sync: _,
            lfo_sync_beats: _,
            lfo_spin_mode: _,
            env_key_routing: _,
            target_frame,
            frame,
            ramp,
            drive_lin,
            phase_step,
            phase_offset: _,
            lfo_global_offset: _,
            lfo_spin_ratio: _,
            lfo_depth: _,
            envelope_depth: _,
            lane,
            secondary_lp,
            vowel_banks,
            comb_buf,
            comb_write,
            resample_hold,
            resample_phase,
            env_attack_bits: _,
            env_attack_coeff: _,
            env_release_bits: _,
            env_release_coeff: _,
            env_hold_frames: _,
            env_hold_remaining,
            env_level,
            phase_l,
            phase_r,
            sh_rng,
            sh_value,
            modulation,
            silent_frames,
        } = source;
        if self.ramp > 0 || *ramp > 0 {
            self.target_frame = *target_frame;
            self.frame = *frame;
            self.ramp = *ramp;
            self.drive_lin = *drive_lin;
        }
        self.phase_step = *phase_step;
        self.lane = *lane;
        let limit = max_tail_frames_u32(self.base.rate);
        let cleared = self.silent_frames >= limit || *silent_frames >= limit;
        match ModeKind::from_mode(self.mode) {
            ModeKind::Comb => {
                self.comb_buf = *comb_buf;
                self.comb_write = *comb_write;
            }
            ModeKind::NotchLp => {
                self.secondary_lp = *secondary_lp;
            }
            ModeKind::Vowel => {
                self.vowel_banks = *vowel_banks;
            }
            ModeKind::Resample => {
                self.resample_hold = *resample_hold;
                self.resample_phase = *resample_phase;
            }
            _ => {}
        }
        if cleared {
            self.secondary_lp = *secondary_lp;
            self.vowel_banks = *vowel_banks;
            self.comb_buf = *comb_buf;
            self.comb_write = *comb_write;
            self.resample_hold = *resample_hold;
            self.resample_phase = *resample_phase;
        }
        self.env_hold_remaining = *env_hold_remaining;
        self.env_level = *env_level;
        self.phase_l = *phase_l;
        self.phase_r = *phase_r;
        self.sh_rng = *sh_rng;
        self.sh_value = *sh_value;
        self.modulation = *modulation;
        self.silent_frames = *silent_frames;
    }
}

impl FilterRuntime {
    pub(super) fn new(base: PreparedFilter) -> Self {
        let mut rng_l = 0xD1B5_4A32_D192_ED03u64;
        let mut rng_r = 0x94D0_49BB_1331_11EBu64;
        let init_l = next_xorshift64(&mut rng_l);
        let init_r = next_xorshift64(&mut rng_r);
        let static_cache =
            StaticModeCache::from_settings(&base.settings, f64::from(base.rate), base.mode);
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            static_cache,
            mode: base.mode,
            circuit: base.circuit,
            oscillator: base.oscillator,
            is_sample_and_hold: base.is_sample_and_hold,
            lfo_sync: base.lfo_sync,
            lfo_sync_beats: base.lfo_sync_beats,
            lfo_spin_mode: base.lfo_spin_mode,
            env_key_routing: base.env_key_routing,
            target_frame: base.frame,
            frame: base.frame,
            ramp: 0,
            drive_lin: base.drive_lin,
            phase_step: base.phase_step,
            phase_offset: base.phase_offset,
            lfo_global_offset: base.lfo_global_offset,
            lfo_spin_ratio: base.lfo_spin_ratio,
            lfo_depth: base.lfo_depth,
            envelope_depth: base.envelope_depth,
            lane: [SvfFilter::new(); 2],
            secondary_lp: [SvfSection::new(); 2],
            vowel_banks: [[SvfSection::new(); 3]; 2],
            comb_buf: [[0.0; MAX_COMB_DELAY]; 2],
            comb_write: 0,
            resample_hold: [0.0; 2],
            resample_phase: [0.0; 2],
            env_attack_bits: base.env_attack_bits,
            env_attack_coeff: base.env_attack_coeff,
            env_release_bits: base.env_release_bits,
            env_release_coeff: base.env_release_coeff,
            env_hold_frames: base.env_hold_frames,
            env_hold_remaining: 0,
            env_level: 0.0,
            phase_l: base.lfo_global_offset.fract(),
            phase_r: (base.lfo_global_offset + base.phase_offset).fract(),
            sh_rng: [rng_l, rng_r],
            sh_value: [init_l, init_r],
            modulation: [base.modulation_smoother; 2],
            silent_frames: max_tail_frames_u32(base.rate),
        }
    }

    pub(super) fn clear_history(&mut self) {
        self.lane = [SvfFilter::new(); 2];
        self.secondary_lp = [SvfSection::new(); 2];
        self.vowel_banks = [[SvfSection::new(); 3]; 2];
        self.comb_buf = [[0.0; MAX_COMB_DELAY]; 2];
        self.comb_write = 0;
        self.resample_hold = [0.0; 2];
        self.resample_phase = [0.0; 2];
        self.env_level = 0.0;
        self.env_hold_remaining = 0;
        self.modulation = [self.base.modulation_smoother; 2];
    }

    pub(super) fn retarget_from_settings(
        &mut self,
        settings: Settings,
        previous: Settings,
        immediate_frame: bool,
    ) -> Result<(), DeviceContractError> {
        let rate = self.base.rate;
        let sample_rate = f64::from(rate);
        if settings.0[TYPE] != previous.0[TYPE] {
            self.mode = settings.0[TYPE];
        }
        if settings.0[TYPE] != previous.0[TYPE]
            || settings.0[SLOPE] != previous.0[SLOPE]
            || settings.0[CUTOFF] != previous.0[CUTOFF]
            || settings.0[RESONANCE] != previous.0[RESONANCE]
            || settings.0[MORPH] != previous.0[MORPH]
            || settings.0[MIX] != previous.0[MIX]
        {
            let next_frame = build_frame(settings, rate)?;
            if immediate_frame {
                self.frame = next_frame;
                self.target_frame = next_frame;
                self.ramp = 0;
            } else if next_frame != self.target_frame {
                self.target_frame = next_frame;
                self.ramp = rate.div_ceil(200);
            }
        }
        if settings.0[TYPE] != previous.0[TYPE]
            || settings.0[CUTOFF] != previous.0[CUTOFF]
            || settings.0[RESONANCE] != previous.0[RESONANCE]
            || settings.0[MORPH] != previous.0[MORPH]
        {
            self.static_cache = StaticModeCache::from_settings(&settings, sample_rate, self.mode);
        }
        if settings.0[CIRCUIT] != previous.0[CIRCUIT] {
            self.circuit = settings.0[CIRCUIT];
        }
        if settings.0[DRIVE] != previous.0[DRIVE] {
            self.drive_lin = 10.0_f64.powf(settings.float(DRIVE) / 20.0);
        }
        if settings.0[LFO_SHAPE] != previous.0[LFO_SHAPE] {
            let shape_choice = settings.0[LFO_SHAPE];
            if shape_choice == 5 {
                self.oscillator = None;
                self.is_sample_and_hold = true;
            } else {
                self.oscillator = Some(Waveform::from_choice(shape_choice)?);
                self.is_sample_and_hold = false;
            }
        }
        if settings.0[LFO_SYNC] != previous.0[LFO_SYNC] {
            self.lfo_sync = settings.0[LFO_SYNC] != 0;
        }
        if settings.0[LFO_SYNC_RATE] != previous.0[LFO_SYNC_RATE] {
            self.lfo_sync_beats = sync_division_beats(settings.0[LFO_SYNC_RATE]);
        }
        if settings.0[LFO_STEREO_MODE] != previous.0[LFO_STEREO_MODE] {
            self.lfo_spin_mode = settings.0[LFO_STEREO_MODE] != 0;
        }
        if settings.0[ENV_KEY_ROUTING] != previous.0[ENV_KEY_ROUTING] {
            self.env_key_routing = settings.0[ENV_KEY_ROUTING];
        }
        self.phase_step = settings.float(LFO_RATE) / sample_rate;
        self.phase_offset = settings.float(LFO_PHASE) * (1.0 / 360.0);
        self.lfo_global_offset = settings.float(LFO_OFFSET) * (1.0 / 360.0);
        self.lfo_spin_ratio = settings.float(LFO_SPIN) * 0.01;
        self.lfo_depth = settings.float(LFO_AMOUNT);
        self.envelope_depth = settings.float(ENV_AMOUNT);
        self.env_hold_frames =
            ((settings.float(ENV_HOLD) * 0.001 * sample_rate).round() as u32).min(rate);
        if settings.0[ENV_ATTACK] != self.env_attack_bits {
            self.env_attack_coeff = envelope_pole(rate, settings.float(ENV_ATTACK))?;
            self.env_attack_bits = settings.0[ENV_ATTACK];
        }
        if settings.0[ENV_RELEASE] != self.env_release_bits {
            self.env_release_coeff = envelope_pole(rate, settings.float(ENV_RELEASE))?;
            self.env_release_bits = settings.0[ENV_RELEASE];
        }
        Ok(())
    }

    #[inline]
    pub(super) fn retarget_single_slot(
        &mut self,
        slot_idx: usize,
        settings: Settings,
        sr_frame_mask: u8,
    ) -> Result<(), DeviceContractError> {
        let rate = self.base.rate;
        let sample_rate = f64::from(rate);
        match slot_idx {
            TYPE | SLOPE | CUTOFF | RESONANCE | MORPH | MIX => {
                if slot_idx == TYPE {
                    self.mode = settings.0[TYPE];
                }
                let immediate_frame = match slot_idx {
                    CUTOFF => (sr_frame_mask & 1) != 0,
                    RESONANCE => (sr_frame_mask & 2) != 0,
                    MORPH => (sr_frame_mask & 4) != 0,
                    MIX => (sr_frame_mask & 8) != 0,
                    _ => false,
                };
                let next_frame = build_frame(settings, rate)?;
                if immediate_frame {
                    self.frame = next_frame;
                    self.target_frame = next_frame;
                    self.ramp = 0;
                } else if next_frame != self.target_frame {
                    self.target_frame = next_frame;
                    self.ramp = rate.div_ceil(200);
                }
                if !matches!(slot_idx, MIX | SLOPE) {
                    self.static_cache =
                        StaticModeCache::from_settings(&settings, sample_rate, self.mode);
                }
            }
            CIRCUIT => self.circuit = settings.0[CIRCUIT],
            LFO_SHAPE => {
                let shape_choice = settings.0[LFO_SHAPE];
                if shape_choice == 5 {
                    self.oscillator = None;
                    self.is_sample_and_hold = true;
                } else {
                    self.oscillator = Some(Waveform::from_choice(shape_choice)?);
                    self.is_sample_and_hold = false;
                }
            }
            LFO_SYNC => self.lfo_sync = settings.0[LFO_SYNC] != 0,
            LFO_SYNC_RATE => self.lfo_sync_beats = sync_division_beats(settings.0[LFO_SYNC_RATE]),
            LFO_STEREO_MODE => self.lfo_spin_mode = settings.0[LFO_STEREO_MODE] != 0,
            ENV_KEY_ROUTING => self.env_key_routing = settings.0[ENV_KEY_ROUTING],
            DRIVE => self.drive_lin = 10.0_f64.powf(settings.float(DRIVE) / 20.0),
            LFO_RATE => self.phase_step = settings.float(LFO_RATE) / sample_rate,
            LFO_PHASE => self.phase_offset = settings.float(LFO_PHASE) * (1.0 / 360.0),
            LFO_OFFSET => self.lfo_global_offset = settings.float(LFO_OFFSET) * (1.0 / 360.0),
            LFO_SPIN => self.lfo_spin_ratio = settings.float(LFO_SPIN) * 0.01,
            LFO_AMOUNT => self.lfo_depth = settings.float(LFO_AMOUNT),
            ENV_AMOUNT => self.envelope_depth = settings.float(ENV_AMOUNT),
            ENV_HOLD => {
                self.env_hold_frames =
                    ((settings.float(ENV_HOLD) * 0.001 * sample_rate).round() as u32).min(rate);
            }
            ENV_ATTACK => {
                if settings.0[ENV_ATTACK] != self.env_attack_bits {
                    self.env_attack_coeff = envelope_pole(rate, settings.float(ENV_ATTACK))?;
                    self.env_attack_bits = settings.0[ENV_ATTACK];
                }
            }
            ENV_RELEASE => {
                if settings.0[ENV_RELEASE] != self.env_release_bits {
                    self.env_release_coeff = envelope_pole(rate, settings.float(ENV_RELEASE))?;
                    self.env_release_bits = settings.0[ENV_RELEASE];
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for FilterRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automated);

    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        self.process_block_with_clock(frames, None, resources);
    }

    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
    ) {
        self.process_frames(frames, clock, false);
    }

    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
    ) {
        self.process_frames(frames, clock, true);
    }

    fn reset(&mut self) {
        *self = Self::new(self.base);
    }
    fn is_quiescent(&self) -> bool {
        self.lane.into_iter().all(SvfFilter::is_quiet)
            && self.silent_frames >= max_tail_frames_u32(self.base.rate)
    }
    fn can_copy_history_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| old.base.rate == self.base.rate)
    }
    fn can_retarget_parameters_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(old)
    }
    fn can_retarget_source_parameters_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(old)
    }
    fn copy_history_from(&mut self, old: &dyn NativeProcessorRuntime) {
        if let Some(old) = old
            .as_any()
            .downcast_ref::<Self>()
            .filter(|old| old.base.rate == self.base.rate)
        {
            self.lane = old.lane;
            self.secondary_lp = old.secondary_lp;
            self.vowel_banks = old.vowel_banks;
            self.comb_buf = old.comb_buf;
            self.comb_write = old.comb_write;
            self.resample_hold = old.resample_hold;
            self.resample_phase = old.resample_phase;
            self.env_level = old.env_level;
            self.env_hold_remaining = old.env_hold_remaining;
            self.phase_l = old.phase_l;
            self.phase_r = old.phase_r;
            self.sh_rng = old.sh_rng;
            self.sh_value = old.sh_value;
            self.silent_frames = old.silent_frames;
            for (dst, src) in self.modulation.iter_mut().zip(&old.modulation) {
                dst.inherit_value(src);
            }
            if BINDINGS
                .iter()
                .any(|b| self.controls.supports(&BINDINGS, b.descriptor.id))
                && BINDINGS
                    .iter()
                    .any(|b| old.controls.supports(&BINDINGS, b.descriptor.id))
            {
                let previous = self.controls.effective();
                self.controls.inherit(&old.controls);
                let inherited = self.controls.effective();
                let _ = self.retarget_from_settings(inherited, previous, false);
            }
            self.frame = old.frame;
            self.ramp = if self.target_frame == old.frame {
                old.ramp
            } else {
                self.base.rate.div_ceil(200)
            };
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
