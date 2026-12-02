use super::filter_bank::{peaking_with_cached_gain, proportional_mid_q};
use super::settings::decode;
use super::*;
use hex_dsp::BiquadCoefficients;
use hex_lattice::{NativeProcessorRuntime, PreparedNativeProcessor, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

fn measure_gain_db(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
    let prepared = ChannelEqDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
    let mut runtime =
        crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
    let total = sample_rate as usize / 2;
    let settle = total / 2;
    let mut frames = Vec::with_capacity(total);
    for i in 0..total {
        let x = (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin() as f32;
        frames.push([x, x]);
    }
    runtime.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let energy: f64 = frames[settle..]
        .iter()
        .map(|f| f64::from(f[0]) * f64::from(f[0]))
        .sum();
    let rms = (energy / (total - settle) as f64).sqrt();
    20.0 * (rms / std::f64::consts::FRAC_1_SQRT_2).log10()
}

#[test]
fn default_channel_eq_is_transparent_and_matches_analytic_response() {
    let default = CHANNEL_EQ_DEFINITION.default_state().unwrap();
    let prepared = ChannelEqDefinition::prepare_owned(&default, 48_000, &[]).unwrap();
    for freq in [40.0, 100.0, 1_000.0, 3_500.0, 10_000.0] {
        let measured = measure_gain_db(&default, 48_000, freq);
        assert!(
            measured.abs() < 0.01,
            "default channel eq must be flat at {freq} hz (got {measured:.4} db)"
        );
        let analytic = prepared.frequency_response_at_hz(freq as f32).unwrap()[0];
        assert!((analytic - 1.0).abs() < 1.0e-5);
    }
}

#[test]
fn hpf_shelves_mid_bell_and_output_trim_match_analytic_oracle() {
    let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
    let shaped = CHANNEL_EQ_DEFINITION
        .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::LOW_GAIN,
                ParameterValue::Float(6.0),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::MID_FREQ,
                ParameterValue::Float(1_200.0),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::MID_GAIN,
                ParameterValue::Float(-6.0),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::HIGH_GAIN,
                ParameterValue::Float(4.5),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::OUTPUT_GAIN,
                ParameterValue::Float(-3.0),
            )
        })
        .unwrap();
    let prepared = ChannelEqDefinition::prepare_owned(&shaped, 48_000, &[]).unwrap();
    for freq in [35.0, 80.0, 1_200.0, 8_000.0] {
        let measured_db = measure_gain_db(&shaped, 48_000, freq);
        let analytic_mag = prepared.frequency_response_at_hz(freq as f32).unwrap()[0];
        let analytic_db = 20.0 * f64::from(analytic_mag).log10();
        assert!(
            (measured_db - analytic_db).abs() < 0.15,
            "freq={freq} hz measured={measured_db:.3} db vs analytic={analytic_db:.3} db"
        );
    }
    // HPF attenuates 35 Hz significantly relative to 100 Hz.
    assert!(measure_gain_db(&shaped, 48_000, 35.0) < -6.0);
}

#[test]
fn low_and_high_shelves_apply_requested_boost_and_cut_gains() {
    let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
    let rate = 48_000_u32;
    for gain_db in [-12.0_f32, -6.0, 6.0, 12.0] {
        // Low shelf (100 Hz, slope 0.7): deep bass matches requested boost/cut; high band stays flat.
        let low_state = CHANNEL_EQ_DEFINITION
            .patch_parameter(&base, parameter::LOW_GAIN, ParameterValue::Float(gain_db))
            .unwrap();
        let low_prepared = ChannelEqDefinition::prepare_owned(&low_state, rate, &[]).unwrap();
        let expected_low = BiquadCoefficients::low_shelf_slope(
            LOW_SHELF_HZ,
            f64::from(rate),
            SHELF_SLOPE,
            f64::from(gain_db),
        )
        .unwrap();
        let expected_low_db = 20.0
            * expected_low
                .magnitude_at_hz(20.0, f64::from(rate))
                .unwrap()
                .log10();
        let measured_low_db = measure_gain_db(&low_state, rate, 20.0);
        let analytic_low_db =
            20.0 * f64::from(low_prepared.frequency_response_at_hz(20.0).unwrap()[0]).log10();
        assert!(
            (measured_low_db - expected_low_db).abs() < 0.15,
            "low shelf gain={gain_db} db at 20 hz: measured={measured_low_db:.3} vs expected={expected_low_db:.3}"
        );
        assert!(
            (analytic_low_db - expected_low_db).abs() < 1.0e-4,
            "low shelf analytic gain={gain_db} db at 20 hz: got={analytic_low_db:.4} vs expected={expected_low_db:.4}"
        );
        assert!(
            (measured_low_db - f64::from(gain_db)).abs() < 1.0,
            "low shelf gain={gain_db} db must reach near full shelf gain at 20 hz (got {measured_low_db:.3})"
        );
        assert!(
            measure_gain_db(&low_state, rate, 10_000.0).abs() < 0.15,
            "low shelf gain={gain_db} db must remain flat at 10 khz"
        );

        // High shelf (3.5 kHz, slope 0.7): high treble matches requested boost/cut; low band stays flat.
        let high_state = CHANNEL_EQ_DEFINITION
            .patch_parameter(&base, parameter::HIGH_GAIN, ParameterValue::Float(gain_db))
            .unwrap();
        let high_prepared = ChannelEqDefinition::prepare_owned(&high_state, rate, &[]).unwrap();
        let expected_high = BiquadCoefficients::high_shelf_slope(
            HIGH_SHELF_HZ,
            f64::from(rate),
            SHELF_SLOPE,
            f64::from(gain_db),
        )
        .unwrap();
        let expected_high_db = 20.0
            * expected_high
                .magnitude_at_hz(16_000.0, f64::from(rate))
                .unwrap()
                .log10();
        let measured_high_db = measure_gain_db(&high_state, rate, 16_000.0);
        let analytic_high_db =
            20.0 * f64::from(high_prepared.frequency_response_at_hz(16_000.0).unwrap()[0]).log10();
        assert!(
            (measured_high_db - expected_high_db).abs() < 0.15,
            "high shelf gain={gain_db} db at 16 khz: measured={measured_high_db:.3} vs expected={expected_high_db:.3}"
        );
        assert!(
            (analytic_high_db - expected_high_db).abs() < 1.0e-4,
            "high shelf analytic gain={gain_db} db at 16 khz: got={analytic_high_db:.4} vs expected={expected_high_db:.4}"
        );
        assert!(
            (measured_high_db - f64::from(gain_db)).abs() < 1.0,
            "high shelf gain={gain_db} db must reach near full shelf gain at 16 khz (got {measured_high_db:.3})"
        );
        assert!(
            measure_gain_db(&high_state, rate, 100.0).abs() < 0.15,
            "high shelf gain={gain_db} db must remain flat at 100 hz"
        );
    }
}

