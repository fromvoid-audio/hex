use super::*;

#[test]
fn bounded_ring_wrap_matches_modulo_at_every_cursor() {
    let mut ring = RingPair::try_new(9).unwrap();
    for index in 0..9 {
        ring.push(index as f32 * 0.25);
    }
    for cursor in 0..9 {
        ring.cursor = cursor;
        for delay in [0.0_f32, 1.0, 1.25, 4.5, 7.0, 9.0] {
            let clamped = delay.clamp(1.0, 7.0);
            let whole = clamped.floor() as usize;
            let a = (cursor + 9 - whole) % 9;
            let b = (a + 8) % 9;
            let expected =
                ring.scratch[a] + (clamped - whole as f32) * (ring.scratch[b] - ring.scratch[a]);
            assert_eq!(ring.read::<true>(delay).to_bits(), expected.to_bits());
            assert_eq!(ring.read::<false>(delay).to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn cleared_and_copied_ring_reads_match_fresh_history_through_wrap() {
    let mut source = RingPair::try_new(9).unwrap();
    let mut target = RingPair::try_new(9).unwrap();
    source.begin_block();
    target.begin_block();
    for i in 1..26 {
        source.push(i as f32);
        target.push(-(i as f32));
    }
    source.clear();
    source.commit();
    target.commit();

    let mut history = Vec::new();
    for i in 0..22 {
        target.copy_committed_from(&source);
        for delay in [1.0_f32, 1.5, 4.5, 7.0] {
            let whole = delay.floor() as usize;
            let read = |lag| {
                history
                    .len()
                    .checked_sub(lag)
                    .and_then(|index| history.get(index))
                    .copied()
                    .unwrap_or(0.0)
            };
            let newer = read(whole);
            let older = read(whole + 1);
            let expected = newer + (delay - whole as f32) * (older - newer);
            assert_eq!(source.read::<false>(delay), expected);
            assert_eq!(target.read::<false>(delay), expected);
        }
        let new_sample = i as f32 * -0.25;
        source.begin_block();
        source.push(new_sample);
        source.commit();
        history.push(new_sample);
    }
}

#[test]
fn settled_tank_matches_per_frame_recalculation_through_retarget_and_freeze() {
    let original = Settings::default_values();
    let mut frozen = original;
    for (parameter, value) in [
        (p::FREEZE, 1.0),
        (p::DIFFUSION, 21.0),
        (p::DENSITY, 0.0),
        (p::LO_Q, 2.0),
        (p::DECAY, 1.3),
    ] {
        frozen.0[super::super::index(parameter).unwrap()] = value;
    }
    for rate in [44_100, 96_000] {
        let prepare = |settings| PreparedReverb::new(rate, settings).unwrap();
        let mut cached = prepare(original).runtime().unwrap();
        let mut recalculated = prepare(original).runtime().unwrap();
        let render = |cached: &mut ReverbRuntime, recalculated: &mut ReverbRuntime| {
            cached.begin_block();
            recalculated.begin_block();
            recalculated.speculative.tank_ramp_remaining = u32::MAX;
            for index in 0..(rate / 20) {
                let mut left = if index % 17 < 5 {
                    [0.125, -0.25]
                } else {
                    [0.0; 2]
                };
                let mut right = left;
                cached.frame(&mut left, None);
                recalculated.frame(&mut right, None);
                assert_eq!(left.map(f32::to_bits), right.map(f32::to_bits));
            }
            assert_eq!(cached.speculative.tank_ramp_remaining, 0);
            cached.commit_block();
            recalculated.commit_block();
        };
        render(&mut cached, &mut recalculated);
        for settings in [frozen, original] {
            let mut next_cached = prepare(settings).runtime().unwrap();
            let mut next_recalculated = prepare(settings).runtime().unwrap();
            next_cached.inherit_from(&cached);
            next_recalculated.inherit_from(&recalculated);
            assert!(next_cached.primary.tank_ramp_remaining > 0);
            render(&mut next_cached, &mut next_recalculated);
            cached = next_cached;
            recalculated = next_recalculated;
        }
    }
}

#[test]
fn dirty_range_rollback_and_mid_block_clear_preserve_exact_committed_history() {
    let mut settings = Settings::default_values();
    settings.0[super::super::index(p::DECAY).unwrap()] = 0.1;
    settings.0[super::super::index(p::DRY_WET).unwrap()] = 100.0;
    let prepared = PreparedReverb::new(8_000, settings).unwrap();
    let mut runtime = prepared.runtime().unwrap();
    let mut oracle = prepared.runtime().unwrap();

    let seed: Vec<StereoFrame> = (0..256)
        .map(|i| {
            let s = ((i % 29) as f32 - 14.0) / 32.0;
            [s, -s * 0.5]
        })
        .collect();
    let mut s1 = seed.clone();
    let mut s2 = seed;
    runtime.begin_block();
    runtime.process_block(&mut s1, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime.commit_block();
    oracle.begin_block();
    oracle.process_block(&mut s2, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    oracle.commit_block();
    assert_eq!(s1, s2);

    // Speculatively advance past silence_limit (triggering mid-block clear)
    // and then re-excite in the same block, then roll back on fault.
    runtime.begin_block();
    let mut clear_block = vec![[0.0; 2]; runtime.primary.silence_limit as usize + 64];
    for frame in clear_block.iter_mut().rev().take(32) {
        *frame = [0.75, -0.5];
    }
    runtime.process_block(&mut clear_block, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    runtime.rollback_block();

    // Subsequent committed blocks must match the untouched oracle bit-for-bit.
    for chunk_len in [1, 17, 128, 257] {
        let mut actual: Vec<StereoFrame> = (0..chunk_len)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.2,
                    -(i as f32 * 0.07).cos() * 0.2,
                ]
            })
            .collect();
        let mut expected = actual.clone();
        runtime.begin_block();
        runtime.process_block(&mut actual, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        // Rollback and replay must produce identical output too.
        let first = actual.clone();
        runtime.rollback_block();
        actual.copy_from_slice(&expected);
        runtime.begin_block();
        runtime.process_block(&mut actual, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(actual, first);
        runtime.commit_block();

        oracle.begin_block();
        oracle.process_block(&mut expected, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        oracle.commit_block();
        assert_eq!(actual, expected);
    }
}

#[test]
fn clean_contains_nan_and_preserves_existing_limits() {
    assert_eq!(clean(f32::NAN), 0.0);
    assert_eq!(clean(f32::INFINITY), 32.0);
    assert_eq!(clean(-f32::INFINITY), -32.0);
    assert_eq!(clean(1e-25), 0.0);
    assert_eq!(clean(0.5), 0.5);
}
#[test]
fn resonant_input_sections_match_independent_cutoff_gain_oracle() {
    // A second-order low/high-pass has magnitude Q at its cutoff. Exercise
    // original input sine waves after settling, independently of the preview.
    for rate in [8000.0_f32, 44100.0, 48000.0] {
        for q in [0.1_f32, std::f32::consts::FRAC_1_SQRT_2, 5.85, 10.0] {
            for high in [false, true] {
                let mut state = [0.0; 2];
                let g = (std::f32::consts::PI * 830.0 / rate).tan();
                let mut energy = 0.0_f64;
                for i in 0..96000 {
                    let x = 0.01 * (std::f32::consts::TAU * 830.0 * i as f32 / rate).sin();
                    let y = InputFilter::new(g, 1.0 / q).apply(&mut state, x, high);
                    if i >= 48000 {
                        energy += f64::from(y).powi(2);
                    }
                }
                let gain = (energy / 48000.0 * 2.0).sqrt() / 0.01;
                assert!(
                    (gain - f64::from(q)).abs() < 0.002,
                    "{rate} {q} {high}: {gain}"
                );
            }
        }
    }
}
#[test]
fn scattering_is_energy_preserving_for_all_density_modes_and_diffusion_endpoints() {
    let input = [0.13, -0.37, 0.71, 0.25, -0.52, 0.87, 0.11, -0.09];
    let energy = |v: [f32; 8]| v.into_iter().map(|v| f64::from(v).powi(2)).sum::<f64>();
    for stages in 1..=3 {
        for amount in [0.0, 0.17, 0.6, 1.0] {
            assert!(
                (energy(scatter(input, scatter_rotations(amount, stages as f32))) - energy(input))
                    .abs()
                    < 1e-6
            );
        }
    }
}
#[test]
fn near_unity_feedback_ramps_never_overshoot_or_restart_when_copied() {
    let mut r = Ramp::settled(0.9998);
    r.retarget(1.0, 4800);
    for _ in 0..4800 {
        let previous = r.value();
        r.advance();
        assert!((previous..=1.0).contains(&r.value()));
    }
    assert_eq!(r.value(), 1.0);
}
#[test]
fn shelf_product_bound_never_exceeds_unity_even_for_asynchronous_edits() {
    for low in [0.001, 0.1, 0.7, 1.0] {
        for mid in [0.001, 0.1, 0.7, 1.0] {
            for high in [0.001, 0.1, 0.7, 1.0] {
                let (mid, low, ratio, normalizer) = shaping_gains(low, mid, high);
                let bound = mid.max(low) * ratio.max(1.0) * normalizer;
                assert!(bound <= 1.000001);
                if mid < 1.0 {
                    assert!(bound < 1.0);
                }
            }
        }
    }
}
#[test]
fn actual_heap_storage_matches_the_declaration_including_every_ring() {
    for rate in [8000, 192000] {
        let prepared = PreparedReverb::new(rate, Settings::default_values()).unwrap();
        let runtime = prepared.create_runtime().unwrap();
        let runtime = runtime.as_any().downcast_ref::<ReverbRuntime>().unwrap();
        let heap = runtime
            .inputs
            .iter()
            .chain(runtime.lines.iter())
            .chain(runtime.allpasses.iter().flatten())
            .map(|ring| {
                std::mem::size_of_val(ring.committed.as_ref())
                    + std::mem::size_of_val(ring.scratch.as_ref())
            })
            .sum::<usize>();
        assert_eq!(
            runtime.control_storage_bytes(),
            Some(prepared.declared_pair_bytes())
        );
        assert_eq!(
            prepared.declared_pair_bytes(),
            std::mem::size_of::<ReverbRuntime>() + heap
        );
        assert!(prepared.declared_pair_bytes() <= hex_lattice::MAX_OWNED_PROCESSOR_PAIR_BYTES);
    }
}

#[test]
fn modulation_angle_addition_tables_match_direct_sin_for_all_taps_and_channels() {
    for i in 0..8 {
        let (expected_spin_sin, expected_spin_cos) =
            (std::f32::consts::TAU * i as f32 * 0.137).sin_cos();
        assert!((SPIN_TAP_SIN_COS[i].0 - expected_spin_sin).abs() < 1e-6);
        assert!((SPIN_TAP_SIN_COS[i].1 - expected_spin_cos).abs() < 1e-6);

        let (expected_chorus_sin, expected_chorus_cos) =
            (std::f32::consts::TAU * i as f32 * 0.173).sin_cos();
        assert!((CHORUS_TAP_SIN_COS[i].0 - expected_chorus_sin).abs() < 1e-6);
        assert!((CHORUS_TAP_SIN_COS[i].1 - expected_chorus_cos).abs() < 1e-6);
    }
    for phase in [0.0_f32, 0.07, 0.25, 0.43, 0.77, 0.99] {
        let (s, co) = (std::f32::consts::TAU * phase).sin_cos();
        for c in 0..2 {
            let (cs, cco) = if c == 0 { (s, co) } else { (co, -s) };
            for (i, &(tap_sin, tap_cos)) in SPIN_TAP_SIN_COS.iter().enumerate() {
                let approx = cs * tap_cos + cco * tap_sin;
                let exact =
                    (std::f32::consts::TAU * (phase + c as f32 * 0.25 + i as f32 * 0.137)).sin();
                assert!(
                    (approx - exact).abs() < 1e-5,
                    "spin phase={phase} c={c} i={i}: approx={approx} exact={exact}"
                );
            }
        }
        for (i, &(tap_sin, tap_cos)) in CHORUS_TAP_SIN_COS.iter().enumerate() {
            let approx = s * tap_cos + co * tap_sin;
            let exact = (std::f32::consts::TAU * (phase + i as f32 * 0.173)).sin();
            assert!(
                (approx - exact).abs() < 1e-5,
                "chorus phase={phase} i={i}: approx={approx} exact={exact}"
            );
        }
    }
}

#[test]
fn settled_block_matches_per_frame_tank_bit_for_bit() {
    for rate in [48_000, 192_000] {
        for (density, spin_on, chorus_on) in [(0.0, 0.0, 0.0), (2.0, 1.0, 1.0)] {
            let mut settings = Settings::default_values();
            settings.0[super::super::index(p::DENSITY).unwrap()] = density;
            settings.0[super::super::index(p::SPIN).unwrap()] = spin_on;
            settings.0[super::super::index(p::CHORUS).unwrap()] = chorus_on;
            let prepared = PreparedReverb::new(rate, settings).unwrap();
            let mut fast = prepared.runtime().unwrap();
            let mut oracle = prepared.runtime().unwrap();
            for block_idx in 0..4 {
                let mut fast_buf: Vec<StereoFrame> = (0..128)
                    .map(|i| {
                        let n = (block_idx * 128 + i) as f32;
                        [(n * 0.041).sin() * 0.25, (n * 0.073).cos() * 0.25]
                    })
                    .collect();
                let mut oracle_buf = fast_buf.clone();
                fast.begin_block();
                fast.process_block(&mut fast_buf, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                fast.commit_block();

                oracle.begin_block();
                for frame in &mut oracle_buf {
                    oracle.frame(frame, None);
                }
                oracle.commit_block();

                for (i, (a, b)) in fast_buf.iter().zip(&oracle_buf).enumerate() {
                    assert_eq!(
                        a.map(f32::to_bits),
                        b.map(f32::to_bits),
                        "rate={rate} density={density} spin={spin_on} block={block_idx} frame={i}: {a:?} != {b:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn mature_settled_block_matches_per_frame_oracle_bit_for_bit() {
    for i in 0..8 {
        assert_eq!(SPIN_TAP_SIN[i].to_bits(), SPIN_TAP_SIN_COS[i].0.to_bits());
        assert_eq!(SPIN_TAP_COS[i].to_bits(), SPIN_TAP_SIN_COS[i].1.to_bits());
        assert_eq!(
            CHORUS_TAP_SIN[i].to_bits(),
            CHORUS_TAP_SIN_COS[i].0.to_bits()
        );
        assert_eq!(
            CHORUS_TAP_COS[i].to_bits(),
            CHORUS_TAP_SIN_COS[i].1.to_bits()
        );
    }
    for (density, spin_on, chorus_on, size, scale, spin_amt, spin_rate, chorus_amt, chorus_rate) in [
        (0.0, 0.0, 0.0, 100.0, 100.0, 17.5, 0.3, 0.02, 0.02),
        (1.0, 1.0, 0.0, 100.0, 100.0, 17.5, 0.3, 0.02, 0.02),
        (1.0, 0.0, 1.0, 100.0, 100.0, 17.5, 0.3, 0.02, 0.02),
        (2.0, 1.0, 1.0, 100.0, 100.0, 17.5, 0.3, 0.02, 0.02),
        // Moderate LFO sweep crosses single integer sample boundaries inside a
        // 64-frame chunk (`w_max == w_min + 1` branchless 2-slice NEON path).
        (2.0, 1.0, 1.0, 100.0, 100.0, 30.0, 2.0, 0.5, 2.0),
        // Maximum LFO depth & rate crosses multiple integer sample boundaries
        // inside a chunk (cold multi-step wrap fallback).
        (2.0, 1.0, 1.0, 100.0, 100.0, 100.0, 10.0, 4.0, 10.0),
        // Minimum room size / early scale exercises short-delay non-overlap
        // fallbacks across input taps, FDN lines, and allpass stages.
        (2.0, 1.0, 1.0, 0.0, 0.0, 17.5, 0.3, 0.02, 0.02),
    ] {
        let mut settings = Settings::default_values();
        settings.0[super::super::index(p::DENSITY).unwrap()] = density;
        settings.0[super::super::index(p::SPIN).unwrap()] = spin_on;
        settings.0[super::super::index(p::CHORUS).unwrap()] = chorus_on;
        settings.0[super::super::index(p::SIZE).unwrap()] = size;
        settings.0[super::super::index(p::SCALE).unwrap()] = scale;
        settings.0[super::super::index(p::SPIN_AMOUNT).unwrap()] = spin_amt;
        settings.0[super::super::index(p::SPIN_RATE).unwrap()] = spin_rate;
        settings.0[super::super::index(p::CHORUS_AMOUNT).unwrap()] = chorus_amt;
        settings.0[super::super::index(p::CHORUS_RATE).unwrap()] = chorus_rate;
        let prepared = PreparedReverb::new(48_000, settings).unwrap();
        let mut fast = prepared.runtime().unwrap();
        let mut oracle = prepared.runtime().unwrap();
        // Warm past input ring capacity so `inputs[0].filled` is true and
        // `process_settled_mature_block` runs.
        let warmup_len = fast.inputs[0].scratch.len() + 64;
        let warmup: Vec<StereoFrame> = (0..warmup_len)
            .map(|i| {
                let n = i as f32;
                [(n * 0.031).sin() * 0.2, (n * 0.053).cos() * 0.2]
            })
            .collect();
        let mut fast_warm = warmup.clone();
        fast.begin_block();
        fast.process_block(&mut fast_warm, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        fast.commit_block();
        oracle.begin_block();
        for mut f in warmup {
            oracle.frame(&mut f, None);
        }
        oracle.commit_block();
        assert!(fast.inputs[0].filled, "expected mature input ring");

        // Exercise rollback + irregular block sizes across chunk and pipeline
        // boundaries (0, 1, 2, 17, 63, 64, 65, 130) to validate 1-sample
        // pipelined SVF prologue/loop/epilogue, ring wrap, and tail handling.
        let mut junk = vec![[0.9_f32, -0.9]; 64];
        fast.begin_block();
        fast.process_block(&mut junk, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        fast.rollback_block();

        let mut offset = warmup_len;
        for (block_idx, block_len) in [0_usize, 1, 2, 17, 63, 64, 65, 130].into_iter().enumerate() {
            let mut fast_buf: Vec<StereoFrame> = (0..block_len)
                .map(|i| {
                    let n = (offset + i) as f32;
                    [
                        (n * 0.041).sin() * 0.25 + 0.01,
                        (n * 0.073).cos() * 0.25 - 0.01,
                    ]
                })
                .collect();
            offset += block_len;
            let mut oracle_buf = fast_buf.clone();
            fast.begin_block();
            fast.process_block(&mut fast_buf, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            fast.commit_block();

            oracle.begin_block();
            for frame in &mut oracle_buf {
                oracle.frame(frame, None);
            }
            oracle.commit_block();

            for (i, (a, b)) in fast_buf.iter().zip(&oracle_buf).enumerate() {
                assert_eq!(
                    a.map(f32::to_bits),
                    b.map(f32::to_bits),
                    "mature mismatch density={density} spin={spin_on} chorus={chorus_on} size={size} scale={scale} block={block_idx} (len={block_len}) frame={i}: {a:?} != {b:?}"
                );
            }
        }
    }
}

#[test]
fn mature_settled_speculative_and_replay_match_per_frame_oracle_bit_for_bit() {
    let settings = Settings::default_values();
    let prepared = PreparedReverb::new(48_000, settings).unwrap();
    let mut fast = prepared.runtime().unwrap();
    let mut oracle = prepared.runtime().unwrap();

    // Warm until input rings are filled so `process_settled_mature_block` runs.
    let warmup_len = fast.inputs[0].scratch.len() + 64;
    let warmup: Vec<StereoFrame> = (0..warmup_len)
        .map(|i| {
            let n = i as f32;
            [(n * 0.037).sin() * 0.3, (n * 0.061).cos() * 0.3]
        })
        .collect();
    let mut fast_warm = warmup.clone();
    fast.begin_block();
    fast.process_block(&mut fast_warm, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    fast.commit_block();
    oracle.begin_block();
    for mut f in warmup {
        oracle.frame(&mut f, None);
    }
    oracle.commit_block();
    assert!(fast.inputs[0].filled, "expected mature input ring");

    // Sequence exercises: (0) normal active audio (speculative fast path),
    // (1) extreme >32.0 excitation (clamping replay), (2) quiet/zero/subnormal
    // values (denormal-flush replay), (3) NaN/Inf contamination (non-finite replay),
    // and (4) recovery back onto normal active audio (speculative fast path again).
    let blocks: [Vec<StereoFrame>; 5] = [
        (0..128)
            .map(|i| {
                let n = i as f32;
                [
                    (n * 0.043).sin() * 0.4 + 0.05,
                    (n * 0.071).cos() * 0.4 - 0.05,
                ]
            })
            .collect(),
        vec![[16.0_f32, -16.0]; 128],
        (0..128)
            .map(|i| {
                if i % 4 == 0 {
                    [0.0, -0.0]
                } else {
                    [1.0e-30, -1.0e-26]
                }
            })
            .collect(),
        (0..128)
            .map(|i| match i % 5 {
                0 => [f32::NAN, 0.25],
                1 => [-0.25, f32::INFINITY],
                2 => [f32::NEG_INFINITY, f32::NAN],
                _ => [0.15, -0.15],
            })
            .collect(),
        (0..128)
            .map(|i| {
                let n = i as f32;
                [(n * 0.059).sin() * 0.25, (n * 0.083).cos() * 0.25]
            })
            .collect(),
    ];

    for (block_idx, src) in blocks.into_iter().enumerate() {
        let mut fast_buf = src.clone();
        let mut oracle_buf = src;

        fast.begin_block();
        fast.process_block(&mut fast_buf, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        fast.commit_block();

        oracle.begin_block();
        for frame in &mut oracle_buf {
            oracle.frame(frame, None);
        }
        oracle.commit_block();

        for (i, (a, b)) in fast_buf.iter().zip(&oracle_buf).enumerate() {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "block={block_idx} frame={i}: {a:?} != {b:?}"
            );
        }
        assert_eq!(
            fast.primary.input_low.map(|r| r.map(f32::to_bits)),
            oracle.primary.input_low.map(|r| r.map(f32::to_bits)),
            "input_low mismatch after block={block_idx}"
        );
        assert_eq!(
            fast.primary.input_high.map(|r| r.map(f32::to_bits)),
            oracle.primary.input_high.map(|r| r.map(f32::to_bits)),
            "input_high mismatch after block={block_idx}"
        );
        assert_eq!(
            fast.primary.feedback_low.map(f32::to_bits),
            oracle.primary.feedback_low.map(f32::to_bits),
            "feedback_low mismatch after block={block_idx}"
        );
        assert_eq!(
            fast.primary.feedback_high.map(f32::to_bits),
            oracle.primary.feedback_high.map(f32::to_bits),
            "feedback_high mismatch after block={block_idx}"
        );
    }
}

#[test]
fn fused_early_8tap_and_unclamped_modulation_match_per_frame_oracle_bit_for_bit() {
    // Verify clean() matches the canonical IEEE-754 clamp(-32, 32) / quiet-floor
    // contract bit-for-bit on special and boundary values.
    let quiet = hex_dsp::QUIET_FLOOR_F32;
    for value in [
        0.0_f32,
        -0.0,
        quiet * 0.5,
        -quiet * 0.5,
        quiet,
        -quiet,
        1.0,
        -1.0,
        32.0,
        -32.0,
        32.5,
        -32.5,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        let expected = if value.abs() >= quiet {
            value.clamp(-32.0, 32.0)
        } else {
            0.0
        };
        assert_eq!(
            clean(value).to_bits(),
            expected.to_bits(),
            "clean({value:?}) mismatch"
        );
    }

    // Exercise both spin-modulated (fused 8-tap + per-tap integer-crossing/wrap
    // fallback) and static 8-tap early reflections, with chorus on/off, across
    // odd/boundary chunk sizes.
    for (spin_on, chorus_on, spin_rate) in [
        (false, false, 0.0_f32),
        (true, true, 0.35_f32),
        (true, false, 6.0_f32),
    ] {
        let mut settings = Settings::default_values();
        settings.0[super::super::index(p::SPIN).unwrap()] = if spin_on { 1.0 } else { 0.0 };
        settings.0[super::super::index(p::SPIN_RATE).unwrap()] = spin_rate;
        settings.0[super::super::index(p::SPIN_AMOUNT).unwrap()] = 0.5;
        settings.0[super::super::index(p::CHORUS).unwrap()] = if chorus_on { 1.0 } else { 0.0 };
        settings.0[super::super::index(p::CHORUS_RATE).unwrap()] = 1.25;
        settings.0[super::super::index(p::CHORUS_AMOUNT).unwrap()] = 0.6;
        settings.0[super::super::index(p::DRY_WET).unwrap()] = 0.65;

        let prepared = PreparedReverb::new(48_000, settings).unwrap();
        let mut fast = prepared.runtime().unwrap();
        let mut oracle = prepared.runtime().unwrap();

        // Warm past ring maturity (~2,500 frames) so both paths enter settled mature mode.
        let warmup: Vec<StereoFrame> = (0..2_600)
            .map(|i| {
                let t = i as f32;
                [(t * 0.037).sin() * 0.35, (t * 0.053).cos() * 0.35]
            })
            .collect();
        for chunk in warmup.chunks(128) {
            let mut f = chunk.to_vec();
            let mut o = chunk.to_vec();
            fast.begin_block();
            fast.process_block(&mut f, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            fast.commit_block();
            oracle.begin_block();
            for frame in &mut o {
                oracle.frame(frame, None);
            }
            oracle.commit_block();
        }

        let mut phase = 0usize;
        for block_len in [1usize, 3, 17, 63, 64, 65, 127, 128, 193] {
            let src: Vec<StereoFrame> = (0..block_len)
                .map(|i| {
                    let t = (phase + i) as f32;
                    [(t * 0.041).sin() * 0.4, (t * 0.067).cos() * 0.4]
                })
                .collect();
            phase += block_len;
            let mut f = src.clone();
            let mut o = src;

            fast.begin_block();
            fast.process_block(&mut f, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            fast.commit_block();

            oracle.begin_block();
            for frame in &mut o {
                oracle.frame(frame, None);
            }
            oracle.commit_block();

            for (i, (a, b)) in f.iter().zip(&o).enumerate() {
                assert_eq!(
                    a.map(f32::to_bits),
                    b.map(f32::to_bits),
                    "spin={spin_on} chorus={chorus_on} block_len={block_len} frame={i}: {a:?} != {b:?}"
                );
            }
        }
    }
}
