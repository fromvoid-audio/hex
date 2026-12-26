use super::*;
use hex_lattice::{EMPTY_DEVICE_RESOURCES, PreparedNativeProcessor, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

fn sine_block(freq_hz: f64, amplitude: f32, frames: usize, sample_rate: u32) -> Vec<StereoFrame> {
    (0..frames)
        .map(|i| {
            let s = (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin()
                as f32
                * amplitude;
            [s, s]
        })
        .collect()
}

fn rms_tail(frames: &[StereoFrame], skip: usize) -> f64 {
    let slice = &frames[skip..];
    let sum: f64 = slice
        .iter()
        .map(|f| 0.5 * (f64::from(f[0]).powi(2) + f64::from(f[1]).powi(2)))
        .sum();
    (sum / slice.len().max(1) as f64).sqrt()
}

#[test]
fn muting_a_soloed_band_leaves_only_the_other_solos() {
    let render = |ids: &[u32]| {
        let definition = &MULTIBAND_DYNAMICS_DEFINITION;
        let mut state = definition.default_state().unwrap();
        for &id in ids {
            state = definition
                .patch_parameter(
                    &state,
                    ParameterId::from_static(id),
                    ParameterValue::Bool(true),
                )
                .expect("the saved band switch must accept boolean changes");
        }
        let mut runtime = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[])
            .unwrap()
            .create_runtime();
        let mut frames = sine_block(830., 0.5, 1024, 48_000);
        runtime.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
        frames
    };
    // Low solo and mute, mid solo. A muted solo never opens the other bands.
    assert_eq!(render(&[29, 30, 32]), render(&[32]));
    assert_eq!(render(&[29, 30]), vec![[0.; 2]; 1024]);
    assert_ne!(render(&[29, 32]), render(&[32]));
}

#[test]
fn disable_passes_the_untrimmed_band_and_all_three_solos_sum_to_the_original() {
    let render = |params: &[(u32, ParameterValue)]| {
        let definition = &MULTIBAND_DYNAMICS_DEFINITION;
        let mut state = definition.default_state().unwrap();
        for &(id, v) in params {
            state = definition
                .patch_parameter(&state, ParameterId::from_static(id), v)
                .unwrap();
        }
        let mut rt = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[])
            .unwrap()
            .create_runtime();
        let mut input = vec![[0.; 2]; 512];
        input[0] = [1., -0.5];
        let meter = hex_lattice::DeviceMeter::default();
        rt.process_block(&mut input, &EMPTY_DEVICE_RESOURCES);
        rt.publish_meters(Some(&meter));
        (input, meter.take_multiband())
    };
    use ParameterValue::{Bool, Float};
    let (dry, _) = render(&[]);
    let mut sum = vec![[0.; 2]; dry.len()];
    for (band, first) in [7, 14, 21].into_iter().enumerate() {
        let enabled = 28 + 3 * band as u32;
        let solo = (enabled + 1, Bool(true));
        let (reference, _) = render(&[solo]);
        let (disabled, readings) = render(&[
            solo,
            (enabled, Bool(false)),
            (first, Float(-60.)),
            (first + 1, Float(12.)),
            (first + 6, Float(-15.)),
        ]);
        assert_eq!(disabled, reference);
        assert!(readings[band].level > 0.);
        assert_eq!(readings[band].gain_db, 0.);
        for (i, reading) in readings.iter().enumerate() {
            if i != band {
                assert_eq!(reading.level, 0.);
            }
        }
        for (channels, data) in sum.iter_mut().zip(reference) {
            for (dst, sample) in channels.iter_mut().zip(data) {
                *dst += sample;
            }
        }
    }
    for (actual, expected) in sum.iter().flatten().zip(dry.iter().flatten()) {
        // Each stem was rounded separately to f32 before summing.
        assert!((actual - expected).abs() <= 2. * f32::EPSILON);
    }
}

