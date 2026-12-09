//! Step-response, moving-target, adaptive history, v4->v5 migration, and audio
//! verification tests for Compressor configurable Attack and Release curves.

use super::*;
use hex_lattice::EMPTY_DEVICE_RESOURCES;

const FIXED_CURVES: [BallisticsCurve; 5] = [
    BallisticsCurve::Exponential,
    BallisticsCurve::Linear,
    BallisticsCurve::FastStart,
    BallisticsCurve::SlowStart,
    BallisticsCurve::SCurve,
];

fn patch_choice(state: &NativeDeviceState, id: ParameterId, value: u32) -> NativeDeviceState {
    COMPRESSOR_DEFINITION
        .patch_parameter(state, id, ParameterValue::Choice(value))
        .unwrap()
}

fn patch_float(state: &NativeDeviceState, id: ParameterId, value: f32) -> NativeDeviceState {
    COMPRESSOR_DEFINITION
        .patch_parameter(state, id, ParameterValue::Float(value))
        .unwrap()
}

#[test]
fn step_response_all_curves_timing_monotonicity_no_overshoot_and_distinct_shapes() {
    let sample_rate = 48_000_u32;
    let excursions = [1.0_f64, 3.0, 6.0, 12.0, 24.0];
    let timings_ms = [0.1_f32, 1.0, 10.0, 100.0, 500.0, 1_000.0];

    for curve in BallisticsCurve::ALL {
        for &excursion_db in &excursions {
            for &time_ms in &timings_ms {
                let coeffs = BallisticsCoeffs::new(sample_rate, time_ms, time_ms);
                let mut ballistics = GainBallistics::new();
                let n_displayed = ((f64::from(time_ms) * 0.001) * f64::from(sample_rate))
                    .round()
                    .max(1.0) as usize;
                // Run long enough for full convergence (up to 4x displayed time, capped for 1000 ms).
                let total_attack = (n_displayed * 3).min(sample_rate as usize * 3).max(8);

                // Attack: 0 -> excursion_db
                let mut prev = 0.0_f64;
                let mut at_displayed = 0.0_f64;
                for i in 1..=total_attack {
                    let y = ballistics.process_sample(excursion_db, curve, curve, &coeffs);
                    assert!(y.is_finite(), "{curve:?} produced non-finite value");
                    assert!(
                        y >= prev - 1e-12,
                        "{curve:?} attack not monotonic at sample {i}: {y} < {prev}"
                    );
                    assert!(
                        y <= excursion_db + 1e-12,
                        "{curve:?} attack overshot target {excursion_db}: {y}"
                    );
                    if i == n_displayed {
                        at_displayed = y;
                    }
                    prev = y;
                }

                // Verify 90% timing semantics for fixed non-Linear curves (for durations >= 1 ms
                // where discrete sample quantization is negligible).
                if time_ms >= 1.0 {
                    match curve {
                        BallisticsCurve::Exponential
                        | BallisticsCurve::FastStart
                        | BallisticsCurve::SlowStart
                        | BallisticsCurve::SCurve => {
                            let ratio = at_displayed / excursion_db;
                            assert!(
                                (ratio - 0.9).abs() < 0.03,
                                "{curve:?} attack 90% timing mismatch at {time_ms}ms ({excursion_db} dB): got {ratio:.4}"
                            );
                        }
                        BallisticsCurve::Linear => {
                            // Calibrated against 12 dB reference excursion.
                            let expected = excursion_db.min(LINEAR_REFERENCE_EXCURSION_DB);
                            assert!(
                                (at_displayed - expected).abs() < 0.35,
                                "Linear attack mismatch at {time_ms}ms ({excursion_db} dB): got {at_displayed:.4}, expected {expected:.4}"
                            );
                        }
                        BallisticsCurve::Adaptive => {
                            assert!(at_displayed > 0.0 && at_displayed <= excursion_db);
                        }
                    }
                }

                // Ensure settled at excursion_db before testing release.
                ballistics.sync_from_applied_gr(excursion_db, excursion_db);
                let mut prev_rel = excursion_db;
                let mut rel_at_displayed = excursion_db;
                for i in 1..=total_attack {
                    let y = ballistics.process_sample(0.0, curve, curve, &coeffs);
                    assert!(y.is_finite());
                    assert!(
                        y <= prev_rel + 1e-12,
                        "{curve:?} release not monotonic at sample {i}: {y} > {prev_rel}"
                    );
                    assert!(y >= -1e-12, "{curve:?} release undershot 0: {y}");
                    if i == n_displayed {
                        rel_at_displayed = y;
                    }
                    prev_rel = y;
                }
                if time_ms >= 1.0 {
                    match curve {
                        BallisticsCurve::Exponential
                        | BallisticsCurve::FastStart
                        | BallisticsCurve::SlowStart
                        | BallisticsCurve::SCurve => {
                            let progress = (excursion_db - rel_at_displayed) / excursion_db;
                            assert!(
                                (progress - 0.9).abs() < 0.03,
                                "{curve:?} release 90% timing mismatch at {time_ms}ms ({excursion_db} dB): got {progress:.4}"
                            );
                        }
                        BallisticsCurve::Linear => {
                            let expected = (excursion_db - LINEAR_REFERENCE_EXCURSION_DB).max(0.0);
                            assert!(
                                (rel_at_displayed - expected).abs() < 0.35,
                                "Linear release mismatch at {time_ms}ms ({excursion_db} dB): got {rel_at_displayed:.4}, expected {expected:.4}"
                            );
                        }
                        BallisticsCurve::Adaptive => {
                            assert!(rel_at_displayed >= 0.0 && rel_at_displayed < excursion_db);
                        }
                    }
                }
            }
        }
    }

    // Verify measurably distinct step-response shapes at 20% of displayed time (10 ms, 12 dB).
    let coeffs = BallisticsCoeffs::new(sample_rate, 10.0, 10.0);
    let sample_at_2ms = (0.002 * f64::from(sample_rate)) as usize; // 20% of 10 ms
    let mut early = [0.0_f64; 5];
    for (idx, &curve) in FIXED_CURVES.iter().enumerate() {
        let mut b = GainBallistics::new();
        for _ in 0..sample_at_2ms {
            early[idx] = b.process_sample(12.0, curve, curve, &coeffs);
        }
    }
    let [exp_early, lin_early, fast_early, slow_early, s_early] = early;
    assert!(
        fast_early > exp_early,
        "FastStart ({fast_early:.3}) must lead Exponential ({exp_early:.3}) early"
    );
    assert!(
        exp_early > lin_early,
        "Exponential ({exp_early:.3}) must lead Linear ({lin_early:.3}) early"
    );
    assert!(
        lin_early > s_early,
        "Linear ({lin_early:.3}) must lead S-Curve ({s_early:.3}) early"
    );
    assert!(
        s_early > slow_early,
        "S-Curve ({s_early:.3}) must lead SlowStart ({slow_early:.3}) early"
    );
    assert!(
        slow_early > 0.0,
        "SlowStart must not stall at zero velocity ({slow_early})"
    );
}

