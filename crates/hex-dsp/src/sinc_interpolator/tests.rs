use super::*;

#[test]
fn kaiser_sinc_bank_warm_and_try_shared_contract() {
    // An uninitialized OnceLock<KaiserSincBank> yields None before warm and the
    // exact same static reference after warm; global try_shared() reflects warm().
    let cell: std::sync::OnceLock<KaiserSincBank> = std::sync::OnceLock::new();
    assert!(cell.get().is_none());
    let warmed = KaiserSincBank::warm();
    let borrowed = KaiserSincBank::try_shared().expect("try_shared must succeed after warm()");
    assert!(std::ptr::eq(warmed, borrowed));
}

#[test]
fn kaiser_sinc_bank_dc_unity_and_stereo_block_interpolation() {
    let bank = KaiserSincBank::warm();
    assert!(KaiserSincKernel::for_rate_with_bank(1.0, bank).is_none());
    let kernel = KaiserSincKernel::for_rate_with_bank(2.0, bank).unwrap();
    let src_l = [1.0_f32; 128];
    let src_r = [-0.5_f32; 128];
    let mut out_l = [0.0_f32; 16];
    let mut out_r = [0.0_f32; 16];
    kernel.interpolate_stereo_block(&src_l, &src_r, 32.25, 2.0, &mut out_l, &mut out_r);
    for i in 0..16 {
        assert!((out_l[i] - 1.0).abs() < 1e-6, "out_l[{i}]={}", out_l[i]);
        assert!((out_r[i] + 0.5).abs() < 1e-6, "out_r[{i}]={}", out_r[i]);
    }
}

#[test]
fn blackman_sinc_32x32_detects_intersample_peak_above_sample_peak() {
    let bank = BlackmanSincBank::shared_32x32();
    // Quarter-rate sine with equal-magnitude samples (+sqrt(2)/2) at taps 15 and 16
    // has its true intersample peak (+1.0) halfway between taps 15 and 16.
    let sig_f64: [f64; 32] = std::array::from_fn(|i| {
        (std::f64::consts::FRAC_PI_2 * (i as f64 - 15.0) + std::f64::consts::FRAC_PI_4).sin()
    });
    let sig_f32: [f32; 32] = std::array::from_fn(|i| sig_f64[i] as f32);
    assert!(sig_f64[15].abs() < 0.72 && sig_f64[16].abs() < 0.72);
    let peak_f64 = bank.true_peak_lane_f64(&sig_f64);
    let peak_f32 = bank.true_peak_lane_f32(&sig_f32);
    assert!(peak_f64 > 0.99 && peak_f64 < 1.01, "peak_f64={peak_f64}");
    assert!((peak_f64 as f32 - peak_f32).abs() < 1e-5);
}

#[test]
fn blackman_and_kaiser_guards_handle_short_slices_and_invalid_positions() {
    let bank = BlackmanSincBank::shared_32x32();
    let short_f64 = [1.0_f64; 31];
    let short_f32 = [1.0_f32; 31];
    assert_eq!(
        BlackmanSincBank::<32, 32>::dot_f64(&short_f64, &bank.phases_f64()[0]),
        0.0
    );
    assert_eq!(
        BlackmanSincBank::<32, 32>::dot_f32(&short_f32, &bank.phases_f32()[0]),
        0.0
    );
    assert_eq!(bank.true_peak_lane_f64(&[]), 0.0);
    assert_eq!(bank.true_peak_lane_f64(&short_f64), 0.0);
    assert_eq!(bank.true_peak_lane_f32(&[]), 0.0);
    assert_eq!(bank.true_peak_lane_f32(&short_f32), 0.0);

    let kaiser = KaiserSincKernel::for_rate_with_bank(2.0, KaiserSincBank::warm()).unwrap();
    let src = [1.0_f32; 64];
    let mut out_l = [99.0_f32; 8];
    let mut out_r = [99.0_f32; 8];
    // Non-finite start_pos zeroes outputs instead of leaving stale caller data.
    kaiser.interpolate_stereo_block(&src, &src, f64::NAN, 1.0, &mut out_l, &mut out_r);
    assert_eq!(out_l, [0.0; 8]);
    assert_eq!(out_r, [0.0; 8]);

    // Extreme near-i64::MAX position must never overflow/panic and returns finite 0.0.
    out_l.fill(99.0);
    out_r.fill(99.0);
    kaiser.interpolate_stereo_block(&src, &src, i64::MAX as f64, 1.0, &mut out_l, &mut out_r);
    assert_eq!(out_l, [0.0; 8]);
    assert_eq!(out_r, [0.0; 8]);
}