#[test]
fn automated_mute_fades_to_exact_silence_across_block_boundaries() {
    struct Mute(usize);
    impl hex_lattice::NativeParameterAutomation for Mute {
        fn parameter_ids(&self) -> &[ParameterId] {
            const { &[ParameterId::from_static(30)] }
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Bool((16..400).contains(&(self.0 + offset))))
        }
    }
    let def = &MULTIBAND_DYNAMICS_DEFINITION;
    let state = def
        .patch_parameter(
            &def.default_state().unwrap(),
            ParameterId::from_static(29),
            ParameterValue::Bool(true),
        )
        .unwrap();
    let prep =
        MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[ParameterId::from_static(30)])
            .unwrap();
    let render = |size| {
        let mut rt = prep.create_runtime();
        rt.process_block(&mut [[0.5; 2]; 2048], &EMPTY_DEVICE_RESOURCES);
        let mut block = [[0.5; 2]; 800];
        for (n, chunk) in block.chunks_mut(size).enumerate() {
            rt.process_block_with_automation(chunk, None, &Mute(n * size), &EMPTY_DEVICE_RESOURCES)
                .unwrap();
        }
        block
    };
    let frames = render(800);
    assert_eq!(frames, render(37));
    assert!(frames[16][0] > 0.49 && frames[16][0] < frames[15][0]);
    assert!(frames[256..400].iter().all(|f| *f == [0.; 2]));
    assert!(frames[400][0] > 0. && frames[400][0] < 0.01);
    assert!(frames[700][0] > 0.49);
}

#[test]
fn live_bypass_keeps_audio_and_finishes_a_fade_through_a_graph_handoff() {
    let def = &MULTIBAND_DYNAMICS_DEFINITION;
    let mut state = def.default_state().unwrap();
    for (id, value) in [
        (29, ParameterValue::Bool(true)),
        (13, ParameterValue::Float(-18.)),
    ] {
        state = def
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    let mut active = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[])
        .unwrap()
        .create_runtime();
    active.process_block(&mut [[0.5; 2]; 2048], &EMPTY_DEVICE_RESOURCES);
    let bypassed = def
        .patch_parameter(
            &state,
            ParameterId::from_static(28),
            ParameterValue::Bool(false),
        )
        .unwrap();
    let prep = MultibandDynamicsDefinition::prepare_owned(&bypassed, 48_000, &[]).unwrap();
    let mut a = prep.create_runtime();
    a.copy_history_from(active.as_ref());
    let mut fade = [[0.5; 2]; 120];
    a.process_block(&mut fade, &EMPTY_DEVICE_RESOURCES);
    assert!(fade[0][0] > 0.06 && fade[0][0] < 0.07);
    assert!(fade[119][0] > 0.2 && fade[119][0] < 0.4);
    let mut b = prep.create_runtime();
    b.copy_history_from(a.as_ref());
    let mut tail_a = [[0.5; 2]; 120];
    let mut tail_b = tail_a;
    a.process_block(&mut tail_a, &EMPTY_DEVICE_RESOURCES);
    b.process_block(&mut tail_b, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(tail_a, tail_b);
    assert!(tail_b[119][0] > 0.49);
}

#[test]
fn legacy_controls_migrate_exactly_and_switch_words_are_strict() {
    // Historical descriptor order, with non-default values in all three bands.
    let words: [f32; 27] = [
        127.,
        3000.,
        f32::from_bits(1),
        0.8,
        1.5,
        -2.,
        -20.,
        2.,
        -48.,
        3.,
        12.,
        225.,
        1.,
        -12.,
        5.,
        -40.,
        1.5,
        5.,
        95.,
        0.,
        -6.,
        1.,
        -44.,
        1.,
        3.,
        63.,
        -1.,
    ];
    let bytes: Vec<_> = words.into_iter().flat_map(f32::to_le_bytes).collect();
    let old = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 1, bytes.clone()).unwrap();
    let definition = &MULTIBAND_DYNAMICS_DEFINITION;
    let new = definition.migrate_state(&old).unwrap();
    assert_eq!(new.state_version(), 2);
    assert_eq!(&new.payload()[..108], bytes);
    assert_eq!(old.payload(), bytes);
    assert_eq!(definition.migrate_state(&new).unwrap(), new);
    for id in 28..=36 {
        assert_eq!(
            definition
                .read_parameter(&new, ParameterId::from_static(id))
                .unwrap(),
            ParameterValue::Bool((id - 28) % 3 == 0),
        );
        let mut bad = new.payload().to_vec();
        bad[(id as usize - 1) * 4] = 2;
        let invalid = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 2, bad).unwrap();
        assert_eq!(
            definition.migrate_state(&invalid),
            Err(DeviceContractError::MalformedState)
        );
    }
    let mut a = sine_block(400., 0.6, 1024, 48_000);
    let mut b = a.clone();
    for (s, out) in [(&old, &mut a), (&new, &mut b)] {
        MultibandDynamicsDefinition::prepare_owned(s, 48_000, &[])
            .unwrap()
            .create_runtime()
            .process_block(out, &EMPTY_DEVICE_RESOURCES);
    }
    assert_eq!(a, b);
}

