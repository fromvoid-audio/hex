use super::crossover::CrossoverPair;
use super::settings::decode;
use super::*;
use hex_dsp::BiquadCoefficients;
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

fn rms_of_sine(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
    let prepared = EqThreeDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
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
    (energy / (total - settle) as f64).sqrt()
}

#[test]
fn flat_sum_is_unity_across_audio_band_for_both_lr4_and_lr8_slopes() {
    let ref_rms = std::f64::consts::FRAC_1_SQRT_2;
    for slope in [0u32, 1u32] {
        let state = EQ_THREE_DEFINITION
            .patch_parameter(
                &EQ_THREE_DEFINITION.default_state().unwrap(),
                parameter::SLOPE,
                ParameterValue::Choice(slope),
            )
            .unwrap();
        for freq in [60.0, 250.0, 800.0, 2_500.0, 8_000.0] {
            let rms = rms_of_sine(&state, 48_000, freq);
            let db_err = 20.0 * (rms / ref_rms).log10();
            assert!(
                db_err.abs() < 0.05,
                "slope={slope} freq={freq} hz deviated by {db_err:.4} db from flat unity"
            );
        }
    }
}

#[test]
fn band_kills_and_gains_isolate_low_mid_and_high_cleanly() {
    let base = EQ_THREE_DEFINITION.default_state().unwrap();
    // Kill mid + high -> only low passes.
    let low_only = EQ_THREE_DEFINITION
        .patch_parameter(&base, parameter::KILL_MID, ParameterValue::Bool(true))
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(
                &s,
                parameter::KILL_HIGH,
                ParameterValue::Bool(true),
            )
        })
        .unwrap();
    let low_at_60 = rms_of_sine(&low_only, 48_000, 60.0);
    let low_at_4k = rms_of_sine(&low_only, 48_000, 4_000.0);
    assert!(low_at_60 > 0.65, "low passband should retain 60 hz");
    assert!(
        20.0 * (low_at_4k / low_at_60).log10() < -40.0,
        "low band must attenuate 4 khz by > 40 db"
    );

    // Kill low + high -> only mid passes.
    let mid_only = EQ_THREE_DEFINITION
        .patch_parameter(&base, parameter::KILL_LOW, ParameterValue::Bool(true))
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(
                &s,
                parameter::KILL_HIGH,
                ParameterValue::Bool(true),
            )
        })
        .unwrap();
    let mid_at_800 = rms_of_sine(&mid_only, 48_000, 800.0);
    let mid_at_50 = rms_of_sine(&mid_only, 48_000, 50.0);
    let mid_at_10k = rms_of_sine(&mid_only, 48_000, 10_000.0);
    assert!(mid_at_800 > 0.65);
    assert!(20.0 * (mid_at_50 / mid_at_800).log10() < -25.0);
    assert!(20.0 * (mid_at_10k / mid_at_800).log10() < -20.0);

    // +6 dB boost on high band amplifies 8 kHz by ~6 dB.
    let high_boost = EQ_THREE_DEFINITION
        .patch_parameter(&base, parameter::GAIN_HIGH, ParameterValue::Float(6.0))
        .unwrap();
    let boost_db = 20.0
        * (rms_of_sine(&high_boost, 48_000, 8_000.0) / std::f64::consts::FRAC_1_SQRT_2).log10();
    assert!(
        (boost_db - 6.0).abs() < 0.2,
        "expected +6 db boost at 8 khz, got {boost_db:.3} db"
    );
}

