use super::*;
use hex_lattice::{EMPTY_DEVICE_RESOURCES, PreparedOwnedProcessorRuntime};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterValue,
};

#[test]
fn codec_round_trips_and_refuses_malformed_or_unsupported_versions() {
    let default = FILTER_DELAY_DEFINITION.default_state().unwrap();
    assert_eq!(default.state_version(), 1);
    assert_eq!(default.payload().len(), STATE_BYTES);
    assert_eq!(
        FILTER_DELAY_DEFINITION.migrate_state(&default).unwrap(),
        default
    );

    let patched = FILTER_DELAY_DEFINITION
        .patch_parameter(&default, parameter::L_TIME_MS, ParameterValue::Float(100.0))
        .unwrap();
    assert_eq!(
        FILTER_DELAY_DEFINITION
            .read_parameter(&patched, parameter::L_TIME_MS)
            .unwrap(),
        ParameterValue::Float(100.0)
    );

    let future =
        NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 2, default.payload().to_vec()).unwrap();
    assert_eq!(
        FILTER_DELAY_DEFINITION.migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let short = NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 1, vec![0; 16]).unwrap();
    assert_eq!(
        FILTER_DELAY_DEFINITION.migrate_state(&short),
        Err(DeviceContractError::MalformedState)
    );
    // Non-boolean word for L_ON must be refused.
    let mut bad_bool = default.payload().to_vec();
    bad_bool[4..8].copy_from_slice(&2_u32.to_le_bytes());
    let bad_state = NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 1, bad_bool).unwrap();
    assert_eq!(
        FILTER_DELAY_DEFINITION.migrate_state(&bad_state),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn impulse_produces_exact_tap_arrival_panning_and_decaying_feedback() {
    let mut state = FILTER_DELAY_DEFINITION.default_state().unwrap();
    // Mute dry, enable only L tap at 10 ms (480 frames at 48 kHz), pan hard left, 0 dB, 0.5 fb.
    for (param, val) in [
        (parameter::DRY_DB, ParameterValue::Float(MIN_DB)),
        (parameter::L_ON, ParameterValue::Bool(true)),
        (parameter::L_TIME_MS, ParameterValue::Float(10.0)),
        (parameter::L_FEEDBACK, ParameterValue::Float(0.5)),
        (parameter::L_VOLUME_DB, ParameterValue::Float(0.0)),
        (parameter::L_PAN, ParameterValue::Float(-1.0)),
        (parameter::C_ON, ParameterValue::Bool(false)),
        (parameter::R_ON, ParameterValue::Bool(false)),
    ] {
        state = FILTER_DELAY_DEFINITION
            .patch_parameter(&state, param, val)
            .unwrap();
    }
    let prepared = FilterDelayDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    assert_eq!(prepared.algorithmic_latency_frames(), Some(0));
    let mut rt = prepared.create_runtime().unwrap();

    let mut buf = vec![[0.0_f32; 2]; 1_200];
    buf[0] = [1.0, 0.0];
    rt.begin_block();
    rt.process_block(&mut buf, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();

    // Silent before 480 frames.
    assert!(buf[..480].iter().all(|&f| f == [0.0, 0.0]));
    // First echo arrives at frame 480 on left channel only (right pan gain == 0).
    let first_peak = buf[480..520]
        .iter()
        .map(|f| f[0].abs())
        .fold(0.0_f32, f32::max);
    let first_right = buf[480..520]
        .iter()
        .map(|f| f[1].abs())
        .fold(0.0_f32, f32::max);
    assert!(
        first_peak > 0.05,
        "expected tap echo at 10 ms, got {first_peak}"
    );
    assert!(
        first_right < 1e-6,
        "hard-left pan must keep right channel silent"
    );

    // Second echo at frame 960 decays by feedback factor 0.5.
    let second_peak = buf[960..1_000]
        .iter()
        .map(|f| f[0].abs())
        .fold(0.0_f32, f32::max);
    let ratio = second_peak / first_peak;
    assert!(
        (ratio - 0.5).abs() < 0.05,
        "expected feedback decay ~0.5, got {ratio:.3}"
    );
}

#[test]
fn block_partition_rollback_and_non_finite_safety() {
    let state = FILTER_DELAY_DEFINITION.default_state().unwrap();
    let prepared = FilterDelayDefinition::prepare_owned(&state, 48_000, &[]).unwrap();

    let mut input = vec![[0.0_f32; 2]; 1_024];
    for (i, frame) in input.iter_mut().enumerate() {
        let s = (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32 * 0.4;
        *frame = [s, -s * 0.5];
    }

    let mut whole = input.clone();
    let mut rt_whole = prepared.create_runtime().unwrap();
    rt_whole.begin_block();
    rt_whole.process_block(&mut whole, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();

    let mut split = input.clone();
    let mut rt_split = prepared.create_runtime().unwrap();
    let mut cursor = 0;
    for chunk in [1, 17, 64, 128, 33, 256, 525] {
        let end = (cursor + chunk).min(split.len());
        // Exercise rollback before commit to prove transactional ring isolation.
        let mut discarded = split[cursor..end].to_vec();
        rt_split.begin_block();
        rt_split.process_block(&mut discarded, &EMPTY_DEVICE_RESOURCES);
        rt_split.rollback_block();

        rt_split.begin_block();
        rt_split.process_block(&mut split[cursor..end], &EMPTY_DEVICE_RESOURCES);
        rt_split.commit_block();
        cursor = end;
    }
    assert_eq!(
        whole, split,
        "block partitioning + rollback must be bit-exact"
    );

    // Non-finite input produces finite output and reset restores quiescence.
    let mut bad = vec![[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, 0.25]];
    rt_whole.begin_block();
    rt_whole.process_block(&mut bad, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();
    assert!(bad.iter().flatten().all(|s| s.is_finite()));

    rt_whole.reset();
    assert!(rt_whole.committed_is_quiescent());
}