#[test]
fn codec_round_trips_and_rejects_malformed_or_unsupported_versions() {
    let default = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    assert_eq!(default.state_version(), 2);
    assert_eq!(default.payload().len(), STATE_BYTES);
    assert_eq!(
        MULTIBAND_DYNAMICS_DEFINITION
            .migrate_state(&default)
            .unwrap(),
        default
    );

    let patched = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &default,
            parameter::LOW_ABOVE_RATIO,
            ParameterValue::Float(4.0),
        )
        .unwrap();
    assert_eq!(
        MULTIBAND_DYNAMICS_DEFINITION
            .read_parameter(&patched, parameter::LOW_ABOVE_RATIO)
            .unwrap(),
        ParameterValue::Float(4.0)
    );

    // Wrong version / truncated / NaN payloads must be explicitly refused.
    let future =
        NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 3, default.payload().to_vec()).unwrap();
    assert_eq!(
        MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let short = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 1, vec![0; 12]).unwrap();
    assert_eq!(
        MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&short),
        Err(DeviceContractError::MalformedState)
    );
    let mut nan_bytes = default.payload().to_vec();
    nan_bytes[0..4].copy_from_slice(&f32::NAN.to_bits().to_le_bytes());
    let nan_state = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 2, nan_bytes).unwrap();
    assert_eq!(
        MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&nan_state),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn lr4_crossover_reconstructs_flat_unity_across_low_mid_and_high_bands() {
    let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    assert_eq!(prepared.algorithmic_latency_frames(), Some(0));

    for freq_hz in [60.0, 120.0, 800.0, 2_500.0, 8_000.0] {
        // 9600 frames at 48 kHz: settle 4800 frames, measure 4800 frames (0.1 s),
        // which is an exact integer number of cycles for every test frequency.
        let input = sine_block(freq_hz, 0.5, 9_600, 48_000);
        let mut output = input.clone();
        let mut runtime = prepared.create_runtime();
        runtime.process_block(&mut output, &EMPTY_DEVICE_RESOURCES);
        let in_rms = rms_tail(&input, 4_800);
        let out_rms = rms_tail(&output, 4_800);
        let diff_db = 20.0 * (out_rms / in_rms).log10();
        assert!(
            diff_db.abs() < 0.01,
            "expected flat 0 dB LR4 sum at {freq_hz} Hz, got {diff_db:.4} dB"
        );
    }
}

