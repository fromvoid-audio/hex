//! Shared typed controls supply canonical targets; the existing compressor
//! alone owns detector, gain and mix smoothing. No authored curves are retained.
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
        } = self;
        let _: [&f32; 11] = [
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
        } = self;
        settings.check_inline();
        let _: &[bool; PARAM_COUNT] = admitted;
        let _: [&u32; 2] = [sample_rate, lookahead_frames];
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
            energy,
            detector_ramp,
            envelope,
            log_envelope_db,
            auto_release_env_db,
            gain_db,
            reduction_db,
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
        let _: &usize = lookahead_pos;
        let _: &[StereoFrame; MAX_LOOKAHEAD_FRAMES] = lookahead_buf;
        let _: [&f64; 11] = [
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
            reduction_db,
        ];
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
        if settings.attack_ms != self.settings.attack_ms {
            self.attack_alpha = time_alpha(settings.attack_ms, self.sample_rate);
        }
        if settings.release_ms != self.settings.release_ms {
            self.release_alpha = time_alpha(settings.release_ms, self.sample_rate);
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
        self.controls.install(next);
        self.settings = settings;
        Ok(())
    }
    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.apply_values(values, &mut resolved, offset)?;
            self.process_frame(frame, *frame, bypassed);
        }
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
        assert_eq!(ids.len(), 17);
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
}
