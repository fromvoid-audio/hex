use super::*;
use hex_lattice::{NativeDeviceRegistry, PreparedNativeProcessor};

static DEFINITIONS: [&dyn NativeDeviceDefinition; 1] = [&AUTO_PAN_DEFINITION];

fn registry() -> NativeDeviceRegistry<'static> {
    NativeDeviceRegistry::new(&DEFINITIONS).expect("valid Auto Pan registry")
}

fn patch(state: &NativeDeviceState, id: ParameterId, value: f32) -> NativeDeviceState {
    AUTO_PAN_DEFINITION
        .patch_parameter(state, id, ParameterValue::Float(value))
        .expect("valid Auto Pan parameter")
}

fn prepared(state: &NativeDeviceState, sample_rate: u32) -> Box<dyn PreparedNativeProcessor> {
    AUTO_PAN_DEFINITION
        .prepare_processor(
            state,
            &hex_lattice::DevicePreparationContext {
                sample_rate,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .expect("valid Auto Pan preparation")
        .expect("stateful Auto Pan")
}

fn runtime(state: &NativeDeviceState, sample_rate: u32) -> Box<dyn NativeProcessorRuntime> {
    prepared(state, sample_rate).create_runtime()
}

#[test]
fn defaults_and_generic_codec_roundtrip_four_controls() {
    let registry = registry();
    let state = registry.default_state(AUTO_PAN_TYPE_ID).expect("defaults");
    assert_eq!(state.state_version(), AUTO_PAN_STATE_VERSION);
    assert_eq!(state.payload().len(), STATE_BYTES);
    assert_eq!(registry.migrate_state(&state).expect("migration"), state);
    for (id, expected) in [
        (parameter::AMOUNT, 0.5),
        (parameter::RATE, 1.0),
        (parameter::RIGHT_PHASE, 180.0),
    ] {
        assert_eq!(
            AUTO_PAN_DEFINITION.read_parameter(&state, id),
            Ok(ParameterValue::Float(expected))
        );
    }
    assert!(
        DESCRIPTORS
            .iter()
            .all(|descriptor| descriptor.validate_descriptor().is_ok())
    );
    assert_eq!(
        AUTO_PAN_DEFINITION.prepare_matrix(&state),
        Err(DeviceContractError::UnsupportedProcessingClass)
    );
}

#[test]
fn rejects_malformed_versions_payloads_nonfinite_parameters_and_sample_rates() {
    let state = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    for (id, value) in [
        (parameter::AMOUNT, f32::NAN),
        (parameter::AMOUNT, -0.01),
        (parameter::AMOUNT, 1.01),
        (parameter::RATE, 0.049),
        (parameter::RATE, 20.01),
        (parameter::RIGHT_PHASE, f32::INFINITY),
        (parameter::RIGHT_PHASE, -0.01),
        (parameter::RIGHT_PHASE, 360.01),
    ] {
        assert!(
            AUTO_PAN_DEFINITION
                .patch_parameter(&state, id, ParameterValue::Float(value))
                .is_err()
        );
    }
    for length in [STATE_BYTES - 1, STATE_BYTES + 1] {
        let malformed =
            NativeDeviceState::new(AUTO_PAN_TYPE_ID, AUTO_PAN_STATE_VERSION, vec![0; length])
                .expect("bounded malformed payload");
        assert_eq!(
            AUTO_PAN_DEFINITION.migrate_state(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }
    let wrong = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.gate"),
        1,
        state.payload().to_vec(),
    )
    .expect("wrong type state");
    assert_eq!(
        AUTO_PAN_DEFINITION.migrate_state(&wrong),
        Err(DeviceContractError::WrongDeviceType)
    );
    let future = NativeDeviceState::new(
        AUTO_PAN_TYPE_ID,
        AUTO_PAN_STATE_VERSION + 1,
        state.payload().to_vec(),
    )
    .expect("future version");
    assert_eq!(
        AUTO_PAN_DEFINITION.migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let mut nonfinite = state.payload().to_vec();
    nonfinite[4..8].copy_from_slice(&f32::NAN.to_le_bytes());
    let nonfinite = NativeDeviceState::new(AUTO_PAN_TYPE_ID, AUTO_PAN_STATE_VERSION, nonfinite)
        .expect("bounded nonfinite state");
    assert_eq!(
        AUTO_PAN_DEFINITION.migrate_state(&nonfinite),
        Err(DeviceContractError::InvalidParameterValue)
    );
    for sample_rate in [0, 7_999, 192_001] {
        assert!(
            AUTO_PAN_DEFINITION
                .prepare_processor(
                    &state,
                    &hex_lattice::DevicePreparationContext {
                        sample_rate,
                        tuning: &hex_lattice::TuningTable::default(),
                        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES
                    }
                )
                .is_err()
        );
    }
    for sample_rate in [8_000, 48_000, 192_000] {
        assert!(
            AUTO_PAN_DEFINITION
                .prepare_processor(
                    &state,
                    &hex_lattice::DevicePreparationContext {
                        sample_rate,
                        tuning: &hex_lattice::TuningTable::default(),
                        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES
                    }
                )
                .is_ok()
        );
    }
}

#[test]
fn sine_pan_has_complementary_channels_and_zero_amount_is_bit_exact_unity() {
    let state = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let mut pan = runtime(&state, 8_000);
    let mut samples = [[1.0, 1.0]; 6_001];
    pan.process_block(&mut samples[..1], &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(samples[0], [0.75, 0.75]);
    pan.process_block(&mut samples[1..2_001], &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!((samples[2_000][0] - 1.0).abs() < 1.0e-12);
    assert!((samples[2_000][1] - 0.5).abs() < 1.0e-12);
    pan.process_block(
        &mut samples[2_001..4_001],
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    );
    assert_eq!(samples[4_000], [0.75, 0.75]);
    pan.process_block(&mut samples[4_001..], &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!((samples[6_000][0] - 0.5).abs() < 1.0e-12);
    assert!((samples[6_000][1] - 1.0).abs() < 1.0e-12);

    let unity = patch(&state, parameter::AMOUNT, 0.0);
    let mut unity_runtime = runtime(&unity, 48_000);
    let mut values = [[f32::from_bits(0x3e80_0001), -0.75], [0.0, -0.0]];
    let original = values;
    unity_runtime.process_block(&mut values, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(
        values.map(|frame| frame.map(f32::to_bits)),
        original.map(|frame| frame.map(f32::to_bits))
    );
}

#[test]
fn zero_offset_tremolo_reset_and_block_partition_are_deterministic() {
    let defaults = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let tremolo = patch(&defaults, parameter::RIGHT_PHASE, 0.0);
    let mut whole = runtime(&tremolo, 8_000);
    let mut split = runtime(&tremolo, 8_000);
    let mut a = [[1.0, 1.0]; 4_017];
    let mut b = a;
    whole.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    for chunk in b.chunks_mut(113) {
        split.process_block(chunk, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    }
    assert_eq!(a, b);
    assert_eq!(a[0][0], 0.75);
    assert_eq!(a[0][0], a[0][1]);
    assert!((a[2_000][0] - 1.0).abs() < 1.0e-7);
    assert_eq!(a[2_000][0], a[2_000][1]);
    whole.reset();
    let mut restarted = [[1.0, 1.0]; 2];
    whole.process_block(&mut restarted, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(restarted[0], [0.75, 0.75]);
    assert_eq!(restarted[1], [0.750_196_35, 0.750_196_35]);
}

#[test]
fn bypass_advances_clock_and_nonfinite_frames_sanitize_without_skipping_clock() {
    let state = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let mut bypassed = runtime(&state, 8_000);
    let mut continuous = runtime(&state, 8_000);
    let mut dry = [[0.25, -0.75]; 2_000];
    let original = dry;
    bypassed.process_bypassed_block(&mut dry, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(dry, original);
    let mut after_bypass = [[1.0, 1.0]; 1];
    let mut after_silence = [[1.0, 1.0]; 1];
    bypassed.process_block(&mut after_bypass, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    continuous.process_block(
        &mut [[1.0, 1.0]; 2_000],
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    );
    continuous.process_block(&mut after_silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(after_bypass, after_silence);

    let mut with_bad = runtime(&state, 8_000);
    let mut untouched = runtime(&state, 8_000);
    let mut bad = [[f32::NAN, 0.25], [1.0, 1.0]];
    with_bad.process_block(&mut bad, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut baseline = [[0.0, 0.25], [1.0, 1.0]];
    untouched.process_block(&mut baseline, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(bad[0], baseline[0]);
    assert_eq!(bad[1], baseline[1]);
}

#[test]
fn compatible_transfer_preserves_phase_and_unchanged_ramps_while_retargeting_changed_controls() {
    let initial = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let old = runtime(&initial, 8_000);
    let edit = patch(&initial, parameter::AMOUNT, 1.0);
    let mut target = runtime(&edit, 8_000);
    target.copy_history_from(old.as_ref());
    let old_pan = old
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("old runtime");
    let target_pan = target
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("new runtime");
    assert_eq!(target_pan.dsp.amount.remaining(), 40);

    let mut first = [[1.0, 1.0]; 10];
    target.process_block(&mut first, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let in_flight = target
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(in_flight.dsp.amount.remaining(), 30);
    let transferred = runtime(&edit, 8_000);
    let mut same = transferred;
    same.copy_history_from(target.as_ref());
    let same_state = same
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(same_state.dsp.phase_cycles, in_flight.dsp.phase_cycles);
    assert_eq!(same_state.dsp.amount.value(), in_flight.dsp.amount.value());
    assert_eq!(same_state.dsp.amount.step(), in_flight.dsp.amount.step());
    assert_eq!(
        same_state.dsp.amount.remaining(),
        in_flight.dsp.amount.remaining()
    );

    let second_edit = patch(&edit, parameter::RATE, 2.0);
    let mut retargeted = runtime(&second_edit, 8_000);
    retargeted.copy_history_from(target.as_ref());
    let retargeted = retargeted
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(
        retargeted.dsp.amount.remaining(),
        in_flight.dsp.amount.remaining()
    );
    assert_eq!(retargeted.dsp.amount.step(), in_flight.dsp.amount.step());
    assert_eq!(retargeted.dsp.rate_hz.remaining(), 40);
    assert_ne!(retargeted.dsp.phase_cycles, old_pan.dsp.phase_cycles);

    let phase_tie = shortest_degrees(0.0, 180.0);
    assert_eq!(phase_tie, 180.0);
    assert_eq!(shortest_degrees(350.0, 10.0), 20.0);
    assert_eq!(shortest_degrees(10.0, 350.0), -20.0);
}

#[test]
fn edits_reach_targets_on_exactly_five_milliseconds_and_phase_retargets_by_shortest_arc() {
    let defaults = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let amount_one = patch(&defaults, parameter::AMOUNT, 1.0);
    let source = runtime(&defaults, 8_000);
    let mut edited = runtime(&amount_one, 8_000);
    edited.copy_history_from(source.as_ref());

    let mut first_ramp_frames = [[1.0, 1.0]; 39];
    edited.process_block(&mut first_ramp_frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let ramp = edited
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(ramp.dsp.amount.remaining(), 1);
    assert!((ramp.dsp.amount.value() - (0.5 + 0.5 * 39.0 / 40.0)).abs() < 1.0e-14);
    let mut final_ramp_frame = [[1.0, 1.0]];
    edited.process_block(&mut final_ramp_frame, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let ramp = edited
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(ramp.dsp.amount.value(), 1.0);
    assert_eq!(ramp.dsp.amount.remaining(), 0);
    let mut held_frame = [[1.0, 1.0]];
    edited.process_block(&mut held_frame, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(
        edited
            .as_any()
            .downcast_ref::<AutoPanRuntime>()
            .expect("runtime")
            .dsp
            .amount
            .value(),
        1.0
    );

    let rate_two = patch(&defaults, parameter::RATE, 2.0);
    let rate_source = runtime(&defaults, 8_000);
    let mut rate_edit = runtime(&rate_two, 8_000);
    rate_edit.copy_history_from(rate_source.as_ref());
    let mut rate_ramp = [[1.0, 1.0]; 40];
    rate_edit.process_block(&mut rate_ramp, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let rate_state = rate_edit
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(rate_state.dsp.rate_hz.value(), 2.0);
    assert_eq!(rate_state.dsp.rate_hz.remaining(), 0);
    assert!((rate_state.dsp.phase_cycles - 60.5 / 8_000.0).abs() < 1.0e-14);
    let phase = rate_state.dsp.phase_cycles;
    let mut after_rate_ramp = [[1.0, 1.0]];
    rate_edit.process_block(&mut after_rate_ramp, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let expected_left = (0.5 + 0.5 * (1.0 + (std::f64::consts::TAU * phase).sin()) * 0.5) as f32;
    assert_eq!(after_rate_ramp[0][0], expected_left);

    let phase_zero = patch(&defaults, parameter::RIGHT_PHASE, 0.0);
    let mut phase_edit = runtime(&phase_zero, 8_000);
    let phase_source = runtime(&defaults, 8_000);
    phase_edit.copy_history_from(phase_source.as_ref());
    let mut first = [[1.0, 1.0]; 20];
    phase_edit.process_block(&mut first, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let phase = phase_edit
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert!((phase.dsp.right_phase_degrees.value() - 270.0).abs() < 1.0e-12);
    assert_eq!(phase.dsp.right_phase_degrees.remaining(), 20);
    let phase_at_sample_20 = 19.0 / 8_000.0;
    let expected_lfo =
        (1.0 + (std::f64::consts::TAU * (phase_at_sample_20 + 270.0 / 360.0)).sin()) * 0.5;
    let expected_right = (0.5 + 0.5 * expected_lfo) as f32;
    assert_eq!(first[19][1], expected_right);

    let phase_ninety = patch(&phase_zero, parameter::RIGHT_PHASE, 90.0);
    let mut retargeted = runtime(&phase_ninety, 8_000);
    retargeted.copy_history_from(phase_edit.as_ref());
    let mut retarget_first = [[1.0, 1.0]];
    retargeted.process_block(&mut retarget_first, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let retargeted = retargeted
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert!((retargeted.dsp.right_phase_degrees.value() - 274.5).abs() < 1.0e-12);
    assert_eq!(retargeted.dsp.right_phase_degrees.remaining(), 39);

    // 360 and 0 are equivalent targets, so an unrelated in-flight phase ramp
    // must be inherited unchanged instead of restarted.
    let phase_360 = patch(&phase_zero, parameter::RIGHT_PHASE, 360.0);
    let mut equivalent = runtime(&phase_360, 8_000);
    equivalent.copy_history_from(phase_edit.as_ref());
    let equivalent = equivalent
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    let in_flight = phase_edit
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(
        equivalent.dsp.right_phase_degrees.value(),
        in_flight.dsp.right_phase_degrees.value()
    );
    assert_eq!(
        equivalent.dsp.right_phase_degrees.step(),
        in_flight.dsp.right_phase_degrees.step()
    );
    assert_eq!(
        equivalent.dsp.right_phase_degrees.remaining(),
        in_flight.dsp.right_phase_degrees.remaining()
    );
}

#[test]
fn reset_clears_phase_and_ramps_and_360_degrees_matches_zero() {
    let defaults = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let mut phase_zero = runtime(&patch(&defaults, parameter::RIGHT_PHASE, 0.0), 8_000);
    let mut phase_full = runtime(&patch(&defaults, parameter::RIGHT_PHASE, 360.0), 8_000);
    let mut a = [[1.0, 1.0]; 17];
    let mut b = a;
    phase_zero.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    phase_full.process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(a, b);

    let changed = patch(&defaults, parameter::AMOUNT, 1.0);
    let mut source = runtime(&defaults, 8_000);
    let mut candidate = runtime(&changed, 8_000);
    candidate.copy_history_from(source.as_ref());
    candidate.reset();
    let candidate = candidate
        .as_any()
        .downcast_ref::<AutoPanRuntime>()
        .expect("runtime");
    assert_eq!(candidate.dsp.phase_cycles, 0.0);
    assert_eq!(candidate.dsp.amount.value(), 1.0);
    assert_eq!(candidate.dsp.amount.target(), 1.0);
    assert_eq!(candidate.dsp.amount.remaining(), 0);
    source.reset();
}

#[test]
fn stateful_auto_pan_declares_zero_latency_and_tail_and_is_quiescent() {
    let state = registry()
        .default_state(AUTO_PAN_TYPE_ID)
        .expect("defaults");
    let processor = prepared(&state, 48_000);
    assert_eq!(processor.algorithmic_latency_frames(), Some(0));
    assert_eq!(
        processor.output_tail(),
        OutputTail::Finite { max_tail_frames: 0 }
    );
    let runtime = processor.create_runtime();
    assert!(runtime.is_quiescent());
    assert_eq!(
        processor.declared_runtime_bytes(),
        std::mem::size_of::<AutoPanRuntime>()
    );
}

#[test]
fn original_sine_pcm_fingerprint() {
    for (rate, expected) in [
        (8000, 0xedd6697d940d64a7_u64),
        (22050, 0x590f0440b4abe9a6_u64),
        (44100, 0xde98d6caef67dc78_u64),
        (48000, 0xd5118d20611337d6_u64),
        (96000, 0xd98e1558236b1ca7_u64),
        (192000, 0x898e485e23dd7ec4_u64),
    ] {
        let state = AUTO_PAN_DEFINITION.default_state().unwrap();
        let mut frames: Vec<_> = (0..2049)
            .map(|n| {
                let x = ((n * 97 % 521) as f32 - 260.0) / 270.0;
                [x, x * -0.173 + (n % 7) as f32 * 0.013]
            })
            .collect();
        runtime(&state, rate).process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut hash = 0xcbf29ce484222325_u64;
        for value in frames.iter().flatten() {
            for byte in value.to_bits().to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
        }
        assert_eq!(hash, expected, "pre-waveform Sine PCM {rate}");
    }
}

#[test]
fn selectable_square_changes_actual_pcm_at_quarter_cycle() {
    let state = patch(
        &AUTO_PAN_DEFINITION.default_state().unwrap(),
        parameter::AMOUNT,
        1.0,
    );
    let square = AUTO_PAN_DEFINITION
        .patch_parameter(
            &state,
            ParameterId::from_static(4),
            ParameterValue::Choice(4),
        )
        .expect("actual waveform choice");
    let mut signal = [[1.0, -0.25]; 2001];
    runtime(&square, 8000).process_block(&mut signal, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(signal[2000], [1.0, -0.0]);
}

fn choice(state: &NativeDeviceState, shape: u32) -> NativeDeviceState {
    AUTO_PAN_DEFINITION
        .patch_parameter(state, parameter::WAVEFORM, ParameterValue::Choice(shape))
        .unwrap()
}

#[test]
fn independent_quarter_cycle_channel_oracles_and_zero_amount_cover_all_shapes() {
    let levels = [
        [0.5, 1.0, 0.5, 0.0],
        [0.5, 1.0, 0.5, 0.0],
        [0.0, 0.25, 0.5, 0.75],
        [1.0, 0.75, 0.5, 0.25],
        [1.0, 1.0, 0.0, 0.0],
    ];
    for (shape, expected) in levels.iter().enumerate() {
        for (degrees, offset) in [(0.0, 0), (180.0, 2), (360.0, 0)] {
            for amount in [0.0_f32, 0.3, 1.0] {
                let state = patch(
                    &patch(
                        &choice(&AUTO_PAN_DEFINITION.default_state().unwrap(), shape as u32),
                        parameter::AMOUNT,
                        amount,
                    ),
                    parameter::RIGHT_PHASE,
                    degrees,
                );
                for quarter in 0..4 {
                    // Seed exact rational phases to test signed step boundaries
                    // independently of floating point clock accumulation.
                    let prepared = prepared(&state, 48000);
                    let boxed = prepared.create_runtime();
                    let initial = boxed.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
                    let mut pan = copy_runtime(initial);
                    pan.dsp.phase_cycles = quarter as f64 / 4.0;
                    let input = [0.8, -0.25];
                    let mut sample = [input];
                    pan.process_block(&mut sample, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                    for (channel, lfo) in [expected[quarter], expected[(quarter + offset) % 4]]
                        .into_iter()
                        .enumerate()
                    {
                        let gain = 1.0 - f64::from(amount) + f64::from(amount) * lfo;
                        assert!(
                            (f64::from(sample[0][channel]) - f64::from(input[channel]) * gain)
                                .abs()
                                < 8.0e-8
                        );
                        if amount == 0.0 {
                            assert_eq!(sample[0][channel].to_bits(), input[channel].to_bits());
                        }
                    }
                }
            }
        }
    }
}
fn copy_runtime(p: &AutoPanRuntime) -> AutoPanRuntime {
    *p
}

#[test]
fn shape_changes_crossfade_independent_steady_streams_without_clock_reset_or_block_restart() {
    for rate in [8000_u32, 22050, 44100, 48000, 96000, 192000] {
        for (from, to) in [(0, 4), (4, 2), (2, 1), (1, 3), (3, 0)] {
            let base = patch(
                &AUTO_PAN_DEFINITION.default_state().unwrap(),
                parameter::RATE,
                20.0,
            );
            let old_state = choice(&base, from);
            let new_state = choice(&base, to);
            let source = runtime(&old_state, rate);
            let mut actual = runtime(&new_state, rate);
            actual.copy_history_from(source.as_ref());
            let count = rate.div_ceil(200) as usize;
            let input = [0.8, -0.21];
            let mut samples = vec![input; count + 17];
            let mut a = samples.clone();
            let mut b = samples.clone();
            runtime(&old_state, rate).process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            runtime(&new_state, rate).process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            let mut start = 0;
            for length in [1, 7, 31, 2, 503].into_iter().cycle() {
                if start == samples.len() {
                    break;
                }
                let end = (start + length).min(samples.len());
                let mut twin = runtime(&new_state, rate);
                twin.copy_history_from(actual.as_ref());
                twin.process_block(
                    &mut samples[start..end],
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                );
                actual = twin;
                start = end;
            }
            for (index, sample) in samples.iter().enumerate() {
                let t = ((index + 1) as f64 / count as f64).min(1.0);
                for (channel, value) in sample.iter().enumerate() {
                    let expected =
                        (1.0 - t) * f64::from(a[index][channel]) + t * f64::from(b[index][channel]);
                    assert!(
                        (f64::from(*value) - expected).abs() < 1.3e-7,
                        "rate{rate} pair{from}->{to} frame{index}"
                    );
                }
            }
            let state = actual.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
            let expected_phase = ((count + 17) as f64 * 20.0 / f64::from(rate)).rem_euclid(1.0);
            assert!((state.dsp.phase_cycles - expected_phase).abs() < 1.0e-12);
            assert!(
                state
                    .dsp
                    .waveform_weights
                    .iter()
                    .all(|w| w.remaining() == 0)
            );
            assert_eq!(
                source
                    .as_any()
                    .downcast_ref::<AutoPanRuntime>()
                    .unwrap()
                    .dsp
                    .phase_cycles,
                0.0,
                "speculative copies never mutate committed source"
            );
            let mut bypass = runtime(&new_state, rate);
            bypass.copy_history_from(source.as_ref());
            let mut dry = vec![input; count + 17];
            bypass.process_bypassed_block(&mut dry, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            assert!(dry.iter().all(|x| *x == input));
            let mut next = [input; 11];
            let mut other = next;
            bypass.process_block(&mut next, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            actual.process_block(&mut other, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            assert_eq!(next, other);
            actual.reset();
            let mut reset = [input; 11];
            let mut fresh = reset;
            actual.process_block(&mut reset, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            runtime(&new_state, rate)
                .process_block(&mut fresh, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            assert_eq!(reset, fresh);
        }
    }
}

#[test]
fn shape_codec_semantics_preview_and_rapid_retarget_remain_validated() {
    let base = AUTO_PAN_DEFINITION.default_state().unwrap();
    // v1 decodes (crate::state_migration_tests); its values are still validated.
    let legacy = NativeDeviceState::new(AUTO_PAN_TYPE_ID, 1, vec![0; 12]).unwrap();
    assert_eq!(
        AUTO_PAN_DEFINITION.migrate_state(&legacy),
        Err(DeviceContractError::InvalidParameterValue)
    );
    for value in [
        ParameterValue::Choice(Waveform::COUNT as u32),
        ParameterValue::Choice(u32::MAX),
        ParameterValue::Float(f32::NAN),
        ParameterValue::Float(1.0),
        ParameterValue::Bool(true),
    ] {
        assert!(
            AUTO_PAN_DEFINITION
                .patch_parameter(&base, parameter::WAVEFORM, value)
                .is_err()
        );
    }
    let mut corrupt = base.payload().to_vec();
    corrupt[24..28].copy_from_slice(&(Waveform::COUNT as u32).to_le_bytes());
    assert!(
        waveform_preview(
            &NativeDeviceState::new(AUTO_PAN_TYPE_ID, AUTO_PAN_STATE_VERSION, corrupt).unwrap()
        )
        .is_err()
    );
    for shape in 0..Waveform::COUNT as u32 {
        let state = choice(&base, shape);
        assert_eq!(AUTO_PAN_DEFINITION.migrate_state(&state).unwrap(), state);
        assert_eq!(
            AUTO_PAN_DEFINITION
                .read_parameter(&state, parameter::WAVEFORM)
                .unwrap(),
            ParameterValue::Choice(shape)
        );
        let semantics = AUTO_PAN_DEFINITION
            .parameter_semantics_for_state(&state, parameter::WAVEFORM)
            .unwrap()
            .unwrap();
        assert_eq!(
            semantics.stepping,
            hex_lattice_contract::ParameterStepping::Choice
        );
        let preview = waveform_preview(&state).unwrap();
        for points in [preview.left, preview.right] {
            assert!(
                points
                    .iter()
                    .all(|[x, y]| (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y))
            );
        }
        assert_eq!(
            waveform_preview(&patch(&state, parameter::RATE, 20.0)).unwrap(),
            preview,
            "one normalized cycle is rate-independent"
        );
    }
    let old = runtime(&base, 8000);
    let square = choice(&base, 4);
    let triangle = choice(&base, 1);
    let mut change = runtime(&square, 8000);
    change.copy_history_from(old.as_ref());
    change.process_block(&mut [[1.0, 1.0]; 20], &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let before = change.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
    let mut rapid = runtime(&triangle, 8000);
    rapid.copy_history_from(change.as_ref());
    let after = rapid.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
    assert_eq!(after.dsp.phase_cycles, before.dsp.phase_cycles);
    assert_eq!(
        after.dsp.waveform_weights.map(|w| w.value()),
        before.dsp.waveform_weights.map(|w| w.value())
    );
    rapid.process_block(&mut [[1.0, 1.0]; 40], &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let settled = rapid.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
    assert_eq!(settled.dsp.waveform_weights[1].value(), 1.0);
}

#[test]
fn intrinsic_edges_and_harmonic_content_are_explicit_not_alias_free_claims() {
    let e = 1.0e-9;
    assert_eq!(Waveform::Square.lfo(0.5 - e), 1.0);
    assert_eq!(Waveform::Square.lfo(0.5), 0.0);
    assert!(Waveform::SawUp.lfo(1.0 - e) > 0.999999);
    assert_eq!(Waveform::SawUp.lfo(0.0), 0.0);
    assert!((Waveform::Triangle.lfo(0.25 - e) - Waveform::Triangle.lfo(0.25 + e)).abs() < 1.0e-8);
    // Independent discrete Fourier measurement: intended square has harmonics;
    // triangle has substantially less third-harmonic energy, Sine virtually none.
    let energy = |shape: Waveform, k: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for n in 0..1024 {
            let phase = n as f64 / 1024.0;
            let y = shape.lfo(phase) - 0.5;
            let angle = std::f64::consts::TAU * k * phase;
            re += y * angle.cos();
            im += y * angle.sin();
        }
        re * re + im * im
    };
    let square = energy(Waveform::Square, 3.0) / energy(Waveform::Square, 1.0);
    let triangle = energy(Waveform::Triangle, 3.0) / energy(Waveform::Triangle, 1.0);
    assert!((square - 1.0 / 9.0).abs() < 1.0e-4);
    assert!((triangle - 1.0 / 81.0).abs() < 1.0e-4);
    assert!(energy(Waveform::Sine, 3.0) / energy(Waveform::Sine, 1.0) < 1.0e-20);
}

#[test]
fn wrapped_and_inflight_phase_retargets_follow_the_shortest_pcm_arc() {
    const RATE: u32 = 8_000;
    const RAMP_FRAMES: usize = 40; // Existing 5 ms transition at 8 kHz.
    let input = [0.8_f32, -0.25];
    let base = patch(
        &patch(
            &AUTO_PAN_DEFINITION.default_state().unwrap(),
            parameter::AMOUNT,
            1.0,
        ),
        parameter::RIGHT_PHASE,
        10.0,
    );
    let phase_350 = patch(&base, parameter::RIGHT_PHASE, 350.0);
    for (elapsed, next_degrees, normalized_start) in [(40, 0.0, 350.0), (30, 5.0, 355.0)] {
        let source = runtime(&base, RATE);
        let mut wrapped = runtime(&phase_350, RATE);
        wrapped.copy_history_from(source.as_ref());
        // 10 -> 350 takes the existing negative 20-degree shortest arc.
        // The second case interrupts that transition after 30 finite samples.
        wrapped.process_block(
            &mut vec![input; elapsed],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        let next = patch(&base, parameter::RIGHT_PHASE, next_degrees);
        let mut edited = runtime(&next, RATE);
        edited.copy_history_from(wrapped.as_ref());
        let mut actual = [input; 49];
        let mut from = 0;
        for frames in [1, 7, 2, 13, 26] {
            let to = from + frames;
            edited.process_block(&mut actual[from..to], &hex_lattice::EMPTY_DEVICE_RESOURCES);
            from = to;
        }
        for (offset, frame) in actual.iter().enumerate() {
            // Both second edits move only +10 degrees across zero. Controls
            // advance before each sample; the oscillator is sampled before its
            // unchanged 1 Hz clock advances. After 40 samples the offset holds.
            let degrees = normalized_start
                + 10.0 * ((offset + 1).min(RAMP_FRAMES) as f64 / RAMP_FRAMES as f64);
            let oscillator = (elapsed + offset) as f64 / f64::from(RATE);
            for channel in 0..2 {
                let phase = if channel == 0 {
                    oscillator
                } else {
                    (oscillator + degrees / 360.0).rem_euclid(1.0)
                };
                let expected =
                    f64::from(input[channel]) * (1.0 + (std::f64::consts::TAU * phase).sin()) * 0.5;
                assert!(
                    (f64::from(frame[channel]) - expected).abs() < 8.0e-8,
                    "elapsed {elapsed}, sample {offset}, channel {channel}: {} != {expected}",
                    frame[channel]
                );
            }
        }
    }
}

/// Historical states keep opening (Pulse #3956). The v1 layout (12 bytes)
/// comes from commit 65e935227.
#[test]
fn auto_pan_v1_state_migrates_to_a_sine_waveform() {
    let payload = [0.75_f32, 2.0, 90.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let v1 = NativeDeviceState::new(AUTO_PAN_TYPE_ID, 1, payload).unwrap();
    let registry = crate::native_registry().unwrap();
    let migrated = registry.migrate_state(&v1).unwrap();
    assert_eq!(
        registry.migrate_state(&migrated).unwrap(),
        migrated,
        "idempotent"
    );
    assert_eq!(migrated.state_version(), AUTO_PAN_STATE_VERSION);
    let read = |id| AUTO_PAN_DEFINITION.read_parameter(&migrated, id).unwrap();
    assert_eq!(read(parameter::AMOUNT), ParameterValue::Float(0.75));
    assert_eq!(
        read(parameter::WAVEFORM),
        ParameterValue::Choice(0),
        "v1 was a sine LFO"
    );
    assert_eq!(
        AUTO_PAN_DEFINITION
            .migrate_state(&NativeDeviceState::new(AUTO_PAN_TYPE_ID, 1, vec![0; 16]).unwrap()),
        Err(DeviceContractError::MalformedState)
    );
    assert_eq!(
        AUTO_PAN_DEFINITION.migrate_state(
            &NativeDeviceState::new(AUTO_PAN_TYPE_ID, AUTO_PAN_STATE_VERSION + 1, vec![0; 16])
                .unwrap()
        ),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
}

/// Pulse #3959: square and saw edges at full depth become a 1 ms linear
/// transition at every rate, so no sample steps the gain by more than the
/// transition slope (formerly a full 0 to 1 step every cycle).
#[test]
fn square_and_saw_edges_ramp_over_one_millisecond_at_full_depth() {
    for sample_rate in [44_100_u32, 192_000] {
        for shape in [2_u32, 3, 4] {
            for rate_hz in [1.0_f32, 20.0] {
                let state = patch(
                    &patch(
                        &choice(&AUTO_PAN_DEFINITION.default_state().unwrap(), shape),
                        parameter::AMOUNT,
                        1.0,
                    ),
                    parameter::RATE,
                    rate_hz,
                );
                let frames = (f64::from(sample_rate) / f64::from(rate_hz) * 1.2) as usize;
                let mut signal = vec![[1.0_f32, 1.0]; frames];
                runtime(&state, sample_rate)
                    .process_block(&mut signal, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                let edge_slope = 1.0 / (EDGE_SECONDS * f64::from(sample_rate));
                let bound = edge_slope + f64::from(rate_hz) / f64::from(sample_rate) + 1.0e-6;
                for channel in 0..2 {
                    let largest = signal
                        .windows(2)
                        .map(|pair| {
                            (f64::from(pair[1][channel]) - f64::from(pair[0][channel])).abs()
                        })
                        .fold(0.0, f64::max);
                    let context = format!("rate={sample_rate} shape={shape} lfo={rate_hz}");
                    assert!(largest <= bound, "{context}: step {largest} > {bound}");
                    // The transition is about 1 ms, not a slower smear of the edge.
                    assert!(largest >= 0.9 * edge_slope, "{context}: step {largest}");
                    let (low, high) = signal.iter().fold((1.0_f32, 0.0_f32), |(l, h), f| {
                        (l.min(f[channel]), h.max(f[channel]))
                    });
                    // A saw turns where its edge transition starts, one edge width
                    // inside its full range; a square still reaches 0 and 1.
                    let inset = f64::from(rate_hz) * EDGE_SECONDS + 1.0e-3;
                    assert!(
                        f64::from(low) < inset && f64::from(high) > 1.0 - inset,
                        "{context}: depth {low}..{high}"
                    );
                }
            }
        }
    }
}

#[test]
fn auto_pan_power_off_skips_automation_and_restarts_at_initial_phase() {
    use hex_lattice::{
        NativeInstrumentClock, NativeRuntimeChain, ParameterAutomationLane,
        ParameterAutomationPoint, PreparedParameterAutomation, PreparedProcessorFactory,
        PreparedRuntimeInstance, ProcessorChainOwner, StereoMatrix,
    };
    use std::{cell::Cell, sync::Arc};

    struct Clock(Cell<usize>);

    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(0)
        }

        fn arrangement_beat_at_offset(&self, _: usize) -> Option<u64> {
            self.0.set(self.0.get() + 1);
            Some(0)
        }
    }

    const RATE: u32 = 8_000;
    const DRY: StereoFrame = [0.25, -0.125];
    let state = Arc::new(patch(
        &AUTO_PAN_DEFINITION.default_state().unwrap(),
        parameter::RATE,
        20.0,
    ));
    let factory = AutoPanDefinition::prepare_owned(&state, RATE, &[parameter::AMOUNT]).unwrap();
    let automation = PreparedParameterAutomation::new(
        vec![ParameterAutomationLane {
            descriptor: factory
                .parameter_automation_descriptor(parameter::AMOUNT)
                .unwrap(),
            semantics: factory
                .parameter_modulation_semantics(parameter::AMOUNT)
                .unwrap(),
            points: 0..2,
        }],
        vec![
            ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 1.0,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 1 << 32,
                normalized: 0.75,
                step: true,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap();
    let prepare = |bypassed| {
        NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            owner: ProcessorChainOwner::Main,
            device_id: 1,
            device_type: AUTO_PAN_TYPE_ID,
            matrix: StereoMatrix::identity(),
            bypassed,
            sample_rate: RATE,
            configuration: Some(Arc::clone(&state)),
            definition: Some(PreparedProcessorFactory::Legacy(Arc::new(factory))),
            automation: automation.clone(),
            modulation: None,
            meter: Default::default(),
        }])
        .unwrap()
    };
    let clock = Clock(Cell::new(0));
    let process = |chain: &mut NativeRuntimeChain, frames: &mut [StereoFrame]| {
        chain.begin_block();
        chain
            .process_range_with_clock(0..1, frames, Some(&clock), Some(&clock))
            .unwrap();
    };

    let mut wet = prepare(false);
    process(&mut wet, &mut [DRY; 107]);
    wet.commit_block();
    let mut off = prepare(true);
    off.transfer_history_from(&mut wet);
    let mut refused = [DRY; 40];
    process(&mut off, &mut refused);
    off.rollback_block();

    let mut retried = [DRY; 40];
    process(&mut off, &mut retried);
    off.commit_block();
    assert_eq!(refused, retried);
    assert_ne!(retried[0], DRY);
    assert_eq!(retried[39], DRY);

    let queries = clock.0.get();
    let mut dry = [DRY; 177];
    process(&mut off, &mut dry);
    off.commit_block();
    assert_eq!(dry, [DRY; 177]);
    assert_eq!(
        clock.0.get(),
        queries,
        "powered-off Auto Pan queried automation"
    );

    let mut on = prepare(false);
    on.transfer_history_from(&mut off);
    let mut actual = [DRY; 83];
    process(&mut on, &mut actual);
    on.commit_block();
    assert!(clock.0.get() > queries);

    let mut fresh = prepare(false);
    let mut expected = [DRY; 83];
    process(&mut fresh, &mut expected);
    fresh.commit_block();
    // The final ramp sample still uses the transition's blend arithmetic.
    assert_eq!(
        actual[40..],
        expected[40..],
        "restart must use fresh phase and authored controls"
    );
}

#[test]
fn v1_and_v2_states_migrate_losslessly_to_v3_and_render_bit_identically() {
    // v1 (12 bytes): amount=0.8, rate=2.5, right_phase=120.0
    let mut v1_bytes = Vec::with_capacity(STATE_BYTES_V1);
    for value in [0.8_f32, 2.5, 120.0] {
        v1_bytes.extend_from_slice(&value.to_le_bytes());
    }
    let v1 = NativeDeviceState::new(AUTO_PAN_TYPE_ID, 1, v1_bytes).unwrap();
    let migrated_v1 = AUTO_PAN_DEFINITION.migrate_state(&v1).unwrap();
    assert_eq!(migrated_v1.state_version(), AUTO_PAN_STATE_VERSION);
    assert_eq!(migrated_v1.payload().len(), STATE_BYTES);
    assert_eq!(
        AUTO_PAN_DEFINITION.read_parameter(&migrated_v1, parameter::WAVEFORM),
        Ok(ParameterValue::Choice(0))
    );
    assert_eq!(
        AUTO_PAN_DEFINITION.read_parameter(&migrated_v1, parameter::MODE),
        Ok(ParameterValue::Choice(0))
    );

    // v2 (16 bytes): adds Triangle waveform (1)
    let mut v2_bytes = v1.payload().to_vec();
    v2_bytes.extend_from_slice(&1u32.to_le_bytes());
    let v2 = NativeDeviceState::new(AUTO_PAN_TYPE_ID, 2, v2_bytes).unwrap();
    let migrated_v2 = AUTO_PAN_DEFINITION.migrate_state(&v2).unwrap();
    assert_eq!(migrated_v2.state_version(), AUTO_PAN_STATE_VERSION);
    assert_eq!(
        AUTO_PAN_DEFINITION.read_parameter(&migrated_v2, parameter::WAVEFORM),
        Ok(ParameterValue::Choice(1))
    );

    // Bit-identical PCM rendering between v2 and migrated v3.
    let mut a = [[0.7_f32, -0.5_f32]; 256];
    let mut b = a;
    runtime(&v2, 48_000).process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime(&migrated_v2, 48_000).process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(a, b);
}

#[test]
fn tremolo_mode_locks_channels_while_panning_offsets_right_channel() {
    let base = patch(
        &AUTO_PAN_DEFINITION.default_state().unwrap(),
        parameter::AMOUNT,
        1.0,
    );
    let tremolo = AUTO_PAN_DEFINITION
        .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
        .unwrap();
    let mut pan_frames = [[1.0_f32, 1.0_f32]; 480];
    let mut trem_frames = pan_frames;
    runtime(&base, 48_000).process_block(&mut pan_frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime(&tremolo, 48_000).process_block(&mut trem_frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    // In Tremolo mode, L and R are strictly identical at every frame.
    for frame in &trem_frames {
        assert_eq!(frame[0], frame[1]);
    }
    // In Panning mode (180 deg offset), L and R diverge cleanly.
    assert!(pan_frames.iter().any(|f| (f[0] - f[1]).abs() > 0.05));
    let preview = waveform_preview(&tremolo).unwrap();
    assert_eq!(preview.left, preview.right);
}

#[test]
fn sync_mode_tracks_clock_tempo_and_beat_position_across_divisions() {
    struct SyncClock {
        bpm: u32,
        sample_rate: f64,
        start_beat: f64,
    }
    impl NativeInstrumentClock for SyncClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            let beats = self.start_beat
                + (offset as f64 / self.sample_rate) * (f64::from(self.bpm) / 60_000_000.0);
            Some((beats * Q32_32_SCALE) as u64)
        }
        fn tempo_micro_bpm_at_offset(&self, _offset: usize) -> Option<u32> {
            Some(self.bpm)
        }
    }

    let base = AUTO_PAN_DEFINITION.default_state().unwrap();
    let synced = AUTO_PAN_DEFINITION
        .patch_parameter(
            &AUTO_PAN_DEFINITION
                .patch_parameter(
                    &patch(&base, parameter::AMOUNT, 1.0),
                    parameter::RATE_MODE,
                    ParameterValue::Choice(1),
                )
                .unwrap(),
            parameter::SYNC_DIVISION,
            ParameterValue::Choice(9), // 1/4 = 1.0 beat per cycle
        )
        .unwrap();
    // At 120 BPM (2 beats/sec), 1/4 beat = 2 Hz: at beat 0.25, Sine is at +1.0 (gain 1.0);
    // at beat 0.75, Sine is at 0.0 (gain 0.0).
    let clock_peak = SyncClock {
        bpm: 120_000_000,
        sample_rate: 48_000.0,
        start_beat: 0.25,
    };
    let clock_trough = SyncClock {
        bpm: 120_000_000,
        sample_rate: 48_000.0,
        start_beat: 0.75,
    };
    let mut peak = [[1.0_f32, 1.0_f32]; 1];
    let mut trough = [[1.0_f32, 1.0_f32]; 1];
    runtime(&synced, 48_000).process_block_with_clock(
        &mut peak,
        Some(&clock_peak),
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    );
    runtime(&synced, 48_000).process_block_with_clock(
        &mut trough,
        Some(&clock_trough),
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    );
    assert!((peak[0][0] - 1.0).abs() < 1e-5, "peak={peak:?}");
    assert!(trough[0][0].abs() < 1e-5, "trough={trough:?}");
    // Right channel (180 deg offset) is inverted relative to left.
    assert!(peak[0][1].abs() < 1e-5, "peak right={peak:?}");
    assert!((trough[0][1] - 1.0).abs() < 1e-5, "trough right={trough:?}");
}

#[test]
fn shape_offset_invert_spin_modulate_and_random_waveform_behave_and_stay_partition_invariant() {
    let default = AUTO_PAN_DEFINITION.default_state().unwrap();
    let full = patch(&default, parameter::AMOUNT, 1.0);

    // Offset shifts phase by 90 deg: Sine starts at peak (1.0) instead of midpoint (0.5).
    let offset90 = patch(&full, parameter::OFFSET, 90.0);
    let mut f = [[1.0_f32, 1.0_f32]; 1];
    runtime(&offset90, 48_000).process_block(&mut f, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!((f[0][0] - 1.0).abs() < 1e-5);

    // Invert flips polarity: Sine at 90 deg (normally 1.0) becomes 0.0.
    let inverted = AUTO_PAN_DEFINITION
        .patch_parameter(&offset90, parameter::INVERT, ParameterValue::Bool(true))
        .unwrap();
    let mut fi = [[1.0_f32, 1.0_f32]; 1];
    runtime(&inverted, 48_000).process_block(&mut fi, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(fi[0][0].abs() < 1e-5);

    // Shape pushes mid-lobe Sine toward 1.0 (e.g. phase 0.125: raw ~0.854 -> shaped > 0.99).
    let shaped = patch(
        &patch(&full, parameter::OFFSET, 45.0),
        parameter::SHAPE,
        1.0,
    );
    let unshaped = patch(&full, parameter::OFFSET, 45.0);
    let mut fs = [[1.0_f32, 1.0_f32]; 1];
    let mut fu = [[1.0_f32, 1.0_f32]; 1];
    runtime(&shaped, 48_000).process_block(&mut fs, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime(&unshaped, 48_000).process_block(&mut fu, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(
        fs[0][0] > fu[0][0] + 0.1,
        "shaped={fs:?} vs unshaped={fu:?}"
    );

    // Att | Mod: Modulate mode swings into negative polarity (-1.0 at trough).
    let modulate = AUTO_PAN_DEFINITION
        .patch_parameter(&inverted, parameter::MOD_MODE, ParameterValue::Choice(1))
        .unwrap();
    let mut fm = [[1.0_f32, 1.0_f32]; 1];
    runtime(&modulate, 48_000).process_block(&mut fm, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(
        (fm[0][0] + 1.0).abs() < 1e-5,
        "modulate trough must invert polarity to -1.0, got {fm:?}"
    );

    // Spin detunes right channel rate relative to left even at right_phase = 0 deg.
    let spin = AUTO_PAN_DEFINITION
        .patch_parameter(
            &patch(
                &patch(
                    &patch(&full, parameter::RATE, 4.0),
                    parameter::RIGHT_PHASE,
                    0.0,
                ),
                parameter::SPIN,
                1.0,
            ),
            parameter::STEREO_MODE,
            ParameterValue::Choice(1),
        )
        .unwrap();
    let mut spin_frames = [[1.0_f32, 1.0_f32]; 4800];
    runtime(&spin, 48_000).process_block(&mut spin_frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(
        spin_frames
            .iter()
            .any(|frame| (frame[0] - frame[1]).abs() > 0.5),
        "spin mode must detune right channel from left"
    );

    // Random waveform is deterministic, resets cleanly, and is block-partition invariant.
    let random_state = AUTO_PAN_DEFINITION
        .patch_parameter(
            &patch(&spin, parameter::RATE, 4.0),
            parameter::WAVEFORM,
            ParameterValue::Choice(5),
        )
        .unwrap();
    let mut whole = [[0.8_f32, -0.6_f32]; 600];
    let mut rt_whole = runtime(&random_state, 48_000);
    rt_whole.process_block(&mut whole, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    let mut chunked = [[0.8_f32, -0.6_f32]; 600];
    let mut rt_chunk = runtime(&random_state, 48_000);
    let mut pos = 0;
    for step in [1, 7, 19, 64, 131, 378] {
        let end = (pos + step).min(chunked.len());
        rt_chunk.process_block(&mut chunked[pos..end], &hex_lattice::EMPTY_DEVICE_RESOURCES);
        pos = end;
    }
    assert_eq!(whole, chunked);
    rt_whole.reset();
    let mut after_reset = [[0.8_f32, -0.6_f32]; 600];
    rt_whole.process_block(&mut after_reset, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(whole, after_reset);
}

#[test]
fn sin_turns_precision_and_hz_phase_fast_paths_match_scalar_process_frame_bit_for_bit() {
    let mut max_err = 0.0_f64;
    for i in 0..=10_000 {
        let p = i as f64 / 10_000.0;
        let expected = (std::f64::consts::TAU * p).sin();
        let actual = sin_turns(p);
        let err = (actual - expected).abs();
        if err > max_err {
            max_err = err;
        }
    }
    assert!(
        max_err < 1.0e-15,
        "sin_turns max error {max_err:e} exceeds 1e-15"
    );
    assert_eq!(sin_turns(0.0), 0.0);
    assert_eq!(sin_turns(0.5), 0.0);
    assert_eq!(sin_turns(1.0), 0.0);

    let defaults = AUTO_PAN_DEFINITION.default_state().unwrap();
    let block_pattern: Vec<StereoFrame> = (0..65)
        .map(|i| match i {
            4..=7 => [0.0, 0.0],
            12 => [-0.0, 0.0],
            29 => [f32::NAN, 0.25],
            44 => [0.5, f32::INFINITY],
            _ => {
                let x = ((i * 37 % 101) as f32 - 50.0) / 64.0;
                [x, -x * 0.75 + 0.1]
            }
        })
        .collect();

    for waveform_choice in 0..Waveform::COUNT as u32 {
        for &right_phase_deg in &[0.0_f32, 37.5, 90.0, 180.0, 270.0] {
            for &amount in &[0.0_f32, 0.65] {
                for &ramping in &[false, true] {
                    for &bypassed in &[false, true] {
                        let mut state = AUTO_PAN_DEFINITION
                            .patch_parameter(
                                &defaults,
                                parameter::WAVEFORM,
                                ParameterValue::Choice(waveform_choice),
                            )
                            .unwrap();
                        state = patch(&state, parameter::RIGHT_PHASE, right_phase_deg);
                        state = patch(&state, parameter::AMOUNT, amount);
                        state = patch(&state, parameter::RATE, 3.5);
                        let prepared =
                            AutoPanDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
                        let mut fast_rt =
                            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(
                                &prepared,
                            );
                        let mut oracle_rt = fast_rt;
                        if ramping {
                            let next_amount = if amount == 0.0 { 0.85 } else { 0.2 };
                            fast_rt.dsp.retarget_amount(next_amount);
                            oracle_rt.dsp.retarget_amount(next_amount);
                        }
                        assert!(fast_rt.dsp.can_use_hz_phase_fast_path());

                        for &len in &[0usize, 1, 3, 4, 5, 17, 65] {
                            let mut fast_buf = block_pattern[..len].to_vec();
                            let mut oracle_buf = fast_buf.clone();
                            fast_rt.dsp.process_hz_phase_block(&mut fast_buf, bypassed);
                            for frame in &mut oracle_buf {
                                let original = *frame;
                                oracle_rt.dsp.process_frame(frame, FALLBACK_TEMPO_BPM, None);
                                if bypassed {
                                    *frame = original;
                                }
                            }
                            for (idx, (a, b)) in fast_buf.iter().zip(&oracle_buf).enumerate() {
                                for ch in 0..2 {
                                    if a[ch].is_nan() && b[ch].is_nan() {
                                        continue;
                                    }
                                    assert_eq!(
                                        a[ch].to_bits(),
                                        b[ch].to_bits(),
                                        "mismatch wf={waveform_choice} rp={right_phase_deg} amt={amount} ramp={ramping} byp={bypassed} len={len} idx={idx} ch={ch}"
                                    );
                                }
                            }
                            assert_eq!(
                                fast_rt.dsp.phase_cycles.to_bits(),
                                oracle_rt.dsp.phase_cycles.to_bits()
                            );
                            assert_eq!(fast_rt.dsp.cycle_count, oracle_rt.dsp.cycle_count);
                            assert_eq!(
                                fast_rt.dsp.right_phase_cycles.to_bits(),
                                oracle_rt.dsp.right_phase_cycles.to_bits()
                            );
                            assert_eq!(
                                fast_rt.dsp.right_cycle_count,
                                oracle_rt.dsp.right_cycle_count
                            );
                            assert_eq!(fast_rt.dsp.active_ramps, oracle_rt.dsp.active_ramps);
                            assert_eq!(
                                fast_rt.dsp.amount.remaining(),
                                oracle_rt.dsp.amount.remaining()
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn settled_sine_chunked_linear_silent_and_wrap_paths_match_oracle_bit_for_bit() {
    let defaults = AUTO_PAN_DEFINITION.default_state().unwrap();
    for &right_phase_deg in &[0.0_f32, 90.0, 180.0] {
        for &bypassed in &[false, true] {
            let state = patch(
                &patch(
                    &patch(&defaults, parameter::RIGHT_PHASE, right_phase_deg),
                    parameter::AMOUNT,
                    0.75,
                ),
                parameter::RATE,
                20.0,
            );
            let prepared = AutoPanDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
            let mut fast_rt =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
            let mut oracle_rt = fast_rt;

            // 1. Clean finite active blocks spanning multiple 64-frame chunks + remainder.
            for &len in &[64usize, 131, 256] {
                let mut fast_buf: Vec<StereoFrame> = (0..len)
                    .map(|i| {
                        let t = i as f32 * 0.037;
                        [t.sin() * 0.7, (t * 1.3).cos() * 0.6]
                    })
                    .collect();
                let mut oracle_buf = fast_buf.clone();
                fast_rt.dsp.process_hz_phase_block(&mut fast_buf, bypassed);
                for frame in &mut oracle_buf {
                    let orig = *frame;
                    oracle_rt.dsp.process_frame(frame, FALLBACK_TEMPO_BPM, None);
                    if bypassed {
                        *frame = orig;
                    }
                }
                for (a, b) in fast_buf.iter().zip(&oracle_buf) {
                    assert_eq!(
                        [a[0].to_bits(), a[1].to_bits()],
                        [b[0].to_bits(), b[1].to_bits()]
                    );
                }
                assert_eq!(
                    fast_rt.dsp.phase_cycles.to_bits(),
                    oracle_rt.dsp.phase_cycles.to_bits()
                );
                assert_eq!(fast_rt.dsp.cycle_count, oracle_rt.dsp.cycle_count);
            }

            // 2. Pure +0.0 silent block and -0.0 block.
            for &fill in &[0.0_f32, -0.0_f32] {
                let mut fast_buf = vec![[fill, fill]; 256];
                let mut oracle_buf = fast_buf.clone();
                fast_rt.dsp.process_hz_phase_block(&mut fast_buf, bypassed);
                for frame in &mut oracle_buf {
                    let orig = *frame;
                    oracle_rt.dsp.process_frame(frame, FALLBACK_TEMPO_BPM, None);
                    if bypassed {
                        *frame = orig;
                    }
                }
                for (a, b) in fast_buf.iter().zip(&oracle_buf) {
                    assert_eq!(
                        [a[0].to_bits(), a[1].to_bits()],
                        [b[0].to_bits(), b[1].to_bits()]
                    );
                }
                assert_eq!(
                    fast_rt.dsp.phase_cycles.to_bits(),
                    oracle_rt.dsp.phase_cycles.to_bits()
                );
                assert_eq!(fast_rt.dsp.cycle_count, oracle_rt.dsp.cycle_count);
            }

            // 3. Wrap-crossing active block (phase crosses 1.0 mid-block, incrementing cycle_count).
            fast_rt.dsp.phase_cycles = 0.995;
            oracle_rt.dsp.phase_cycles = 0.995;
            let mut fast_buf = vec![[0.5_f32, -0.25_f32]; 256];
            let mut oracle_buf = fast_buf.clone();
            fast_rt.dsp.process_hz_phase_block(&mut fast_buf, bypassed);
            for frame in &mut oracle_buf {
                let orig = *frame;
                oracle_rt.dsp.process_frame(frame, FALLBACK_TEMPO_BPM, None);
                if bypassed {
                    *frame = orig;
                }
            }
            for (a, b) in fast_buf.iter().zip(&oracle_buf) {
                assert_eq!(
                    [a[0].to_bits(), a[1].to_bits()],
                    [b[0].to_bits(), b[1].to_bits()]
                );
            }
            assert_eq!(
                fast_rt.dsp.phase_cycles.to_bits(),
                oracle_rt.dsp.phase_cycles.to_bits()
            );
            assert_eq!(fast_rt.dsp.cycle_count, oracle_rt.dsp.cycle_count);
            assert!(fast_rt.dsp.cycle_count >= 1);
            assert_eq!(
                fast_rt.dsp.right_phase_cycles.to_bits(),
                oracle_rt.dsp.right_phase_cycles.to_bits()
            );
            assert_eq!(
                fast_rt.dsp.right_cycle_count,
                oracle_rt.dsp.right_cycle_count
            );
        }
    }
}

#[test]
fn auto_pan_sanitizes_non_finite_inputs_and_advances_lfo_clock() {
    let state = patch(
        &AUTO_PAN_DEFINITION.default_state().unwrap(),
        parameter::AMOUNT,
        1.0,
    );
    let mut rt = runtime(&state, 48_000);
    let mut frames = [[f32::NAN, f32::INFINITY], [0.5, f32::NEG_INFINITY]];
    rt.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    for frame in frames {
        assert!(
            frame[0].is_finite() && frame[1].is_finite(),
            "non-finite output: {frame:?}"
        );
    }
    let inspected = rt.as_any().downcast_ref::<AutoPanRuntime>().unwrap();
    assert!(
        inspected.dsp.phase_cycles > 0.0,
        "LFO phase must still advance on non-finite frames"
    );
}