#[test]
fn downward_and_upward_compression_operate_independently_per_band() {
    let mut down_state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    // Compress Low band above -18 dB at 4:1; leave Mid and High transparent.
    down_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &down_state,
            parameter::LOW_ABOVE_THRESH,
            ParameterValue::Float(-18.0),
        )
        .unwrap();
    down_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &down_state,
            parameter::LOW_ABOVE_RATIO,
            ParameterValue::Float(4.0),
        )
        .unwrap();
    down_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &down_state,
            parameter::LOW_ATTACK,
            ParameterValue::Float(1.0),
        )
        .unwrap();

    let prepared_down =
        MultibandDynamicsDefinition::prepare_owned(&down_state, 48_000, &[]).unwrap();

    // Loud 55 Hz low-band tone (-6 dBFS peak) should be attenuated significantly.
    let low_in = sine_block(55.0, 0.5, 9_600, 48_000);
    let mut low_out = low_in.clone();
    let mut rt = prepared_down.create_runtime();
    rt.process_block(&mut low_out, &EMPTY_DEVICE_RESOURCES);
    let low_gain_db = 20.0 * (rms_tail(&low_out, 4_800) / rms_tail(&low_in, 4_800)).log10();
    assert!(
        low_gain_db < -4.0,
        "expected downward compression on loud low band, got {low_gain_db:.2} dB"
    );

    // Loud 800 Hz mid-band tone stays transparent since Mid ratio is 1:1.
    let mid_in = sine_block(800.0, 0.5, 9_600, 48_000);
    let mut mid_out = mid_in.clone();
    rt.reset();
    rt.process_block(&mut mid_out, &EMPTY_DEVICE_RESOURCES);
    let mid_gain_db = 20.0 * (rms_tail(&mid_out, 4_800) / rms_tail(&mid_in, 4_800)).log10();
    assert!(
        mid_gain_db.abs() < 0.05,
        "expected transparent mid band, got {mid_gain_db:.4} dB"
    );

    // Upward compress High band below -20 dB at 4:1.
    let mut up_state = down_state;
    up_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &up_state,
            parameter::HIGH_BELOW_THRESH,
            ParameterValue::Float(-20.0),
        )
        .unwrap();
    up_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &up_state,
            parameter::HIGH_BELOW_RATIO,
            ParameterValue::Float(4.0),
        )
        .unwrap();
    up_state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &up_state,
            parameter::HIGH_ATTACK,
            ParameterValue::Float(1.0),
        )
        .unwrap();
    let prepared_up = MultibandDynamicsDefinition::prepare_owned(&up_state, 48_000, &[]).unwrap();

    // Quiet 8 kHz high-band tone (-34 dBFS) should receive upward boost.
    let high_in = sine_block(8_000.0, 0.02, 9_600, 48_000);
    let mut high_out = high_in.clone();
    let mut rt_up = prepared_up.create_runtime();
    rt_up.process_block(&mut high_out, &EMPTY_DEVICE_RESOURCES);
    let high_gain_db = 20.0 * (rms_tail(&high_out, 4_800) / rms_tail(&high_in, 4_800)).log10();
    assert!(
        high_gain_db > 4.0,
        "expected upward boost on quiet high band, got {high_gain_db:.2} dB"
    );

    // Pure silence never explodes into noise despite upward compression.
    let mut silence = vec![[0.0, 0.0]; 2_048];
    rt_up.reset();
    rt_up.process_block(&mut silence, &EMPTY_DEVICE_RESOURCES);
    assert!(silence.iter().all(|&f| f == [0.0, 0.0]));
    assert!(rt_up.is_quiescent());
}

#[test]
fn block_partition_invariance_extreme_inputs_and_quiescence() {
    let mut state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(
            &state,
            parameter::MID_ABOVE_RATIO,
            ParameterValue::Float(6.0),
        )
        .unwrap();
    state = MULTIBAND_DYNAMICS_DEFINITION
        .patch_parameter(&state, parameter::DETECTOR, ParameterValue::Choice(1)) // RMS
        .unwrap();
    let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();

    let input = sine_block(750.0, 0.8, 1_024, 48_000);
    let mut whole = input.clone();
    let mut rt_whole = prepared.create_runtime();
    rt_whole.process_block(&mut whole, &EMPTY_DEVICE_RESOURCES);

    let mut split = input;
    let mut rt_split = prepared.create_runtime();
    let mut cursor = 0;
    for chunk in [1, 7, 13, 64, 128, 31, 255, 525] {
        let end = (cursor + chunk).min(split.len());
        rt_split.process_block(&mut split[cursor..end], &EMPTY_DEVICE_RESOURCES);
        cursor = end;
    }
    assert_eq!(whole, split, "block partitioning must be bit-exact");

    // Non-finite inputs are sanitized to finite output.
    let mut bad = vec![[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, 0.25]];
    rt_whole.process_block(&mut bad, &EMPTY_DEVICE_RESOURCES);
    assert!(bad.iter().flatten().all(|s| s.is_finite()));

    // Reset restores quiescence.
    rt_whole.reset();
    assert!(rt_whole.is_quiescent());
}