#[test]
fn block_partition_invariant_finite_tail_and_malformed_state_refusal() {
    let state = CHANNEL_EQ_DEFINITION
        .patch_parameter(
            &CHANNEL_EQ_DEFINITION.default_state().unwrap(),
            parameter::MID_GAIN,
            ParameterValue::Float(8.0),
        )
        .unwrap();
    let prepared = ChannelEqDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
    let mut chunked =
        crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
    let input: Vec<StereoFrame> = (0..512)
        .map(|i| {
            let s = ((i as f32) * 0.17).sin() * 0.4;
            [s, s * 0.5]
        })
        .collect();
    let mut out_single = input.clone();
    single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut out_chunked = input;
    let mut pos = 0;
    for size in [1, 5, 17, 63, 128, 298] {
        let end = (pos + size).min(out_chunked.len());
        chunked.process_block(
            &mut out_chunked[pos..end],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        pos = end;
    }
    assert_eq!(out_single, out_chunked);

    let mut silence = vec![[0.0f32; 2]; 25_000];
    single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(single.is_quiescent());

    assert!(
        decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
            .is_err()
    );
    assert!(decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
    let mut bad_bool = state.payload().to_vec();
    bad_bool[0..4].copy_from_slice(&3u32.to_le_bytes());
    assert!(decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 1, bad_bool).unwrap()).is_err());
}

struct TestAutomation {
    ids: Vec<ParameterId>,
    values: Vec<Vec<Option<ParameterValue>>>,
    advertise_constant: bool,
}

