//! Shared typed controls supply canonical targets; the existing compressor
//! alone owns detector, gain and mix smoothing. No authored curves are retained.
use super::settled::{
    SettledAlphas, SettledPeakState, SettledVaryingCoeffs,
    process_settled_peak_compress_varying_threshold,
};
use super::*;

fn time_alpha(milliseconds: f32, sample_rate: u32) -> f64 {
    hex_dsp::one_pole_pole(sample_rate, f64::from(milliseconds) * 0.001).unwrap_or(0.0)
}

fn db_to_linear(db: f32) -> f64 {
    if db == 0.0 {
        1.0
    } else {
        hex_dsp::Decibels::new(f64::from(db))
            .and_then(hex_dsp::Decibels::linear_amplitude)
            .map_or(1.0, hex_dsp::LinearAmplitude::value)
    }
}

impl CompressorSettings {
    fn check_inline(&self) {
        let Self {
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
            knee_db,
            makeup_db,
            dry_wet,
            detector,
            mode,
            envelope,
            auto_release,
            auto_makeup,
            lookahead,
            sidechain_gain_db,
            sidechain_mix,
            sidechain_eq_mode,
            sidechain_eq_freq_hz,
            sidechain_eq_q,
            attack_curve,
            release_curve,
            hold_ms,
            range_db,
        } = self;
        let _: [&f32; 13] = [
            hold_ms,
            range_db,
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
            knee_db,
            makeup_db,
            dry_wet,
            sidechain_gain_db,
            sidechain_mix,
            sidechain_eq_freq_hz,
            sidechain_eq_q,
        ];
        let _: &Detector = detector;
        let _: &CompressorMode = mode;
        let _: &EnvelopeMode = envelope;
        let _: [&bool; 2] = [auto_release, auto_makeup];
        let _: &Lookahead = lookahead;
        let _: &SidechainEqMode = sidechain_eq_mode;
        let _: [&BallisticsCurve; 2] = [attack_curve, release_curve];
    }
}

impl PreparedCompressor {
    pub(super) fn new(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut admitted = [false; PARAM_COUNT];
        for &id in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, id)?;
            binding.semantics.validate(binding.descriptor)?;
            if !binding.declares_arrangement_automation() {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            let index = BINDINGS
                .iter()
                .position(|b| b.descriptor.id == id)
                .ok_or(DeviceContractError::UnknownParameter)?;
            admitted[index] = true;
        }
        let settings = decode(state)?;
        Ok(Self {
            admitted,
            settings,
            sample_rate,
            attack_alpha: time_alpha(settings.attack_ms, sample_rate),
            release_alpha: time_alpha(settings.release_ms, sample_rate),
            gain_alpha: hex_dsp::one_pole_pole(sample_rate, GAIN_SMOOTH_MS * 0.001)
                .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            rms_alpha: hex_dsp::one_pole_pole(sample_rate, RMS_INTEGRATION_SECONDS)
                .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            auto_release_alpha: hex_dsp::one_pole_pole(
                sample_rate,
                AUTO_RELEASE_INTEGRATION_SECONDS,
            )
            .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            sidechain_gain_linear: db_to_linear(settings.sidechain_gain_db),
            lookahead_frames: settings.lookahead.frames(sample_rate),
            ballistics_coeffs: BallisticsCoeffs::new(
                sample_rate,
                settings.attack_ms,
                settings.release_ms,
            ),
        })
    }
    fn check_inline(&self) {
        let Self {
            admitted,
            settings,
            sample_rate,
            attack_alpha,
            release_alpha,
            gain_alpha,
            rms_alpha,
            auto_release_alpha,
            sidechain_gain_linear,
            lookahead_frames,
            ballistics_coeffs,
        } = self;
        settings.check_inline();
        let _: &[bool; PARAM_COUNT] = admitted;
        let _: [&u32; 2] = [sample_rate, lookahead_frames];
        let _: &BallisticsCoeffs = ballistics_coeffs;
        let _: [&f64; 6] = [
            attack_alpha,
            release_alpha,
            gain_alpha,
            rms_alpha,
            auto_release_alpha,
            sidechain_gain_linear,
        ];
    }
    pub(super) fn supports(&self, id: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == id)
            .is_some_and(|i| self.admitted[i])
    }
}

