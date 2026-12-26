//! Unit tests for native Crush (`hex.redux`) downsampling, quantization, automation, and history transfer.

use super::bindings::{STATE_BYTES, decode};
use super::dsp::QuantizerParams;
use super::*;
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

#[test]
fn sample_rate_reduction_holds_exact_staircase_and_bit_quantization_reduces_levels() {
    // 48 kHz -> 6 kHz holds every 8 samples cleanly.
    let base = REDUX_DEFINITION.default_state().unwrap();
    let downsampled = REDUX_DEFINITION
        .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
        .unwrap();
    let prepared = ReduxDefinition::prepare_owned(&downsampled, 48_000, &[]).unwrap();
    let mut runtime =
        crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
    let mut frames: Vec<StereoFrame> = (0..32).map(|i| [(i as f32) / 32.0; 2]).collect();
    runtime.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    for chunk in frames.chunks_exact(8) {
        let first = chunk[0][0];
        for sample in chunk {
            assert_eq!(sample[0], first, "8-sample hold staircase must stay flat");
        }
    }

    // 3-bit quantization produces at most 9 distinct values on [-1, 1] ramp.
    let crushed = REDUX_DEFINITION
        .patch_parameter(&base, parameter::BITS, ParameterValue::Float(3.0))
        .unwrap();
    let prepared_bits = ReduxDefinition::prepare_owned(&crushed, 48_000, &[]).unwrap();
    let mut rt_bits =
        crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared_bits);
    let mut ramp: Vec<StereoFrame> = (0..401)
        .map(|i| {
            let x = -1.0 + 2.0 * (i as f32) / 400.0;
            [x, x]
        })
        .collect();
    rt_bits.process_block(&mut ramp, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut distinct: Vec<i32> = ramp
        .iter()
        .map(|f| (f[0] * 1_000.0).round() as i32)
        .collect();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 9, "3-bit mid-tread quantizer has 9 levels");
}

#[test]
fn post_filter_smooths_staircase_and_jitter_is_block_partition_invariant() {
    let base = REDUX_DEFINITION.default_state().unwrap();
    let raw_state = REDUX_DEFINITION
        .patch_parameter(&base, parameter::RATE, ParameterValue::Float(3_000.0))
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::JITTER, ParameterValue::Float(0.6))
        })
        .unwrap();
    let filtered_state = REDUX_DEFINITION
        .patch_parameter(
            &raw_state,
            parameter::POST_FILTER,
            ParameterValue::Bool(true),
        )
        .unwrap();

    let input: Vec<StereoFrame> = (0..1_024)
        .map(|i| {
            let x = (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32;
            [x, x]
        })
        .collect();

    // Measure high-frequency step energy (RMS of first difference).
    let hf_step_rms = |state: &NativeDeviceState| -> f64 {
        let prep = ReduxDefinition::prepare_owned(state, 48_000, &[]).unwrap();
        let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut buf = input.clone();
        rt.process_block(&mut buf, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let sum_sq: f64 = buf
            .windows(2)
            .map(|w| {
                let d = f64::from(w[1][0] - w[0][0]);
                d * d
            })
            .sum();
        (sum_sq / buf.len() as f64).sqrt()
    };
    let raw_rough = hf_step_rms(&raw_state);
    let filtered_rough = hf_step_rms(&filtered_state);
    assert!(
        filtered_rough < raw_rough * 0.5,
        "post-filter must reduce staircase step energy by > 2x ({filtered_rough:.5} vs {raw_rough:.5})"
    );

    // Partition invariance with jitter enabled!
    let prep = ReduxDefinition::prepare_owned(&raw_state, 48_000, &[]).unwrap();
    let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut chunked = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut out_single = input.clone();
    single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut out_chunked = input;
    let mut pos = 0;
    for size in [1, 3, 13, 64, 191, 752] {
        let end = (pos + size).min(out_chunked.len());
        chunked.process_block(
            &mut out_chunked[pos..end],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        pos = end;
    }
    assert_eq!(out_single, out_chunked);

    // Finite tail & malformed state refusal.
    let mut silence = vec![[0.0f32; 2]; 25_000];
    single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(single.is_quiescent());
    assert!(
        decode(&NativeDeviceState::new(REDUX_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap()).is_err()
    );
    assert!(decode(&NativeDeviceState::new(REDUX_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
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
fn companded_quantizer_matches_reference_and_is_partition_invariant() {
    let reference = |sample: f64, bits: f64, shape: f64| -> f64 {
        if bits >= 16.0 {
            return sample;
        }
        let levels = 2.0_f64.powf((bits - 1.0).clamp(0.0, 15.0));
        let mu = 15.0 * shape.clamp(0.0, 1.0);
        if mu <= 1.0e-6 {
            (sample * levels).round() / levels
        } else {
            let sign = sample.signum();
            let mag = sample.abs().min(1.0);
            let compressed = (1.0 + mu * mag).ln() / (1.0 + mu).ln();
            let stepped = (compressed * levels).round() / levels;
            let expanded = ((1.0 + mu).powf(stepped) - 1.0) / mu;
            sign * expanded
        }
    };

    for bits in [2.0, 4.5, 8.0, 12.0, 16.0] {
        for shape in [0.0, 0.25, 0.75, 1.0] {
            let q = QuantizerParams::from_bits_shape(bits, shape);
            for i in -100..=100 {
                let s = i as f64 / 100.0;
                let got = q.quantize(s);
                let want = reference(s, bits, shape);
                assert!(
                    (got - want).abs() <= 1.0e-12,
                    "bits={bits} shape={shape} s={s}: got={got} want={want}"
                );
            }
        }
    }

    // Partition invariance with companding + downsampling + jitter (exercises held-sample cache).
    let base = REDUX_DEFINITION.default_state().unwrap();
    let state = REDUX_DEFINITION
        .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::BITS, ParameterValue::Float(6.0))
        })
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::SHAPE, ParameterValue::Float(0.75))
        })
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::JITTER, ParameterValue::Float(0.4))
        })
        .unwrap();
    let prep = ReduxDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let input: Vec<StereoFrame> = (0..512)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.7,
                (i as f32 * 0.17).cos() * 0.65,
            ]
        })
        .collect();
    let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut chunked = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut out_single = input.clone();
    single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut out_chunked = input;
    let mut pos = 0;
    for size in [1, 3, 7, 17, 64, 191, 229] {
        let end = (pos + size).min(out_chunked.len());
        chunked.process_block(
            &mut out_chunked[pos..end],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        pos = end;
    }
    assert_eq!(out_single, out_chunked);
}