#[test]
fn moving_targets_reversals_ramps_and_curve_switches_stay_continuous_and_never_stall() {
    let sample_rate = 48_000_u32;
    let coeffs = BallisticsCoeffs::new(sample_rate, 15.0, 60.0);

    // 1. Slowly rising & falling ramp: SlowStart and SCurve must track continuously without stalling.
    for curve in BallisticsCurve::ALL {
        let mut b = GainBallistics::new();
        let mut prev = 0.0;
        for i in 1..=2400 {
            let target = (i as f64 / 2400.0) * 18.0;
            let y = b.process_sample(target, curve, curve, &coeffs);
            assert!(y.is_finite());
            assert!(y <= target + 1e-9);
            assert!(
                (y - prev).abs() < 1.5,
                "{curve:?} jumped on ramp: {prev} -> {y}"
            );
            prev = y;
        }
        assert!(
            prev > 10.0,
            "{curve:?} stalled on rising ramp: reached only {prev:.3} dB of 18 dB"
        );
        for i in 1..=4800 {
            let target = (1.0 - i as f64 / 4800.0) * 18.0;
            let y = b.process_sample(target, curve, curve, &coeffs);
            assert!(y.is_finite());
            assert!((y - prev).abs() < 1.5, "{curve:?} jumped on falling ramp");
            prev = y;
        }
        let ramp_bound = if curve == BallisticsCurve::Adaptive {
            10.0 // Sustained ramp intentionally engages Adaptive's slower release time constant.
        } else {
            7.0
        };
        assert!(
            prev < ramp_bound,
            "{curve:?} stalled on falling ramp: remained at {prev:.3} dB"
        );
        // Holding at 0.0 must settle cleanly toward 0 dB.
        let settle_ms = if curve == BallisticsCurve::Adaptive {
            240
        } else {
            80
        };
        for _ in 0..(sample_rate as usize * settle_ms / 1000) {
            prev = b.process_sample(0.0, curve, curve, &coeffs);
        }
        assert!(
            prev < 1.0,
            "{curve:?} failed to settle to 0 after falling ramp: {prev:.3} dB"
        );
    }

    // 2. Completed envelope followed by higher target must NOT jump directly to new target.
    for curve in FIXED_CURVES {
        let mut b = GainBallistics::new();
        for _ in 0..2000 {
            b.process_sample(6.0, curve, curve, &coeffs);
        }
        assert!((b.applied_gr_db() - 6.0).abs() < 0.05);
        let first_step = b.process_sample(18.0, curve, curve, &coeffs);
        assert!(
            first_step < 7.5,
            "{curve:?} jumped directly to new target after completion: 6.0 -> {first_step}"
        );
    }

    // 3. Rapid alternating targets, deterministic random modulation, and live curve switching.
    let mut b = GainBallistics::new();
    let mut seed = 0x1234_5678_u64;
    let mut prev = 0.0_f64;
    for i in 0..6000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let target = if i % 400 < 200 {
            // Alternating high/low transients + random jitter
            if (i / 17) % 2 == 0 {
                14.0 + ((seed >> 40) as f64 / (1u64 << 24) as f64) * 6.0
            } else {
                2.0
            }
        } else {
            // Random target modulation in 0..24 dB
            ((seed >> 40) as f64 / (1u64 << 24) as f64) * 24.0
        };
        let attack_curve = BallisticsCurve::ALL[(i / 113) % BallisticsCurve::ALL.len()];
        let release_curve = BallisticsCurve::ALL[(i / 137 + 2) % BallisticsCurve::ALL.len()];
        let y = b.process_sample(target, attack_curve, release_curve, &coeffs);
        assert!(y.is_finite() && (0.0..=120.0).contains(&y));
        assert!(
            (y - prev).abs() < 2.0,
            "discontinuity at sample {i} ({attack_curve:?}/{release_curve:?}): {prev:.3} -> {y:.3}"
        );
        prev = y;
    }
}

