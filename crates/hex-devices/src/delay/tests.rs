use super::state::DESCRIPTORS;
use super::*;
use hex_lattice::{DevicePreparationContext, EMPTY_DEVICE_RESOURCES, TuningTable};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata, ParameterValue};
fn factory(rate: u32, values: [f32; 3]) -> Arc<dyn PreparedOwnedProcessorRuntime> {
    let state = super::state::encode(Settings::from_legacy(values)).unwrap();
    let Some(PreparedProcessorFactory::Owned(factory)) = DEFINITION
        .prepare_runtime_factory(
            &state,
            &DevicePreparationContext {
                sample_rate: rate,
                tuning: &TuningTable::default(),
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
    else {
        panic!("owned delay")
    };
    factory
}
fn render(
    runtime: &mut dyn OwnedProcessorRuntime,
    input: &[StereoFrame],
    partitions: &[usize],
) -> Vec<StereoFrame> {
    let mut output = input.to_vec();
    let mut offset = 0;
    for count in partitions.iter().cycle() {
        if offset == output.len() {
            break;
        }
        let end = (offset + count).min(output.len());
        runtime.begin_block();
        runtime.process_block(&mut output[offset..end], &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
        offset = end;
    }
    output
}
#[test]
fn exact_impulse_repeats_stereo_and_partition_oracles_at_supported_rates() {
    for rate in [8000, 44100, 48000, 96000, 192000] {
        let frames = rate as usize / 10;
        let factory = factory(rate, [100.0, 0.5, 1.0]);
        assert_eq!(factory.output_tail(), OutputTail::Unbounded);
        assert_eq!(factory.algorithmic_latency_frames(), Some(0));
        let mut input = vec![[0.0; 2]; frames * 5 + 1];
        input[0] = [1.0, -0.25];
        let mut a = factory.create_runtime().unwrap();
        let mut b = factory.create_runtime().unwrap();
        let output = render(a.as_mut(), &input, &[input.len()]);
        assert_eq!(output, render(b.as_mut(), &input, &[1, 63, 257, 19]));
        for (index, frame) in output.iter().enumerate() {
            let expected = if index > 0 && index % frames == 0 {
                let gain = 0.5_f32.powi((index / frames - 1) as i32);
                [gain, -0.25 * gain]
            } else {
                [0.0; 2]
            };
            assert_eq!(*frame, expected, "rate={rate} index={index}");
        }
        assert!(!a.committed_is_quiescent(), "dormant samples still matter");
        let silence = vec![[0.0; 2]; rate as usize * 22];
        render(a.as_mut(), &silence, &[257]);
        assert!(a.committed_is_quiescent());
    }
}
#[test]
fn fractional_tap_has_two_known_weights_and_no_channel_crosstalk() {
    let mut runtime = factory(8000, [100.0625, 0.0, 1.0])
        .create_runtime()
        .unwrap();
    let mut input = vec![[0.0; 2]; 900];
    input[0] = [1.0, 0.0];
    let output = render(runtime.as_mut(), &input, &[17]);
    assert_eq!(output[800], [0.5, 0.0]);
    assert_eq!(output[801], [0.5, 0.0]);
    assert_eq!(output.iter().map(|f| f[0]).sum::<f32>(), 1.0);
}
#[test]
fn transactions_restore_wrapped_histories_and_reopened_speculation() {
    let factory = factory(8000, [3.25, 0.85, 0.6]);
    let mut runtime = factory.create_runtime().unwrap();
    let mut reference = factory.create_runtime().unwrap();
    let input: Vec<_> = (0..20000)
        .map(|i| if i % 997 == 0 { [0.5, -0.75] } else { [0.0; 2] })
        .collect();
    assert_eq!(
        render(runtime.as_mut(), &input[..100], &[17]),
        render(reference.as_mut(), &input[..100], &[31])
    );
    runtime.begin_block();
    let mut speculative = input.clone();
    runtime.process_block(&mut speculative[..777], &EMPTY_DEVICE_RESOURCES);
    runtime.process_block(&mut speculative[777..], &EMPTY_DEVICE_RESOURCES);
    runtime.begin_block(); // abandoning a multiwrap transaction rolls back too
    runtime.process_block(&mut [[1.0; 2]; 63], &EMPTY_DEVICE_RESOURCES);
    runtime.rollback_block();
    assert_eq!(
        render(runtime.as_mut(), &input, &[20000]),
        render(reference.as_mut(), &input, &[1, 23, 255])
    );
}
#[test]
fn retarget_glide_is_partition_independent_preserves_history_and_rollback() {
    let mut old = factory(8000, [100.0, 0.7, 1.0]).create_runtime().unwrap();
    let mut impulse = [[0.0; 2]; 400];
    impulse[0] = [1.0, 0.5];
    render(old.as_mut(), &impulse, &[17]);
    let new = factory(8000, [110.0, 0.3, 0.5]);
    let mut a = new.create_runtime().unwrap();
    let mut b = new.create_runtime().unwrap();
    assert!(a.can_retarget_parameters_from(old.as_ref()));
    a.inherit_from(old.as_ref());
    b.inherit_from(old.as_ref());
    let input = [[0.0; 2]; 1000];
    a.begin_block();
    let mut discarded = input;
    a.process_block(&mut discarded, &EMPTY_DEVICE_RESOURCES);
    a.rollback_block();
    let output = render(a.as_mut(), &input, &[1000]);
    assert_eq!(output, render(b.as_mut(), &input, &[1, 19, 63]));
    assert!(
        output.iter().any(|f| f[0] != 0.0),
        "old impulse is retained"
    );
    let wrong_rate = factory(48000, [110.0, 0.3, 0.5]).create_runtime().unwrap();
    assert!(!wrong_rate.can_inherit_from(a.as_ref()));
}
#[test]
fn bypass_is_exact_dry_but_warm_reset_clears_and_dry_endpoint_is_exact() {
    let mut runtime = factory(8000, [10.0, 0.0, 1.0]).create_runtime().unwrap();
    runtime.begin_block();
    let mut dry = [[0.0; 2]; 80];
    dry[0] = [1.0, 0.25];
    let original = dry;
    runtime.process_bypassed_block_with_clock(&mut dry, None, &EMPTY_DEVICE_RESOURCES);
    runtime.commit_block();
    assert_eq!(dry, original);
    assert_eq!(render(runtime.as_mut(), &[[0.0; 2]], &[1]), [[1.0, 0.25]]);
    runtime.reset();
    assert!(runtime.committed_is_quiescent());
    assert!(runtime.speculative_is_quiescent());
    assert!(
        render(runtime.as_mut(), &[[0.0; 2]; 500], &[63])
            .iter()
            .all(|f| *f == [0.0; 2])
    );
    let mut dry_only = factory(8000, [10.0, 0.85, 0.0]).create_runtime().unwrap();
    assert_eq!(render(dry_only.as_mut(), &original, &[17]), original);
}

#[test]
fn block_bypass_matches_single_frame_history() {
    for size in [1, 64, 256, 513] {
        let factory = factory(8000, [10.0, 0.6, 0.7]);
        let mut block = factory.create_runtime().unwrap();
        let mut reference = factory.create_runtime().unwrap();
        let input: Vec<_> = (0..size)
            .map(|i| [i as f32 / 512.0, -(i as f32) / 1024.0])
            .collect();
        let mut dry = input.clone();
        block.begin_block();
        reference.begin_block();
        block.process_bypassed_block_with_clock(&mut dry, None, &EMPTY_DEVICE_RESOURCES);
        for frame in &input {
            let mut discarded = [*frame];
            reference.process_block(&mut discarded, &EMPTY_DEVICE_RESOURCES);
        }
        block.commit_block();
        reference.commit_block();
        assert_eq!(dry, input);
        let tail = [[0.0; 2]; 512];
        assert_eq!(
            render(block.as_mut(), &tail, &[64]),
            render(reference.as_mut(), &tail, &[64])
        );
    }
}
#[test]
fn codec_versions_link_laws_validation_and_fully_charged_storage() {
    use hex_lattice_contract::ParameterKind;
    let state = DEFINITION.default_state().unwrap();
    assert_eq!(state, DEFINITION.migrate_state(&state).unwrap());
    for (index, descriptor) in DESCRIPTORS.iter().enumerate() {
        let bads = match descriptor.kind {
            ParameterKind::Float { min, max, .. } => {
                vec![min - 1.0, max + 1.0, f32::NAN, f32::INFINITY]
            }
            ParameterKind::Bool => vec![-1.0, 2.0, f32::NAN, f32::INFINITY],
            ParameterKind::Choice { labels } => vec![-1.0, labels.len() as f32, 0.5, f32::NAN],
        };
        for bad in bads {
            let mut bytes = state.payload().to_vec();
            bytes[index * 4..index * 4 + 4].copy_from_slice(&bad.to_le_bytes());
            assert!(
                decode(&NativeDeviceState::new(TYPE_ID, STATE_VERSION, bytes).unwrap()).is_err()
            );
        }
    }
    let old = NativeDeviceState::new(
        TYPE_ID,
        1,
        [250.0_f32, 0.75, 0.4]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    )
    .unwrap();
    let migrated = DEFINITION.migrate_state(&old).unwrap();
    let settings = decode(&migrated).unwrap();
    assert_eq!(settings.value(TIME), 250.0);
    assert_eq!(settings.value(RIGHT_TIME), 250.0);
    assert!(!settings.flag(LEFT_SYNC));
    assert!(!settings.flag(FILTER));
    assert_eq!(settings.value(FEEDBACK), 0.75);
    let linked = DEFINITION
        .patch_parameter(&state, RIGHT_DIVISION, ParameterValue::Choice(7))
        .unwrap();
    assert_eq!(
        DEFINITION.read_parameter(&linked, LEFT_DIVISION).unwrap(),
        ParameterValue::Choice(7)
    );
    let offset = DEFINITION
        .patch_parameter(&linked, RIGHT_OFFSET, ParameterValue::Float(12.5))
        .unwrap();
    assert_eq!(
        DEFINITION.read_parameter(&offset, LEFT_OFFSET).unwrap(),
        ParameterValue::Float(0.0)
    );
    for value in [
        NativeDeviceState::new(TYPE_ID, 3, vec![0; 12]).unwrap(),
        NativeDeviceState::new(TYPE_ID, STATE_VERSION, vec![0; 11]).unwrap(),
        NativeDeviceState::new(
            DeviceTypeId::from_static("hex.wrong"),
            STATE_VERSION,
            vec![0; 12],
        )
        .unwrap(),
    ] {
        assert!(decode(&value).is_err());
    }
    for rate in [0, 7999, 192001, u32::MAX] {
        assert!(
            DEFINITION
                .prepare_runtime_factory(
                    &state,
                    &DevicePreparationContext {
                        sample_rate: rate,
                        tuning: &TuningTable::default(),
                        resources: &EMPTY_DEVICE_RESOURCES
                    }
                )
                .is_err()
        );
    }
    let f = factory(192000, [1000.0, 0.85, 1.0]);
    let mut runtime = f.create_runtime().unwrap();
    assert_eq!(
        runtime.fixed_storage_pair_bytes(),
        Some(f.declared_pair_bytes())
    );
    assert!(f.declared_pair_bytes() < hex_lattice::MAX_OWNED_PROCESSOR_PAIR_BYTES);
    let output = render(
        runtime.as_mut(),
        &[[f32::NAN, f32::INFINITY], [f32::MAX, -f32::MAX]],
        &[1],
    );
    assert!(output.iter().flatten().all(|v| v.is_finite()));
}

#[test]
fn live_delay_history_covers_maximum_modulated_time_and_rollback() {
    let mut settings = Settings::from_legacy([5000.0, 0.0, 1.0]);
    settings.set(LFO_WAVE, 4.0); // positive square for the first 50 seconds
    settings.set(LFO_RATE, 0.01);
    settings.set(LFO_DELAY, 1.0);
    let state = super::state::encode(settings).unwrap();
    let mut factory = DelayDefinition::prepare_owned(&state, 8000, &[TIME, LFO_DELAY]).unwrap();
    let full = factory.declared_pair_bytes();
    factory.set_minimum_tempo_micro_bpm(40_000_000);
    assert_eq!(factory.declared_pair_bytes(), full);
    factory.set_minimum_tempo_micro_bpm(64_000_000);
    let mut runtime = factory.create_runtime().unwrap();
    assert_eq!(
        runtime.fixed_storage_pair_bytes(),
        Some(factory.declared_pair_bytes())
    );
    let mut input = vec![[0.0; 2]; 80_008];
    input[0] = [1.0, -0.5];
    let mut speculative = input.clone();
    runtime.begin_block();
    runtime.process_block(&mut speculative, &EMPTY_DEVICE_RESOURCES);
    runtime.rollback_block();
    let output = render(runtime.as_mut(), &input, &[257]);
    assert!(output[..80_000].iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(output[80_000], input[0]);
}

#[test]
fn tiered_delay_rings_bound_short_memory_and_preserve_cross_tier_handoff() {
    // Default free 250 ms delay at 48 kHz uses the 1 s tier (~768 KB) rather than 12.3 MB.
    let short_f = factory(48_000, [250.0, 0.5, 0.5]);
    assert!(
        short_f.declared_pair_bytes() < 2 * 1024 * 1024,
        "short delay should stay well under 2 MB, got {}",
        short_f.declared_pair_bytes()
    );
    // 192 kHz 250 ms free delay stays well under 4 MB instead of 49.2 MB.
    let short_192 = factory(192_000, [250.0, 0.5, 0.5]);
    assert!(
        short_192.declared_pair_bytes() < 4 * 1024 * 1024,
        "192 kHz short delay should stay under 4 MB, got {}",
        short_192.declared_pair_bytes()
    );
    // Long 4 s free delay steps up to the 4 s tier, and cross-tier handoff preserves history.
    let long_f = factory(8_000, [3000.0, 0.5, 1.0]);
    let small_f = factory(8_000, [10.0, 0.0, 1.0]);
    assert!(small_f.declared_pair_bytes() < long_f.declared_pair_bytes());

    let mut donor = small_f.create_runtime().unwrap();
    let mut impulse = [[0.0; 2]; 80];
    impulse[0] = [0.75, -0.5];
    donor.begin_block();
    donor.process_block(&mut impulse, &EMPTY_DEVICE_RESOURCES);
    donor.commit_block();

    let mut receiver = long_f.create_runtime().unwrap();
    assert!(receiver.can_inherit_from(donor.as_ref()));
    receiver.transfer_history_from(donor.as_mut());
    assert!(!receiver.committed_is_quiescent());
}

#[test]
fn settled_block_fast_paths_match_per_frame_oracle_bit_for_bit() {
    let rate = 8_000;
    let patch = |base: &NativeDeviceState,
                 pairs: &[(hex_lattice_contract::ParameterId, ParameterValue)]| {
        pairs.iter().fold(base.clone(), |acc, &(id, val)| {
            DEFINITION.patch_parameter(&acc, id, val).unwrap()
        })
    };
    let default = DEFINITION.default_state().unwrap();
    let cases: [(&str, NativeDeviceState, bool); 9] = [
        ("default_sync_integer", default.clone(), false),
        (
            "default_sync_integer_ping_pong",
            patch(&default, &[(PING_PONG, ParameterValue::Bool(true))]),
            false,
        ),
        ("default_sync_integer_bypassed", default.clone(), true),
        (
            "linked_fractional_hq",
            patch(
                &default,
                &[
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(12.345)),
                    (HIGH_QUALITY, ParameterValue::Bool(true)),
                ],
            ),
            false,
        ),
        (
            "linked_fractional_linear",
            patch(
                &default,
                &[
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(12.345)),
                    (HIGH_QUALITY, ParameterValue::Bool(false)),
                ],
            ),
            false,
        ),
        (
            "unlinked_mixed_ping_pong",
            patch(
                &default,
                &[
                    (LINK, ParameterValue::Bool(false)),
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (RIGHT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(10.0)),
                    (RIGHT_TIME, ParameterValue::Float(17.4)),
                    (PING_PONG, ParameterValue::Bool(true)),
                ],
            ),
            false,
        ),
        (
            "modulated_sine_default_morph",
            patch(
                &default,
                &[
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(250.0)),
                    (FEEDBACK, ParameterValue::Float(0.8)),
                    (LFO_DELAY, ParameterValue::Float(0.2)),
                    (LFO_FILTER, ParameterValue::Float(0.2)),
                ],
            ),
            false,
        ),
        (
            "modulated_skewed_morph_ping_pong",
            patch(
                &default,
                &[
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(200.0)),
                    (LFO_DELAY, ParameterValue::Float(0.15)),
                    (LFO_FILTER, ParameterValue::Float(0.25)),
                    (LFO_MORPH, ParameterValue::Float(0.25)),
                    (PING_PONG, ParameterValue::Bool(true)),
                ],
            ),
            false,
        ),
        (
            "modulated_unlinked_saw",
            patch(
                &default,
                &[
                    (LINK, ParameterValue::Bool(false)),
                    (LEFT_SYNC, ParameterValue::Bool(false)),
                    (RIGHT_SYNC, ParameterValue::Bool(false)),
                    (TIME, ParameterValue::Float(180.0)),
                    (RIGHT_TIME, ParameterValue::Float(230.0)),
                    (LFO_DELAY, ParameterValue::Float(0.1)),
                    (LFO_FILTER, ParameterValue::Float(0.15)),
                    (LFO_WAVE, ParameterValue::Choice(2)),
                    (LFO_MORPH, ParameterValue::Float(0.75)),
                ],
            ),
            false,
        ),
    ];

    // Exceed 1 s ring (8,004 frames at 8 kHz) so settled full-ring paths execute
    // across wrap boundaries, non-finite inputs, and tail silence.
    let total = 8_600;
    let mut input = Vec::with_capacity(total);
    for i in 0..total {
        let f = if i < 8_300 {
            let t = i as f32 * 0.031;
            [t.sin() * 0.4, (t * 1.37).cos() * 0.35]
        } else {
            [0.0, 0.0]
        };
        input.push(f);
    }
    input[8_100] = [f32::NAN, f32::INFINITY];
    input[8_101] = [-0.0, 0.0];
    input[8_102] = [1.0e-13, -1.0e-13];
    // Exercise the `SHIFTED_SAFE_MIX` clamping fallback (`|x| >= 2^125`) alongside normal spans.
    input[8_150] = [1.0e38, -1.0e38];

    let chunks = [0, 1, 2, 63, 64, 65, 130, 257, 13, 128, 300];
    for (name, state, bypassed) in cases {
        let prepared = DelayDefinition::prepare_owned(&state, rate, &[]).unwrap();
        let mut fast = prepared.create_runtime().unwrap();
        let mut oracle_box = prepared.create_runtime().unwrap();
        let oracle = oracle_box
            .as_any_mut()
            .unwrap()
            .downcast_mut::<runtime::Runtime>()
            .unwrap();

        let mut fast_out = input.clone();
        let mut oracle_out = input.clone();
        let mut pos = 0;
        let mut ci = 0;
        while pos < total {
            let n = chunks[ci % chunks.len()].min(total - pos);
            ci += 1;

            fast.begin_block();
            if bypassed {
                fast.process_bypassed_block_with_clock(
                    &mut fast_out[pos..pos + n],
                    None,
                    &EMPTY_DEVICE_RESOURCES,
                );
            } else {
                fast.process_block(&mut fast_out[pos..pos + n], &EMPTY_DEVICE_RESOURCES);
            }
            fast.commit_block();

            oracle.begin_block();
            oracle.process_block_per_frame_oracle(&mut oracle_out[pos..pos + n], bypassed);
            oracle.commit_block();

            pos += n;
        }
        for i in 0..total {
            assert_eq!(
                [fast_out[i][0].to_bits(), fast_out[i][1].to_bits()],
                [oracle_out[i][0].to_bits(), oracle_out[i][1].to_bits()],
                "case {name} diverged at frame {i}"
            );
        }
        assert_eq!(
            fast.committed_is_quiescent(),
            oracle.committed_is_quiescent(),
            "case {name} quiescence mismatch"
        );
    }
}