#[test]
fn blackman_sinc_32x32_true_peak_matches_exhaustive_32_phase_search() {
    let bank = BlackmanSincBank::shared_32x32();
    let phases_f64 = bank.phases_f64();
    let phases_f32 = bank.phases_f32();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next_unit = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = (seed >> 11) as f64 / ((1u64 << 53) as f64);
        bits * 2.0 - 1.0
    };

    for case in 0..512usize {
        let x64: [f64; 32] = match case % 4 {
            // Broadband uniform noise
            0 => std::array::from_fn(|_| next_unit()),
            // Alternating / binary +/- 1 steps (worst-case intersample peaks)
            1 => std::array::from_fn(|_| if next_unit() >= 0.0 { 1.0 } else { -1.0 }),
            // Smooth multi-tone signal
            2 => {
                let phase = (case as f64) * 0.13;
                std::array::from_fn(|k| {
                    let t = (k as f64) / 48_000.0;
                    0.6 * (std::f64::consts::TAU * 440.0 * t + phase).sin()
                        + 0.3 * (std::f64::consts::TAU * 1_760.0 * t + 2.0 * phase).sin()
                })
            }
            // Near-Nyquist sweeps + sparse spikes
            _ => {
                let freq = 10_000.0 + (case as f64) * 27.0;
                let phase = (case as f64) * 0.37;
                std::array::from_fn(|k| {
                    let t = (k as f64) / 48_000.0;
                    (std::f64::consts::TAU * freq * t + phase).sin()
                })
            }
        };
        let x32: [f32; 32] = std::array::from_fn(|i| x64[i] as f32);

        let mut exact_f64 = x64[15].abs().max(x64[16].abs());
        let mut exact_f32 = x32[15].abs().max(x32[16].abs());
        for phase in 1..32 {
            exact_f64 =
                exact_f64.max(BlackmanSincBank::<32, 32>::dot_f64(&x64, &phases_f64[phase]).abs());
            exact_f32 =
                exact_f32.max(BlackmanSincBank::<32, 32>::dot_f32(&x32, &phases_f32[phase]).abs());
        }

        let fast_f64 = bank.true_peak_lane_f64(&x64);
        let fast_f32 = bank.true_peak_lane_f32(&x32);
        assert_eq!(
            fast_f64.to_bits(),
            exact_f64.to_bits(),
            "f64 mismatch on case {case}: fast={fast_f64} exact={exact_f64}"
        );
        assert_eq!(
            fast_f32.to_bits(),
            exact_f32.to_bits(),
            "f32 mismatch on case {case}: fast={fast_f32} exact={exact_f32}"
        );
    }
}