#[test]
fn adaptive_release_recovers_faster_after_transient_than_sustained_and_adaptive_attack_scales() {
    let sample_rate = 48_000_u32;
    let coeffs = BallisticsCoeffs::new(sample_rate, 10.0, 100.0);

    // 1. Compare Adaptive release after short isolated transient vs sustained compression
    // starting from the same peak gain reduction (~12 dB).
    let mut transient = GainBallistics::new();
    let mut sustained = GainBallistics::new();

    // Short 4 ms transient (fast attack so it hits ~12 dB while slow memory stays low).
    let fast_attack_coeffs = BallisticsCoeffs::new(sample_rate, 1.0, 100.0);
    for _ in 0..(sample_rate as usize * 4 / 1000) {
        transient.process_sample(
            12.0,
            BallisticsCurve::FastStart,
            BallisticsCurve::Adaptive,
            &fast_attack_coeffs,
        );
    }
    // Sustained 350 ms loud signal at 12 dB GR (charges slow program history).
    for _ in 0..(sample_rate as usize * 350 / 1000) {
        sustained.process_sample(
            12.0,
            BallisticsCurve::FastStart,
            BallisticsCurve::Adaptive,
            &fast_attack_coeffs,
        );
    }
    assert!((transient.applied_gr_db() - 12.0).abs() < 0.2);
    assert!((sustained.applied_gr_db() - 12.0).abs() < 0.2);

    // Release into silence for 60 ms.
    let release_samples = sample_rate as usize * 60 / 1000;
    for _ in 0..release_samples {
        transient.process_sample(
            0.0,
            BallisticsCurve::Adaptive,
            BallisticsCurve::Adaptive,
            &coeffs,
        );
        sustained.process_sample(
            0.0,
            BallisticsCurve::Adaptive,
            BallisticsCurve::Adaptive,
            &coeffs,
        );
    }
    assert!(
        transient.applied_gr_db() < sustained.applied_gr_db() * 0.55,
        "Adaptive release must recover much faster after transient ({:.2} dB left) than sustained ({:.2} dB left)",
        transient.applied_gr_db(),
        sustained.applied_gr_db()
    );

    // 2. Adaptive attack responds faster proportionally to a large sudden jump (24 dB)
    // than to a small gentle jump (2 dB).
    let mut big = GainBallistics::new();
    let mut small = GainBallistics::new();
    let check_samples = sample_rate as usize * 3 / 1000;
    for _ in 0..check_samples {
        big.process_sample(
            24.0,
            BallisticsCurve::Adaptive,
            BallisticsCurve::Adaptive,
            &coeffs,
        );
        small.process_sample(
            2.0,
            BallisticsCurve::Adaptive,
            BallisticsCurve::Adaptive,
            &coeffs,
        );
    }
    let big_frac = big.applied_gr_db() / 24.0;
    let small_frac = small.applied_gr_db() / 2.0;
    assert!(
        big_frac > small_frac * 1.25,
        "Adaptive attack should react proportionally faster to large sudden excursion ({big_frac:.3}) than gentle change ({small_frac:.3})"
    );
}

