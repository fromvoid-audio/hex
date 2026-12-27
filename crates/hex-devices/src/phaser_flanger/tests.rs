use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

use super::{
    PHASER_FLANGER_DEFINITION, PHASER_FLANGER_TYPE_ID, PhaserFlangerDefinition, STATE_BYTES,
    parameter, settings::decode,
};

#[test]
fn stereo_sweep_follows_the_rendered_oscillator_in_quiet_blocks() {
    let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    let meter = hex_lattice::DeviceMeter::default();
    assert_eq!(meter.stereo_sweep(), None);
    for mode in 0..=2 {
        let state = PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(mode))
            .unwrap();
        let prep = PhaserFlangerDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        // Default sine, 0.5 Hz, quarter-cycle stereo offset. The channels
        // exchange the base and upper excursion in half a second.
        for (frame, count) in [(0, 1), (1, 24_000)] {
            let mut frames = vec![[1e-6; 2]; count];
            rt.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            rt.publish_meters(Some(&meter));
            let (hz, notches) = meter.stereo_sweep().expect("active stereo sweep");
            assert_eq!(notches > 0, mode == 0);
            let [base, high] = match mode {
                0 => [800., 800. * 1.25_f32.exp2()],
                1 => [400., 400. / 1.425],
                _ => [80., 1000. / 14.5],
            };
            assert!((hz[frame] - base).abs() < 0.1, "{hz:?}");
            assert!((hz[1 - frame] - high).abs() < 0.1, "{hz:?}");
        }
        rt.reset();
        rt.publish_meters(Some(&meter));
        assert_eq!(meter.stereo_sweep(), None);
    }
}

#[test]
fn sweep_uses_the_selected_shape_and_depth_and_stops_at_zero() {
    for amount in [0., 0.4, 1.] {
        let mut state = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        for (id, value) in [
            (parameter::LFO_AMOUNT, ParameterValue::Float(amount)),
            (parameter::LFO_PHASE, ParameterValue::Float(0.)),
            (parameter::LFO_SHAPE, ParameterValue::Choice(2)),
            (parameter::LFO_RATE, ParameterValue::Float(2.)),
        ] {
            state = PHASER_FLANGER_DEFINITION
                .patch_parameter(&state, id, value)
                .unwrap();
        }
        let prep = PhaserFlangerDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let meter = hex_lattice::DeviceMeter::default();
        for (count, value) in [(1, -1.), (12_000, 0.)] {
            rt.process_block(
                &mut vec![[0.25; 2]; count],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            rt.publish_meters(Some(&meter));
            let (hz, notches) = meter.stereo_sweep().unwrap();
            assert_eq!(notches, 3);
            assert_eq!(hz[0], hz[1]);
            assert!((hz[0] - 800. * (value * amount * 2.5).exp2()).abs() < 0.01);
        }
    }
}

fn sine_rms(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
    let prep = PhaserFlangerDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
    let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let total = 8_192;
    let settle = 4_096;
    let mut frames: Vec<StereoFrame> = (0..total)
        .map(|i| {
            let x =
                (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin() as f32;
            [x, x]
        })
        .collect();
    rt.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let energy: f64 = frames[settle..]
        .iter()
        .map(|f| f64::from(f[0]) * f64::from(f[0]))
        .sum();
    (energy / (total - settle) as f64).sqrt()
}

#[test]
fn phaser_creates_exact_notch_and_flanger_creates_comb_cancellation() {
    let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    // 2-stage phaser at 1000 Hz, 50/50 dry/wet, no feedback, static LFO -> exact -180 deg notch at 1000 Hz!
    let phaser = PHASER_FLANGER_DEFINITION
        .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(0))
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::NOTCHES,
                ParameterValue::Choice(0), // 2 stages
            )
        })
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::CENTER_FREQ,
                ParameterValue::Float(1_000.0),
            )
        })
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::FEEDBACK,
                ParameterValue::Float(0.0),
            )
        })
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::LFO_AMOUNT,
                ParameterValue::Float(0.0),
            )
        })
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::DRY_WET,
                ParameterValue::Float(0.5),
            )
        })
        .unwrap();
    let notch_1k = sine_rms(&phaser, 48_000, 1_000.0);
    let pass_100 = sine_rms(&phaser, 48_000, 100.0);
    assert!(
        20.0 * (notch_1k / pass_100).log10() < -35.0,
        "2-stage phaser must deeply cancel 1000 hz notch (notch={notch_1k:.5}, pass={pass_100:.5})"
    );

    // Flanger with 1.0 ms static delay cancels 500 Hz and reinforces 1000 Hz.
    let flanger = PHASER_FLANGER_DEFINITION
        .patch_parameter(&phaser, parameter::MODE, ParameterValue::Choice(1))
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::DELAY_MS,
                ParameterValue::Float(1.0),
            )
        })
        .unwrap();
    let comb_null_500 = sine_rms(&flanger, 48_000, 500.0);
    let comb_peak_1000 = sine_rms(&flanger, 48_000, 1_000.0);
    assert!(
        20.0 * (comb_null_500 / comb_peak_1000).log10() < -30.0,
        "1 ms flanger must cancel 500 hz relative to 1000 hz ({comb_null_500:.5} vs {comb_peak_1000:.5})"
    );
}

