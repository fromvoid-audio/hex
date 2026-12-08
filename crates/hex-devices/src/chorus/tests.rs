use super::runtime::{catmull_rom, read_ring_cubic};
use super::*;
use hex_lattice::{EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry};

static DEFINITIONS: [&dyn NativeDeviceDefinition; 1] = [&CHORUS_DEFINITION];

fn registry() -> NativeDeviceRegistry<'static> {
    NativeDeviceRegistry::new(&DEFINITIONS).expect("valid chorus registry")
}

fn patch(state: &NativeDeviceState, id: ParameterId, value: f32) -> NativeDeviceState {
    CHORUS_DEFINITION
        .patch_parameter(state, id, ParameterValue::Float(value))
        .expect("valid chorus parameter")
}

fn make_runtime(state: &NativeDeviceState, rate: u32) -> Box<dyn OwnedProcessorRuntime> {
    ChorusDefinition::prepare_owned(state, rate, &[])
        .expect("valid preparation")
        .create_runtime()
        .expect("bounded runtime")
}

#[test]
fn codec_descriptors_validation_and_malformed_states() {
    let reg = registry();
    let state = reg.default_state(CHORUS_TYPE_ID).expect("default state");
    assert_eq!(state.state_version(), CHORUS_STATE_VERSION);
    assert_eq!(state.payload().len(), STATE_BYTES);
    assert_eq!(reg.migrate_state(&state).unwrap(), state);
    assert!(DESCRIPTORS.iter().all(|d| d.validate_descriptor().is_ok()));
    assert_eq!(
        CHORUS_DEFINITION.prepare_matrix(&state),
        Err(DeviceContractError::UnsupportedProcessingClass)
    );
    assert_eq!(
        CHORUS_DEFINITION.prepare_effect_matrix(&state),
        Ok(StereoMatrix::identity())
    );

    // Reject invalid parameter values & malformed states.
    for (id, value) in [
        (parameter::RATE, 0.01),
        (parameter::RATE, 15.0),
        (parameter::RATE, f32::NAN),
        (parameter::AMOUNT, -0.1),
        (parameter::AMOUNT, 1.1),
        (parameter::DELAY_MS, 0.5),
        (parameter::DELAY_MS, 30.0),
        (parameter::FEEDBACK, -0.8),
        (parameter::FEEDBACK, 0.8),
        (parameter::STEREO_WIDTH, -0.01),
        (parameter::HPF_HZ, 10.0),
        (parameter::WARMTH, 1.5),
        (parameter::DRY_WET, f32::INFINITY),
    ] {
        assert!(
            CHORUS_DEFINITION
                .patch_parameter(&state, id, ParameterValue::Float(value))
                .is_err()
        );
    }
    for len in [0, STATE_BYTES - 1, STATE_BYTES + 1] {
        let bad = NativeDeviceState::new(CHORUS_TYPE_ID, CHORUS_STATE_VERSION, vec![0; len])
            .expect("wrapper");
        assert_eq!(
            CHORUS_DEFINITION.migrate_state(&bad),
            Err(DeviceContractError::MalformedState)
        );
    }
    let future = NativeDeviceState::new(
        CHORUS_TYPE_ID,
        CHORUS_STATE_VERSION + 1,
        state.payload().to_vec(),
    )
    .unwrap();
    assert_eq!(
        CHORUS_DEFINITION.migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let wrong = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.delay"),
        1,
        state.payload().to_vec(),
    )
    .unwrap();
    assert_eq!(
        CHORUS_DEFINITION.migrate_state(&wrong),
        Err(DeviceContractError::WrongDeviceType)
    );
}