impl CompressorRuntime {
    pub(super) fn check_inline_ownership(&self) {
        let Self {
            base,
            controls,
            settings,
            sample_rate,
            attack_alpha,
            release_alpha,
            gain_alpha,
            rms_alpha,
            auto_release_alpha,
            sidechain_gain_linear,
            lookahead_frames,
            ballistics_coeffs,
            energy,
            detector_ramp,
            envelope,
            log_envelope_db,
            auto_release_env_db,
            gain_db,
            makeup_db_smoothed,
            reduction_db,
            ballistics,
            hold,
            meter,
            mix_ramp,
            sidechain_eq,
            lookahead_pos,
            lookahead_buf,
        } = self;
        base.check_inline();
        controls.check_inline(CompressorSettings::check_inline);
        settings.check_inline();
        let _: &[f64; 2] = energy;
        let _: [&u32; 2] = [sample_rate, lookahead_frames];
        let _: [&hex_dsp::LinearRamp; 2] = [detector_ramp, mix_ramp];
        let _: &hex_lattice::DynamicsMeter = meter;
        let _: &SidechainEq = sidechain_eq;
        let _: &BallisticsCoeffs = ballistics_coeffs;
        let _: &GainBallistics = ballistics;
        let _: &super::runtime::DetectorHold = hold;
        let _: &usize = lookahead_pos;
        let _: &[StereoFrame; MAX_LOOKAHEAD_FRAMES] = lookahead_buf;
        let _: [&f64; 12] = [
            attack_alpha,
            release_alpha,
            gain_alpha,
            rms_alpha,
            auto_release_alpha,
            sidechain_gain_linear,
            envelope,
            log_envelope_db,
            auto_release_env_db,
            gain_db,
            makeup_db_smoothed,
            reduction_db,
        ];
    }

    #[inline]
    fn install_effective_settings(&mut self, settings: CompressorSettings) {
        let was_custom = self.uses_custom_ballistics();
        let will_be_custom = settings.attack_curve != BallisticsCurve::Exponential
            || settings.release_curve != BallisticsCurve::Exponential;
        if settings.attack_ms != self.settings.attack_ms {
            self.attack_alpha = time_alpha(settings.attack_ms, self.sample_rate);
            self.ballistics_coeffs
                .update_attack(self.sample_rate, settings.attack_ms);
        }
        if settings.release_ms != self.settings.release_ms {
            self.release_alpha = time_alpha(settings.release_ms, self.sample_rate);
            self.ballistics_coeffs
                .update_release(self.sample_rate, settings.release_ms);
        }
        if settings.dry_wet != self.settings.dry_wet {
            self.mix_ramp
                .retarget(f64::from(settings.dry_wet), self.sample_rate.div_ceil(200));
        }
        if settings.detector != self.settings.detector {
            self.detector_ramp.retarget(
                f64::from(settings.detector == Detector::Rms),
                self.sample_rate.div_ceil(200),
            );
        }
        if settings.sidechain_gain_db != self.settings.sidechain_gain_db {
            self.sidechain_gain_linear = db_to_linear(settings.sidechain_gain_db);
        }
        if settings.sidechain_eq_mode != self.settings.sidechain_eq_mode
            || settings.sidechain_eq_freq_hz != self.settings.sidechain_eq_freq_hz
            || settings.sidechain_eq_q != self.settings.sidechain_eq_q
        {
            self.sidechain_eq.update(
                settings.sidechain_eq_mode,
                settings.sidechain_eq_freq_hz,
                settings.sidechain_eq_q,
                self.sample_rate,
            );
        }
        if self.settings.envelope == EnvelopeMode::Linear
            && settings.envelope == EnvelopeMode::Logarithmic
        {
            self.log_envelope_db = linear_amplitude_to_clamped_db(self.envelope);
        }
        if !was_custom && will_be_custom {
            self.ballistics
                .sync_from_applied_gr((-self.reduction_db).max(0.0), self.auto_release_env_db);
            self.makeup_db_smoothed = (self.gain_db - self.reduction_db).clamp(-24.0, 48.0);
        } else if was_custom && !will_be_custom {
            self.reduction_db = -self.ballistics.applied_gr_db();
            self.gain_db = self.reduction_db + self.makeup_db_smoothed;
        }
        self.settings = settings;
    }

    pub(super) fn apply_values(
        &mut self,
        values: &dyn NativeParameterAutomation,
        resolved: &mut crate::parameter_binding::Resolved<PARAM_COUNT>,
        offset: usize,
    ) -> Result<(), DeviceContractError> {
        let Some(next) = self.controls.sample(&BINDINGS, resolved, values, offset)? else {
            return Ok(());
        };
        let settings = next.effective();
        self.controls.install(next);
        self.install_effective_settings(settings);
        Ok(())
    }

    pub(super) fn apply_single_varying_first(
        &mut self,
        resolved: &mut crate::parameter_binding::Resolved<PARAM_COUNT>,
        varying_slot: usize,
        value: Option<ParameterValue>,
    ) -> Result<(), DeviceContractError> {
        let Some(next) =
            self.controls
                .sample_single_varying(&BINDINGS, resolved, varying_slot, value)?
        else {
            return Ok(());
        };
        let settings = next.effective();
        self.controls.install(next);
        self.install_effective_settings(settings);
        Ok(())
    }

