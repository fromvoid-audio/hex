use super::*;
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, NativeProcessorRuntime, NativeRuntimeChain,
    OutputTail, PreparedNativeProcessor, PreparedProcessorInstance, ProcessorChainOwner,
    StereoFrame,
};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

static DEFINITIONS: [&dyn NativeDeviceDefinition; 1] = [&SATURATOR_DEFINITION];

fn registry() -> NativeDeviceRegistry<'static> {
    NativeDeviceRegistry::new(&DEFINITIONS).expect("valid saturator registry")
}

fn patch(
    state: &NativeDeviceState,
    parameter: ParameterId,
    value: ParameterValue,
) -> NativeDeviceState {
    SATURATOR_DEFINITION
        .patch_parameter(state, parameter, value)
        .expect("valid parameter patch")
}

fn runtime(state: &NativeDeviceState) -> Box<dyn NativeProcessorRuntime> {
    SATURATOR_DEFINITION
        .prepare_processor(
            state,
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .expect("valid preparation")
        .expect("nonlinear processor")
        .create_runtime()
}

fn render(state: &NativeDeviceState, frames: &mut [StereoFrame]) {
    runtime(state).process_block(frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
}

/// Frames for a held input to fill the oversampler and dry delay.
const SETTLE_FRAMES: usize = 32;

/// The output once `frame` has been held long enough to reach the static
/// transfer.
fn settle(state: &NativeDeviceState, frame: StereoFrame) -> StereoFrame {
    let mut frames = [frame; SETTLE_FRAMES];
    render(state, &mut frames);
    frames[SETTLE_FRAMES - 1]
}

fn assert_near(actual: StereoFrame, expected: StereoFrame) {
    for (a, e) in actual.into_iter().zip(expected) {
        assert!((a - e).abs() <= 1.0e-6, "{actual:?} vs {expected:?}");
    }
}

#[test]
fn default_codec_and_descriptors_round_trip_through_the_generic_registry() {
    let registry = registry();
    let state = registry
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    assert_eq!(state.state_version(), SATURATOR_STATE_VERSION);
    assert_eq!(state.payload().len(), STATE_BYTES);
    assert_eq!(registry.migrate_state(&state).expect("migration"), state);
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&state, parameter::DRIVE),
        Ok(ParameterValue::Float(0.0))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&state, parameter::OUTPUT),
        Ok(ParameterValue::Float(0.0))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&state, parameter::DRY_WET),
        Ok(ParameterValue::Float(1.0))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&state, parameter::CURVE),
        Ok(ParameterValue::Choice(0))
    );
    assert!(
        DESCRIPTORS
            .iter()
            .all(|descriptor| descriptor.validate_descriptor().is_ok())
    );

    let changed = patch(&state, parameter::DRIVE, ParameterValue::Float(12.0));
    let changed = patch(&changed, parameter::OUTPUT, ParameterValue::Float(-3.0));
    let changed = patch(&changed, parameter::DRY_WET, ParameterValue::Float(0.25));
    let changed = patch(&changed, parameter::CURVE, ParameterValue::Choice(1));
    assert_eq!(
        registry.migrate_state(&changed).expect("changed state"),
        changed
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&changed, parameter::DRIVE),
        Ok(ParameterValue::Float(12.0))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&changed, parameter::CURVE),
        Ok(ParameterValue::Choice(1))
    );
}