#[test]
fn automation_fast_paths_bypass_silence_wakeup_and_history_copy() {
    let base = REDUX_DEFINITION.default_state().unwrap();
    let state = REDUX_DEFINITION
        .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::BITS, ParameterValue::Float(6.0))
        })
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, parameter::SHAPE, ParameterValue::Float(0.75))
        })
        .unwrap();
    let params = [parameter::BITS, parameter::DRY_WET];
    let prep = ReduxDefinition::prepare_owned(&state, 48_000, &params).unwrap();
    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.5,
                (i as f32 * 0.19).cos() * 0.45,
            ]
        })
        .collect();

    // 1. Constant-block fast path vs scalar fallback (bit-identical).
    let const_fast = TestAutomation {
        ids: params.to_vec(),
        values: vec![
            vec![Some(ParameterValue::Float(5.0)); input.len()],
            vec![Some(ParameterValue::Float(0.75)); input.len()],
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

    // 2. Single-varying-lane on DRY_WET (quantizer fixed) and on BITS (quantizer moving).
    for vary_bits in [false, true] {
        let varying = TestAutomation {
            ids: params.to_vec(),
            values: if vary_bits {
                vec![
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(3.0 + 8.0 * i as f32 / 128.0)))
                        .collect(),
                    vec![Some(ParameterValue::Float(0.8)); input.len()],
                ]
            } else {
                vec![
                    vec![Some(ParameterValue::Float(6.0)); input.len()],
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(0.2 + 0.6 * i as f32 / 128.0)))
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
        assert_eq!(out_single, out_ref, "vary_bits={vary_bits}");
    }

    // 3. Bypass preserves input bit-identically.
    let mut bypassed = input.clone();
    rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(bypassed, input);

    // 4. Quiescence via silence, repeated silent blocks, wake-up, and copy_history_from.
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
fn preview_exposes_real_holds_and_the_unprocessed_reference() {
    let patch = |state: &NativeDeviceState, id, value| {
        REDUX_DEFINITION.patch_parameter(state, id, value).unwrap()
    };
    let base = REDUX_DEFINITION.default_state().unwrap();
    let slow = patch(&base, parameter::RATE, ParameterValue::Float(6_000.));
    let wet = preview(&slow, 48_000).unwrap();
    for held in wet.output.chunks_exact(8) {
        assert!(held.iter().all(|&sample| sample == held[0]));
    }
    assert!(wet.output.windows(2).any(|p| p[0] != p[1]));
    let dry = preview(
        &patch(&slow, parameter::DRY_WET, ParameterValue::Float(0.)),
        48_000,
    )
    .unwrap();
    assert_eq!(dry.input, dry.output);
    assert_eq!(dry.input, wet.input);
    assert!(preview(&base, 0).is_err());
    let very_slow = patch(&base, parameter::RATE, ParameterValue::Float(20.));
    let expanded = preview(&very_slow, 48_000).unwrap();
    assert_eq!(expanded.span_ms, 64.);
    assert_eq!(expanded.with_state(&base).unwrap().span_ms, 64.);
    assert_eq!(wet.with_state(&very_slow).unwrap().span_ms, 1.);
    let coarse = patch(&slow, parameter::BITS, ParameterValue::Float(3.5));
    let reduced = preview(&coarse, 48_000).unwrap();
    assert_ne!(wet.output, reduced.output);
    for (id, value) in [
        (parameter::PRE_FILTER, ParameterValue::Bool(true)),
        (parameter::POST_FILTER, ParameterValue::Bool(true)),
        (parameter::SHAPE, ParameterValue::Float(0.9)),
        (parameter::JITTER, ParameterValue::Float(1.)),
    ] {
        let state = patch(&coarse, id, value);
        let result = preview(&state, 48_000).unwrap();
        assert_eq!(result.input, reduced.input);
        assert!(result.output.iter().all(|x| x.is_finite()));
        assert_ne!(result.output, reduced.output, "{id:?}");
        assert_eq!(result.output, preview(&state, 48_000).unwrap().output);
    }
}