    pub(super) fn apply_single_varying_next(
        &mut self,
        resolved: &mut crate::parameter_binding::Resolved<PARAM_COUNT>,
        varying_slot: usize,
        value: Option<ParameterValue>,
    ) -> Result<(), DeviceContractError> {
        if let Some(slot_idx) = self.controls.update_initialized_single_varying(
            &BINDINGS,
            resolved,
            varying_slot,
            value,
        )? {
            let settings = *self.controls.effective_ref();
            let was_custom = self.uses_custom_ballistics();
            let will_be_custom = settings.attack_curve != BallisticsCurve::Exponential
                || settings.release_curve != BallisticsCurve::Exponential;
            match slot_idx {
                2 => {
                    self.attack_alpha = time_alpha(settings.attack_ms, self.sample_rate);
                    self.ballistics_coeffs
                        .update_attack(self.sample_rate, settings.attack_ms);
                }
                3 => {
                    self.release_alpha = time_alpha(settings.release_ms, self.sample_rate);
                    self.ballistics_coeffs
                        .update_release(self.sample_rate, settings.release_ms);
                }
                6 => self
                    .mix_ramp
                    .retarget(f64::from(settings.dry_wet), self.sample_rate.div_ceil(200)),
                7 => self.detector_ramp.retarget(
                    f64::from(settings.detector == Detector::Rms),
                    self.sample_rate.div_ceil(200),
                ),
                13 => self.sidechain_gain_linear = db_to_linear(settings.sidechain_gain_db),
                15..=17 => self.sidechain_eq.update(
                    settings.sidechain_eq_mode,
                    settings.sidechain_eq_freq_hz,
                    settings.sidechain_eq_q,
                    self.sample_rate,
                ),
                _ => {}
            }
            if self.settings.envelope == EnvelopeMode::Linear
                && settings.envelope == EnvelopeMode::Logarithmic
            {
                self.log_envelope_db = linear_amplitude_to_clamped_db(self.envelope);
            }
            if !was_custom && will_be_custom {
                self.ballistics
                    .sync_from_applied_gr((-self.reduction_db).max(0.0), self.auto_release_env_db);
                self.makeup_db_smoothed = (self.gain_db - self.reduction_db).clamp(-24.0, 48.0);
            } else if was_custom && !will_be_custom {
                self.reduction_db = -self.ballistics.applied_gr_db();
                self.gain_db = self.reduction_db + self.makeup_db_smoothed;
            }
            self.settings = settings;
        }
        Ok(())
    }

