//! Borrowed canonical controls retarget the original 5 ms coefficient ramps.
//! Only changed coefficient groups perform bounded conversion; held targets
//! retain the original trajectory. No curves, clocks or resources are owned here.
use super::runtime::{ChunkCoreCoeffs, ChunkCoreOutputs};
use super::*;
impl OverdriveDefinition {
    /// Prepare an owned factory for the host’s closed constructor.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedOverdrive, DeviceContractError> {
        PreparedOverdrive::new(state, rate, parameters)
    }
}

impl PreparedOverdrive {
    pub(super) fn new(
        state: &NativeDeviceState,
        rate: u32,
        parameters: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        state.require_asset_free_processing()?;
        validate_rate(rate)?;
        if parameters.windows(2).any(|p| p[0] >= p[1]) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut admitted = [false; 6];
        for &id in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, id)?;
            binding.semantics.validate(binding.descriptor)?;
            admitted[index(id)?] = true;
        }
        hex_dsp::warm_ln_cosh_table();
        let settings = decode(state)?;
        let prepared = Self {
            settings,
            admitted,
            targets: targets(settings, rate),
            rate,
            kernel: Kernel::shared(),
        };
        prepared.check_inline_ownership();
        Ok(prepared)
    }
    fn check_inline_ownership(&self) {
        let Self {
            settings: Settings(values),
            admitted,
            targets,
            rate,
            kernel,
        } = self;
        let _: (&[f32; 6], &[bool; 6], &[f64; 6], &u32, &&'static Kernel) =
            (values, admitted, targets, rate, kernel);
    }

    pub(super) fn supports(&self, id: ParameterId) -> bool {
        index(id).is_ok_and(|i| self.admitted[i])
    }
}
impl OverdriveRuntime {
    pub(super) fn check_inline_ownership(&self) {
        let Self {
            base_targets,
            controls,
            ramps,
            rate,
            channels,
            envelope,
            attack,
            release,
            dc_pole,
            kernel,
            delay,
            delay_index,
            silent_frames,
        } = self;
        controls.check_inline(|Settings(values)| {
            let _: &[f32; 6] = values;
        });
        let _: (&[f64; 6], &[hex_dsp::LinearRamp; 6]) = (base_targets, ramps);
        let _: (&u32, &u32, &usize) = (rate, silent_frames, delay_index);
        let _: (
            &[f64; 2],
            &f64,
            &f64,
            &f64,
            &&'static Kernel,
            &[[f64; 3]; LATENCY_FRAMES],
        ) = (envelope, attack, release, dc_pole, kernel, delay);
        for Channel {
            high,
            low,
            oversampler,
            dc_in,
            dc_out,
            tone,
        } in channels
        {
            let _: (&[f64; 2], &[f64; 2], &Oversampler, &f64, &f64, &f64) =
                (high, low, oversampler, dc_in, dc_out, tone);
        }
    }