#[test]
fn v4_state_migrates_losslessly_to_v5_with_bit_exact_legacy_pcm_and_stable_curve_ids() {
    // Construct an explicit v4 (72-byte) payload with non-default settings.
    let mut v4_bytes = Vec::with_capacity(72);
    for value in [-20.0_f32, 6.0, 8.0, 120.0, 4.0, 3.0, 0.85] {
        v4_bytes.extend_from_slice(&value.to_le_bytes());
    }
    for choice in [1_u32, 0, 1, 1, 0, 0] {
        v4_bytes.extend_from_slice(&choice.to_le_bytes());
    }
    v4_bytes.extend_from_slice(&2.0_f32.to_le_bytes()); // sidechain_gain_db
    v4_bytes.extend_from_slice(&1.0_f32.to_le_bytes()); // sidechain_mix
    v4_bytes.extend_from_slice(&1_u32.to_le_bytes()); // sidechain_eq_mode = HP
    v4_bytes.extend_from_slice(&140.0_f32.to_le_bytes()); // sidechain_eq_freq_hz
    v4_bytes.extend_from_slice(&0.9_f32.to_le_bytes()); // sidechain_eq_q
    assert_eq!(v4_bytes.len(), 72);

    let v4 = NativeDeviceState::new(COMPRESSOR_TYPE_ID, 4, v4_bytes).unwrap();
    let migrated = COMPRESSOR_DEFINITION.migrate_state(&v4).unwrap();
    assert_eq!(migrated.state_version(), COMPRESSOR_STATE_VERSION);
    assert_eq!(migrated.payload().len(), STATE_BYTES);
    assert_eq!(
        COMPRESSOR_DEFINITION
            .read_parameter(&migrated, parameter::ATTACK_CURVE)
            .unwrap(),
        ParameterValue::Choice(BallisticsCurve::Exponential.to_choice())
    );
    assert_eq!(
        COMPRESSOR_DEFINITION
            .read_parameter(&migrated, parameter::RELEASE_CURVE)
            .unwrap(),
        ParameterValue::Choice(BallisticsCurve::Exponential.to_choice())
    );

    // Verify bit-exact PCM equivalence between opening v4 directly and migrated v5.
    let input: Vec<[f32; 2]> = (0..512)
        .map(|i| {
            let env = if i < 200 { 0.85 } else { 0.08 };
            [
                env * ((i as f32) * 0.05).sin(),
                -env * ((i as f32) * 0.07).cos(),
            ]
        })
        .collect();
    let mut pcm_v4 = input.clone();
    let mut pcm_v5 = input;
    PreparedCompressor::new(&v4, 48_000, &[])
        .unwrap()
        .create_runtime()
        .process_block(&mut pcm_v4, &EMPTY_DEVICE_RESOURCES);
    PreparedCompressor::new(&migrated, 48_000, &[])
        .unwrap()
        .create_runtime()
        .process_block(&mut pcm_v5, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(pcm_v4, pcm_v5);

    // Invalid curve IDs in v5 payload must be rejected cleanly.
    let mut bad_v5 = migrated.payload().to_vec();
    bad_v5[72..76].copy_from_slice(&99_u32.to_le_bytes());
    let bad_state =
        NativeDeviceState::new(COMPRESSOR_TYPE_ID, COMPRESSOR_STATE_VERSION, bad_v5).unwrap();
    assert_eq!(
        COMPRESSOR_DEFINITION.migrate_state(&bad_state),
        Err(DeviceContractError::InvalidParameterValue)
    );
}

#[test]
fn audio_processing_distinct_across_curves_block_sizes_sample_rates_and_sidechain() {
    let base = COMPRESSOR_DEFINITION.default_state().unwrap();
    let base = patch_float(&base, parameter::THRESHOLD, -24.0);
    let base = patch_float(&base, parameter::RATIO, 8.0);
    let base = patch_float(&base, parameter::ATTACK, 15.0);
    let base = patch_float(&base, parameter::RELEASE, 80.0);
    let base = patch_float(&base, parameter::KNEE, 0.0);

    // 1. All 8 suggested curve combinations produce finite, click-free audio and
    // block-size-independent output across 44.1, 48, 96, and 192 kHz.
    let combinations = [
        (BallisticsCurve::Exponential, BallisticsCurve::Exponential),
        (BallisticsCurve::SlowStart, BallisticsCurve::FastStart),
        (BallisticsCurve::FastStart, BallisticsCurve::Linear),
        (BallisticsCurve::FastStart, BallisticsCurve::SlowStart),
        (BallisticsCurve::SCurve, BallisticsCurve::SCurve),
        (BallisticsCurve::Exponential, BallisticsCurve::Adaptive),
        (BallisticsCurve::Adaptive, BallisticsCurve::Adaptive),
        (BallisticsCurve::FastStart, BallisticsCurve::Adaptive),
    ];

    for sample_rate in [44_100_u32, 48_000, 96_000, 192_000] {
        let len = (sample_rate as usize / 20).min(2400); // 50 ms test signal
        let freq_hz = 50.0_f32;
        let input: Vec<[f32; 2]> = (0..len)
            .map(|i| {
                let amp = if i < len / 2 { 0.9 } else { 0.02 };
                let s = amp
                    * (2.0 * std::f32::consts::PI * freq_hz * i as f32 / sample_rate as f32).sin();
                [s, s * 0.8]
            })
            .collect();
        for (atk, rel) in combinations {
            let state = patch_choice(&base, parameter::ATTACK_CURVE, atk.to_choice());
            let state = patch_choice(&state, parameter::RELEASE_CURVE, rel.to_choice());
            let mut single = input.clone();
            let mut chunked = input.clone();
            PreparedCompressor::new(&state, sample_rate, &[])
                .unwrap()
                .create_runtime()
                .process_block(&mut single, &EMPTY_DEVICE_RESOURCES);
            let mut rt = PreparedCompressor::new(&state, sample_rate, &[])
                .unwrap()
                .create_runtime();
            let mut offset = 0;
            let sizes = [1, 13, 64, 128, 256];
            let mut idx = 0;
            while offset < chunked.len() {
                let end = (offset + sizes[idx % sizes.len()]).min(chunked.len());
                rt.process_block(&mut chunked[offset..end], &EMPTY_DEVICE_RESOURCES);
                offset = end;
                idx += 1;
            }
            assert_eq!(
                single, chunked,
                "block-size independence failed for {atk:?}/{rel:?} at {sample_rate} Hz"
            );
            assert!(single.iter().flatten().all(|v| v.is_finite()));
        }
    }

    // 2. Verify all 6 attack curves affect actual audio PCM distinctly on a transient burst.
    let burst: Vec<[f32; 2]> = (0..2048)
        .map(|i| {
            let amp = if i < 600 { 0.9 } else { 0.05 };
            [amp, amp]
        })
        .collect();
    let mut outputs = Vec::new();
    for curve in BallisticsCurve::ALL {
        let state = patch_choice(&base, parameter::ATTACK_CURVE, curve.to_choice());
        let state = patch_choice(
            &state,
            parameter::RELEASE_CURVE,
            BallisticsCurve::Linear.to_choice(),
        );
        let mut buf = burst.clone();
        PreparedCompressor::new(&state, 48_000, &[])
            .unwrap()
            .create_runtime()
            .process_block(&mut buf, &EMPTY_DEVICE_RESOURCES);
        outputs.push((curve, buf));
    }
    for i in 0..outputs.len() {
        for j in (i + 1)..outputs.len() {
            assert_ne!(
                outputs[i].1, outputs[j].1,
                "{:?} and {:?} must produce measurably distinct audio output",
                outputs[i].0, outputs[j].0
            );
        }
    }

    // 3. External sidechain drives custom curve ballistics cleanly (SlowStart preserves
    // early transient at ~4 ms, then reaches deep ducking by ~20 ms, and SCurve releases).
    let sc_state = patch_choice(
        &base,
        parameter::ATTACK_CURVE,
        BallisticsCurve::SlowStart.to_choice(),
    );
    let sc_state = patch_choice(
        &sc_state,
        parameter::RELEASE_CURVE,
        BallisticsCurve::SCurve.to_choice(),
    );
    let mut main_buf = vec![[0.5_f32, 0.5]; 6400];
    let key_buf: Vec<[f32; 2]> = (0..6400)
        .map(|i| if i < 1200 { [0.95, 0.95] } else { [0.0, 0.0] })
        .collect();
    let mut rt = PreparedCompressor::new(&sc_state, 48_000, &[])
        .unwrap()
        .create_runtime();
    let mut silence = vec![[0.0_f32, 0.0]; 6400];
    rt.process_block_with_auxiliary(
        StereoAuxiliaryBlock::new(&mut main_buf, Some(&key_buf), &mut silence, 6400).unwrap(),
        None,
        None,
        false,
        &EMPTY_DEVICE_RESOURCES,
    )
    .unwrap();
    assert!(
        main_buf[200][0].abs() > 0.45,
        "SlowStart attack should preserve early transient at ~4 ms (got {})",
        main_buf[200][0].abs()
    );
    assert!(
        main_buf[1150][0].abs() < 0.12,
        "sidechain key must duck main audio deeply after 15 ms SlowStart attack (got {})",
        main_buf[1150][0].abs()
    );
    assert!(
        main_buf[6390][0].abs() > 0.48,
        "SCurve release must recover fully after sidechain key ends (got {})",
        main_buf[6390][0].abs()
    );
}

#[test]
fn curve_preview_matches_reference_direction_and_marks_adaptive_illustrative() {
    for curve in BallisticsCurve::ALL {
        let atk = ballistics_curve_preview(curve, false);
        let rel = ballistics_curve_preview(curve, true);
        assert_eq!(atk.illustrative, curve == BallisticsCurve::Adaptive);
        assert_eq!(rel.illustrative, curve == BallisticsCurve::Adaptive);
        assert_eq!(atk.secondary.is_some(), curve == BallisticsCurve::Adaptive);
        assert_eq!(rel.secondary.is_some(), curve == BallisticsCurve::Adaptive);
        // Attack starts high (1.0) and moves down toward 0.0.
        assert!((atk.points[0][1] - 1.0).abs() < 1e-5);
        assert!(atk.points[32][1] < 0.25);
        // Release starts low (0.0) and moves up toward 1.0.
        assert!(rel.points[0][1].abs() < 1e-5);
        assert!(rel.points[32][1] > 0.75);
    }
}