    #[inline(never)]
    fn try_process_varying_threshold_peak_compress(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<PARAM_COUNT>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        bypassed: bool,
        meter: &mut super::CompressorBlockMeter,
    ) -> Result<bool, DeviceContractError> {
        if bypassed
            || !self.can_use_legacy_detector()
            || self.uses_custom_ballistics()
            || self.lookahead_frames != 0
            || !self.detector_ramp.is_settled()
            || !self.mix_ramp.is_settled()
            || self.settings.sidechain_eq_mode != SidechainEqMode::Off
            || self.settings.auto_release
            || self.settings.auto_makeup
            || (self.settings.sidechain_mix != 0.0 && self.settings.sidechain_mix != 1.0)
            || self.detector_ramp.value() != 0.0
            || self.sidechain_gain_linear != 1.0
            || self.mix_ramp.value() != 1.0
            || self.settings.mode != CompressorMode::Compress
        {
            return Ok(false);
        }
        let thresh_desc = BINDINGS[0].descriptor;
        let base_threshold = f64::from(self.base.settings.threshold_db);
        let mut thresholds = [0.0_f64; 256];
        thresholds[0] = f64::from(self.settings.threshold_db);
        for (dst, &val) in thresholds[1..frames.len()]
            .iter_mut()
            .zip(&lane_values[1..frames.len()])
        {
            match val {
                Some(v) => {
                    if thresh_desc.validate(v).is_err() {
                        return Ok(false);
                    }
                    let ParameterValue::Float(f) = v else {
                        return Ok(false);
                    };
                    *dst = f64::from(f);
                }
                None => *dst = base_threshold,
            }
        }
        let ratio_slope = 1.0 / f64::from(self.settings.ratio) - 1.0;
        let knee_db = f64::from(self.settings.knee_db);
        let effective_makeup_db = f64::from(self.settings.makeup_db);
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
        let coeffs = SettledVaryingCoeffs {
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
            ratio_slope,
            knee_db,
            effective_makeup_db,
        };
        let mut state = SettledPeakState {
            energy0: self.energy[0],
            energy1: self.energy[1],
            envelope: self.envelope,
            log_envelope_db: self.log_envelope_db,
            auto_release_env_db: self.auto_release_env_db,
            gain_db: self.gain_db,
            reduction_db: self.reduction_db,
            max_neg_reduction_db: f64::NEG_INFINITY,
            max_envelope: f64::NEG_INFINITY,
            max_log_envelope_db: meter.max_log_envelope_db,
        };
        let mut scratch = CompressorBlockScratch::default();
        meter.has_frames = true;
        if self.settings.envelope == EnvelopeMode::Logarithmic {
            process_settled_peak_compress_varying_threshold::<true>(
                frames,
                &thresholds[..frames.len()],
                coeffs,
                &mut state,
                &mut scratch,
            );
            meter.max_log_envelope_db = state.max_log_envelope_db;
        } else {
            process_settled_peak_compress_varying_threshold::<false>(
                frames,
                &thresholds[..frames.len()],
                coeffs,
                &mut state,
                &mut scratch,
            );
            meter.post_input_peak = meter.post_input_peak.max(state.max_envelope as f32);
        }
        meter.peak_reduction_db = meter
            .peak_reduction_db
            .max(state.max_neg_reduction_db as f32);
        self.energy = [state.energy0, state.energy1];
        self.envelope = state.envelope;
        self.log_envelope_db = state.log_envelope_db;
        self.auto_release_env_db = state.auto_release_env_db;
        self.gain_db = state.gain_db;
        self.reduction_db = state.reduction_db;
        if let Some(&last_val) = lane_values[1..frames.len()].last() {
            self.apply_single_varying_next(resolved, varying_slot, last_val)?;
        }
        Ok(true)
    }

    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            self.apply_values(values, &mut resolved, 0)?;
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        let mut meter = super::CompressorBlockMeter::new();
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                self.apply_single_varying_first(&mut resolved, varying_slot, first)?;
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            self.apply_single_varying_first(&mut resolved, varying_slot, first)?;
            let frame_count = frames.len();
            if varying_id == parameter::THRESHOLD
                && self.try_process_varying_threshold_peak_compress(
                    frames,
                    &mut resolved,
                    varying_slot,
                    &lane_values[..frame_count],
                    bypassed,
                    &mut meter,
                )?
            {
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            let key0 = frames[0];
            self.process_frame_metered(&mut frames[0], key0, bypassed, &mut meter);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                self.apply_single_varying_next(&mut resolved, varying_slot, lane_values[offset])?;
                self.process_frame_metered(frame, *frame, bypassed, &mut meter);
            }
            meter.finish(&mut self.meter, bypassed);
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.apply_values(values, &mut resolved, offset)?;
            self.process_frame_metered(frame, *frame, bypassed, &mut meter);
        }
        meter.finish(&mut self.meter, bypassed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice::EMPTY_DEVICE_RESOURCES as R;
    struct Values {
        ids: Vec<ParameterId>,
        value: Option<ParameterValue>,
    }
    impl NativeParameterAutomation for Values {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            self.value
        }
    }
    #[test]
    fn all_controls_match_established_state_handoff_pcm_and_fallback() {
        let base = COMPRESSOR_DEFINITION.default_state().unwrap();
        for (id, value) in [
            (parameter::THRESHOLD, ParameterValue::Float(-30.0)),
            (parameter::RATIO, ParameterValue::Float(10.0)),
            (parameter::ATTACK, ParameterValue::Float(1.0)),
            (parameter::RELEASE, ParameterValue::Float(10.0)),
            (parameter::KNEE, ParameterValue::Float(12.0)),
            (parameter::MAKEUP, ParameterValue::Float(12.0)),
            (parameter::DRY_WET, ParameterValue::Float(0.25)),
            (parameter::DETECTOR, ParameterValue::Choice(1)),
        ] {
            let mut dynamic = PreparedCompressor::new(&base, 8000, &[id])
                .unwrap()
                .create_runtime();
            let mut prior = PreparedCompressor::new(&base, 8000, &[])
                .unwrap()
                .create_runtime();
            let mut a = [[0.5, -0.25]; 137];
            let mut b = a;
            dynamic.process_block(&mut a, &R);
            prior.process_block(&mut b, &R);
            assert_eq!(a, b);
            let state = COMPRESSOR_DEFINITION
                .patch_parameter(&base, id, value)
                .unwrap();
            let mut reference = PreparedCompressor::new(&state, 8000, &[])
                .unwrap()
                .create_runtime();
            reference.copy_history_from(prior.as_ref());
            let mut values = Values {
                ids: vec![id],
                value: Some(value),
            };
            let signal: Vec<_> = (0..800)
                .map(|i| if i < 400 { [0.5, -0.25] } else { [0.02, -0.01] })
                .collect();
            let mut actual = signal.clone();
            let mut expected = signal;
            reference.process_block(&mut expected, &R);
            for block in actual.chunks_mut(13) {
                dynamic
                    .process_block_with_automation(block, None, &values, &R)
                    .unwrap();
            }
            assert_eq!(actual, expected, "parameter {}", id.value());
            let mut fallback = PreparedCompressor::new(&base, 8000, &[])
                .unwrap()
                .create_runtime();
            fallback.copy_history_from(reference.as_ref());
            values.value = None;
            let mut actual = [[0.2, -0.1]; 99];
            let mut expected = actual;
            dynamic
                .process_block_with_automation(&mut actual, None, &values, &R)
                .unwrap();
            fallback.process_block(&mut expected, &R);
            assert_eq!(actual, expected, "fallback {}", id.value());
        }
    }
    struct Dense {
        ids: Vec<ParameterId>,
        start: usize,
        changing: bool,
    }
    impl NativeParameterAutomation for Dense {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let descriptor = BINDINGS.iter().find(|b| b.descriptor.id == id)?.descriptor;
            let frame = self.start + offset;
            match descriptor.kind {
                ParameterKind::Choice { labels } => {
                    Some(ParameterValue::Choice(if self.changing {
                        ((frame / 17) % labels.len()) as u32
                    } else {
                        1.min(labels.len().saturating_sub(1)) as u32
                    }))
                }
                ParameterKind::Bool => Some(ParameterValue::Bool(if self.changing {
                    (frame / 17) % 2 == 1
                } else {
                    true
                })),
                ParameterKind::Float { min, max, .. } if self.changing => {
                    let fraction = ((frame * 7 + id.value() as usize * 3) % 65) as f32 / 64.0;
                    Some(ParameterValue::Float(min + (max - min) * fraction))
                }
                _ => Some(descriptor.default),
            }
        }
    }
    fn automatable_ids() -> Vec<ParameterId> {
        BINDINGS
            .iter()
            .filter(|b| b.declares_arrangement_automation())
            .map(|b| b.descriptor.id)
            .collect()
    }
    #[test]
    fn all_automatable_dense_controls_match_canonical_pcm_at_both_rates() {
        let ids = automatable_ids();
        assert_eq!(ids.len(), 21);
        let mut values = Dense {
            ids: ids.clone(),
            start: 0,
            changing: true,
        };
        let state = COMPRESSOR_DEFINITION.default_state().unwrap();
        for rate in [8000, 96000] {
            let prepared = PreparedCompressor::new(&state, rate, &ids).unwrap();
            let mut actual = prepared.create_runtime();
            let mut split = prepared.create_runtime();
            let mut reference = PreparedCompressor::new(&state, rate, &[])
                .unwrap()
                .create_runtime();
            let mut input: Vec<_> = (0..128)
                .map(|i| {
                    if i % 17 < 4 {
                        [0.8, -0.4]
                    } else {
                        [0.05, -0.1]
                    }
                })
                .collect();
            let mut expected = input.clone();
            let mut partitioned = input.clone();
            values.start = 0;
            actual
                .process_block_with_automation(&mut input, None, &values, &R)
                .unwrap();
            for (offset, block) in partitioned.chunks_mut(13).enumerate() {
                values.start = offset * 13;
                split
                    .process_block_with_automation(block, None, &values, &R)
                    .unwrap();
            }
            assert_eq!(input, partitioned);
            values.start = 0;
            for (offset, frame) in expected.iter_mut().enumerate() {
                let mut changed = state.clone();
                for &id in &ids {
                    changed = COMPRESSOR_DEFINITION
                        .patch_parameter(&changed, id, values.value_at(id, offset).unwrap())
                        .unwrap();
                }
                let mut next = PreparedCompressor::new(&changed, rate, &[])
                    .unwrap()
                    .create_runtime();
                next.copy_history_from(reference.as_ref());
                next.process_block(std::slice::from_mut(frame), &R);
                reference = next;
            }
            assert_eq!(input, expected);
            assert!(input.iter().flatten().all(|v| v.is_finite()));
        }
    }
    #[test]
    fn detector_choices_keep_warm_histories_across_both_directions_and_bad_values() {
        let base = COMPRESSOR_DEFINITION.default_state().unwrap();
        for rate in [8000, 96000] {
            let mut actual = PreparedCompressor::new(&base, rate, &[parameter::DETECTOR])
                .unwrap()
                .create_runtime();
            let mut reference = PreparedCompressor::new(&base, rate, &[])
                .unwrap()
                .create_runtime();
            let mut warm = [[0.8, -0.1]; 137];
            let mut other = warm;
            actual.process_block(&mut warm, &R);
            reference.process_block(&mut other, &R);
            for choice in [1, 0, 1, 0] {
                let values = Values {
                    ids: vec![parameter::DETECTOR],
                    value: Some(ParameterValue::Choice(choice)),
                };
                let changed = COMPRESSOR_DEFINITION
                    .patch_parameter(&base, parameter::DETECTOR, ParameterValue::Choice(choice))
                    .unwrap();
                let mut next = PreparedCompressor::new(&changed, rate, &[])
                    .unwrap()
                    .create_runtime();
                next.copy_history_from(reference.as_ref());
                let mut output: Vec<_> = (0..83)
                    .map(|i| {
                        if i % 13 < 3 {
                            [0.8, -0.4]
                        } else {
                            [0.01, -0.1]
                        }
                    })
                    .collect();
                let mut expected = output.clone();
                actual
                    .process_block_with_automation(&mut output, None, &values, &R)
                    .unwrap();
                next.process_block(&mut expected, &R);
                assert_eq!(output, expected);
                reference = next;
            }
            for invalid in [ParameterValue::Choice(2), ParameterValue::Float(1.0)] {
                let values = Values {
                    ids: vec![parameter::DETECTOR],
                    value: Some(invalid),
                };
                let mut frame = [[0.5; 2]];
                assert!(
                    actual
                        .process_block_with_automation(&mut frame, None, &values, &R)
                        .is_err()
                );
                assert_eq!(frame, [[0.5; 2]]);
            }
        }
    }
    #[test]
    #[ignore = "release-only targeted delivery microbenchmark"]
    fn compressor_delivery_cost() {
        use std::{hint::black_box, time::Instant};
        assert!(!black_box(cfg!(debug_assertions)), "run with --release");
        let state = COMPRESSOR_DEFINITION.default_state().unwrap();
        let ids = automatable_ids();
        for mode in 0..3 {
            let source = Dense {
                ids: ids.clone(),
                start: 0,
                changing: mode == 2,
            };
            let mut room =
                PreparedCompressor::new(&state, 48000, if mode == 0 { &[] } else { &ids })
                    .unwrap()
                    .create_runtime();
            let mut block = [[0.5, -0.25]; 128];
            let mut run = || {
                for _ in 0..128 {
                    block.fill([0.5, -0.25]);
                    if mode == 0 {
                        room.process_block(&mut block, &R)
                    } else {
                        room.process_block_with_automation(&mut block, None, &source, &R)
                            .unwrap()
                    };
                    black_box(&block);
                }
            };
            for _ in 0..4 {
                run();
            }
            let mut samples = [0.0; 7];
            for sample in &mut samples {
                let start = Instant::now();
                run();
                *sample = start.elapsed().as_nanos() as f64 / 16384.0;
            }
            samples.sort_by(f64::total_cmp);
            eprintln!(
                "mode={mode} rate=48000 block=128 frames=16384 warmup=4 repeats=7 median_ns_per_frame={:.3}",
                samples[3]
            );
        }
    }
    #[test]
    fn metadata_mapping_and_invalid_delivery_are_explicit_and_atomic() {
        let state = COMPRESSOR_DEFINITION.default_state().unwrap();
        for binding in &BINDINGS {
            binding.semantics.validate(binding.descriptor).unwrap();
            let expected = binding.descriptor.id != parameter::LOOKAHEAD;
            assert_eq!(
                COMPRESSOR_DEFINITION
                    .supports_parameter_automation(&state, binding.descriptor.id)
                    .unwrap(),
                expected
            );
        }
        assert!(PreparedCompressor::new(&state, 8000, &[parameter::LOOKAHEAD]).is_err());
        assert!(PreparedCompressor::new(&state, 8000, &[parameter::DETECTOR]).is_ok());
        assert!(
            PreparedCompressor::new(&state, 8000, &[parameter::RATIO, parameter::RATIO]).is_err()
        );
        let attack = &BINDINGS[2];
        let ParameterValue::Float(mid) = attack
            .semantics
            .normalization
            .denormalize(attack.descriptor, 0.5)
            .unwrap()
        else {
            panic!("attack");
        };
        assert!((mid - 10.0_f32.sqrt()).abs() < 1e-5);
        let prepared = PreparedCompressor::new(&state, 8000, &[parameter::RATIO]).unwrap();
        let mut actual = prepared.create_runtime();
        let mut reference = prepared.create_runtime();
        let mut bad = Values {
            ids: vec![parameter::RATIO],
            value: Some(ParameterValue::Float(f32::NAN)),
        };
        let mut output = [[0.5; 2]; 5];
        assert!(
            actual
                .process_block_with_automation(&mut output, None, &bad, &R)
                .is_err()
        );
        assert_eq!(output, [[0.5; 2]; 5]);
        bad.value = Some(ParameterValue::Float(2.0));
        let mut expected = output;
        actual
            .process_block_with_automation(&mut output, None, &bad, &R)
            .unwrap();
        reference
            .process_block_with_automation(&mut expected, None, &bad, &R)
            .unwrap();
        assert_eq!(output, expected);
    }
    #[test]
    fn automated_history_bypass_and_auxiliary_keep_the_original_detector() {
        let state = COMPRESSOR_DEFINITION.default_state().unwrap();
        let prepared = PreparedCompressor::new(&state, 8000, &[parameter::DETECTOR]).unwrap();
        let values = Values {
            ids: vec![parameter::DETECTOR],
            value: Some(ParameterValue::Choice(1)),
        };
        let mut source = prepared.create_runtime();
        source
            .process_block_with_automation(&mut [[0.5; 2]; 19], None, &values, &R)
            .unwrap();
        let mut copied = prepared.create_runtime();
        copied.copy_history_from(source.as_ref());
        let mut bypassed = prepared.create_runtime();
        bypassed.copy_history_from(source.as_ref());
        let mut a = [[0.5; 2]; 13];
        let mut b = a;
        source
            .process_block_with_automation(&mut a, None, &values, &R)
            .unwrap();
        copied
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
        b.fill([0.5; 2]);
        bypassed
            .process_bypassed_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(b, [[0.5; 2]; 13]);
        a.fill([0.5; 2]);
        source
            .process_block_with_automation(&mut a, None, &values, &R)
            .unwrap();
        bypassed
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
        let mut aux = prepared.create_runtime();
        let mut self_key = prepared.create_runtime();
        let mut a = [[0.5; 2]; 13];
        let mut b = a;
        let key = a;
        aux.process_block_with_auxiliary(
            StereoAuxiliaryBlock::new(&mut a, Some(&key), &mut [], 13).unwrap(),
            None,
            Some(&values),
            false,
            &R,
        )
        .unwrap();
        self_key
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
    }
    #[test]
    fn canonical_mode_and_base_changes_reach_a_runtime_with_an_unchanged_lane() {
        let base = COMPRESSOR_DEFINITION.default_state().unwrap();
        let values = Values {
            ids: vec![parameter::MAKEUP],
            value: Some(ParameterValue::Float(6.0)),
        };
        let mut source = PreparedCompressor::new(&base, 8000, &values.ids)
            .unwrap()
            .create_runtime();
        source
            .process_block_with_automation(&mut [[0.5; 2]; 83], None, &values, &R)
            .unwrap();
        let changed = COMPRESSOR_DEFINITION
            .patch_parameter(&base, parameter::DETECTOR, ParameterValue::Choice(1))
            .unwrap();
        let changed = COMPRESSOR_DEFINITION
            .patch_parameter(&changed, parameter::DRY_WET, ParameterValue::Float(0.25))
            .unwrap();
        let mut candidate = PreparedCompressor::new(&changed, 8000, &values.ids)
            .unwrap()
            .create_runtime();
        candidate.copy_history_from(source.as_ref());
        let reference_state = COMPRESSOR_DEFINITION
            .patch_parameter(&changed, parameter::MAKEUP, ParameterValue::Float(6.0))
            .unwrap();
        let mut reference = PreparedCompressor::new(&reference_state, 8000, &[])
            .unwrap()
            .create_runtime();
        reference.copy_history_from(source.as_ref());
        let mut actual = [[0.01; 2]; 199];
        let mut expected = actual;
        candidate
            .process_block_with_automation(&mut actual, None, &values, &R)
            .unwrap();
        reference.process_block(&mut expected, &R);
        assert_eq!(actual, expected);
        candidate.reset();
        let mut fresh = PreparedCompressor::new(&changed, 8000, &[])
            .unwrap()
            .create_runtime();
        let absent = Values {
            ids: vec![],
            value: None,
        };
        actual.fill([0.1; 2]);
        expected = actual;
        candidate
            .process_block_with_automation(&mut actual, None, &absent, &R)
            .unwrap();
        fresh.process_block(&mut expected, &R);
        assert_eq!(actual, expected);
    }

    struct LaneAutomation {
        ids: Vec<ParameterId>,
        values: Vec<Vec<Option<ParameterValue>>>,
        advertise_constant: bool,
    }

    impl NativeParameterAutomation for LaneAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let idx = self.ids.iter().position(|&p| p == id)?;
            self.values[idx][offset]
        }
        fn constant_block_values(
            &self,
            _frames: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            if !self.advertise_constant {
                return Ok(false);
            }
            for (slot, lane) in output.iter_mut().zip(&self.values) {
                *slot = lane[0];
            }
            Ok(true)
        }
    }

    #[test]
    fn constant_block_single_varying_and_deferred_log_meter_match_scalar_bit_for_bit() {
        let base = COMPRESSOR_DEFINITION.default_state().unwrap();
        let state = COMPRESSOR_DEFINITION
            .patch_parameter(&base, parameter::ENVELOPE, ParameterValue::Choice(1))
            .unwrap();
        let params = [parameter::THRESHOLD, parameter::ENVELOPE];
        let prepared = PreparedCompressor::new(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.6,
                    (i as f32 * 0.19).cos() * 0.55,
                ]
            })
            .collect();

        // 1. Constant-block fast path in Log envelope vs scalar fallback (PCM + meter bit-identical).
        let const_fast = LaneAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(-18.0)); input.len()],
                vec![Some(ParameterValue::Choice(1)); input.len()],
            ],
            advertise_constant: true,
        };
        let const_scalar = LaneAutomation {
            ids: params.to_vec(),
            values: const_fast.values.clone(),
            advertise_constant: false,
        };
        let mut rt_fast = prepared.create_runtime();
        let mut rt_scalar = prepared.create_runtime();
        let mut out_fast = input.clone();
        let mut out_scalar = input.clone();
        rt_fast
            .process_block_with_automation(&mut out_fast, None, &const_fast, &R)
            .unwrap();
        rt_scalar
            .process_block_with_automation(&mut out_scalar, None, &const_scalar, &R)
            .unwrap();
        assert_eq!(out_fast, out_scalar);
        assert_eq!(
            rt_fast.take_dynamics_meter(),
            rt_scalar.take_dynamics_meter()
        );

        // 2. Single-varying-lane on THRESHOLD and on mid-block ENVELOPE toggle with auxiliary key.
        let key: Vec<StereoFrame> = (0..input.len())
            .map(|i| [(i as f32 * 0.09).sin() * 0.7; 2])
            .collect();
        for vary_envelope in [false, true] {
            let varying = LaneAutomation {
                ids: params.to_vec(),
                values: if vary_envelope {
                    vec![
                        vec![Some(ParameterValue::Float(-20.0)); input.len()],
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Choice(u32::from(i >= 64))))
                            .collect(),
                    ]
                } else {
                    vec![
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(-24.0 + 12.0 * i as f32 / 128.0)))
                            .collect(),
                        vec![Some(ParameterValue::Choice(1)); input.len()],
                    ]
                },
                advertise_constant: false,
            };
            let mut rt_single = prepared.create_runtime();
            let mut rt_ref = prepared.create_runtime();
            let mut out_single = input.clone();
            let mut out_ref = input.clone();
            let mut scratch = [[0.0f32; 2]; 128];
            rt_single
                .process_block_with_auxiliary(
                    StereoAuxiliaryBlock::new(&mut out_single, Some(&key), &mut scratch, 256)
                        .unwrap(),
                    None,
                    Some(&varying),
                    false,
                    &R,
                )
                .unwrap();
            for (i, frame) in out_ref.iter_mut().enumerate() {
                let one = LaneAutomation {
                    ids: params.to_vec(),
                    values: vec![vec![varying.values[0][i]], vec![varying.values[1][i]]],
                    advertise_constant: false,
                };
                rt_ref
                    .process_block_with_auxiliary(
                        StereoAuxiliaryBlock::new(
                            std::slice::from_mut(frame),
                            Some(std::slice::from_ref(&key[i])),
                            &mut scratch,
                            256,
                        )
                        .unwrap(),
                        None,
                        Some(&one),
                        false,
                        &R,
                    )
                    .unwrap();
            }
            assert_eq!(out_single, out_ref, "vary_envelope={vary_envelope}");
            assert_eq!(
                rt_single.take_dynamics_meter(),
                rt_ref.take_dynamics_meter(),
                "vary_envelope={vary_envelope}"
            );
        }

        // 3. Constant-block automated silence matches scalar silent PCM + meter bit-for-bit.
        let mut rt_s_fast = prepared.create_runtime();
        let mut rt_s_scalar = prepared.create_runtime();
        let mut s_fast = vec![[0.0f32; 2]; input.len()];
        let mut s_scalar = s_fast.clone();
        rt_s_fast
            .process_block_with_automation(&mut s_fast, None, &const_fast, &R)
            .unwrap();
        rt_s_scalar
            .process_block_with_automation(&mut s_scalar, None, &const_scalar, &R)
            .unwrap();
        assert_eq!(s_fast, s_scalar);
        assert_eq!(
            rt_s_fast.take_dynamics_meter(),
            rt_s_scalar.take_dynamics_meter()
        );
    }

    #[test]
    fn varying_threshold_chunked_peak_compress_matches_scalar_oracle_bit_exact() {
        let base = COMPRESSOR_DEFINITION.default_state().unwrap();
        let input: Vec<StereoFrame> = (0..131)
            .map(|i| {
                let amp = if i < 30 {
                    0.000_05
                } else if i < 70 {
                    0.65
                } else {
                    0.18
                };
                [(i as f32 * 0.13).sin() * amp, (i as f32 * 0.19).cos() * amp]
            })
            .collect();
        for env_choice in [0_u32, 1] {
            for knee in [0.0_f32, 6.0] {
                let state = COMPRESSOR_DEFINITION
                    .patch_parameter(
                        &base,
                        parameter::ENVELOPE,
                        ParameterValue::Choice(env_choice),
                    )
                    .and_then(|s| {
                        COMPRESSOR_DEFINITION.patch_parameter(
                            &s,
                            parameter::KNEE,
                            ParameterValue::Float(knee),
                        )
                    })
                    .unwrap();
                let prep =
                    PreparedCompressor::new(&state, 48_000, &[parameter::THRESHOLD]).unwrap();
                let mut rt_fast = prep.create_runtime();
                let mut rt_ref = prep.create_runtime();
                let lane = LaneAutomation {
                    ids: vec![parameter::THRESHOLD],
                    values: vec![
                        (0..input.len())
                            .map(|i| {
                                if i == 64 {
                                    None
                                } else {
                                    Some(ParameterValue::Float(-36.0 + 30.0 * i as f32 / 131.0))
                                }
                            })
                            .collect(),
                    ],
                    advertise_constant: false,
                };
                let mut out_fast = input.clone();
                let mut out_ref = input.clone();
                rt_fast
                    .process_block_with_automation(&mut out_fast, None, &lane, &R)
                    .unwrap();
                for (i, frame) in out_ref.iter_mut().enumerate() {
                    let one = LaneAutomation {
                        ids: vec![parameter::THRESHOLD],
                        values: vec![vec![lane.values[0][i]]],
                        advertise_constant: false,
                    };
                    rt_ref
                        .process_block_with_automation(std::slice::from_mut(frame), None, &one, &R)
                        .unwrap();
                }
                for (idx, (&fa, &fb)) in out_fast.iter().zip(out_ref.iter()).enumerate() {
                    assert_eq!(
                        fa[0].to_bits(),
                        fb[0].to_bits(),
                        "env={env_choice} knee={knee} idx={idx} L"
                    );
                    assert_eq!(
                        fa[1].to_bits(),
                        fb[1].to_bits(),
                        "env={env_choice} knee={knee} idx={idx} R"
                    );
                }
                assert_eq!(
                    rt_fast.take_dynamics_meter(),
                    rt_ref.take_dynamics_meter(),
                    "meter env={env_choice} knee={knee}"
                );
                // Follow-up block verifies final threshold & controls state match bit-for-bit.
                let mut tail_a = input[..32].to_vec();
                let mut tail_b = tail_a.clone();
                rt_fast.process_block(&mut tail_a, &R);
                rt_ref.process_block(&mut tail_b, &R);
                assert_eq!(tail_a, tail_b, "tail env={env_choice} knee={knee}");
            }
        }
    }
}