#[test]
fn true_peak_curvature_pruning_matches_exhaustive_32_phases_on_adversarial_stress() {
    let bank = BlackmanSincBank::shared_32x32();
    let phases_f64 = bank.phases_f64();
    let phases_f32 = bank.phases_f32();
    let mut x64 = [0.0_f64; 32];
    let mut x32 = [0.0_f32; 32];
    let mut state = 0x1234_5678_9abc_def0_u64;
    for step in 0..8_192usize {
        let sample = match step / 2_048 {
            0 => {
                let env = if step % 97 < 13 { 10.0 } else { 0.5 };
                env * (step as f64 * 2.71 + 0.3).sin()
            }
            1 => {
                let t = (step % 2_048) as f64 / 2_048.0;
                (std::f64::consts::PI * t * (step % 2_048) as f64).sin()
            }
            2 => {
                if step % 37 == 0 {
                    2.5
                } else if step % 37 == 1 {
                    -2.5
                } else if step % 5 < 2 {
                    1.0
                } else {
                    -1.0
                }
            }
            _ => {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
            }
        };
        x64.rotate_left(1);
        x64[31] = sample;
        x32.rotate_left(1);
        x32[31] = sample as f32;

        let mut exact_f64 = x64[15].abs().max(x64[16].abs());
        let mut exact_f32 = x32[15].abs().max(x32[16].abs());
        for phase in 1..32 {
            exact_f64 =
                exact_f64.max(BlackmanSincBank::<32, 32>::dot_f64(&x64, &phases_f64[phase]).abs());
            exact_f32 =
                exact_f32.max(BlackmanSincBank::<32, 32>::dot_f32(&x32, &phases_f32[phase]).abs());
        }
        let fast_f64 = bank.true_peak_lane_f64(&x64);
        let fast_f32 = bank.true_peak_lane_f32(&x32);
        assert!(
            (exact_f64 - fast_f64).max(0.0) <= 1.0e-12 * exact_f64.max(1.0),
            "f64 under-read at step {step}: fast={fast_f64} exact={exact_f64}"
        );
        assert!(
            (exact_f32 - fast_f32).max(0.0) <= 1.0e-5 * exact_f32.max(1.0),
            "f32 under-read at step {step}: fast={fast_f32} exact={exact_f32}"
        );
    }
}

#[test]
fn true_peak_stereo_chunk_matches_scalar_lane_bit_for_bit() {
    let bank = BlackmanSincBank::shared_32x32();
    let mut history = [[0.0_f64; 2]; 32 + 96];
    for (i, frame) in history.iter_mut().enumerate() {
        let t = i as f64;
        *frame = match i / 24 {
            0 => [0.0, 0.0],
            1 => [(t * 0.41).sin() * 0.9, (t * 2.87).cos() * 1.3],
            2 => [
                if i % 2 == 0 { 1.1 } else { -1.1 },
                (t * 1.17).sin() * 0.65 + (t * 2.93).cos() * 0.65,
            ],
            _ => [(t * 0.19 + 0.5).sin() * 0.4, (t * 2.31 - 0.2).sin() * 1.8],
        };
    }
    let mut chunk_out = [[0.0_f64; 2]; 96];
    bank.true_peak_stereo_chunk_f64(&history, &mut chunk_out);
    for (k, &got) in chunk_out.iter().enumerate() {
        let win: &[[f64; 2]; 32] = history[k + 1..k + 33].try_into().unwrap();
        let pair = bank.true_peak_stereo_pair_f64(win);
        let xl: [f64; 32] = std::array::from_fn(|t| win[t][0]);
        let xr: [f64; 32] = std::array::from_fn(|t| win[t][1]);
        let exp_l = bank.true_peak_lane_f64(&xl);
        let exp_r = bank.true_peak_lane_f64(&xr);
        assert_eq!(pair[0].to_bits(), exp_l.to_bits(), "pair L frame {k}");
        assert_eq!(pair[1].to_bits(), exp_r.to_bits(), "pair R frame {k}");
        assert_eq!(
            got[0].to_bits(),
            win[31][0].abs().max(exp_l).to_bits(),
            "chunk L frame {k}"
        );
        assert_eq!(
            got[1].to_bits(),
            win[31][1].abs().max(exp_r).to_bits(),
            "chunk R frame {k}"
        );
    }
    // Short history returns zeroed output safely without panicking.
    let mut short_out = [[1.0_f64; 2]; 4];
    bank.true_peak_stereo_chunk_f64(&history[..35], &mut short_out);
    assert_eq!(short_out, [[0.0; 2]; 4]);
}