#[test]
fn malformed_states_and_parameter_values_are_rejected() {
    let registry = registry();
    let state = registry
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    assert_eq!(
        registry.patch_parameter(&state, parameter::DRIVE, ParameterValue::Float(f32::NAN)),
        Err(DeviceContractError::InvalidParameterValue)
    );
    assert!(
        registry
            .patch_parameter(&state, parameter::DRIVE, ParameterValue::Float(36.01))
            .is_err()
    );
    assert!(
        registry
            .patch_parameter(&state, parameter::OUTPUT, ParameterValue::Float(-36.01))
            .is_err()
    );
    assert!(
        registry
            .patch_parameter(&state, parameter::DRY_WET, ParameterValue::Float(1.01))
            .is_err()
    );
    assert!(
        registry
            .patch_parameter(&state, parameter::CURVE, ParameterValue::Choice(8))
            .is_err()
    );

    let wrong_type = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.utility"),
        SATURATOR_STATE_VERSION,
        vec![0; STATE_BYTES],
    )
    .expect("bounded state");
    assert_eq!(
        registry.migrate_state(&wrong_type),
        Err(DeviceContractError::WrongDeviceType)
    );
    let future = NativeDeviceState::new(
        SATURATOR_TYPE_ID,
        SATURATOR_STATE_VERSION + 1,
        state.payload().to_vec(),
    )
    .expect("future state wrapper");
    assert_eq!(
        registry.migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    assert_eq!(
        NativeDeviceState::new(SATURATOR_TYPE_ID, 0, state.payload().to_vec()),
        Err(DeviceContractError::InvalidStateVersion)
    );
    for length in [0, STATE_BYTES - 1, STATE_BYTES + 1] {
        let malformed =
            NativeDeviceState::new(SATURATOR_TYPE_ID, SATURATOR_STATE_VERSION, vec![0; length])
                .expect("bounded malformed payload");
        assert_eq!(
            registry.migrate_state(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }
    let mut invalid_choice = state.payload().to_vec();
    invalid_choice[52] = 8;
    let malformed =
        NativeDeviceState::new(SATURATOR_TYPE_ID, SATURATOR_STATE_VERSION, invalid_choice)
            .expect("bounded malformed choice");
    assert_eq!(
        registry.migrate_state(&malformed),
        Err(DeviceContractError::MalformedState)
    );
    for bool_offset in [53, 54, 55] {
        let mut invalid_bool = state.payload().to_vec();
        invalid_bool[bool_offset] = 2;
        let malformed =
            NativeDeviceState::new(SATURATOR_TYPE_ID, SATURATOR_STATE_VERSION, invalid_bool)
                .expect("bounded malformed bool");
        assert_eq!(
            registry.migrate_state(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }
    // Malformed v1 payloads are also rejected explicitly.
    for length in [0, STATE_BYTES_V1 - 1, STATE_BYTES_V1 + 1] {
        let malformed = NativeDeviceState::new(SATURATOR_TYPE_ID, 1, vec![0; length])
            .expect("bounded malformed v1 payload");
        assert_eq!(
            registry.migrate_state(&malformed),
            Err(DeviceContractError::MalformedState)
        );
    }
    let mut invalid_v1_choice = vec![0u8; STATE_BYTES_V1];
    invalid_v1_choice[12] = 2;
    let malformed = NativeDeviceState::new(SATURATOR_TYPE_ID, 1, invalid_v1_choice)
        .expect("bounded malformed v1 choice");
    assert_eq!(
        registry.migrate_state(&malformed),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn soft_clip_matches_known_anchors_and_is_symmetric_at_the_join() {
    let state = registry()
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    let frames = [
        [-f32::MAX, -1.0],
        [-0.500_01, -0.5],
        [-0.25, 0.0],
        [0.5, 0.500_01],
        [1.0, f32::MAX],
        [2.0, -2.0],
    ]
    .map(|frame| settle(&state, frame));

    for frame in frames {
        assert!(frame[0].is_finite() && frame[1].is_finite());
        assert!(frame[0].abs() <= 1.0 && frame[1].abs() <= 1.0);
    }
    // The oversampled ADAA stage is exactly odd.
    assert_eq!(frames[1][1], -frames[3][0]);
    assert_eq!(frames[1][0], -frames[3][1]);
    assert_eq!(frames[2][1], 0.0);
    assert_near(frames[2], [-0.25, 0.0]);
    assert_near([frames[3][0], frames[4][0]], [0.5, 0.75]);
    assert_near([frames[4][1], frames[0][0]], [1.0, -1.0]);
    assert_near(frames[5], [0.875, -0.875]);
}

#[test]
fn digital_clip_drive_output_and_wet_have_their_declared_audible_effects() {
    let registry = registry();
    let defaults = registry
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    let digital = patch(&defaults, parameter::CURVE, ParameterValue::Choice(1));
    assert_near(settle(&digital, [-2.0, 0.25]), [-1.0, 0.25]);
    assert_near(settle(&digital, [2.0, -0.25]), [1.0, -0.25]);

    let driven = patch(&defaults, parameter::DRIVE, ParameterValue::Float(12.0));
    let driven_frame = settle(&driven, [0.25, -0.25]);
    assert!(driven_frame[0] > 0.25);
    assert!(driven_frame[1] < -0.25);

    let output = patch(&defaults, parameter::OUTPUT, ParameterValue::Float(-6.0));
    let output_frame = settle(&output, [0.5, -0.5]);
    assert!(output_frame[0] < 0.5);
    assert!(output_frame[1] > -0.5);

    let dry = patch(&defaults, parameter::DRY_WET, ParameterValue::Float(0.0));
    let dry = patch(&dry, parameter::CURVE, ParameterValue::Choice(1));
    let dry = patch(&dry, parameter::DRIVE, ParameterValue::Float(36.0));
    let dry = patch(&dry, parameter::OUTPUT, ParameterValue::Float(6.0));
    // Zero wet is the exact dry signal, delayed by the declared latency;
    // non-finite input sanitizes to 0.0 without slipping latency alignment.
    let input = [0.25, f32::from_bits(0x7f80_0000)];
    let mut dry_frames = [input; LATENCY_FRAMES + 1];
    render(&dry, &mut dry_frames);
    for (index, frame) in dry_frames.iter().enumerate() {
        let expected = if index < LATENCY_FRAMES {
            0.0
        } else {
            input[0]
        };
        assert_eq!(frame[0].to_bits(), expected.to_bits());
        assert_eq!(frame[1].to_bits(), 0.0_f32.to_bits());
    }
}

#[test]
fn linear_utility_and_saturator_observe_the_declared_device_order() {
    use crate::utility::{UTILITY_DEFINITION, parameter as utility_parameter};
    use hex_lattice_contract::NativeDeviceMetadata;

    let utility_state = UTILITY_DEFINITION
        .patch_parameter(
            &UTILITY_DEFINITION.default_state().expect("utility default"),
            utility_parameter::GAIN,
            ParameterValue::Float(4.0),
        )
        .expect("utility gain");
    let saturator_state = SATURATOR_DEFINITION
        .patch_parameter(
            &SATURATOR_DEFINITION
                .default_state()
                .expect("saturator default"),
            parameter::CURVE,
            ParameterValue::Choice(1),
        )
        .expect("digital clip");
    let catalog = crate::native_registry().expect("built-in catalog");
    let utility = catalog
        .prepare_device(
            &utility_state,
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .expect("prepared linear utility");
    let saturator = catalog
        .prepare_device(
            &saturator_state,
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .expect("prepared nonlinear saturator");
    let saturator_processor: std::sync::Arc<dyn PreparedNativeProcessor> =
        std::sync::Arc::from(saturator.processor.expect("nonlinear runtime"));

    let instance = |device_id, device_type, matrix, definition| PreparedProcessorInstance {
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id,
        device_type,
        matrix,
        bypassed: false,
        sample_rate: 48_000,
        configuration: None,
        definition,
    };
    let utility_first = vec![
        instance(2, utility_state.type_id(), utility.matrix, None),
        instance(
            3,
            saturator_state.type_id(),
            saturator.matrix,
            Some(std::sync::Arc::clone(&saturator_processor)),
        ),
    ];
    let saturator_first = vec![
        instance(
            3,
            saturator_state.type_id(),
            saturator.matrix,
            Some(saturator_processor),
        ),
        instance(2, utility_state.type_id(), utility.matrix, None),
    ];

    let render = |instances| {
        let mut chain = NativeRuntimeChain::new(instances).expect("runtime chain");
        let mut signal = [[1.0, -1.0]; SETTLE_FRAMES];
        chain.begin_block();
        chain.process_block(&mut signal).unwrap();
        chain.commit_block();
        signal[SETTLE_FRAMES - 1]
    };
    assert_near(render(utility_first), [1.0, -1.0]);
    assert_near(render(saturator_first), [4.0, -4.0]);
}

#[test]
fn nonlinear_processor_refuses_matrix_compilation_and_reports_oversampling_delay_and_tail() {
    let state = registry()
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    assert_eq!(
        SATURATOR_DEFINITION.prepare_matrix(&state),
        Err(DeviceContractError::UnsupportedProcessingClass)
    );
    assert_eq!(
        SATURATOR_DEFINITION
            .prepare_effect_matrix(&state)
            .expect("identity linear placeholder"),
        StereoMatrix::identity()
    );
    let prepared = SATURATOR_DEFINITION
        .prepare_processor(
            &state,
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .expect("processor prepared")
        .expect("stateful contract processor");
    assert_eq!(prepared.algorithmic_latency_frames(), Some(11));
    let OutputTail::Finite { max_tail_frames } = prepared.output_tail() else {
        panic!("saturator tail must be finite");
    };
    let mut runtime = prepared.create_runtime();
    assert!(runtime.is_quiescent());
    // A held signal leaves history; the declared tail drains it exactly.
    let mut signal = [[0.5, -0.25]; 64];
    runtime.process_block(&mut signal, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(!runtime.is_quiescent());
    let mut tail = vec![[0.0; 2]; max_tail_frames as usize];
    runtime.process_block(&mut tail, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert!(
        tail[..LATENCY_FRAMES + 1]
            .iter()
            .any(|frame| *frame != [0.0; 2])
    );
    assert!(runtime.is_quiescent());
    let mut after = [[0.0; 2]; 64];
    runtime.process_block(&mut after, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    assert_eq!(after, [[0.0; 2]; 64]);
    runtime.process_block(&mut signal, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime.reset();
    assert!(runtime.is_quiescent());
    assert!(
        SATURATOR_DEFINITION
            .prepare_processor(
                &state,
                &hex_lattice::DevicePreparationContext {
                    sample_rate: 7_999,
                    tuning: &hex_lattice::TuningTable::default(),
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES
                }
            )
            .is_err()
    );
}

#[test]
fn non_finite_inputs_are_sanitized_to_silence_without_slipping_delay_alignment() {
    let state = registry()
        .default_state(SATURATOR_TYPE_ID)
        .expect("default state");
    let mut faulted = [[0.25, -0.5]; 2 * SETTLE_FRAMES];
    faulted[3] = [f32::NAN, f32::INFINITY];
    faulted[4] = [f32::NEG_INFINITY, -0.5];
    let mut oracle = [[0.25, -0.5]; 2 * SETTLE_FRAMES];
    oracle[3] = [0.0, 0.0];
    oracle[4] = [0.0, -0.5];
    render(&state, &mut faulted);
    render(&state, &mut oracle);
    assert!(faulted.iter().flatten().all(|v| v.is_finite()));
    assert_eq!(faulted, oracle);
}

#[test]
fn transfer_preview_matches_runtime_and_exposes_output_axis_without_clipping() {
    let default = SATURATOR_DEFINITION.default_state().expect("default state");
    for curve in [0, 1] {
        for (drive, output, wet) in [(0.0, 0.0, 1.0), (24.0, 6.0, 0.75), (-12.0, -6.0, 0.0)] {
            let state = patch(&default, parameter::CURVE, ParameterValue::Choice(curve));
            let state = patch(&state, parameter::DRIVE, ParameterValue::Float(drive));
            let state = patch(&state, parameter::OUTPUT, ParameterValue::Float(output));
            let state = patch(&state, parameter::DRY_WET, ParameterValue::Float(wet));
            let preview = transfer_curve(&state).expect("valid preview");
            for (index, [x, y]) in preview.points.iter().enumerate() {
                let input = index as f32 / 64.0 - 1.0;
                let frame = settle(&state, [input, input]);
                assert!((0.0..=1.0).contains(x) && (0.0..=1.0).contains(y));
                let represented = (y * 2.0 - 1.0) * preview.output_peak;
                assert!(
                    (represented - frame[0]).abs() < 1.0e-6,
                    "{index}: {represented} vs {}",
                    frame[0]
                );
            }
            assert_eq!(preview.points[64], [0.5, 0.5]);
            assert!(preview.output_peak >= 1.0);
            if output > 0.0 {
                assert!(preview.output_peak > 1.0);
            }
        }
    }
    let malformed = NativeDeviceState::new(SATURATOR_TYPE_ID, 1, vec![0]).expect("state");
    assert_eq!(
        transfer_curve(&malformed),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn shared_binding_retarget_and_subset_restore_base_with_unchanged_drive() {
    struct Values(Vec<(ParameterId, ParameterValue)>, Vec<ParameterId>);
    impl Values {
        fn new(items: Vec<(ParameterId, ParameterValue)>) -> Self {
            Self(items.clone(), items.iter().map(|v| v.0).collect())
        }
    }
    impl hex_lattice::NativeParameterAutomation for Values {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.1
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            self.0.iter().find(|v| v.0 == id).map(|v| v.1)
        }
    }
    let base = SATURATOR_DEFINITION.default_state().unwrap();
    let parameters = [parameter::DRIVE, parameter::OUTPUT];
    let both = Values::new(vec![
        (parameter::DRIVE, ParameterValue::Float(12.0)),
        (parameter::OUTPUT, ParameterValue::Float(-6.0)),
    ]);
    let drive = Values::new(vec![(parameter::DRIVE, ParameterValue::Float(12.0))]);
    let mut previous = SaturatorDefinition::prepare_owned(&base, 48_000, &parameters)
        .unwrap()
        .create_runtime();
    let mut discard = [[0.25, -0.5]; 4];
    previous
        .process_block_with_automation(
            &mut discard,
            None,
            &both,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    for output in [0.0, 3.0] {
        let new_base = patch(&base, parameter::OUTPUT, ParameterValue::Float(output));
        let mut candidate = SaturatorDefinition::prepare_owned(&new_base, 48_000, &parameters)
            .unwrap()
            .create_runtime();
        candidate.copy_history_from(previous.as_ref());
        let expected_state = patch(&new_base, parameter::DRIVE, ParameterValue::Float(12.0));
        let mut actual = [[0.25, -0.5]; 4];
        candidate
            .process_block_with_automation(
                &mut actual,
                None,
                &drive,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        // The candidate inherits the oversampler history the previous runtime
        // built with drive 12, so the reference renders that history first.
        let mut reference = runtime(&expected_state);
        let mut reference_history = [[0.25, -0.5]; 4];
        reference.process_block(&mut reference_history, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut expected = [[0.25, -0.5]; 4];
        reference.process_block(&mut expected, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(actual, expected);
        let invalid = Values::new(vec![(parameter::DRIVE, ParameterValue::Float(f32::NAN))]);
        let mut untouched = [[0.25, -0.5]; 4];
        assert!(
            candidate
                .process_block_with_automation(
                    &mut untouched,
                    None,
                    &invalid,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES
                )
                .is_err()
        );
        assert_eq!(untouched, [[0.25, -0.5]; 4]);
        let mut retry = [[0.25, -0.5]; 4];
        candidate
            .process_block_with_automation(
                &mut retry,
                None,
                &drive,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        let mut expected_retry = [[0.25, -0.5]; 4];
        reference.process_block(&mut expected_retry, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(retry, expected_retry);
    }
}

/// Pulse #4085: a direct drive/output edit ramps its linear gains over 5 ms at
/// every sample rate, with bounded per-sample steps and block-size invariance.
#[test]
fn direct_gain_edit_ramps_across_handoff_at_every_rate() {
    let old_state = SATURATOR_DEFINITION.default_state().unwrap();
    let new_state = patch(
        &patch(&old_state, parameter::DRIVE, ParameterValue::Float(12.0)),
        parameter::OUTPUT,
        ParameterValue::Float(-6.0),
    );
    let prepare = |state: &NativeDeviceState, rate| {
        SaturatorDefinition::prepare_owned(state, rate, &[])
            .unwrap()
            .create_runtime()
    };
    let gains = |runtime: &dyn NativeProcessorRuntime| {
        let runtime = runtime.as_any().downcast_ref::<SaturatorRuntime>().unwrap();
        (runtime.drive_gain(), runtime.output_gain())
    };
    let resources = &hex_lattice::EMPTY_DEVICE_RESOURCES;
    for rate in [8_000, 44_100, 48_000, 192_000] {
        let old = prepare(&old_state, rate);
        let (old_drive, old_output) = gains(old.as_ref());
        let target = SaturatorDefinition::prepare_owned(&new_state, rate, &[]).unwrap();
        let ramp = rate.div_ceil(200) as usize;
        assert!(
            (ramp as f64 / f64::from(rate) - 0.005).abs() <= 1.0 / f64::from(rate),
            "rate={rate}: {ramp} frames"
        );
        let mut runtime = target.create_runtime();
        runtime.copy_history_from(old.as_ref());
        let mut audio = vec![[0.01_f32, -0.02]; ramp + 8];
        // Steps are measured from the gains the previous runtime last used.
        let (mut drive, mut output) = (old_drive, old_output);
        let (mut largest_drive, mut largest_output) = (0.0_f64, 0.0_f64);
        for frame in audio.iter_mut() {
            runtime.process_block(std::slice::from_mut(frame), resources);
            let (next_drive, next_output) = gains(runtime.as_ref());
            largest_drive = largest_drive.max((next_drive - drive).abs());
            largest_output = largest_output.max((next_output - output).abs());
            (drive, output) = (next_drive, next_output);
        }
        assert_eq!((drive, output), (target.drive_gain, target.output_gain));
        let tolerance = 1.0 + 1.0e-9;
        assert!(
            largest_drive <= (target.drive_gain - old_drive).abs() / ramp as f64 * tolerance,
            "rate={rate}: drive step {largest_drive}"
        );
        assert!(
            largest_output <= (target.output_gain - old_output).abs() / ramp as f64 * tolerance,
            "rate={rate}: output step {largest_output}"
        );
        // Block partitions and scratch-twin handoffs follow the same trajectory.
        let mut chunked = target.create_runtime();
        chunked.copy_history_from(old.as_ref());
        let mut chunked_audio = vec![[0.01_f32, -0.02]; ramp + 8];
        let mut offset = 0;
        for size in [1_usize, 7, 64, 128].into_iter().cycle() {
            if offset == chunked_audio.len() {
                break;
            }
            let end = (offset + size).min(chunked_audio.len());
            let mut twin = target.create_runtime();
            twin.copy_history_from(chunked.as_ref());
            twin.process_block(&mut chunked_audio[offset..end], resources);
            chunked = twin;
            offset = end;
        }
        assert_eq!(audio, chunked_audio, "rate={rate}");
        // Reset jumps straight to the targets.
        let mut reset = target.create_runtime();
        reset.copy_history_from(old.as_ref());
        reset.reset();
        assert_eq!(
            gains(reset.as_ref()),
            (target.drive_gain, target.output_gain)
        );
    }
}

#[test]
fn direct_gain_edits_ramp_even_when_wet_is_automated() {
    struct Wet;
    impl hex_lattice::NativeParameterAutomation for Wet {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&parameter::DRY_WET)
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(1.0))
        }
    }
    let old = SATURATOR_DEFINITION.default_state().unwrap();
    let new = patch(&old, parameter::DRIVE, ParameterValue::Float(12.0));
    let prepare = |state| {
        SaturatorDefinition::prepare_owned(state, 48_000, &[parameter::DRY_WET])
            .unwrap()
            .create_runtime()
    };
    let mut previous = prepare(&old);
    previous
        .process_block_with_automation(
            &mut [[0.1, 0.1]],
            None,
            &Wet,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    let old_gain = previous
        .as_any()
        .downcast_ref::<SaturatorRuntime>()
        .unwrap()
        .drive_gain();
    let mut candidate = prepare(&new);
    candidate.copy_history_from(previous.as_ref());
    candidate
        .process_block_with_automation(
            &mut [[0.1, 0.1]],
            None,
            &Wet,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    let first = candidate
        .as_any()
        .downcast_ref::<SaturatorRuntime>()
        .unwrap()
        .drive_gain();
    let target = amplitude_from_db(12.0).unwrap();
    assert!(
        first > old_gain && first < target,
        "old={old_gain} first={first} target={target}"
    );
}

#[test]
fn automated_drive_stays_exact_while_direct_output_ramps_across_partitions() {
    struct Drive;
    impl hex_lattice::NativeParameterAutomation for Drive {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&parameter::DRIVE)
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(6.0))
        }
    }
    let old = SATURATOR_DEFINITION.default_state().unwrap();
    let new = patch(&old, parameter::OUTPUT, ParameterValue::Float(-6.0));
    let prepare = |state| {
        SaturatorDefinition::prepare_owned(state, 48_000, &[parameter::DRIVE])
            .unwrap()
            .create_runtime()
    };
    let mut previous = prepare(&old);
    previous
        .process_block_with_automation(
            &mut [[0.1, 0.1]],
            None,
            &Drive,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    let mut whole = prepare(&new);
    whole.copy_history_from(previous.as_ref());
    let mut one = [[0.1, -0.1]; 248];
    whole
        .process_block_with_automation(&mut one, None, &Drive, &hex_lattice::EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let state = whole.as_any().downcast_ref::<SaturatorRuntime>().unwrap();
    assert_eq!(state.drive_gain(), amplitude_from_db(6.0).unwrap());
    assert_eq!(state.output_gain(), amplitude_from_db(-6.0).unwrap());
    let mut chunked = prepare(&new);
    chunked.copy_history_from(previous.as_ref());
    let mut split = [[0.1, -0.1]; 248];
    for chunk in split.chunks_mut(7) {
        let mut twin = prepare(&new);
        twin.copy_history_from(chunked.as_ref());
        twin.process_block_with_automation(
            chunk,
            None,
            &Drive,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
        chunked = twin;
    }
    assert_eq!(one, split);
    let mut bypassed = prepare(&new);
    bypassed.copy_history_from(previous.as_ref());
    bypassed
        .process_bypassed_block_with_automation(
            &mut [[0.1, 0.1]],
            None,
            &Drive,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    let state = bypassed
        .as_any()
        .downcast_ref::<SaturatorRuntime>()
        .unwrap();
    assert_eq!(state.drive_gain(), amplitude_from_db(6.0).unwrap());
    assert_eq!(state.output_gain(), amplitude_from_db(-6.0).unwrap());
}

/// Pulse #4146: both curves at +36 db drive keep summed non-harmonic
/// (aliased) energy of a 7 kHz sine at 48 kHz below -60 db relative to the
/// fundamental. Measured: soft clip -64.3 db, digital clip -62.2 db. The
/// former memoryless base-rate law measured about -14 db for its largest
/// single aliased component (prototype, peak metric).
#[test]
fn full_drive_7khz_sine_aliasing_stays_below_minus_60_db_for_both_curves() {
    use crate::oversampling::spectrum::inharmonic_energy_db;
    let rate = 48_000_u32;
    let count = (1 << 16) + 2048;
    for curve in [0, 1] {
        let state = patch(
            &patch(
                &SATURATOR_DEFINITION.default_state().unwrap(),
                parameter::DRIVE,
                ParameterValue::Float(36.0),
            ),
            parameter::CURVE,
            ParameterValue::Choice(curve),
        );
        let mut frames: Vec<StereoFrame> = (0..count)
            .map(|frame| {
                let value =
                    (std::f64::consts::TAU * 7_000.0 * frame as f64 / f64::from(rate)).sin() as f32;
                [value, value]
            })
            .collect();
        render(&state, &mut frames);
        let energy = inharmonic_energy_db(&frames, 7_000.0, rate);
        assert!(
            energy < -60.0,
            "curve {curve}: inharmonic energy {energy:.1} db"
        );
    }
}

/// A bypassed block advances every history exactly once, whether or not it
/// carries automation, and exactly as an audible block would.
#[test]
fn bypassed_blocks_advance_histories_once_with_or_without_automation() {
    struct Wet;
    impl hex_lattice::NativeParameterAutomation for Wet {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&parameter::DRY_WET)
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(1.0))
        }
    }
    let state = patch(
        &SATURATOR_DEFINITION.default_state().unwrap(),
        parameter::DRIVE,
        ParameterValue::Float(18.0),
    );
    let prepare = || {
        SaturatorDefinition::prepare_owned(&state, 48_000, &[parameter::DRY_WET])
            .unwrap()
            .create_runtime()
    };
    let resources = &hex_lattice::EMPTY_DEVICE_RESOURCES;
    let first: Vec<StereoFrame> = (0..37)
        .map(|frame| {
            [
                (frame as f32 * 0.37).sin() * 0.8,
                (frame as f32 * 0.23).cos() * 0.6,
            ]
        })
        .collect();
    // A bypassed block shorter than the histories exposes a repeated advance.
    let bypassed_input = [[0.7_f32, -0.3], [-0.6, 0.9], [0.2, -0.8]];
    let resumed = |prime: &dyn Fn(&mut dyn NativeProcessorRuntime, &mut [StereoFrame])| {
        let mut runtime = prepare();
        let mut warm = first.clone();
        runtime.process_block(&mut warm, resources);
        let mut bypassed = bypassed_input;
        prime(runtime.as_mut(), &mut bypassed);
        let mut next = [[0.25_f32, -0.5]; 48];
        runtime
            .process_block_with_automation(&mut next, None, &Wet, resources)
            .unwrap();
        (bypassed, next)
    };
    let (automated_dry, automated) = resumed(&|runtime, frames| {
        runtime
            .process_bypassed_block_with_automation(frames, None, &Wet, resources)
            .unwrap()
    });
    let (plain_dry, plain) =
        resumed(&|runtime, frames| runtime.process_bypassed_block(frames, resources));
    let (_, audible) = resumed(&|runtime, frames| runtime.process_block(frames, resources));
    assert_eq!(automated_dry, bypassed_input, "bypass keeps its input");
    assert_eq!(plain_dry, bypassed_input, "bypass keeps its input");
    assert_eq!(automated, plain);
    assert_eq!(automated, audible);
}

#[test]
fn retained_gain_eligibility_preserves_manual_ramps_and_transactional_twins() {
    struct Values([Option<f32>; 2], Vec<ParameterId>);
    impl hex_lattice::NativeParameterAutomation for Values {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.1
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            let index = if id == parameter::DRIVE { 0 } else { 1 };
            self.0[index].map(ParameterValue::Float)
        }
    }
    let ids = [parameter::DRIVE, parameter::OUTPUT];
    let resources = &hex_lattice::EMPTY_DEVICE_RESOURCES;
    let old = SATURATOR_DEFINITION.default_state().unwrap();
    let new = patch(
        &patch(&old, parameter::DRIVE, ParameterValue::Float(-6.0)),
        parameter::OUTPUT,
        ParameterValue::Float(-12.0),
    );
    let prepare = |state, admitted: &[ParameterId]| {
        SaturatorDefinition::prepare_owned(state, 48_000, admitted)
            .unwrap()
            .create_runtime()
    };
    let mut previous = prepare(&old, &ids);
    previous
        .process_block_with_automation(
            &mut [[0.2, -0.3]; 128],
            None,
            &Values([Some(18.0), Some(-3.0)], ids.to_vec()),
            resources,
        )
        .unwrap();
    for new in [&old, &new] {
        for active in [[None, None], [Some(18.0), None], [None, Some(-3.0)]] {
            let admitted: Vec<_> = ids
                .into_iter()
                .zip(active)
                .filter_map(|(id, v)| v.map(|_| id))
                .collect();
            let mut oracle = prepare(new, &admitted);
            oracle.copy_history_from(previous.as_ref());
            let mut actual = prepare(new, &ids);
            actual.copy_history_from(previous.as_ref());
            let mut expected = [[0.2, -0.3]; 248];
            oracle
                .process_block_with_automation(
                    &mut expected,
                    None,
                    &Values(active, admitted.clone()),
                    resources,
                )
                .unwrap();
            let mut output = [[0.2, -0.3]; 248];
            for chunk in output.chunks_mut(7) {
                let mut twin = prepare(new, &ids);
                twin.copy_history_from(actual.as_ref());
                twin.process_block_with_automation(
                    chunk,
                    None,
                    &Values(active, ids.to_vec()),
                    resources,
                )
                .unwrap();
                actual = twin;
            }
            assert_eq!(output, expected, "active={active:?}");
            let mut resumed = [[0.2, -0.3]; 32];
            actual
                .process_block_with_automation(
                    &mut resumed,
                    None,
                    &Values([Some(18.0), Some(-3.0)], ids.to_vec()),
                    resources,
                )
                .unwrap();
            let state = actual.as_any().downcast_ref::<SaturatorRuntime>().unwrap();
            assert_eq!(state.drive_gain(), amplitude_from_db(18.0).unwrap());
            assert_eq!(state.output_gain(), amplitude_from_db(-3.0).unwrap());
        }
    }
}

#[test]
fn shared_lfo_matches_independent_saturator_control_frames() {
    use hex_lattice::{
        ModulationRoute, ModulationTarget, NativeParameterAutomation, PreparedModulation,
    };
    struct Expected;
    impl NativeParameterAutomation for Expected {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[parameter::DRIVE, parameter::DRY_WET]
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let lfo = [0.0, 1.0, 0.0, -1.0][offset % 4];
            match id {
                parameter::DRIVE => Some(ParameterValue::Float(lfo * 7.2)),
                parameter::DRY_WET => Some(ParameterValue::Float(
                    (1.0 + lfo * 0.25_f32).clamp(0.0, 1.0),
                )),
                _ => None,
            }
        }
    }
    let state = SATURATOR_DEFINITION.default_state().unwrap();
    let ids = [parameter::DRIVE, parameter::DRY_WET];
    let factory = SaturatorDefinition::prepare_owned(&state, 48_000, &ids).unwrap();
    let targets = ids.map(|id| ModulationTarget {
        descriptor: *DESCRIPTORS.iter().find(|d| d.id == id).unwrap(),
        semantics: factory.parameter_modulation_semantics(id).unwrap(),
        base: SATURATOR_DEFINITION.read_parameter(&state, id).unwrap(),
    });
    let program = PreparedModulation::new(
        &targets,
        &[
            ModulationRoute {
                source: 0,
                target: ids[0],
                amount: 0.1,
                range: [-1.0, 1.0],
            },
            ModulationRoute {
                source: 0,
                target: ids[1],
                amount: 0.25,
                range: [-1.0, 1.0],
            },
        ],
        1,
    )
    .unwrap();
    let mut lfo =
        hex_dsp::ModulationLfo::new(hex_dsp::LfoRate::free(48_000.0, 12_000.0).unwrap(), 0.0)
            .unwrap();
    let mut samples = [0.0; 64];
    lfo.render(&mut samples);
    let sources = [&samples[..]];
    let block = program.block(None, &sources, samples.len()).unwrap();

    let mut actual_runtime = factory.create_runtime();
    let mut expected_runtime = factory.create_runtime();
    let mut actual = [[0.2, -0.1]; 64];
    let mut expected = actual;
    actual_runtime
        .process_block_with_automation(
            &mut actual,
            None,
            &block,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    expected_runtime
        .process_block_with_automation(
            &mut expected,
            None,
            &Expected,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    for (a, b) in actual.into_iter().zip(expected) {
        assert_near(a, b);
    }
    assert_eq!(SATURATOR_DEFINITION.default_state().unwrap(), state);
}

#[test]
fn v1_state_migrates_losslessly_to_v2_and_renders_bit_identically() {
    let mut v1_payload = Vec::with_capacity(STATE_BYTES_V1);
    v1_payload.extend_from_slice(&14.5_f32.to_le_bytes());
    v1_payload.extend_from_slice(&(-3.25_f32).to_le_bytes());
    v1_payload.extend_from_slice(&0.75_f32.to_le_bytes());
    v1_payload.push(1); // DigitalClip
    let v1_state =
        NativeDeviceState::new(SATURATOR_TYPE_ID, 1, v1_payload).expect("valid v1 state");
    let migrated = SATURATOR_DEFINITION
        .migrate_state(&v1_state)
        .expect("lossless v1 -> v2 migration");
    assert_eq!(migrated.state_version(), SATURATOR_STATE_VERSION);
    assert_eq!(migrated.payload().len(), STATE_BYTES);
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::DRIVE),
        Ok(ParameterValue::Float(14.5))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::OUTPUT),
        Ok(ParameterValue::Float(-3.25))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::DRY_WET),
        Ok(ParameterValue::Float(0.75))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::CURVE),
        Ok(ParameterValue::Choice(1))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::BASE),
        Ok(ParameterValue::Float(0.0))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::COLOR),
        Ok(ParameterValue::Bool(false))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::SOFT_CLIP_OUT),
        Ok(ParameterValue::Bool(false))
    );
    assert_eq!(
        SATURATOR_DEFINITION.read_parameter(&migrated, parameter::DC_FILTER),
        Ok(ParameterValue::Bool(false))
    );

    let input: Vec<StereoFrame> = (0..128)
        .map(|i| {
            let phase = std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0;
            [(phase.sin() * 0.6) as f32, (phase.cos() * 0.4) as f32]
        })
        .collect();
    let mut from_v1 = input.clone();
    let mut from_v2 = input;
    render(&v1_state, &mut from_v1);
    render(&migrated, &mut from_v2);
    assert_eq!(from_v1, from_v2);
}

#[test]
fn all_eight_curves_are_distinct_finite_and_antiderivatives_match_derivatives() {
    let default = SATURATOR_DEFINITION.default_state().unwrap();
    // Verify analytical antiderivatives numerically for every curve including Waveshaper.
    let eps = 1.0e-6;
    let xs = [-2.5, -1.0, -0.75, -0.5, -0.2, 0.0, 0.2, 0.5, 0.75, 1.0, 2.5];
    let check_shaper = |shaper: &dyn Shaper, name: &str| {
        assert_eq!(shaper.value(0.0), 0.0, "{name}: f(0) must be 0");
        assert!(
            shaper.antiderivative(0.0).abs() < 1.0e-12,
            "{name}: F(0) must be 0"
        );
        for &x in &xs {
            let numeric =
                (shaper.antiderivative(x + eps) - shaper.antiderivative(x - eps)) / (2.0 * eps);
            let exact = shaper.value(x);
            assert!(
                (numeric - exact).abs() < 1.0e-3,
                "{name} at x={x}: numeric={numeric} vs exact={exact}"
            );
        }
    };
    check_shaper(&AnalogClip, "analog clip");
    check_shaper(&DigitalClip, "digital clip");
    check_shaper(&SoftSine, "soft sine");
    check_shaper(&MediumCurve, "medium curve");
    check_shaper(&HardCurve, "hard curve");
    check_shaper(&SinoidFold, "sinoid fold");
    check_shaper(&BassShaper, "bass shaper");
    let custom_ws = Waveshaper::from_settings(
        SaturatorSettings {
            ws_drive: 0.75,
            ws_curve: 0.6,
            ws_depth: 0.5,
            ws_lin: 0.3,
            ws_damp: 0.4,
            ws_period: 0.7,
            ..SaturatorSettings::default()
        },
        WS_TAG_A,
    );
    check_shaper(&custom_ws, "waveshaper");

    // Verify all 8 curves produce distinct transfer curves at +12 dB drive and stay finite.
    let driven = patch(&default, parameter::DRIVE, ParameterValue::Float(12.0));
    let curves: Vec<SaturatorTransferCurve> = (0..8)
        .map(|index| {
            let state = patch(&driven, parameter::CURVE, ParameterValue::Choice(index));
            let curve = transfer_curve(&state).expect("transfer curve");
            assert!(
                curve
                    .points
                    .iter()
                    .all(|p| p[0].is_finite() && p[1].is_finite())
            );
            curve
        })
        .collect();
    for i in 0..curves.len() {
        for j in (i + 1)..curves.len() {
            assert_ne!(curves[i], curves[j], "curves {i} and {j} must be distinct");
        }
    }

    // Sinoid Fold folds back down past |driven| > 1.
    let fold_state = patch(&default, parameter::CURVE, ParameterValue::Choice(5));
    let fold_at_1 = settle(&fold_state, [1.0, 1.0])[0];
    let fold_at_2 = settle(&fold_state, [2.0, 2.0])[0];
    assert!(fold_at_1 > 0.95, "sinoid fold peaks near 1: {fold_at_1}");
    assert!(
        fold_at_2.abs() < 0.05,
        "sinoid fold folds back to 0 at x=2: {fold_at_2}"
    );

    // Bass Shaper is asymmetric (positive vs negative half-waves differ) and generates 2nd harmonic.
    let bass_state = patch(
        &patch(&default, parameter::CURVE, ParameterValue::Choice(6)),
        parameter::DRIVE,
        ParameterValue::Float(6.0),
    );
    let pos = settle(&bass_state, [0.8, 0.8])[0];
    let neg = settle(&bass_state, [-0.8, -0.8])[0];
    assert!(
        (pos + neg).abs() > 0.05,
        "bass shaper must be asymmetric: pos={pos}, neg={neg}"
    );
}

#[test]
fn all_six_waveshaper_parameters_visibly_shape_curve_and_audio() {
    let base = patch(
        &patch(
            &SATURATOR_DEFINITION.default_state().unwrap(),
            parameter::CURVE,
            ParameterValue::Choice(7),
        ),
        parameter::WS_DEPTH,
        ParameterValue::Float(0.4),
    );
    let base_curve = transfer_curve(&base).unwrap();
    for (param, value) in [
        (parameter::WS_DRIVE, 0.9),
        (parameter::WS_CURVE, 0.8),
        (parameter::WS_DEPTH, 0.9),
        (parameter::WS_LIN, 0.1),
        (parameter::WS_DAMP, 0.9),
        (parameter::WS_PERIOD, 0.8),
    ] {
        let modified = patch(&base, param, ParameterValue::Float(value));
        assert_ne!(
            transfer_curve(&modified).unwrap(),
            base_curve,
            "waveshaper parameter {param:?} must affect transfer curve"
        );
    }
}

#[test]
fn extended_curves_maintain_low_aliasing_under_oversampling() {
    use crate::oversampling::spectrum::inharmonic_energy_db;
    let rate = 48_000_u32;
    let count = (1 << 16) + 2048;
    let default = SATURATOR_DEFINITION.default_state().unwrap();
    // Monotonic saturating curves stay below -60 dB inharmonic energy at +36 dB drive.
    for curve in [2u32, 3, 4, 6, 7] {
        let state = patch(
            &patch(&default, parameter::DRIVE, ParameterValue::Float(36.0)),
            parameter::CURVE,
            ParameterValue::Choice(curve),
        );
        let mut frames: Vec<StereoFrame> = (0..count)
            .map(|frame| {
                let value =
                    (std::f64::consts::TAU * 7_000.0 * frame as f64 / f64::from(rate)).sin() as f32;
                [value, value]
            })
            .collect();
        render(&state, &mut frames);
        let energy = inharmonic_energy_db(&frames, 7_000.0, rate);
        assert!(
            energy < -60.0,
            "curve {curve}: inharmonic energy {energy:.1} db"
        );
    }
    // Sinoid Fold stays below -60 dB inharmonic energy at +12 dB drive (before wavefold harmonics exceed 192 kHz).
    let fold_state = patch(
        &patch(&default, parameter::DRIVE, ParameterValue::Float(12.0)),
        parameter::CURVE,
        ParameterValue::Choice(5),
    );
    let mut frames: Vec<StereoFrame> = (0..count)
        .map(|frame| {
            let value =
                (std::f64::consts::TAU * 7_000.0 * frame as f64 / f64::from(rate)).sin() as f32;
            [value, value]
        })
        .collect();
    render(&fold_state, &mut frames);
    let energy = inharmonic_energy_db(&frames, 7_000.0, rate);
    assert!(
        energy < -60.0,
        "sinoid fold (+12 dB): inharmonic energy {energy:.1} db"
    );
}

#[test]
fn color_and_base_pre_post_filters_are_flat_at_low_level_and_selective_at_high_drive() {
    let default = SATURATOR_DEFINITION.default_state().unwrap();
    let colored = patch(
        &patch(
            &patch(
                &patch(
                    &patch(&default, parameter::BASE, ParameterValue::Float(12.0)),
                    parameter::COLOR,
                    ParameterValue::Bool(true),
                ),
                parameter::COLOR_FREQ,
                ParameterValue::Float(2_000.0),
            ),
            parameter::COLOR_WIDTH,
            ParameterValue::Float(0.6),
        ),
        parameter::COLOR_DEPTH,
        ParameterValue::Float(12.0),
    );
    // Low-level signal stays inside AnalogClip's linear region, so pre+post inverse EQ cancels cleanly.
    let render_rms = |state: &NativeDeviceState, hz: f64, amp: f64| -> f64 {
        let mut frames: Vec<StereoFrame> = (0..4_096)
            .map(|i| {
                let s = (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin() * amp;
                [s as f32, s as f32]
            })
            .collect();
        render(state, &mut frames);
        let tail = &frames[2_048..];
        (tail.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / tail.len() as f64).sqrt()
    };
    for hz in [80.0, 1_000.0, 2_000.0, 8_000.0] {
        let clean = render_rms(&default, hz, 0.02);
        let with_color = render_rms(&colored, hz, 0.02);
        let diff_db = 20.0 * (with_color / clean).log10();
        assert!(
            diff_db.abs() < 0.25,
            "low-level {hz} Hz should stay flat across inverse pre/post EQ: diff={diff_db:.3} dB"
        );
    }
    // At high level, +12 dB Color boost at 2 kHz pushes 2 kHz deeper into compression,
    // so post-shaper inverse cut lowers 2 kHz output relative to uncolored saturation.
    let high_clean = render_rms(&default, 2_000.0, 0.6);
    let high_color = render_rms(&colored, 2_000.0, 0.6);
    assert!(
        high_color < high_clean * 0.8,
        "pre-emphasis color should drive 2 kHz harder into saturation: clean={high_clean}, color={high_color}"
    );
}

#[test]
fn soft_clip_output_ceiling_and_dc_filter_behave_and_drain_to_quiescence() {
    let default = SATURATOR_DEFINITION.default_state().unwrap();
    // +6 dB output normally exceeds 1.0; Soft Clip caps it strictly <= 1.0.
    let hot = patch(
        &patch(&default, parameter::DRIVE, ParameterValue::Float(18.0)),
        parameter::OUTPUT,
        ParameterValue::Float(6.0),
    );
    let clipped = patch(&hot, parameter::SOFT_CLIP_OUT, ParameterValue::Bool(true));
    assert!(settle(&hot, [1.0, 1.0])[0] > 1.5);
    let out = settle(&clipped, [1.0, 1.0])[0];
    assert!(
        out <= 1.0 && out > 0.8,
        "post-output soft clip must softly cap at 1.0, got {out}"
    );
    assert_eq!(transfer_curve(&clipped).unwrap().output_peak, 1.0);

    // DC filter removes DC offset introduced by asymmetric Bass Shaper or input DC.
    let dc_state = patch(
        &patch(
            &patch(&default, parameter::CURVE, ParameterValue::Choice(6)),
            parameter::DRIVE,
            ParameterValue::Float(12.0),
        ),
        parameter::DC_FILTER,
        ParameterValue::Bool(true),
    );
    let mut frames = [[0.5_f32, 0.5_f32]; 8_192];
    render(&dc_state, &mut frames);
    assert!(
        frames[8_191][0].abs() < 1.0e-3,
        "DC filter must block steady DC, got {}",
        frames[8_191][0]
    );

    // Active IIR/DC stages declare a finite tail and drain cleanly to is_quiescent() within it.
    let full = patch(
        &patch(
            &patch(&dc_state, parameter::BASE, ParameterValue::Float(9.0)),
            parameter::COLOR,
            ParameterValue::Bool(true),
        ),
        parameter::COLOR_DEPTH,
        ParameterValue::Float(12.0),
    );
    let prepared = SaturatorDefinition::prepare_owned(&full, 48_000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = prepared.output_tail() else {
        panic!("expected finite tail");
    };
    let mut rt = prepared.create_runtime();
    let resources = &hex_lattice::EMPTY_DEVICE_RESOURCES;
    rt.process_block(&mut [[0.7, -0.6]; 256], resources);
    assert!(!rt.is_quiescent());
    let mut drain = vec![[0.0_f32, 0.0_f32]; max_tail_frames as usize];
    rt.process_block(&mut drain, resources);
    assert!(rt.is_quiescent(), "must be quiescent after max_tail_frames");
}

#[test]
fn filtered_and_waveshaper_modes_are_block_partition_invariant() {
    let state = patch(
        &patch(
            &patch(
                &patch(
                    &patch(
                        &patch(
                            &SATURATOR_DEFINITION.default_state().unwrap(),
                            parameter::CURVE,
                            ParameterValue::Choice(7),
                        ),
                        parameter::WS_DEPTH,
                        ParameterValue::Float(0.6),
                    ),
                    parameter::BASE,
                    ParameterValue::Float(6.0),
                ),
                parameter::COLOR,
                ParameterValue::Bool(true),
            ),
            parameter::COLOR_DEPTH,
            ParameterValue::Float(8.0),
        ),
        parameter::DC_FILTER,
        ParameterValue::Bool(true),
    );
    let input: Vec<StereoFrame> = (0..300)
        .map(|i| {
            let t = i as f64 / 48_000.0;
            [
                ((std::f64::consts::TAU * 330.0 * t).sin() * 0.7) as f32,
                ((std::f64::consts::TAU * 770.0 * t).cos() * 0.5) as f32,
            ]
        })
        .collect();
    let mut whole = input.clone();
    render(&state, &mut whole);
    let mut chunked = input;
    let mut rt = runtime(&state);
    let mut pos = 0;
    for step in [1, 3, 7, 13, 31, 64, 181] {
        let end = (pos + step).min(chunked.len());
        rt.process_block(&mut chunked[pos..end], &hex_lattice::EMPTY_DEVICE_RESOURCES);
        pos = end;
    }
    assert_eq!(whole, chunked);
}

#[test]
fn vectorized_shaper_antiderivative_8_matches_scalar_bitwise() {
    let batches: [[f64; 8]; 3] = [
        [-20.0, -2.5, -0.76, -0.5, -0.14, 0.0, 0.49, 0.51],
        [0.5, 0.74, 0.75, 0.76, 1.25, 3.5, 18.0, 25.0],
        [-0.25, -0.1, -0.01, 0.0, 0.01, 0.1, 0.2, 0.25],
    ];
    let custom_ws = Waveshaper::from_settings(
        SaturatorSettings {
            ws_drive: 0.75,
            ws_curve: 0.6,
            ws_depth: 0.5,
            ws_lin: 0.3,
            ws_damp: 0.4,
            ws_period: 0.7,
            ..SaturatorSettings::default()
        },
        WS_TAG_A,
    );
    for batch in batches {
        for (i, &x) in batch.iter().enumerate() {
            assert_eq!(
                AnalogClip.antiderivative_8(&batch)[i].to_bits(),
                AnalogClip.antiderivative(x).to_bits()
            );
            assert_eq!(
                SoftSine.antiderivative_8(&batch)[i].to_bits(),
                SoftSine.antiderivative(x).to_bits()
            );
            assert_eq!(
                MediumCurve.antiderivative_8(&batch)[i].to_bits(),
                MediumCurve.antiderivative(x).to_bits()
            );
            assert_eq!(
                HardCurve.antiderivative_8(&batch)[i].to_bits(),
                HardCurve.antiderivative(x).to_bits()
            );
            assert_eq!(
                SinoidFold.antiderivative_8(&batch)[i].to_bits(),
                SinoidFold.antiderivative(x).to_bits()
            );
            assert_eq!(
                BassShaper.antiderivative_8(&batch)[i].to_bits(),
                BassShaper.antiderivative(x).to_bits()
            );
            assert_eq!(
                custom_ws.antiderivative_8(&batch)[i].to_bits(),
                custom_ws.antiderivative(x).to_bits()
            );
        }
    }
    // Verify precomputed BassShaper constants match runtime tanh and fast_ln_cosh_f64 bit-for-bit.
    let tb = BASS_SHAPER_BIAS.tanh();
    let inv = 1.0 / (1.0 - tb * tb);
    let f0 = hex_dsp::fast_ln_cosh_f64(BASS_SHAPER_BIAS);
    for x in [-4.0, -0.14, 0.0, 0.5, 3.0] {
        let expected_v = ((x + BASS_SHAPER_BIAS).tanh() - tb) * inv;
        let expected_ad = (hex_dsp::fast_ln_cosh_f64(x + BASS_SHAPER_BIAS) - f0 - x * tb) * inv;
        assert_eq!(BassShaper.value(x).to_bits(), expected_v.to_bits());
        assert_eq!(
            BassShaper.antiderivative(x).to_bits(),
            expected_ad.to_bits()
        );
    }
}

#[test]
fn clean_full_wet_fast_path_matches_per_frame_output_delay_and_silence_state() {
    let base = SATURATOR_DEFINITION.default_state().unwrap();
    let variants = [
        patch(&base, parameter::DRIVE, ParameterValue::Float(12.0)),
        patch(
            &patch(&base, parameter::DRIVE, ParameterValue::Float(15.0)),
            parameter::OUTPUT,
            ParameterValue::Float(-3.5),
        ),
        patch(
            &patch(
                &patch(&base, parameter::DRIVE, ParameterValue::Float(18.0)),
                parameter::OUTPUT,
                ParameterValue::Float(4.0),
            ),
            parameter::SOFT_CLIP_OUT,
            ParameterValue::Bool(true),
        ),
    ];
    let partitions = [1_usize, 5, 11, 12, 64, 255, 256, 300];
    let total: usize = partitions.iter().sum();
    let finite_input: Vec<StereoFrame> = (0..total)
        .map(|i| {
            if (380..410).contains(&i) || i + 17 >= total {
                [0.0, 0.0]
            } else {
                let t = i as f32 * 0.19;
                [0.45 * t.sin(), -0.38 * (t * 1.3).cos()]
            }
        })
        .collect();

    let resources = &hex_lattice::EMPTY_DEVICE_RESOURCES;
    for (v_idx, state) in variants.iter().enumerate() {
        let mut oracle = runtime(state);
        let mut expected = finite_input.clone();
        for frame in &mut expected {
            oracle.process_block(std::slice::from_mut(frame), resources);
        }

        let mut fast = runtime(state);
        let mut actual = finite_input.clone();
        let mut pos = 0;
        for &len in &partitions {
            fast.process_block(&mut actual[pos..pos + len], resources);
            pos += len;
        }

        assert_eq!(actual.len(), expected.len());
        for (i, (&a, &e)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(a[0].to_bits(), e[0].to_bits(), "v={v_idx} L[{i}]");
            assert_eq!(a[1].to_bits(), e[1].to_bits(), "v={v_idx} R[{i}]");
        }

        let fast_rt = fast.as_any().downcast_ref::<SaturatorRuntime>().unwrap();
        let oracle_rt = oracle.as_any().downcast_ref::<SaturatorRuntime>().unwrap();
        assert_eq!(fast_rt.delay_index, oracle_rt.delay_index, "v={v_idx}");
        assert_eq!(fast_rt.silent_frames, oracle_rt.silent_frames, "v={v_idx}");
        assert_eq!(fast_rt.delay, oracle_rt.delay, "v={v_idx}");

        // Switch to dry_wet = 0.0 with history copy to confirm dry-delay readback parity.
        let dry_only = patch(state, parameter::DRY_WET, ParameterValue::Float(0.0));
        let mut fast_dry = runtime(&dry_only);
        fast_dry.copy_history_from(fast.as_ref());
        let mut oracle_dry = runtime(&dry_only);
        oracle_dry.copy_history_from(oracle.as_ref());
        let mut tail_fast = [[0.25_f32, -0.15]; 32];
        let mut tail_oracle = tail_fast;
        fast_dry.process_block(&mut tail_fast, resources);
        oracle_dry.process_block(&mut tail_oracle, resources);
        assert_eq!(tail_fast, tail_oracle, "v={v_idx} dry readback");
    }

    // Verify non-finite injection inside a 256-frame chunk falls back identically.
    let mut nan_input = finite_input.clone();
    nan_input[420] = [f32::NAN, 0.1];
    let mut oracle_nan = runtime(&variants[0]);
    let mut expected_nan = nan_input.clone();
    for frame in &mut expected_nan {
        oracle_nan.process_block(std::slice::from_mut(frame), resources);
    }
    let mut fast_nan = runtime(&variants[0]);
    let mut actual_nan = nan_input;
    fast_nan.process_block(&mut actual_nan, resources);
    for (i, (&a, &e)) in actual_nan.iter().zip(&expected_nan).enumerate() {
        assert_eq!(a[0].to_bits(), e[0].to_bits(), "nan L[{i}]");
        assert_eq!(a[1].to_bits(), e[1].to_bits(), "nan R[{i}]");
    }
}