#[test]
fn copy_history_preserves_steady_automated_discrete_settings() {
    struct ConstParam {
        id: ParameterId,
        value: ParameterValue,
    }
    impl hex_lattice::NativeParameterAutomation for ConstParam {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&self.id)
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == self.id).then_some(self.value)
        }
        fn constant_block_values(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            output[0] = Some(self.value);
            Ok(true)
        }
    }

    let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    let prep =
        MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[parameter::MID_ABOVE_RATIO])
            .unwrap();
    let auto = ConstParam {
        id: parameter::MID_ABOVE_RATIO,
        value: ParameterValue::Float(10.0),
    };
    let input = sine_block(1_000.0, 0.9, 512, 48_000);
    let mut rt = prep.create_runtime();
    let mut warmup = input.clone();
    rt.process_block_with_automation(&mut warmup, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();

    let mut successor = prep.create_runtime();
    successor.copy_history_from(rt.as_ref());

    let mut out_orig = input.clone();
    let mut out_copy = input;
    rt.process_block_with_automation(&mut out_orig, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    successor
        .process_block_with_automation(&mut out_copy, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    assert_eq!(out_orig, out_copy);
}

#[test]
fn upward_to_downward_transition_uses_attack_time_not_release() {
    let mut state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    for (param, val) in [
        (parameter::MID_BELOW_THRESH, ParameterValue::Float(-20.0)),
        (parameter::MID_BELOW_RATIO, ParameterValue::Float(4.0)),
        (parameter::MID_ABOVE_THRESH, ParameterValue::Float(-12.0)),
        (parameter::MID_ABOVE_RATIO, ParameterValue::Float(8.0)),
        (parameter::MID_ATTACK, ParameterValue::Float(1.0)),
        (parameter::MID_RELEASE, ParameterValue::Float(2_000.0)),
    ] {
        state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(&state, param, val)
            .unwrap();
    }
    let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let mut rt = prepared.create_runtime();

    // Establish strong positive upward boost with a quiet mid-band tone.
    let mut quiet = sine_block(750.0, 0.02, 9_600, 48_000);
    rt.process_block(&mut quiet, &EMPTY_DEVICE_RESOURCES);
    let quiet_gain_db =
        20.0 * (rms_tail(&quiet, 4_800) / 0.02_f64 * std::f64::consts::SQRT_2).log10();
    assert!(
        quiet_gain_db > 3.0,
        "expected upward boost prior to loud transient, got {quiet_gain_db:.2} dB"
    );

    // Immediately switch to a loud mid-band tone: fast 1 ms attack must pull gain below 0 dB
    // within 20 ms instead of decaying at the 2000 ms release time constant.
    let loud_in = sine_block(750.0, 0.9, 1_440, 48_000);
    let mut loud_out = loud_in.clone();
    rt.process_block(&mut loud_out, &EMPTY_DEVICE_RESOURCES);
    let loud_gain_db = 20.0 * (rms_tail(&loud_out, 480) / rms_tail(&loud_in, 480)).log10();
    assert!(
        loud_gain_db < -3.0,
        "expected fast downward attack after upward boost, got {loud_gain_db:.2} dB"
    );
}

#[test]
fn max_release_and_time_scale_reach_quiescence_within_declared_tail() {
    let mut state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    for (param, val) in [
        (parameter::MID_ABOVE_THRESH, ParameterValue::Float(-24.0)),
        (parameter::MID_ABOVE_RATIO, ParameterValue::Float(8.0)),
        (parameter::MID_ATTACK, ParameterValue::Float(1.0)),
        (parameter::MID_RELEASE, ParameterValue::Float(2_000.0)),
        (parameter::TIME, ParameterValue::Float(10.0)),
    ] {
        state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(&state, param, val)
            .unwrap();
    }
    let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 8_000, &[]).unwrap();
    let max_tail = match prepared.output_tail() {
        hex_lattice::OutputTail::Finite { max_tail_frames } => max_tail_frames as usize,
        other => panic!("expected finite tail, got {other:?}"),
    };
    let mut rt = prepared.create_runtime();

    let mut burst = sine_block(750.0, 0.9, 512, 8_000);
    rt.process_block(&mut burst, &EMPTY_DEVICE_RESOURCES);
    assert!(!rt.is_quiescent());

    let mut silence = vec![[0.0_f32; 2]; max_tail];
    rt.process_block(&mut silence, &EMPTY_DEVICE_RESOURCES);
    assert!(
        rt.is_quiescent(),
        "multiband dynamics must become quiescent at declared OutputTail::Finite ceiling ({max_tail} frames)"
    );
    assert_eq!(silence[max_tail - 1], [0.0, 0.0]);
}

#[test]
fn negative_zero_silence_counts_toward_finite_tail_quiescence() {
    let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 8_000, &[]).unwrap();
    let hex_lattice::OutputTail::Finite { max_tail_frames } = prepared.output_tail() else {
        panic!("expected finite tail");
    };
    let mut rt = prepared.create_runtime();
    let mut burst = sine_block(750.0, 0.8, 128, 8_000);
    rt.process_block(&mut burst, &EMPTY_DEVICE_RESOURCES);
    assert!(!rt.is_quiescent());

    let mut neg_zero = vec![[-0.0_f32, -0.0_f32]; max_tail_frames as usize];
    rt.process_block(&mut neg_zero, &EMPTY_DEVICE_RESOURCES);
    assert!(
        rt.is_quiescent(),
        "negative zero (-0.0) silence must advance quiescence countdown"
    );
}