impl hex_lattice::NativeParameterAutomation for TestAutomation {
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
fn automation_fast_paths_partial_redesign_bypass_and_silence() {
    let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
    let state = CHANNEL_EQ_DEFINITION
        .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::LOW_GAIN,
                ParameterValue::Float(3.0),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::MID_GAIN,
                ParameterValue::Float(-3.0),
            )
        })
        .unwrap();
    let params = [parameter::MID_FREQ, parameter::OUTPUT_GAIN];
    let prep = ChannelEqDefinition::prepare_owned(&state, 48_000, &params).unwrap();
    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.45,
                (i as f32 * 0.19).cos() * 0.4,
            ]
        })
        .collect();

    // 1. Constant-block fast path vs scalar fallback (bit-identical).
    let const_fast = TestAutomation {
        ids: params.to_vec(),
        values: vec![
            vec![Some(ParameterValue::Float(1_400.0)); input.len()],
            vec![Some(ParameterValue::Float(-2.5)); input.len()],
        ],
        advertise_constant: true,
    };
    let const_scalar = TestAutomation {
        ids: params.to_vec(),
        values: const_fast.values.clone(),
        advertise_constant: false,
    };
    let mut rt_fast = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut rt_scalar = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut out_fast = input.clone();
    let mut out_scalar = input.clone();
    rt_fast
        .process_block_with_automation(
            &mut out_fast,
            None,
            &const_fast,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    rt_scalar
        .process_block_with_automation(
            &mut out_scalar,
            None,
            &const_scalar,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    assert_eq!(out_fast, out_scalar);

    // 2. Single-varying-lane on OUTPUT_GAIN and MID_FREQ vs 1-frame scalar reference.
    for vary_mid in [false, true] {
        let varying = TestAutomation {
            ids: params.to_vec(),
            values: if vary_mid {
                vec![
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(400.0 + 2_000.0 * i as f32 / 128.0)))
                        .collect(),
                    vec![Some(ParameterValue::Float(-1.0)); input.len()],
                ]
            } else {
                vec![
                    vec![Some(ParameterValue::Float(1_200.0)); input.len()],
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(-6.0 + 6.0 * i as f32 / 128.0)))
                        .collect(),
                ]
            },
            advertise_constant: false,
        };
        let mut rt_single =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut rt_ref = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_single = input.clone();
        let mut out_ref = input.clone();
        rt_single
            .process_block_with_automation(
                &mut out_single,
                None,
                &varying,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        for (i, frame) in out_ref.iter_mut().enumerate() {
            let one = TestAutomation {
                ids: params.to_vec(),
                values: vec![vec![varying.values[0][i]], vec![varying.values[1][i]]],
                advertise_constant: false,
            };
            rt_ref
                .process_block_with_automation(
                    std::slice::from_mut(frame),
                    None,
                    &one,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
        }
        assert_eq!(out_single, out_ref, "vary_mid={vary_mid}");
    }

    // 3. Bypass, silence quiescence, wake-up, and history copy.
    let mut bypassed = input.clone();
    rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(bypassed, input);

    let mut silence = vec![[0.0f32; 2]; 25_000];
    rt_fast.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(rt_fast.is_quiescent());
    let mut more_silence = vec![[0.0f32; 2]; 256];
    rt_fast.process_block(&mut more_silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(rt_fast.is_quiescent());

    let mut wake = input.clone();
    rt_fast.process_block(&mut wake, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(!rt_fast.is_quiescent());

    let mut copied = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    copied.copy_history_from(&rt_fast);
    assert!(!copied.is_quiescent());
    let mut a = input.clone();
    let mut b = input;
    rt_fast.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    copied.process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(a, b);
}

#[test]
fn optimized_peaking_and_stereo_paths_match_scalar_oracle_bit_exact() {
    for rate in [44_100.0_f64, 48_000.0, 96_000.0] {
        for gain_db in [-12.0_f64, -3.5, 2.5, 10.0] {
            let a = 10.0_f64.powf(gain_db / 40.0);
            let two_q = 2.0 * proportional_mid_q(gain_db);
            for freq in [120.0_f64, 850.0, 2_400.0, 7_500.0] {
                let fast = peaking_with_cached_gain(freq, rate, two_q, a);
                let exact =
                    BiquadCoefficients::peaking(freq, rate, proportional_mid_q(gain_db), gain_db)
                        .unwrap();
                assert_eq!(fast.b0.to_bits(), exact.b0.to_bits());
                assert_eq!(fast.b1.to_bits(), exact.b1.to_bits());
                assert_eq!(fast.b2.to_bits(), exact.b2.to_bits());
                assert_eq!(fast.a1.to_bits(), exact.a1.to_bits());
                assert_eq!(fast.a2.to_bits(), exact.a2.to_bits());
            }
        }
    }

    // Verify steady (both full-active and partial-identity bands), quiet-floor fallback,
    // non-finite inputs, and single-lane OUTPUT_GAIN / MID_FREQ automation match 1-frame
    // processing bit-for-bit.
    let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
    let partial = CHANNEL_EQ_DEFINITION
        .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::MID_GAIN,
                ParameterValue::Float(-4.0),
            )
        })
        .unwrap();
    let full = CHANNEL_EQ_DEFINITION
        .patch_parameter(&partial, parameter::LOW_GAIN, ParameterValue::Float(3.0))
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                parameter::HIGH_GAIN,
                ParameterValue::Float(2.0),
            )
        })
        .unwrap();

    for state in [partial, full] {
        let prep = ChannelEqDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut block_rt =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut scalar_rt =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let blocks: Vec<Vec<StereoFrame>> = vec![
            (0..131)
                .map(|i| {
                    [
                        (i as f32 * 0.13).sin() * 0.45,
                        (i as f32 * 0.19).cos() * 0.4,
                    ]
                })
                .collect(),
            vec![[1.0e-34_f32, -1.0e-34_f32]; 70],
            vec![
                [0.2, -0.1],
                [f32::NAN, 0.3],
                [0.0, 0.0],
                [f32::INFINITY, -0.2],
                [-0.15, 0.25],
            ],
        ];
        for src in blocks {
            let mut a = src.clone();
            let mut b = src;
            block_rt.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            for frame in &mut b {
                scalar_rt.process_block(
                    std::slice::from_mut(frame),
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                );
            }
            for (idx, (&fa, &fb)) in a.iter().zip(b.iter()).enumerate() {
                assert_eq!(fa[0].to_bits(), fb[0].to_bits(), "idx={idx} L");
                assert_eq!(fa[1].to_bits(), fb[1].to_bits(), "idx={idx} R");
            }
        }
    }
}