#[test]
fn undo_log_rollback_restores_wrapped_and_saturated_settled_spans() {
    let rate = 8_000;
    let default = DEFINITION.default_state().unwrap();
    let state = [
        (LEFT_SYNC, ParameterValue::Bool(false)),
        (TIME, ParameterValue::Float(250.0)),
        (FEEDBACK, ParameterValue::Float(0.65)),
    ]
    .into_iter()
    .fold(default, |acc, (id, val)| {
        DEFINITION.patch_parameter(&acc, id, val).unwrap()
    });
    let prepared = DelayDefinition::prepare_owned(&state, rate, &[]).unwrap();
    let mut tested = prepared.create_runtime().unwrap();
    let mut reference = prepared.create_runtime().unwrap();

    // Warm both runtimes past one full 1 s ring (8,004 frames) so the settled
    // integer-linked fast path is active and cursor sits near the wrap edge.
    let mut warm: Vec<StereoFrame> = (0..7_900)
        .map(|i| {
            let t = i as f32 * 0.043;
            [t.sin() * 0.35, (t * 1.19).cos() * 0.3]
        })
        .collect();
    let mut warm_ref = warm.clone();
    for (chunk, chunk_ref) in warm.chunks_mut(256).zip(warm_ref.chunks_mut(256)) {
        tested.begin_block();
        tested.process_block(chunk, &EMPTY_DEVICE_RESOURCES);
        tested.commit_block();

        reference.begin_block();
        reference.process_block(chunk_ref, &EMPTY_DEVICE_RESOURCES);
        reference.commit_block();
    }

    // 1. Speculative span crossing the ring wrap boundary, then rolled back.
    let mut wrap_spec = vec![[0.9, -0.8]; 300];
    tested.begin_block();
    tested.process_block(&mut wrap_spec[..173], &EMPTY_DEVICE_RESOURCES);
    tested.process_block(&mut wrap_spec[173..], &EMPTY_DEVICE_RESOURCES);
    tested.rollback_block();

    // 2. Multi-chunk uncommitted span saturating `dirty_len == ring_len`, then rolled back.
    let mut sat_spec = vec![[-0.7, 0.6]; 9_000];
    tested.begin_block();
    for chunk in sat_spec.chunks_mut(256) {
        tested.process_block(chunk, &EMPTY_DEVICE_RESOURCES);
    }
    tested.rollback_block();

    // Subsequent committed blocks must match the untouched reference bit-for-bit.
    let mut tail_tested: Vec<StereoFrame> = (0..1_024)
        .map(|i| {
            let t = i as f32 * 0.071;
            [(t * 0.8).cos() * 0.25, t.sin() * 0.25]
        })
        .collect();
    let mut tail_ref = tail_tested.clone();
    for (chunk, chunk_ref) in tail_tested.chunks_mut(256).zip(tail_ref.chunks_mut(256)) {
        tested.begin_block();
        tested.process_block(chunk, &EMPTY_DEVICE_RESOURCES);
        tested.commit_block();

        reference.begin_block();
        reference.process_block(chunk_ref, &EMPTY_DEVICE_RESOURCES);
        reference.commit_block();
    }
    for i in 0..tail_tested.len() {
        assert_eq!(
            [tail_tested[i][0].to_bits(), tail_tested[i][1].to_bits()],
            [tail_ref[i][0].to_bits(), tail_ref[i][1].to_bits()],
            "rollback diverged at frame {i}"
        );
    }
}

mod expanded;
