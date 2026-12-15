//! Settled block processing and `NativeProcessorRuntime` impl for `CompressorRuntime`.

use super::*;

impl CompressorRuntime {
    pub(in super::super) fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let mut scratch = CompressorBlockScratch::default();
        self.process_frames_with_scratch(frames, bypassed, &mut scratch);
    }

    pub(in super::super) fn process_frames_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        scratch: &mut CompressorBlockScratch,
    ) {
        if self.try_process_quiescent_silence(frames, bypassed) {
            return;
        }
        let mut meter = CompressorBlockMeter::new();
        if !bypassed
            && self.can_use_legacy_detector()
            && !self.uses_custom_ballistics()
            && self.lookahead_frames == 0
            && self.detector_ramp.is_settled()
            && self.mix_ramp.is_settled()
            && self.settings.sidechain_eq_mode == SidechainEqMode::Off
            && !self.settings.auto_release
            && (self.settings.sidechain_mix == 0.0 || self.settings.sidechain_mix == 1.0)
        {
            self.process_frames_settled(frames, &mut meter, scratch);
            meter.finish(&mut self.meter, false);
            return;
        }
        for frame in frames {
            self.process_frame_metered(frame, *frame, bypassed, &mut meter);
        }
        meter.finish(&mut self.meter, bypassed);
    }

    /// Bit-exact hoisted settled-block loop for ordinary active processing
    /// (`key == main`, no lookahead, no sidechain EQ, no auto-release, settled
    /// detector and dry/wet ramps). Keeps all state updates in registers, skips
    /// `log10` strictly below the exact linear knee start, and caches
    /// `gain_db -> linear_gain` across consecutive constant-gain frames.
    fn process_frames_settled(
        &mut self,
        frames: &mut [StereoFrame],
        meter: &mut CompressorBlockMeter,
        scratch: &mut CompressorBlockScratch,
    ) {
        let is_rms = self.detector_ramp.value() == 1.0;
        let mix = self.mix_ramp.value();
        let is_log = self.settings.envelope == EnvelopeMode::Logarithmic;
        let mode = self.settings.mode;
        let threshold_db = f64::from(self.settings.threshold_db);
        let ratio = f64::from(self.settings.ratio);
        let knee_db = f64::from(self.settings.knee_db);
        let ratio_slope = 1.0 / ratio - 1.0;
        let expand_slope = 1.0 - ratio;
        let knee_half = knee_db * 0.5;
        let inv_two_knee = if knee_db > 0.0 {
            1.0 / (2.0 * knee_db)
        } else {
            0.0
        };
        let effective_makeup_db =
            f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        let linear_zero_reduction_ceiling = if !is_log && mode == CompressorMode::Compress {
            (fast_linear_from_db(threshold_db - knee_half) * (1.0 - 1.0e-11)).max(1.0e-4)
        } else {
            0.0
        };
        let key_scale = self.sidechain_gain_linear;
        let has_key_scale = key_scale != 1.0;
        let rms_alpha = self.rms_alpha;
        let one_minus_rms = 1.0 - rms_alpha;
        let attack_alpha = self.attack_alpha;
        let one_minus_attack = 1.0 - attack_alpha;
        let release_alpha = self.release_alpha;
        let one_minus_release = 1.0 - release_alpha;
        let auto_release_alpha = self.auto_release_alpha;
        let one_minus_auto_release = 1.0 - auto_release_alpha;
        let gain_alpha = self.gain_alpha;
        let one_minus_gain = 1.0 - gain_alpha;

        let mut energy0 = self.energy[0];
        let mut energy1 = self.energy[1];
        let mut envelope = self.envelope;
        let mut log_envelope_db = self.log_envelope_db;
        let mut auto_release_env_db = self.auto_release_env_db;
        let mut gain_db = self.gain_db;
        let mut reduction_db = self.reduction_db;
        let mut cached_gain_db = 0.0_f64;
        let mut cached_gain_lin = 1.0_f64;
        let mut max_neg_reduction_db = f64::NEG_INFINITY;
        let mut max_envelope = f64::NEG_INFINITY;
        let mut max_log_envelope_db = meter.max_log_envelope_db;

        meter.has_frames = true;
        if !is_log && !is_rms && !has_key_scale && mix == 1.0 && mode == CompressorMode::Compress {
            let mut state = SettledPeakState {
                energy0,
                energy1,
                envelope,
                log_envelope_db,
                auto_release_env_db,
                gain_db,
                reduction_db,
                max_neg_reduction_db,
                max_envelope,
                max_log_envelope_db,
            };
            process_settled_linear_peak_compress(
                frames,
                SettledLinearCoeffs {
                    alphas: SettledAlphas {
                        rms: rms_alpha,
                        one_minus_rms,
                        attack: attack_alpha,
                        one_minus_attack,
                        release: release_alpha,
                        one_minus_release,
                        auto_release: auto_release_alpha,
                        one_minus_auto_release,
                        gain: gain_alpha,
                        one_minus_gain,
                    },
                    curve: CompressCurveCoeffs {
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_half,
                        inv_two_knee,
                    },
                    effective_makeup_db,
                    linear_zero_reduction_ceiling,
                },
                &mut state,
                scratch,
            );
            energy0 = state.energy0;
            energy1 = state.energy1;
            envelope = state.envelope;
            auto_release_env_db = state.auto_release_env_db;
            gain_db = state.gain_db;
            reduction_db = state.reduction_db;
            max_neg_reduction_db = state.max_neg_reduction_db;
            max_envelope = state.max_envelope;
        } else if is_log
            && !is_rms
            && !has_key_scale
            && mix == 1.0
            && mode == CompressorMode::Compress
        {
            let mut state = SettledPeakState {
                energy0,
                energy1,
                envelope,
                log_envelope_db,
                auto_release_env_db,
                gain_db,
                reduction_db,
                max_neg_reduction_db,
                max_envelope,
                max_log_envelope_db,
            };
            process_settled_log_peak_compress(
                frames,
                SettledLogCoeffs {
                    alphas: SettledAlphas {
                        rms: rms_alpha,
                        one_minus_rms,
                        attack: attack_alpha,
                        one_minus_attack,
                        release: release_alpha,
                        one_minus_release,
                        auto_release: auto_release_alpha,
                        one_minus_auto_release,
                        gain: gain_alpha,
                        one_minus_gain,
                    },
                    curve: CompressCurveCoeffs {
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_half,
                        inv_two_knee,
                    },
                    effective_makeup_db,
                },
                &mut state,
                scratch,
            );
            energy0 = state.energy0;
            energy1 = state.energy1;
            envelope = state.envelope;
            log_envelope_db = state.log_envelope_db;
            auto_release_env_db = state.auto_release_env_db;
            gain_db = state.gain_db;
            reduction_db = state.reduction_db;
            max_neg_reduction_db = state.max_neg_reduction_db;
            max_log_envelope_db = state.max_log_envelope_db;
        } else {
            let reduction_law = GainReductionLaw {
                threshold_db,
                ratio_slope,
                expand_slope,
                knee_db,
                knee_half,
                inv_two_knee,
                mode,
            };
            for frame in frames {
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
                let (key_left, key_right) = if has_key_scale {
                    (left * key_scale, right * key_scale)
                } else {
                    (left, right)
                };
                energy0 = hex_dsp::flush_below(
                    rms_alpha * energy0 + one_minus_rms * key_left * key_left,
                    hex_dsp::POWER_FLOOR,
                );
                energy1 = hex_dsp::flush_below(
                    rms_alpha * energy1 + one_minus_rms * key_right * key_right,
                    hex_dsp::POWER_FLOOR,
                );
                let detector = if is_rms {
                    energy0.max(energy1).sqrt()
                } else {
                    key_left.abs().max(key_right.abs())
                };
                let (coeff, one_minus_coeff) = if detector > envelope {
                    (attack_alpha, one_minus_attack)
                } else {
                    (release_alpha, one_minus_release)
                };
                envelope = hex_dsp::flush_quiet(coeff * envelope + one_minus_coeff * detector);
                let step_reduction_db = if is_log {
                    let detector_db = if detector == 0.0 {
                        SILENCE_FLOOR_DB
                    } else {
                        fast_db_from_linear(detector).max(SILENCE_FLOOR_DB)
                    };
                    let (log_coeff, one_minus_log_coeff) = if detector_db > log_envelope_db {
                        (attack_alpha, one_minus_attack)
                    } else {
                        (release_alpha, one_minus_release)
                    };
                    log_envelope_db = (log_coeff * log_envelope_db
                        + one_minus_log_coeff * detector_db)
                        .clamp(SILENCE_FLOOR_DB, 60.0);
                    gain_reduction_db_precomputed(log_envelope_db, reduction_law)
                } else if envelope < linear_zero_reduction_ceiling {
                    0.0
                } else {
                    let level_db = fast_db_from_linear(envelope);
                    gain_reduction_db_precomputed(level_db, reduction_law)
                };
                auto_release_env_db = hex_dsp::flush_quiet(
                    auto_release_alpha * auto_release_env_db
                        + one_minus_auto_release * step_reduction_db.abs(),
                );
                let target_gain_db = step_reduction_db + effective_makeup_db;
                gain_db = hex_dsp::flush_subnormal(
                    gain_alpha * gain_db + one_minus_gain * target_gain_db,
                );
                reduction_db = hex_dsp::flush_quiet(
                    gain_alpha * reduction_db + one_minus_gain * step_reduction_db,
                );

                max_neg_reduction_db = max_neg_reduction_db.max(-reduction_db);
                if is_log {
                    max_log_envelope_db = max_log_envelope_db.max(log_envelope_db);
                } else {
                    max_envelope = max_envelope.max(envelope);
                }

                if mix == 0.0 {
                    frame[0] = left as f32;
                    frame[1] = right as f32;
                    continue;
                }
                if left.to_bits() == 0 && right.to_bits() == 0 {
                    frame[0] = 0.0;
                    frame[1] = 0.0;
                    continue;
                }
                let gain = if gain_db == cached_gain_db {
                    cached_gain_lin
                } else {
                    let linear = fast_linear_from_db(gain_db);
                    cached_gain_db = gain_db;
                    cached_gain_lin = linear;
                    linear
                };
                if mix == 1.0 {
                    frame[0] = (left * gain) as f32;
                    frame[1] = (right * gain) as f32;
                } else {
                    frame[0] = (left * (1.0 - mix) + left * gain * mix) as f32;
                    frame[1] = (right * (1.0 - mix) + right * gain * mix) as f32;
                }
            }
        }

        meter.peak_reduction_db = meter.peak_reduction_db.max(max_neg_reduction_db as f32);
        if is_log {
            meter.max_log_envelope_db = max_log_envelope_db;
        } else {
            meter.post_input_peak = meter.post_input_peak.max(max_envelope as f32);
        }

        self.energy = [energy0, energy1];
        self.envelope = envelope;
        self.log_envelope_db = log_envelope_db;
        self.auto_release_env_db = auto_release_env_db;
        self.gain_db = gain_db;
        self.reduction_db = reduction_db;
    }
}