    fn apply_values(
        &mut self,
        values: &dyn hex_lattice::NativeParameterAutomation,
        resolved: &mut crate::parameter_binding::Resolved<6>,
        offset: usize,
    ) -> Result<(), DeviceContractError> {
        let Some(next) = self.controls.sample(&BINDINGS, resolved, values, offset)? else {
            return Ok(());
        };
        let settings = next.effective();
        let old = self.controls.effective();
        let mut target = self.ramps.map(hex_dsp::LinearRamp::target);
        if settings.0[..2] != old.0[..2] {
            let [hp, lp] = band_poles(settings, self.rate);
            target[0] = hp;
            target[1] = lp;
        }
        if settings.0[2] != old.0[2] {
            target[2] = drive_gain(settings.0[2]);
        }
        if settings.0[3] != old.0[3] {
            target[3] = tone_pole(settings.0[3], self.rate);
        }
        target[4] = f64::from(settings.0[4]);
        target[5] = f64::from(settings.0[5]);
        self.controls.install(next);
        if target
            .iter()
            .zip(&self.ramps)
            .any(|(&value, ramp)| value != ramp.target())
        {
            let frames = (self.rate / 200).max(1);
            for (ramp, value) in self.ramps.iter_mut().zip(target) {
                ramp.retarget(value, frames);
            }
        }
        Ok(())
    }
    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut scratch = OverdriveBlockScratch::default();
        self.process_automated_with_scratch(frames, values, bypassed, &mut scratch)
    }

    pub(super) fn process_automated_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
        scratch: &mut OverdriveBlockScratch,
    ) -> Result<(), DeviceContractError> {
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        if resolved.is_constant_block() {
            self.apply_values(values, &mut resolved, 0)?;
            self.process_block_settled_with_scratch(frames, bypassed, scratch);
            return Ok(());
        }
        if let Some((_, param_id)) = resolved.single_varying_lane()
            && (param_id == parameter::DRY_WET || param_id == parameter::DYNAMICS)
        {
            self.process_post_shaper_automated(frames, values, &mut resolved, bypassed, scratch)?;
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.apply_values(values, &mut resolved, offset)?;
            let original = *frame;
            self.frame(frame);
            if bypassed {
                *frame = original;
            }
        }
        Ok(())
    }

    fn process_post_shaper_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        resolved: &mut crate::parameter_binding::Resolved<6>,
        bypassed: bool,
        scratch: &mut OverdriveBlockScratch,
    ) -> Result<(), DeviceContractError> {
        let limit = self.rate * 4;
        let mut wet_l = [0.0_f64; BLOCK_CHUNK];
        let mut wet_r = [0.0_f64; BLOCK_CHUNK];
        let mut dry_l = [0.0_f64; BLOCK_CHUNK];
        let mut dry_r = [0.0_f64; BLOCK_CHUNK];
        let mut restore = [1.0_f64; BLOCK_CHUNK];
        let mut dyn_vals = [0.0_f64; BLOCK_CHUNK];
        let mut mix_vals = [0.0_f64; BLOCK_CHUNK];

        let mut chunk_start = 0_usize;
        for chunk in frames.chunks_mut(BLOCK_CHUNK) {
            let n = chunk.len();
            let near_flush = self.silent_frames.saturating_add(n as u32) >= limit;
            let all_finite = chunk.iter().all(|f| f[0].is_finite() && f[1].is_finite());
            if near_flush || !all_finite || !self.pre_shaper_ramps_settled() {
                for (j, frame) in chunk.iter_mut().enumerate() {
                    self.apply_values(values, resolved, chunk_start + j)?;
                    let original = *frame;
                    self.frame(frame);
                    if bypassed {
                        *frame = original;
                    }
                }
                chunk_start += n;
                continue;
            }

            // Apply and advance the first sample to confirm pre-shaper ramps stay settled
            // after any constant-lane update at offset 0.
            self.apply_values(values, resolved, chunk_start)?;
            if !self.pre_shaper_ramps_settled() {
                let original = chunk[0];
                self.frame(&mut chunk[0]);
                if bypassed {
                    chunk[0] = original;
                }
                for (j, frame) in chunk.iter_mut().enumerate().skip(1) {
                    self.apply_values(values, resolved, chunk_start + j)?;
                    let original = *frame;
                    self.frame(frame);
                    if bypassed {
                        *frame = original;
                    }
                }
                chunk_start += n;
                continue;
            }

            dyn_vals[0] = self.ramps[4].advance();
            mix_vals[0] = self.ramps[5].advance();
            for j in 1..n {
                self.apply_values(values, resolved, chunk_start + j)?;
                dyn_vals[j] = self.ramps[4].advance();
                mix_vals[j] = self.ramps[5].advance();
            }

            let hp = self.ramps[0].target();
            let lp = self.ramps[1].target();
            let drive = self.ramps[2].target();
            let tone = self.ramps[3].target();
            self.process_chunk_core(
                chunk,
                ChunkCoreCoeffs {
                    hp,
                    lp,
                    drive,
                    tone,
                    compute_restore: !bypassed,
                },
                ChunkCoreOutputs {
                    wet_l: &mut wet_l,
                    wet_r: &mut wet_r,
                    dry_l: &mut dry_l,
                    dry_r: &mut dry_r,
                    restore_out: &mut restore,
                },
                scratch,
            );
            if !bypassed {
                for i in 0..n {
                    let dynamics = dyn_vals[i];
                    let mix = mix_vals[i];
                    if mix == 0.0 {
                        chunk[i][0] = dry_l[i] as f32;
                        chunk[i][1] = dry_r[i] as f32;
                    } else {
                        let gain = 1.0 + dynamics * (restore[i] - 1.0);
                        let dry_mix = 1.0 - mix;
                        chunk[i][0] = (dry_l[i] * dry_mix + wet_l[i] * gain * mix) as f32;
                        chunk[i][1] = (dry_r[i] * dry_mix + wet_r[i] * gain * mix) as f32;
                    }
                }
            }
            chunk_start += n;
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
    impl hex_lattice::NativeParameterAutomation for Values {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            self.value
        }
    }
    #[test]
    fn all_six_controls_match_established_ramped_pcm_and_base_fallback() {
        let state = OVERDRIVE_DEFINITION.default_state().unwrap();
        for (id, value) in [
            (parameter::FREQUENCY, 500.0),
            (parameter::BANDWIDTH, 2.0),
            (parameter::DRIVE, 0.9),
            (parameter::TONE, 0.1),
            (parameter::DYNAMICS, 0.8),
            (parameter::DRY_WET, 0.0),
        ] {
            let mut actual = PreparedOverdrive::new(&state, 8000, &[id])
                .unwrap()
                .create_runtime();
            let mut old = PreparedOverdrive::new(&state, 8000, &[])
                .unwrap()
                .create_runtime();
            let mut a = [[0.15, -0.2]; 73];
            let mut b = a;
            actual.process_block(&mut a, &R);
            old.process_block(&mut b, &R);
            assert_eq!(a, b);
            let value = ParameterValue::Float(value);
            let changed = OVERDRIVE_DEFINITION
                .patch_parameter(&state, id, value)
                .unwrap();
            let mut reference = PreparedOverdrive::new(&changed, 8000, &[])
                .unwrap()
                .create_runtime();
            reference.copy_history_from(old.as_ref());
            let mut values = Values {
                ids: vec![id],
                value: Some(value),
            };
            let signal: Vec<_> = (0..513)
                .map(|i| {
                    let v = (i as f32 * 0.23).sin() * 0.2;
                    [v, -v * 0.3]
                })
                .collect();
            let mut output = signal.clone();
            let mut expected = signal;
            reference.process_block(&mut expected, &R);
            for block in output.chunks_mut(13) {
                actual
                    .process_block_with_automation(block, None, &values, &R)
                    .unwrap();
            }
            assert_eq!(output, expected, "control {}", id.value());
            let mut fallback = PreparedOverdrive::new(&state, 8000, &[])
                .unwrap()
                .create_runtime();
            fallback.copy_history_from(reference.as_ref());
            values.value = None;
            let mut a = [[0.13, -0.1]; 113];
            let mut b = a;
            actual
                .process_block_with_automation(&mut a, None, &values, &R)
                .unwrap();
            fallback.process_block(&mut b, &R);
            assert_eq!(a, b, "fallback {}", id.value());
        }
    }
    #[test]
    fn mapping_unprepared_and_invalid_targets_refuse_without_poisoning_history() {
        let state = OVERDRIVE_DEFINITION.default_state().unwrap();
        for b in &BINDINGS {
            b.semantics.validate(b.descriptor).unwrap();
            assert!(
                OVERDRIVE_DEFINITION
                    .supports_parameter_automation(&state, b.descriptor.id)
                    .unwrap()
            );
        }
        let frequency = &BINDINGS[0];
        let ParameterValue::Float(mid) = frequency
            .semantics
            .normalization
            .denormalize(frequency.descriptor, 0.5)
            .unwrap()
        else {
            panic!("frequency");
        };
        assert!((mid - 1000.0).abs() < 0.001);
        assert!(
            PreparedOverdrive::new(&state, 8000, &[parameter::DRIVE, parameter::FREQUENCY])
                .is_err()
        );
        assert!(PreparedOverdrive::new(&state, 8000, &[ParameterId::from_static(7)]).is_err());
        let prepared = PreparedOverdrive::new(&state, 8000, &[parameter::DRIVE]).unwrap();
        let mut actual = prepared.create_runtime();
        let mut reference = prepared.create_runtime();
        let mut values = Values {
            ids: vec![parameter::DRIVE],
            value: Some(ParameterValue::Float(f32::NAN)),
        };
        let mut a = [[0.1; 2]; 17];
        assert!(
            actual
                .process_block_with_automation(&mut a, None, &values, &R)
                .is_err()
        );
        assert_eq!(a, [[0.1; 2]; 17]);
        values.value = Some(ParameterValue::Float(0.9));
        let mut b = a;
        actual
            .process_block_with_automation(&mut a, None, &values, &R)
            .unwrap();
        reference
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
    }
    #[test]
    fn automated_handoff_bypass_and_reset_keep_filter_envelope_and_latency_state() {
        let state = OVERDRIVE_DEFINITION.default_state().unwrap();
        let prepared = PreparedOverdrive::new(&state, 8000, &[parameter::TONE]).unwrap();
        let values = Values {
            ids: vec![parameter::TONE],
            value: Some(ParameterValue::Float(0.1)),
        };
        let mut source = prepared.create_runtime();
        source
            .process_block_with_automation(&mut [[0.15; 2]; 19], None, &values, &R)
            .unwrap();
        let mut copied = prepared.create_runtime();
        copied.copy_history_from(source.as_ref());
        let mut bypassed = prepared.create_runtime();
        bypassed.copy_history_from(source.as_ref());
        let mut a = [[0.15; 2]; 13];
        let mut b = a;
        source
            .process_block_with_automation(&mut a, None, &values, &R)
            .unwrap();
        copied
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
        b.fill([0.15; 2]);
        bypassed
            .process_bypassed_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(b, [[0.15; 2]; 13]);
        a.fill([0.15; 2]);
        source
            .process_block_with_automation(&mut a, None, &values, &R)
            .unwrap();
        bypassed
            .process_block_with_automation(&mut b, None, &values, &R)
            .unwrap();
        assert_eq!(a, b);
        copied.reset();
        let mut fresh = PreparedOverdrive::new(&state, 8000, &[])
            .unwrap()
            .create_runtime();
        let absent = Values {
            ids: vec![],
            value: None,
        };
        a.fill([0.15; 2]);
        b = a;
        copied
            .process_block_with_automation(&mut a, None, &absent, &R)
            .unwrap();
        fresh.process_block(&mut b, &R);
        assert_eq!(a, b);
    }
}
