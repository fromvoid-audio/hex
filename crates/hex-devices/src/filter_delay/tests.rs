use super::*;
use hex_lattice::{EMPTY_DEVICE_RESOURCES, PreparedOwnedProcessorRuntime};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};

#[test]
fn preview_tracks_timing_level_feedback_and_muting_independently() {
    let mut settings = settings::Settings::default();
    let read = |s| {
        preview(&settings::encode(s).unwrap())
            .unwrap()
            .map(|tap| tap.echoes())
    };
    let original = read(settings);
    settings.taps[0].time_ms = 250.;
    settings.taps[0].feedback = 0.5;
    settings.taps[0].volume_db = 0.;
    let echoes = read(settings);
    assert_eq!(echoes[1..], original[1..]);
    assert_eq!(echoes[0].len(), 4);
    for (i, [x, y]) in echoes[0].iter().copied().enumerate() {
        assert_eq!(x, (i + 1) as f32 * 0.25);
        assert!((y * 72. - 60. + 6.0206 * i as f32).abs() < 0.001);
    }
    settings.taps[0].feedback = 0.;
    assert_eq!(read(settings)[0].len(), 1);
    settings.taps[0].on = false;
    settings.taps[1].volume_db = MIN_DB;
    settings.taps[2].time_ms = 1.;
    settings.taps[2].feedback = 0.95;
    let [left, sum, right] = read(settings);
    assert!(left.is_empty() && sum.is_empty());
    assert_eq!(right.len(), 64);
}