#[test]
fn unmodulated_impulse_lands_at_exact_declared_delay_ms() {
    let base = CHORUS_DEFINITION.default_state().unwrap();
    // Zero modulation, zero feedback, 100% wet, open warmth, minimum HPF.
    let state = patch(
        &patch(
            &patch(
                &patch(
                    &patch(
                        &patch(&base, parameter::AMOUNT, 0.0),
                        parameter::DELAY_MS,
                        10.0,
                    ),
                    parameter::FEEDBACK,
                    0.0,
                ),
                parameter::HPF_HZ,
                20.0,
            ),
            parameter::WARMTH,
            0.0,
        ),
        parameter::DRY_WET,
        1.0,
    );
    let rate = 48_000_u32;
    let mut rt = make_runtime(&state, rate);
    let mut frames = vec![[0.0_f32; 2]; 1_000];
    frames[0] = [1.0, -0.5];
    rt.begin_block();
    rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    // 10 ms at 48 kHz = 480 frames exactly.
    assert!(
        (frames[480][0] - 1.0).abs() < 1e-5,
        "expected left impulse at frame 480, got {}",
        frames[480][0]
    );
    assert!(
        (frames[480][1] + 0.5).abs() < 1e-5,
        "expected right impulse at frame 480, got {}",
        frames[480][1]
    );
    assert!(frames[0][0].abs() < 1e-6);
    assert!(frames[479][0].abs() < 1e-6);
}