#[test]
fn metering_follows_band_detector_and_applied_dynamics_before_trim() {
    let def = &MULTIBAND_DYNAMICS_DEFINITION;
    for (band, hz, amplitude, ratio, detector) in [
        (0, 30., 0.8, parameter::LOW_ABOVE_RATIO, 0),
        (1, 600., 0.001, parameter::MID_BELOW_RATIO, 1),
        (2, 12000., 0.5, parameter::HIGH_ABOVE_RATIO, 0),
    ] {
        let state = def.default_state().unwrap();
        let state = def
            .patch_parameter(&state, ratio, ParameterValue::Float(4.))
            .unwrap();
        let state = def
            .patch_parameter(
                &state,
                parameter::DETECTOR,
                ParameterValue::Choice(detector),
            )
            .unwrap();
        let state = def
            .patch_parameter(&state, parameter::LOW_GAIN, ParameterValue::Float(6.))
            .unwrap();
        let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut runtime = prepared.create_runtime();
        let meter = hex_lattice::DeviceMeter::default();
        let mut frames = sine_block(hz, amplitude, 24000, 48000);
        // At 12 kHz there are only four samples per cycle. Crossover phase
        // changes the sample peak even when the passband gain is near unity.
        let mut channel = crossover::CrossoverChannelState::default();
        let sample_peak = frames
            .iter()
            .map(|frame| channel.split(f64::from(frame[0]), &prepared.crossover)[band].abs() as f32)
            .skip(22000)
            .fold(0., f32::max);
        runtime.process_block(&mut frames[..22000], &EMPTY_DEVICE_RESOURCES);
        runtime.publish_meters(None);
        for block in frames[22000..].chunks_mut(127) {
            runtime.process_block(block, &EMPTY_DEVICE_RESOURCES);
            runtime.publish_meters(Some(&meter));
        }
        let readings = meter.take_multiband();
        let selected = readings[band];
        if detector == 1 {
            let expected = amplitude * std::f32::consts::FRAC_1_SQRT_2;
            assert!(
                (selected.level - expected).abs() < amplitude * 0.06,
                "{readings:?}"
            );
        } else {
            assert_eq!(selected.level, sample_peak);
        }
        for (i, reading) in readings.iter().enumerate() {
            if i != band {
                assert!(reading.level < amplitude * 0.1);
                assert_eq!(reading.gain_db, 0.);
            }
        }
        if band == 1 {
            assert!(selected.gain_db > 3.);
        } else {
            assert!(selected.gain_db < -1.);
        }
        assert_eq!(
            meter.take_multiband(),
            [hex_lattice::BandReading::default(); 3]
        );
    }
}