#[test]
fn preview_uses_the_tap_filter_at_the_project_rate() {
    let mut settings = settings::Settings::default();
    settings.taps[0].filter_freq_hz = 2000.;
    settings.taps[1].filter_freq_hz = 2000.;
    settings.taps[1].filter_width = 4.;
    settings.taps[2].on = false;
    let taps = preview(&settings::encode(settings).unwrap()).unwrap();
    let [wide, narrow, off] = taps.map(|tap| tap.band(48_000).unwrap());
    assert!(off.is_empty());
    assert!(taps[0].band(0).is_err());
    assert_ne!(wide, taps[0].band(96_000).unwrap());
    for curve in [&wide, &narrow] {
        let &[x, y] = curve.iter().max_by(|a, b| a[1].total_cmp(&b[1])).unwrap();
        assert!((x - 2. / 3.).abs() < 0.01 && y > 0.98);
        assert!(curve.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
    }
    assert!(wide[wide.len() / 2][1] > narrow[narrow.len() / 2][1]);
}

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

#[test]
fn silent_block_advances_unsettled_tap_smoothers_while_quiescent() {
    struct ConstTapTime(f32);
    impl hex_lattice::NativeParameterAutomation for ConstTapTime {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&parameter::L_TIME_MS)
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == parameter::L_TIME_MS).then_some(ParameterValue::Float(self.0))
        }
        fn constant_block_values(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            output[0] = Some(ParameterValue::Float(self.0));
            Ok(true)
        }
    }

    let base = FILTER_DELAY_DEFINITION.default_state().unwrap();
    let start_state = FILTER_DELAY_DEFINITION
        .patch_parameter(&base, parameter::L_TIME_MS, ParameterValue::Float(100.0))
        .and_then(|s| {
            FILTER_DELAY_DEFINITION.patch_parameter(&s, parameter::L_ON, ParameterValue::Bool(true))
        })
        .and_then(|s| {
            FILTER_DELAY_DEFINITION.patch_parameter(
                &s,
                parameter::C_ON,
                ParameterValue::Bool(false),
            )
        })
        .and_then(|s| {
            FILTER_DELAY_DEFINITION.patch_parameter(
                &s,
                parameter::R_ON,
                ParameterValue::Bool(false),
            )
        })
        .and_then(|s| {
            FILTER_DELAY_DEFINITION.patch_parameter(
                &s,
                parameter::DRY_DB,
                ParameterValue::Float(MIN_DB),
            )
        })
        .unwrap();
    let target_state = FILTER_DELAY_DEFINITION
        .patch_parameter(
            &start_state,
            parameter::L_TIME_MS,
            ParameterValue::Float(10.0),
        )
        .unwrap();

    let prep_auto =
        FilterDelayDefinition::prepare_owned(&start_state, 48_000, &[parameter::L_TIME_MS])
            .unwrap();
    let prep_ref = FilterDelayDefinition::prepare_owned(&target_state, 48_000, &[]).unwrap();
    let mut rt_auto = prep_auto.create_runtime().unwrap();
    let mut rt_ref = prep_ref.create_runtime().unwrap();

    // Feed 1 second of pure silence while automated L_TIME_MS is retargeted from 100 ms -> 10 ms.
    // Even though the runtime is quiescent, the unsettled tap smoother must advance to 10 ms.
    let auto = ConstTapTime(10.0);
    let mut silence = vec![[0.0_f32; 2]; 48_000];
    rt_auto.begin_block();
    rt_auto
        .process_block_with_automation(&mut silence, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_auto.commit_block();

    // Now inject an impulse: the echo must land at 10 ms (~480 frames), matching rt_ref.
    let mut out_auto = vec![[0.0_f32; 2]; 1_024];
    let mut out_ref = vec![[0.0_f32; 2]; 1_024];
    out_auto[0] = [1.0, 0.0];
    out_ref[0] = [1.0, 0.0];
    rt_auto.begin_block();
    rt_auto
        .process_block_with_automation(&mut out_auto, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_auto.commit_block();
    rt_ref.begin_block();
    rt_ref.process_block(&mut out_ref, &EMPTY_DEVICE_RESOURCES);
    rt_ref.commit_block();

    assert_eq!(
        out_auto, out_ref,
        "quiescent silent block must advance unsettled tap smoothers before audio resumes"
    );
}

#[test]
fn high_feedback_honors_declared_finite_tail_and_clears_state_on_quiescence() {
    let mut state = FILTER_DELAY_DEFINITION.default_state().unwrap();
    for (param, val) in [
        (parameter::DRY_DB, ParameterValue::Float(MIN_DB)),
        (parameter::L_ON, ParameterValue::Bool(true)),
        (parameter::L_TIME_MS, ParameterValue::Float(1_000.0)),
        (parameter::L_FEEDBACK, ParameterValue::Float(0.95)),
        (parameter::L_VOLUME_DB, ParameterValue::Float(0.0)),
        (parameter::C_ON, ParameterValue::Bool(false)),
        (parameter::R_ON, ParameterValue::Bool(false)),
    ] {
        state = FILTER_DELAY_DEFINITION
            .patch_parameter(&state, param, val)
            .unwrap();
    }
    let prepared = FilterDelayDefinition::prepare_owned(&state, 44_100, &[]).unwrap();
    let max_tail = match prepared.output_tail() {
        hex_lattice::OutputTail::Finite { max_tail_frames } => max_tail_frames as usize,
        other => panic!("expected finite tail, got {other:?}"),
    };
    let mut rt = prepared.create_runtime().unwrap();

    // Inject an impulse on frame 0.
    let mut impulse = [[1.0_f32, 0.0]];
    rt.begin_block();
    rt.process_block(&mut impulse, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(!rt.committed_is_quiescent());

    // Process exactly `max_tail` silent frames in chunks.
    let mut remaining = max_tail;
    let mut last_frame = [1.0_f32; 2];
    let mut buf = vec![[0.0_f32; 2]; 8_192];
    while remaining > 0 {
        let n = remaining.min(buf.len());
        buf[..n].fill([0.0; 2]);
        rt.begin_block();
        rt.process_block(&mut buf[..n], &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        last_frame = buf[n - 1];
        remaining -= n;
    }

    assert_eq!(last_frame, [0.0, 0.0], "final tail frame must fade to zero");
    assert!(
        rt.committed_is_quiescent(),
        "high-feedback Filter Delay must become quiescent at declared OutputTail::Finite ceiling"
    );

    // Subsequent silence stays identically zero and a fresh impulse has no stale echo before 1000 ms.
    let mut after = vec![[0.0_f32; 2]; 256];
    rt.begin_block();
    rt.process_block(&mut after, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(after.iter().all(|&f| f == [0.0, 0.0]));

    let mut fresh = vec![[0.0_f32; 2]; 256];
    fresh[0] = [0.5, 0.0];
    rt.begin_block();
    rt.process_block(&mut fresh, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(
        fresh.iter().all(|&f| f == [0.0, 0.0]),
        "cleared ring/filter state must not leak pre-quiescence echoes when audio resumes"
    );
}

#[test]
fn feedback_soft_clipper_is_monotonic_and_continuous_across_knee() {
    let mut state = FILTER_DELAY_DEFINITION.default_state().unwrap();
    for (param, val) in [
        (parameter::DRY_DB, ParameterValue::Float(MIN_DB)),
        (parameter::L_ON, ParameterValue::Bool(true)),
        (parameter::L_TIME_MS, ParameterValue::Float(1.0)),
        (parameter::L_FEEDBACK, ParameterValue::Float(0.95)),
        (parameter::L_VOLUME_DB, ParameterValue::Float(0.0)),
        (parameter::C_ON, ParameterValue::Bool(false)),
        (parameter::R_ON, ParameterValue::Bool(false)),
    ] {
        state = FILTER_DELAY_DEFINITION
            .patch_parameter(&state, param, val)
            .unwrap();
    }
    let prepared = FilterDelayDefinition::prepare_owned(&state, 48_000, &[]).unwrap();

    // Measure the first echo peak across finely stepped input amplitudes spanning |fed| = 1..3.
    // A C1 soft knee produces smoothly monotonic outputs with no step jump around 2.0.
    let mut prev_peak = 0.0_f32;
    for step in 8..=30 {
        let amp = step as f32 * 0.1;
        let mut rt = prepared.create_runtime().unwrap();
        let mut buf = vec![[0.0_f32; 2]; 128];
        buf[0] = [amp, 0.0];
        rt.begin_block();
        rt.process_block(&mut buf, &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        let peak = buf[32..80]
            .iter()
            .map(|f| f[0].abs())
            .fold(0.0_f32, f32::max);
        assert!(peak.is_finite() && peak <= 2.0, "amp={amp}: peak={peak}");
        if step > 8 {
            assert!(
                peak >= prev_peak - 1e-6,
                "feedback clipper must be monotonic across knee: amp={amp}, prev={prev_peak}, peak={peak}"
            );
            assert!(
                (peak - prev_peak) <= 0.12,
                "unexpected step discontinuity in feedback clipper at amp={amp}: prev={prev_peak}, peak={peak}"
            );
        }
        prev_peak = peak;
    }
}

#[test]
fn automated_handoff_preserves_controls_and_smoother_targets() {
    struct ConstAuto {
        id: ParameterId,
        value: f32,
    }
    impl hex_lattice::NativeParameterAutomation for ConstAuto {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&self.id)
        }
        fn value_at(&self, id: ParameterId, _offset: usize) -> Option<ParameterValue> {
            (id == self.id).then_some(ParameterValue::Float(self.value))
        }
    }

    let mut base = FILTER_DELAY_DEFINITION.default_state().unwrap();
    for (param, val) in [
        (parameter::DRY_DB, ParameterValue::Float(0.0)),
        (parameter::L_ON, ParameterValue::Bool(false)),
        (parameter::C_ON, ParameterValue::Bool(false)),
        (parameter::R_ON, ParameterValue::Bool(false)),
    ] {
        base = FILTER_DELAY_DEFINITION
            .patch_parameter(&base, param, val)
            .unwrap();
    }
    let prepared =
        FilterDelayDefinition::prepare_owned(&base, 48_000, &[parameter::DRY_DB]).unwrap();
    let mut old_rt = prepared.create_runtime().unwrap();
    let auto = ConstAuto {
        id: parameter::DRY_DB,
        value: -6.0,
    };
    let mut warmup = vec![[1.0_f32, 1.0]; 2048];
    old_rt.begin_block();
    old_rt
        .process_block_with_automation(&mut warmup, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    old_rt.commit_block();
    let settled_dry = warmup.last().unwrap()[0];
    assert!(
        (settled_dry - 0.501_187_2).abs() < 0.02,
        "expected dry signal near -6 dB (~0.501), got {settled_dry}"
    );

    // Hand off to a fresh automated runtime and run an ordinary block (before
    // the next producer sample arrives): dry gain must stay at the inherited
    // automated target (~0.501) instead of snapping back toward canonical 0 dB (1.0).
    let mut new_rt = prepared.create_runtime().unwrap();
    assert!(new_rt.can_inherit_from(&*old_rt));
    new_rt.inherit_from(&*old_rt);
    let mut probe = vec![[1.0_f32, 1.0]; 2048];
    new_rt.begin_block();
    new_rt.process_block(&mut probe, &EMPTY_DEVICE_RESOURCES);
    new_rt.commit_block();
    let after_handoff = probe.last().unwrap()[0];
    assert!(
        (after_handoff - settled_dry).abs() < 0.02,
        "automated->automated handoff must preserve dry_gain smoother target (~{settled_dry}), got {after_handoff}"
    );
}