#[test]
fn stereo_width_dry_wet_feedback_quiescence_and_irregular_partitions_hold() {
    let base = CHORUS_DEFINITION.default_state().unwrap();

    // 0% wet is bit-exact dry.
    let dry_state = patch(&base, parameter::DRY_WET, 0.0);
    let input: Vec<StereoFrame> = (0..512)
        .map(|i| {
            let t = i as f64 / 48_000.0;
            [
                (TAU * 440.0 * t).sin() as f32,
                (TAU * 660.0 * t).cos() as f32,
            ]
        })
        .collect();
    let mut dry_out = input.clone();
    let mut rt = make_runtime(&dry_state, 48_000);
    rt.begin_block();
    rt.process_block(&mut dry_out, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert_eq!(dry_out, input);

    // Stereo width 0 => identical L/R on mono input; width 1 => wide quadrature stereo separation.
    let mono_in: Vec<StereoFrame> = (0..2_048)
        .map(|i| {
            let s = (TAU * 520.0 * i as f64 / 48_000.0).sin() as f32;
            [s, s]
        })
        .collect();
    let mono_chorus = patch(&base, parameter::STEREO_WIDTH, 0.0);
    let wide_chorus = patch(&base, parameter::STEREO_WIDTH, 1.0);
    let mut out_mono = mono_in.clone();
    let mut out_wide = mono_in.clone();
    let mut rt_m = make_runtime(&mono_chorus, 48_000);
    rt_m.begin_block();
    rt_m.process_block(&mut out_mono, &EMPTY_DEVICE_RESOURCES);
    rt_m.commit_block();
    let mut rt_w = make_runtime(&wide_chorus, 48_000);
    rt_w.begin_block();
    rt_w.process_block(&mut out_wide, &EMPTY_DEVICE_RESOURCES);
    rt_w.commit_block();
    assert!(out_mono.iter().all(|f| f[0] == f[1]));
    assert!(
        out_wide.iter().any(|f| (f[0] - f[1]).abs() > 0.1),
        "stereo width 1.0 must separate L/R channels"
    );

    // Positive feedback creates echo repeats and drains to strict quiescence within declared tail.
    let fb_state = patch(
        &patch(&base, parameter::FEEDBACK, 0.7),
        parameter::DRY_WET,
        1.0,
    );
    let factory = ChorusDefinition::prepare_owned(&fb_state, 48_000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = factory.output_tail() else {
        panic!("expected finite tail");
    };
    let mut rt_fb = factory.create_runtime().unwrap();
    rt_fb.begin_block();
    rt_fb.process_block(&mut [[0.8, -0.8]; 128], &EMPTY_DEVICE_RESOURCES);
    rt_fb.commit_block();
    assert!(!rt_fb.committed_is_quiescent());
    let mut drain = vec![[0.0_f32; 2]; max_tail_frames as usize];
    rt_fb.begin_block();
    rt_fb.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);
    rt_fb.commit_block();
    assert!(rt_fb.committed_is_quiescent());

    // Non-finite inputs never poison subsequent finite frames; rollback/commit & irregular partitions are exact.
    let mut whole = mono_in[..400].to_vec();
    let mut rt_whole = make_runtime(&wide_chorus, 48_000);
    rt_whole.begin_block();
    rt_whole.process_block(&mut whole, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();

    let mut chunked = mono_in[..400].to_vec();
    let mut rt_chunk = make_runtime(&wide_chorus, 48_000);
    let mut pos = 0;
    for step in [1, 3, 7, 19, 64, 100, 206] {
        let end = (pos + step).min(chunked.len());
        // Exercise rollback before commit to prove O(dirty_len) speculative safety.
        let mut trial = chunked[pos..end].to_vec();
        rt_chunk.begin_block();
        rt_chunk.process_block(&mut trial, &EMPTY_DEVICE_RESOURCES);
        rt_chunk.rollback_block();

        rt_chunk.begin_block();
        rt_chunk.process_block(&mut chunked[pos..end], &EMPTY_DEVICE_RESOURCES);
        rt_chunk.commit_block();
        pos = end;
    }
    assert_eq!(whole, chunked);

    // Non-finite fault boundary check: non-finite samples sanitize without poisoning state.
    let mut bad = [[f32::NAN, f32::INFINITY]];
    rt_whole.begin_block();
    rt_whole.process_block(&mut bad, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();
    assert!(bad[0][0].is_finite() && bad[0][1].is_finite());
    let mut after = [[0.25_f32, -0.25_f32]; 32];
    rt_whole.begin_block();
    rt_whole.process_block(&mut after, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();
    assert!(after.iter().all(|f| f[0].is_finite() && f[1].is_finite()));

    // Reset restores deterministic start.
    rt_whole.reset();
    let mut after_reset = mono_in[..400].to_vec();
    rt_whole.begin_block();
    rt_whole.process_block(&mut after_reset, &EMPTY_DEVICE_RESOURCES);
    rt_whole.commit_block();
    assert_eq!(whole, after_reset);
}

#[test]
fn automation_and_history_transfer_preserve_state_and_storage_accounting() {
    struct AutoWet;
    impl NativeParameterAutomation for AutoWet {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&parameter::DRY_WET)
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == parameter::DRY_WET).then_some(ParameterValue::Float(1.0))
        }
    }
    let state = CHORUS_DEFINITION.default_state().unwrap();
    let factory = ChorusDefinition::prepare_owned(&state, 48_000, &[parameter::DRY_WET]).unwrap();
    let mut rt = factory.create_runtime().unwrap();
    assert_eq!(
        rt.fixed_storage_pair_bytes(),
        Some(factory.declared_pair_bytes())
    );
    let mut frames = [[0.5_f32, -0.5_f32]; 64];
    rt.begin_block();
    rt.process_block_with_automation(&mut frames, None, &AutoWet, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.commit_block();

    let mut next_rt = factory.create_runtime().unwrap();
    assert!(next_rt.can_inherit_from(rt.as_ref()));
    next_rt.transfer_history_from(rt.as_mut());
    assert!(rt.committed_is_quiescent());
    assert!(!next_rt.committed_is_quiescent());
}

#[test]
fn cached_poles_ring_wrap_and_automation_fast_paths_match_reference() {
    // 1. Verify division-free read_ring_cubic matches modulo formula across wrap boundaries.
    let len = 64_usize;
    let ring: Vec<StereoFrame> = (0..len)
        .map(|i| [(i as f32 + 1.0) * 0.01, -(i as f32 + 1.0) * 0.02])
        .collect();
    let reference = |write_pos: usize, valid: usize, delay: f64, ch: usize| {
        let max_d = (len - 4) as f64;
        let d = delay.clamp(1.0, max_d);
        let base = d.floor() as usize;
        let frac = d - base as f64;
        let at = |lag: usize| {
            if lag == 0 || lag > valid {
                return 0.0;
            }
            let idx = (write_pos + len - (lag % len)) % len;
            f64::from(ring[idx][ch])
        };
        catmull_rom(
            at(base.saturating_sub(1)),
            at(base),
            at(base + 1),
            at(base + 2),
            frac,
        )
    };
    for write_pos in [0, 1, 2, 3, 4, 31, 63] {
        for valid in [0, 1, 2, 5, 16, 64] {
            for delay in [1.0, 1.35, 2.0, 2.75, 5.25, 59.9] {
                for ch in 0..2 {
                    assert_eq!(
                        read_ring_cubic(&ring, write_pos, valid, delay, ch).to_bits(),
                        reference(write_pos, valid, delay, ch).to_bits(),
                        "mismatch at write_pos={write_pos} valid={valid} delay={delay} ch={ch}"
                    );
                }
            }
        }
    }

    // 2. Verify constant_block_values and single_varying_lane fast paths match
    //    the general per-sample automation path bit-for-bit (including HPF/warmth/width ramps).
    struct VaryingSingle {
        ids: [ParameterId; 2],
        allow_constant_hint: bool,
        varying_second: bool,
    }
    impl NativeParameterAutomation for VaryingSingle {
        fn parameter_ids(&self) -> &[ParameterId] {
            if self.varying_second {
                &self.ids
            } else {
                &self.ids[..1]
            }
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            if id == self.ids[0] {
                Some(ParameterValue::Float(0.2 + 0.6 * (offset as f32 / 128.0)))
            } else if self.varying_second && id == self.ids[1] {
                Some(ParameterValue::Float(0.35))
            } else {
                None
            }
        }
        fn constant_block_values(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            if self.allow_constant_hint {
                for slot in output {
                    *slot = Some(ParameterValue::Float(0.45));
                }
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }

    let base = CHORUS_DEFINITION.default_state().unwrap();
    let state = patch(
        &patch(
            &patch(&base, parameter::WARMTH, 0.45),
            parameter::HPF_HZ,
            180.0,
        ),
        parameter::STEREO_WIDTH,
        0.37,
    );
    let source: Vec<StereoFrame> = (0..128)
        .map(|i| {
            [
                (TAU * 330.0 * i as f64 / 48_000.0).sin() as f32 * 0.4,
                (TAU * 510.0 * i as f64 / 48_000.0).cos() as f32 * 0.35,
            ]
        })
        .collect();

    // Single varying lane (len=128 <= 256 fast path) vs 2-lane general path.
    let factory = ChorusDefinition::prepare_owned(
        &state,
        48_000,
        &[parameter::STEREO_WIDTH, parameter::WARMTH],
    )
    .unwrap();
    let mut rt_fast = factory.create_runtime().unwrap();
    let mut rt_ref = factory.create_runtime().unwrap();
    let mut out_fast = source.clone();
    let mut out_ref = source.clone();
    let auto_single = VaryingSingle {
        ids: [parameter::WARMTH, parameter::STEREO_WIDTH],
        allow_constant_hint: false,
        varying_second: false,
    };
    rt_fast.begin_block();
    rt_fast
        .process_block_with_automation(&mut out_fast, None, &auto_single, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_fast.commit_block();

    struct RefTwoLane;
    impl NativeParameterAutomation for RefTwoLane {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[parameter::STEREO_WIDTH, parameter::WARMTH]
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            if id == parameter::WARMTH {
                Some(ParameterValue::Float(0.2 + 0.6 * (offset as f32 / 128.0)))
            } else if id == parameter::STEREO_WIDTH {
                Some(ParameterValue::Float(0.37))
            } else {
                None
            }
        }
    }
    rt_ref.begin_block();
    rt_ref
        .process_block_with_automation(&mut out_ref, None, &RefTwoLane, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_ref.commit_block();
    assert_eq!(out_fast, out_ref);

    // Constant block hint path matches steady-state process_block when value equals base.
    let const_state = patch(&state, parameter::WARMTH, 0.45);
    let const_factory =
        ChorusDefinition::prepare_owned(&const_state, 48_000, &[parameter::WARMTH]).unwrap();
    let mut rt_const = const_factory.create_runtime().unwrap();
    let mut rt_plain = const_factory.create_runtime().unwrap();
    let mut out_const = source.clone();
    let mut out_plain = source;
    let const_auto = VaryingSingle {
        ids: [parameter::WARMTH, parameter::STEREO_WIDTH],
        allow_constant_hint: true,
        varying_second: false,
    };
    rt_const.begin_block();
    rt_const
        .process_block_with_automation(&mut out_const, None, &const_auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_const.commit_block();
    rt_plain.begin_block();
    rt_plain.process_block(&mut out_plain, &EMPTY_DEVICE_RESOURCES);
    rt_plain.commit_block();
    assert_eq!(out_const, out_plain);
}

#[test]
fn extreme_finite_input_with_feedback_never_poisons_delay_ring() {
    let base = CHORUS_DEFINITION.default_state().unwrap();
    let state = patch(
        &patch(&base, parameter::FEEDBACK, 0.75),
        parameter::DRY_WET,
        1.0,
    );
    let factory = ChorusDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let mut rt = factory.create_runtime().unwrap();

    let mut huge = vec![[f32::MAX * 0.9, -f32::MAX * 0.9]; 512];
    rt.begin_block();
    rt.process_block(&mut huge, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(
        huge.iter().flatten().all(|s| s.is_finite()),
        "extreme finite input must not overflow chorus delay ring into Inf/NaN"
    );

    let mut follow_up = vec![[0.25_f32, -0.25_f32]; 512];
    rt.begin_block();
    rt.process_block(&mut follow_up, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(follow_up.iter().flatten().all(|s| s.is_finite()));
}

#[test]
fn quiescence_at_tail_limit_flushes_ring_and_prevents_stale_echo_resurrection() {
    let base = CHORUS_DEFINITION.default_state().unwrap();
    let state = patch(
        &patch(&base, parameter::FEEDBACK, 0.75),
        parameter::DRY_WET,
        1.0,
    );
    let factory = ChorusDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = factory.output_tail() else {
        panic!("expected finite tail");
    };
    let mut rt = factory.create_runtime().unwrap();

    // Fill the feedback ring with loud audio, then drain the declared tail in blocks so the
    // final block hits `tail_limit` and must flush the ring rather than returning early.
    let mut burst = vec![[0.9_f32, -0.9_f32]; 256];
    rt.begin_block();
    rt.process_block(&mut burst, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(!rt.committed_is_quiescent());

    let mut remaining = max_tail_frames as usize;
    let mut buf = vec![[0.0_f32; 2]; 1_024];
    while remaining > 0 {
        let n = remaining.min(buf.len());
        buf[..n].fill([0.0; 2]);
        rt.begin_block();
        rt.process_block(&mut buf[..n], &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        remaining -= n;
    }
    assert!(rt.committed_is_quiescent());

    // Wake with a tiny impulse at 100% wet: before the chorus delay (~10+ ms) elapses,
    // output must remain silent rather than resurrecting un-flushed pre-silence ring energy.
    let mut wake = vec![[0.0_f32; 2]; 64];
    wake[0] = [1e-4, 1e-4];
    rt.begin_block();
    rt.process_block(&mut wake, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    let peak = wake
        .iter()
        .flatten()
        .map(|s| s.abs())
        .fold(0.0_f32, f32::max);
    assert!(
        peak < 1e-5,
        "quiescent chorus ring must be flushed before resuming; leaked peak={peak}"
    );
}

#[test]
fn negative_zero_silence_counts_toward_finite_tail_quiescence() {
    let state = CHORUS_DEFINITION.default_state().unwrap();
    let factory = ChorusDefinition::prepare_owned(&state, 8_000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = factory.output_tail() else {
        panic!("expected finite tail");
    };
    let mut rt = factory.create_runtime().unwrap();
    let mut burst = vec![[0.7_f32, -0.7_f32]; 64];
    rt.begin_block();
    rt.process_block(&mut burst, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(!rt.committed_is_quiescent());

    let mut remaining = max_tail_frames as usize;
    let mut buf = vec![[-0.0_f32, -0.0_f32]; 512];
    while remaining > 0 {
        let n = remaining.min(buf.len());
        buf[..n].fill([-0.0_f32, -0.0_f32]);
        rt.begin_block();
        rt.process_block(&mut buf[..n], &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        remaining -= n;
    }
    assert!(
        rt.committed_is_quiescent(),
        "negative zero (-0.0) must advance chorus quiescence"
    );
}

#[test]
fn chorus_sanitizes_non_finite_inputs_to_finite_output() {
    let state = CHORUS_DEFINITION.default_state().unwrap();
    let factory = ChorusDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
    let mut rt = factory.create_runtime().unwrap();

    let mut quiescent = [[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, f32::NAN]];
    rt.begin_block();
    rt.process_block(&mut quiescent, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert_eq!(quiescent, [[0.0, 0.0]; 2]);

    let mut active = [
        [0.5_f32, -0.5],
        [f32::NAN, 0.25],
        [0.25, f32::INFINITY],
        [0.1, -0.1],
    ];
    rt.begin_block();
    rt.process_block(&mut active, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    for frame in active {
        assert!(
            frame[0].is_finite() && frame[1].is_finite(),
            "non-finite output: {frame:?}"
        );
    }

    // Active dry_wet == 0.0 must still sanitize non-finite dry samples per-channel,
    // while bypassed quiescent silence must leave the buffer untouched.
    let dry_state = patch(&state, parameter::DRY_WET, 0.0);
    let dry_factory = ChorusDefinition::prepare_owned(&dry_state, 48_000, &[]).unwrap();
    let mut dry_rt = dry_factory.create_runtime().unwrap();
    let mut dry_bad = [[0.5_f32, -0.5], [f32::NAN, 0.25]];
    dry_rt.begin_block();
    dry_rt.process_block(&mut dry_bad, &EMPTY_DEVICE_RESOURCES);
    dry_rt.commit_block();
    assert_eq!(dry_bad[1], [0.0, 0.25]);

    let mut bypassed_rt = dry_factory.create_runtime().unwrap();
    let mut bypassed_buf = [[f32::INFINITY, f32::NEG_INFINITY]];
    bypassed_rt.begin_block();
    bypassed_rt.process_bypassed_block_with_clock(&mut bypassed_buf, None, &EMPTY_DEVICE_RESOURCES);
    bypassed_rt.commit_block();
    assert!(bypassed_buf[0][0].is_infinite() && bypassed_buf[0][1].is_infinite());
}

#[test]
fn removing_automation_with_unchanged_base_retargets_to_canonical_settings() {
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

    let base = patch(
        &CHORUS_DEFINITION.default_state().unwrap(),
        parameter::DRY_WET,
        0.5,
    );
    let auto_factory =
        ChorusDefinition::prepare_owned(&base, 48_000, &[parameter::DRY_WET]).unwrap();
    let mut old_rt = auto_factory.create_runtime().unwrap();
    let mut buf = [[0.25_f32, -0.25]; 512];
    let auto = ConstAuto {
        id: parameter::DRY_WET,
        value: 1.0,
    };
    old_rt.begin_block();
    old_rt
        .process_block_with_automation(&mut buf, None, &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    old_rt.commit_block();

    // Delete automation while keeping canonical base settings identical.
    let plain_factory = ChorusDefinition::prepare_owned(&base, 48_000, &[]).unwrap();
    let mut new_rt = plain_factory.create_runtime().unwrap();
    assert!(new_rt.can_inherit_from(&*old_rt));
    new_rt.inherit_from(&*old_rt);

    let chorus = new_rt
        .as_any()
        .downcast_ref::<super::ChorusRuntime>()
        .unwrap();
    assert!(
        (chorus.primary.targets.dry_wet - 0.5).abs() < 1e-6,
        "removing automation with unchanged base must retarget dry_wet to 0.5, got {}",
        chorus.primary.targets.dry_wet
    );
}