#[test]
fn feedback_stays_bounded_doubler_widens_stereo_and_partition_invariance_holds() {
    let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    let high_fb = PHASER_FLANGER_DEFINITION
        .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::FEEDBACK,
                ParameterValue::Float(0.95),
            )
        })
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::LFO_SHAPE,
                ParameterValue::Choice(4), // S&H
            )
        })
        .unwrap();

    let prep = PhaserFlangerDefinition::prepare_owned(&high_fb, 48_000, &[]).unwrap();
    let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut chunked = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
    let mut input = vec![[0.0f32; 2]; 1_024];
    input[0] = [1.0, 1.0];
    let mut out_single = input.clone();
    single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(
        out_single
            .iter()
            .all(|f| f[0].is_finite() && f[1].is_finite() && f[0].abs() <= 2.5),
        "high feedback must remain strictly finite and bounded"
    );

    let mut out_chunked = input;
    let mut pos = 0;
    for size in [1, 7, 19, 64, 193, 740] {
        let end = (pos + size).min(out_chunked.len());
        chunked.process_block(
            &mut out_chunked[pos..end],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        pos = end;
    }
    assert_eq!(out_single, out_chunked);

    // Doubler with 180 deg phase widens mono input into stereo difference.
    let doubler = PHASER_FLANGER_DEFINITION
        .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(2))
        .and_then(|s| {
            PHASER_FLANGER_DEFINITION.patch_parameter(
                &s,
                parameter::LFO_PHASE,
                ParameterValue::Float(180.0),
            )
        })
        .unwrap();
    let prep_d = PhaserFlangerDefinition::prepare_owned(&doubler, 48_000, &[]).unwrap();
    let mut rt_d = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_d);
    let mut mono: Vec<StereoFrame> = (0..4_096)
        .map(|i| {
            let x = (std::f64::consts::TAU * 330.0 * i as f64 / 48_000.0).sin() as f32;
            [x, x]
        })
        .collect();
    rt_d.process_block(&mut mono, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let diff_energy: f64 = mono[1_024..]
        .iter()
        .map(|f| {
            let d = f64::from(f[0] - f[1]);
            d * d
        })
        .sum();
    assert!(diff_energy > 1.0, "doubler must produce stereo width");

    // Malformed states refused cleanly.
    assert!(
        decode(&NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
            .is_err()
    );
    assert!(
        decode(&NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, 1, vec![0; 8]).unwrap()).is_err()
    );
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
fn partition_invariance_across_modes_and_lfo_configurations() {
    let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    let configs = [
        base.clone(),
        PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::LFO_PHASE, ParameterValue::Float(0.0))
            .unwrap(),
        PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::LFO_AMOUNT, ParameterValue::Float(0.0))
            .unwrap(),
        PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
            .unwrap(),
        PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(2))
            .unwrap(),
    ];
    let input: Vec<StereoFrame> = (0..512)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.45,
                (i as f32 * 0.17).cos() * 0.4,
            ]
        })
        .collect();
    for (idx, state) in configs.iter().enumerate() {
        let prep = PhaserFlangerDefinition::prepare_owned(state, 48_000, &[]).unwrap();
        let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut out_chunked = input.clone();
        let mut pos = 0;
        for size in [1, 7, 19, 64, 193, 228] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked, "config {idx} partition mismatch");
    }
}