impl NativeProcessorRuntime for CompressorRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.base.supports(id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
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
        let mut meter = CompressorBlockMeter::new();
        if let (Some(values), Some(resolved)) = (automation, resolved.as_mut()) {
            if resolved.is_constant_block() {
                self.apply_values(values, resolved, 0)?;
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
                    self.apply_single_varying_first(resolved, varying_slot, first)?;
                    for (frame, key) in main.iter_mut().zip(key) {
                        let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                        self.process_frame_metered(frame, key, bypassed, &mut meter);
                    }
                    meter.finish(&mut self.meter, bypassed);
                    return Ok(());
                }
                self.apply_single_varying_first(resolved, varying_slot, first)?;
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
                    )?;
                    let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame, key, bypassed, &mut meter);
                }
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            for (offset, (frame, key)) in main.iter_mut().zip(key).enumerate() {
                self.apply_values(values, resolved, offset)?;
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
        self.attack_alpha = self.base.attack_alpha;
        self.release_alpha = self.base.release_alpha;
        self.sidechain_gain_linear = self.base.sidechain_gain_linear;
        self.ballistics_coeffs = self.base.ballistics_coeffs;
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
        if let Some(previous) = previous.as_any().downcast_ref::<Self>().filter(|previous| {
            self.sample_rate == previous.sample_rate
                && self.lookahead_frames == previous.lookahead_frames
        }) {
            if self.base.admitted.iter().any(|&v| v) && previous.base.admitted.iter().any(|&v| v) {
                self.controls.inherit(&previous.controls);
                self.settings = previous.settings;
                self.attack_alpha = previous.attack_alpha;
                self.release_alpha = previous.release_alpha;
                self.sidechain_gain_linear = previous.sidechain_gain_linear;
                self.ballistics_coeffs = previous.ballistics_coeffs;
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
            }
            self.energy = previous.energy;
            self.detector_ramp = previous.detector_ramp;
            if self.settings.detector != previous.settings.detector {
                self.detector_ramp.retarget(
                    f64::from(self.settings.detector == Detector::Rms),
                    hex_dsp::ramp_frames_for_ms(self.sample_rate, 5.0).unwrap_or(1),
                );
            }
            self.envelope = previous.envelope;
            self.log_envelope_db = if previous.settings.envelope == EnvelopeMode::Linear
                && self.settings.envelope == EnvelopeMode::Logarithmic
            {
                linear_amplitude_to_clamped_db(previous.envelope)
            } else {
                previous.log_envelope_db
            };
            self.auto_release_env_db = previous.auto_release_env_db;
            self.gain_db = previous.gain_db;
            self.makeup_db_smoothed = previous.makeup_db_smoothed;
            self.reduction_db = previous.reduction_db;
            self.ballistics = previous.ballistics;
            self.hold = previous.hold;
            if !previous.uses_custom_ballistics() && self.uses_custom_ballistics() {
                self.ballistics.sync_from_applied_gr(
                    (-previous.reduction_db).max(0.0),
                    previous.auto_release_env_db,
                );
                self.makeup_db_smoothed =
                    (previous.gain_db - previous.reduction_db).clamp(-24.0, 48.0);
            } else if previous.uses_custom_ballistics() && !self.uses_custom_ballistics() {
                self.reduction_db = -previous.ballistics.applied_gr_db();
                self.gain_db = self.reduction_db + previous.makeup_db_smoothed;
            }
            // A scratch twin starts a new render transaction. Its previous
            // readings may belong to an aborted block.
            self.meter = DynamicsMeter::default();
            self.mix_ramp = previous.mix_ramp;
            if self.settings.dry_wet != previous.settings.dry_wet {
                // Same preparation/history handoff as the existing gain smoother.
                self.mix_ramp.retarget(
                    f64::from(self.settings.dry_wet),
                    hex_dsp::ramp_frames_for_ms(self.sample_rate, 5.0).unwrap_or(1),
                );
            }
            if self.lookahead_frames > 0 {
                let len = self.lookahead_frames as usize;
                self.lookahead_buf[..len].copy_from_slice(&previous.lookahead_buf[..len]);
                self.lookahead_pos = previous.lookahead_pos % len;
            }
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