#[test]
fn block_partition_invariant_finite_tail_and_malformed_state_refusal() {
    let state = EQ_THREE_DEFINITION
        .patch_parameter(
            &EQ_THREE_DEFINITION.default_state().unwrap(),
            parameter::GAIN_LOW,
            ParameterValue::Float(-12.0),
        )
        .unwrap();
    let prepared = EqThreeDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
    let mut chunked =
        crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);

    let input: Vec<StereoFrame> = (0..512)
        .map(|i| {
            let s = ((i as f32) * 0.13).sin() * 0.5;
            [s, -s * 0.7]
        })
        .collect();
    let mut out_single = input.clone();
    single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);

    let mut out_chunked = input;
    let mut pos = 0;
    for size in [1, 7, 19, 64, 128, 293] {
        let end = (pos + size).min(out_chunked.len());
        chunked.process_block(
            &mut out_chunked[pos..end],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        pos = end;
    }
    assert_eq!(out_single, out_chunked);

    // Finite tail reaches quiescence after silence window.
    let mut silence = vec![[0.0f32; 2]; 25_000];
    single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(single.is_quiescent());

    // Malformed states refused cleanly.
    assert!(
        decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
            .is_err()
    );
    assert!(decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
    let mut bad_bool = state.payload().to_vec();
    bad_bool[12..16].copy_from_slice(&2u32.to_le_bytes());
    assert!(decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 1, bad_bool).unwrap()).is_err());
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
fn automation_fast_paths_partial_crossover_bypass_and_silence() {
    let base = EQ_THREE_DEFINITION.default_state().unwrap();
    let state = EQ_THREE_DEFINITION
        .patch_parameter(&base, parameter::SLOPE, ParameterValue::Choice(1))
        .unwrap();
    let params = [
        parameter::GAIN_LOW,
        parameter::FREQ_LOW,
        parameter::FREQ_HIGH,
    ];
    let prep = EqThreeDefinition::prepare_owned(&state, 48_000, &params).unwrap();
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
            vec![Some(ParameterValue::Float(-4.0)); input.len()],
            vec![Some(ParameterValue::Float(220.0)); input.len()],
            vec![Some(ParameterValue::Float(3_000.0)); input.len()],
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

    // 2. Single-varying-lane on GAIN_LOW, FREQ_LOW, and FREQ_HIGH vs 1-frame reference.
    for varying_lane in 0..3 {
        let varying = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                if varying_lane == 0 {
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(-12.0 + 12.0 * i as f32 / 128.0)))
                        .collect()
                } else {
                    vec![Some(ParameterValue::Float(-2.0)); input.len()]
                },
                if varying_lane == 1 {
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(120.0 + 400.0 * i as f32 / 128.0)))
                        .collect()
                } else {
                    vec![Some(ParameterValue::Float(250.0)); input.len()]
                },
                if varying_lane == 2 {
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(1_500.0 + 3_000.0 * i as f32 / 128.0)))
                        .collect()
                } else {
                    vec![Some(ParameterValue::Float(2_500.0)); input.len()]
                },
            ],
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
                values: vec![
                    vec![varying.values[0][i]],
                    vec![varying.values[1][i]],
                    vec![varying.values[2][i]],
                ],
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
        assert_eq!(out_single, out_ref, "varying_lane={varying_lane}");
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
fn optimized_crossover_design_and_stereo_paths_match_scalar_oracle_bit_exact() {
    let assert_coeff_bits_eq = |a: BiquadCoefficients, b: BiquadCoefficients| {
        assert_eq!(a.b0.to_bits(), b.b0.to_bits());
        assert_eq!(a.b1.to_bits(), b.b1.to_bits());
        assert_eq!(a.b2.to_bits(), b.b2.to_bits());
        assert_eq!(a.a1.to_bits(), b.a1.to_bits());
        assert_eq!(a.a2.to_bits(), b.a2.to_bits());
    };
    let q_48 = [
        BiquadCoefficients::butterworth_section_q(2, 0).unwrap(),
        BiquadCoefficients::butterworth_section_q(2, 1).unwrap(),
    ];
    for rate in [44_100_u32, 48_000, 96_000] {
        for slope_48 in [false, true] {
            for (fl, fh) in [(80.0, 1_200.0), (250.0, 2_500.0), (1_500.0, 8_000.0)] {
                let cx = CrossoverPair::compute(fl, fh, slope_48, rate, q_48);
                let r = f64::from(rate);
                if !slope_48 {
                    let q = std::f64::consts::FRAC_1_SQRT_2;
                    assert_coeff_bits_eq(
                        cx.low_lp[0],
                        BiquadCoefficients::low_pass(fl, r, q).unwrap(),
                    );
                    assert_coeff_bits_eq(
                        cx.low_hp[0],
                        BiquadCoefficients::high_pass(fl, r, q).unwrap(),
                    );
                    assert_coeff_bits_eq(
                        cx.high_lp[0],
                        BiquadCoefficients::low_pass(fh, r, q).unwrap(),
                    );
                    assert_coeff_bits_eq(
                        cx.high_hp[0],
                        BiquadCoefficients::high_pass(fh, r, q).unwrap(),
                    );
                    assert_coeff_bits_eq(
                        cx.low_phase_ap[0],
                        BiquadCoefficients::all_pass(fh, r, q).unwrap(),
                    );
                } else {
                    for (idx, &q) in q_48.iter().enumerate() {
                        assert_coeff_bits_eq(
                            cx.low_lp[idx],
                            BiquadCoefficients::low_pass(fl, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.low_hp[idx],
                            BiquadCoefficients::high_pass(fl, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.high_lp[idx],
                            BiquadCoefficients::low_pass(fh, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.high_hp[idx],
                            BiquadCoefficients::high_pass(fh, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.low_phase_ap[idx],
                            BiquadCoefficients::all_pass(fh, r, q).unwrap(),
                        );
                    }
                }
            }
        }
    }

    // Compare chunked steady, quiet-floor fallback, non-finite, zero, and bypassed blocks
    // against 1-frame processing bit-for-bit across both 24 dB/oct and 48 dB/oct slopes.
    let base = EQ_THREE_DEFINITION.default_state().unwrap();
    for slope in [0_u32, 1] {
        let state = EQ_THREE_DEFINITION
            .patch_parameter(&base, parameter::SLOPE, ParameterValue::Choice(slope))
            .and_then(|s| {
                EQ_THREE_DEFINITION.patch_parameter(
                    &s,
                    parameter::GAIN_LOW,
                    ParameterValue::Float(2.5),
                )
            })
            .and_then(|s| {
                EQ_THREE_DEFINITION.patch_parameter(
                    &s,
                    parameter::GAIN_MID,
                    ParameterValue::Float(-4.0),
                )
            })
            .and_then(|s| {
                EQ_THREE_DEFINITION.patch_parameter(
                    &s,
                    parameter::GAIN_HIGH,
                    ParameterValue::Float(1.5),
                )
            })
            .unwrap();
        let prep = EqThreeDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut block_rt =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut scalar_rt =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);

        let blocks: Vec<Vec<StereoFrame>> = vec![
            // Active block triggering speculative stereo path.
            (0..131)
                .map(|i| {
                    [
                        (i as f32 * 0.11).sin() * 0.4,
                        (i as f32 * 0.17).cos() * 0.35,
                    ]
                })
                .collect(),
            // Ultra-quiet input triggering speculative quiet-floor fallback.
            vec![[1.0e-34_f32, -1.0e-34_f32]; 70],
            // Mixed non-finite and zero frames.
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
                assert_eq!(
                    fa[0].to_bits(),
                    fb[0].to_bits(),
                    "slope={slope} idx={idx} L"
                );
                assert_eq!(
                    fa[1].to_bits(),
                    fb[1].to_bits(),
                    "slope={slope} idx={idx} R"
                );
            }
        }
    }
}

#[test]
fn copy_history_preserves_steady_automated_slope() {
    let base = EQ_THREE_DEFINITION.default_state().unwrap();
    let state = EQ_THREE_DEFINITION
        .patch_parameter(&base, parameter::GAIN_LOW, ParameterValue::Float(-12.0))
        .unwrap();
    let params = [parameter::SLOPE];
    let prep = EqThreeDefinition::prepare_owned(&state, 48_000, &params).unwrap();
    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.08).sin() * 0.5,
                (i as f32 * 0.14).cos() * 0.45,
            ]
        })
        .collect();
    let auto = TestAutomation {
        ids: params.to_vec(),
        values: vec![vec![Some(ParameterValue::Choice(1)); input.len()]], // 48 dB/oct (default is 24)
        advertise_constant: true,
    };

    let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut warmup = input.clone();
    rt.process_block_with_automation(
        &mut warmup,
        None,
        &auto,
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    )
    .unwrap();

    let mut successor = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    successor.copy_history_from(&rt);

    let mut out_orig = input.clone();
    let mut out_copy = input;
    rt.process_block_with_automation(
        &mut out_orig,
        None,
        &auto,
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    )
    .unwrap();
    successor
        .process_block_with_automation(
            &mut out_copy,
            None,
            &auto,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    assert_eq!(out_orig, out_copy);
}