#[test]
fn automation_fast_paths_bypass_silence_wakeup_and_history_copy() {
    let state = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    let params = [parameter::CENTER_FREQ, parameter::DRY_WET];
    let prep = PhaserFlangerDefinition::prepare_owned(&state, 48_000, &params).unwrap();
    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.11).sin() * 0.4,
                (i as f32 * 0.19).cos() * 0.35,
            ]
        })
        .collect();

    // 1. Constant-block fast path vs scalar fallback (bit-identical).
    let const_fast = TestAutomation {
        ids: params.to_vec(),
        values: vec![
            vec![Some(ParameterValue::Float(1_100.0)); input.len()],
            vec![Some(ParameterValue::Float(0.65)); input.len()],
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

    // 2. Single-varying-lane fast path (both DRY_WET and CENTER_FREQ) vs 1-frame reference.
    for vary_freq in [false, true] {
        let varying = TestAutomation {
            ids: params.to_vec(),
            values: if vary_freq {
                vec![
                    (0..input.len())
                        .map(|i| Some(ParameterValue::Float(400.0 + 1_200.0 * i as f32 / 128.0)))
                        .collect(),
                    vec![Some(ParameterValue::Float(0.5)); input.len()],
                ]
            } else {
                vec![
                    vec![Some(ParameterValue::Float(900.0)); input.len()],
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
        assert_eq!(out_single, out_ref, "vary_freq={vary_freq}");
    }

    // 3. Bypass preserves input bit-identically.
    let mut bypassed = input.clone();
    rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(bypassed, input);

    // 4. Quiescence via silence, repeated silent blocks, wake-up, and copy_history_from.
    let mut silence = vec![[0.0f32; 2]; 200_000];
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
fn copy_history_preserves_steady_automated_mode_notches_and_lfo_shape() {
    let state = PHASER_FLANGER_DEFINITION.default_state().unwrap();
    let params = [parameter::MODE, parameter::NOTCHES, parameter::LFO_SHAPE];
    let prep = PhaserFlangerDefinition::prepare_owned(&state, 48_000, &params).unwrap();
    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.5,
                (i as f32 * 0.17).cos() * 0.45,
            ]
        })
        .collect();
    let auto = TestAutomation {
        ids: params.to_vec(),
        values: vec![
            vec![Some(ParameterValue::Choice(1)); input.len()], // Flanger (default is Phaser)
            vec![Some(ParameterValue::Choice(4)); input.len()],
            vec![Some(ParameterValue::Choice(2)); input.len()],
        ],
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

#[test]
fn delay_mode_sub_two_frame_delay_does_not_read_unwritten_ring_slot() {
    let mut ch = super::channel::ChannelState::new(0x1234_5678);
    // Write a loud sentinel into ring[0], then advance write_pos all the way around to 0
    // using zeros so ring[write_pos] still holds the 4096-sample-old sentinel `1.0`.
    let _ = ch.process_delay_mode(1.0, 10.0, 0.0);
    for _ in 1..super::DELAY_RING_LEN {
        let _ = ch.process_delay_mode(0.0, 10.0, 0.0);
    }
    // Now write_pos == 0 and ring[0] == 1.0 (unwritten for current sample), while x[n-1] = x[n-2] = 0.
    let out = ch.process_delay_mode(0.0, 1.5, 0.0);
    assert_eq!(
        out, 0.0,
        "delay_frames in [1.0, 2.0) must not read unwritten ring[write_pos]"
    );
}

#[test]
fn delay_ring_covers_max_37ms_flanger_sweep_at_192khz_without_clipping() {
    let mut ch = super::channel::ChannelState::new(0x1234_5678);
    let target_delay = 7_104usize; // 37.0 ms * 192 kHz
    assert!(target_delay <= super::DELAY_RING_LEN - 4);
    let _ = ch.process_delay_mode(1.0, target_delay as f64, 0.0);
    for _ in 1..target_delay {
        let out = ch.process_delay_mode(0.0, target_delay as f64, 0.0);
        assert_eq!(out, 0.0);
    }
    let impulse = ch.process_delay_mode(0.0, target_delay as f64, 0.0);
    assert!(
        (impulse - 1.0).abs() < 1e-5,
        "expected unclipped 37 ms delay impulse at 192 kHz, got {impulse}"
    );
}
