use super::*;
use crate::window::fast_ln_cosh_f64;

struct TanhShaper;
impl AdaaShaper for TanhShaper {
    fn tag(&self) -> u8 {
        1
    }
    fn value(&self, x: f64) -> f64 {
        x.tanh()
    }
    fn antiderivative(&self, x: f64) -> f64 {
        fast_ln_cosh_f64(x)
    }
}

#[test]
fn kaiser_oversample_8x_kernel_warm_and_try_shared_contract() {
    let warmed = KaiserOversample8xKernel::warm();
    let borrowed =
        KaiserOversample8xKernel::try_shared().expect("try_shared must return Some after warm()");
    assert!(std::ptr::eq(warmed, borrowed));
    assert!(std::ptr::eq(warmed, KaiserOversample8xKernel::shared()));
}

#[test]
fn kernel_is_symmetric_with_unity_dc_and_phase_gains() {
    let kernel = KaiserOversample8xKernel::new();
    for n in 0..OVERSAMPLE_8X_TAPS {
        assert!((kernel.taps[n] - kernel.taps[OVERSAMPLE_8X_TAPS - 1 - n]).abs() < 1e-15);
    }
    assert!((kernel.taps.iter().sum::<f64>() - 1.0).abs() < 1e-12);
    for phase in 0..OVERSAMPLE_8X_FACTOR {
        let gain: f64 = (0..OVERSAMPLE_8X_PHASE_TAPS)
            .map(|j| kernel.taps[phase + OVERSAMPLE_8X_FACTOR * j])
            .sum();
        assert!((gain * OVERSAMPLE_8X_FACTOR as f64 - 1.0).abs() < 1e-12);
    }
}

#[test]
fn block_and_sample_paths_are_bit_identical_across_partitions() {
    let kernel = KaiserOversample8xKernel::shared();
    let input: [f32; 137] = std::array::from_fn(|i| 0.7 * ((i as f32) * 0.31).sin());

    let mut single = Oversampler8x::new();
    let mut expected = [0.0_f32; 137];
    for (dst, &src) in expected.iter_mut().zip(&input) {
        *dst = single.process_sample(f64::from(src), 12.0, kernel, &TanhShaper) as f32;
    }

    let mut blocked = Oversampler8x::new();
    let mut actual = input;
    for (start, len) in [(0, 13), (13, 64), (77, 1), (78, 59)] {
        blocked.process_block(&mut actual[start..start + len], 12.0, kernel, &TanhShaper);
    }

    assert_eq!(actual, expected);
    assert_eq!(blocked, single);
}

#[test]
fn slice_antiderivative_path_matches_sample_path_bit_for_bit() {
    struct SliceTanhShaper;
    impl AdaaShaper for SliceTanhShaper {
        fn tag(&self) -> u8 {
            9
        }
        fn value(&self, x: f64) -> f64 {
            x.tanh()
        }
        fn antiderivative(&self, x: f64) -> f64 {
            fast_ln_cosh_f64(x)
        }
        fn prefers_slice_antiderivative(&self) -> bool {
            true
        }
        fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
            crate::window::fast_ln_cosh_f64_slice(xs, out);
        }
    }

    let kernel = KaiserOversample8xKernel::shared();
    let input: [f32; 163] = std::array::from_fn(|i| 0.85 * ((i as f32) * 0.29).sin());

    let mut single = Oversampler8x::new();
    let mut expected = [0.0_f32; 163];
    for (dst, &src) in expected.iter_mut().zip(&input) {
        *dst = single.process_sample(f64::from(src), 10.0, kernel, &SliceTanhShaper) as f32;
    }

    let mut blocked = Oversampler8x::new();
    let mut actual = input;
    for (start, len) in [(0, 17), (17, 64), (81, 1), (82, 33), (115, 48)] {
        blocked.process_block(
            &mut actual[start..start + len],
            10.0,
            kernel,
            &SliceTanhShaper,
        );
    }

    assert_eq!(actual, expected);
    assert_eq!(blocked, single);
}

#[test]
fn small_signal_passes_with_unity_gain_and_declared_delay() {
    let kernel = KaiserOversample8xKernel::shared();
    let mut stage = Oversampler8x::new();
    let drive = 1.0e-3;
    let response: Vec<f64> = (0..64)
        .map(|n| {
            stage.process_sample(if n == 0 { 1.0 } else { 0.0 }, drive, kernel, &TanhShaper) / drive
        })
        .collect();
    let sum: f64 = response.iter().sum();
    let centroid: f64 = response
        .iter()
        .enumerate()
        .map(|(n, y)| n as f64 * y)
        .sum::<f64>()
        / sum;
    assert!((sum - 1.0).abs() < 1e-5, "dc gain {sum}");
    assert!(
        (centroid - 88.5 / OVERSAMPLE_8X_FACTOR as f64).abs() < 1e-3,
        "delay {centroid}"
    );
    assert_eq!(centroid.round() as usize, OVERSAMPLE_8X_LATENCY_FRAMES);
}

#[test]
fn extreme_f32_max_input_remains_finite() {
    let kernel = KaiserOversample8xKernel::shared();
    let mut stage = Oversampler8x::new();
    let mut buf = [f32::MAX; 32];
    stage.process_block(&mut buf, 1.0, kernel, &TanhShaper);
    assert!(buf[31].is_finite() && (buf[31] - 1.0).abs() < 1e-5);
}

#[test]
fn silence_drains_every_history_before_the_fast_path() {
    let kernel = KaiserOversample8xKernel::shared();
    let mut stage = Oversampler8x::new();
    let mut active: [f32; 128] = std::array::from_fn(|n| ((n as f32) * 0.7).sin());
    stage.process_block(&mut active, 30.0, kernel, &TanhShaper);
    let mut silence = [0.0_f32; OVERSAMPLE_8X_DRAIN_FRAMES];
    stage.process_block(&mut silence, 30.0, kernel, &TanhShaper);
    assert!(stage.is_drained());
    assert!(stage.is_quiescent());
    assert_eq!(stage.process_sample(0.0, 30.0, kernel, &TanhShaper), 0.0);
}

#[test]
fn linear_limit_fast_path_matches_sample_path_and_general_adaa_across_partitions() {
    struct HalfClip {
        declare_linear: bool,
    }
    impl AdaaShaper for HalfClip {
        fn tag(&self) -> u8 {
            if self.declare_linear { 11 } else { 12 }
        }
        fn value(&self, x: f64) -> f64 {
            x.clamp(-0.5, 0.5)
        }
        fn antiderivative(&self, x: f64) -> f64 {
            let a = x.abs();
            if a <= 0.5 {
                0.5 * x * x
            } else {
                0.5 * a - 0.125
            }
        }
        fn linear_limit(&self) -> f64 {
            if self.declare_linear { 0.5 } else { 0.0 }
        }
    }

    let kernel = KaiserOversample8xKernel::shared();
    let input: [f32; 137] = std::array::from_fn(|i| 0.6 * ((i as f32) * 0.27).sin());
    let with_limit = HalfClip {
        declare_linear: true,
    };
    let without_limit = HalfClip {
        declare_linear: false,
    };

    for drive in [0.4, 1.2, 12.0] {
        let mut single = Oversampler8x::new();
        let mut expected = [0.0_f32; 137];
        for (dst, &src) in expected.iter_mut().zip(&input) {
            *dst = single.process_sample(f64::from(src), drive, kernel, &with_limit) as f32;
        }

        let mut blocked = Oversampler8x::new();
        let mut actual = input;
        for (start, len) in [(0, 13), (13, 64), (77, 1), (78, 59)] {
            blocked.process_block(&mut actual[start..start + len], drive, kernel, &with_limit);
        }
        assert_eq!(
            actual, expected,
            "partition parity failed for drive={drive}"
        );
        assert_eq!(blocked, single, "state parity failed for drive={drive}");

        let mut reference = Oversampler8x::new();
        let mut ref_buf = input;
        reference.process_block(&mut ref_buf, drive, kernel, &without_limit);
        for (idx, (&a, &b)) in actual.iter().zip(&ref_buf).enumerate() {
            assert!(
                (a - b).abs() <= 1e-6,
                "drive={drive} idx={idx}: fast={a} ref={b}"
            );
        }
    }
}

#[test]
fn phase_major_chunk_tails_match_sample_path_across_all_remainders() {
    struct LinearClip;
    impl AdaaShaper for LinearClip {
        fn tag(&self) -> u8 {
            21
        }
        fn value(&self, x: f64) -> f64 {
            x.clamp(-0.5, 0.5)
        }
        fn antiderivative(&self, x: f64) -> f64 {
            let a = x.abs();
            if a <= 0.5 {
                0.5 * x * x
            } else {
                0.5 * a - 0.125
            }
        }
        fn linear_limit(&self) -> f64 {
            0.5
        }
    }

    let kernel = KaiserOversample8xKernel::shared();
    // Covers odd/even 2-frame interp remainders, 4-frame all-linear remainders,
    // and 8-frame decimate remainders plus full 64-frame chunks.
    let partitions = [1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 63, 64];
    let total: usize = partitions.iter().sum();
    let input: Vec<f32> = (0..total)
        .map(|i| 0.35 * ((i as f32) * 0.23).sin() + 0.05 * ((i as f32) * 1.13).cos())
        .collect();

    for drive in [0.25, 2.5] {
        let mut single = Oversampler8x::new();
        let expected: Vec<f32> = input
            .iter()
            .map(|&s| single.process_sample(f64::from(s), drive, kernel, &LinearClip) as f32)
            .collect();

        let mut blocked = Oversampler8x::new();
        let mut actual = input.clone();
        let mut offset = 0;
        for len in partitions {
            blocked.process_block(
                &mut actual[offset..offset + len],
                drive,
                kernel,
                &LinearClip,
            );
            offset += len;
        }
        assert_eq!(actual, expected, "output parity failed for drive={drive}");
        assert_eq!(blocked, single, "state parity failed for drive={drive}");
    }
}

#[test]
fn stereo_and_block_slice_adaa_match_sample_bit_for_bit_across_plateaus_and_partitions() {
    struct SliceTanhShaper;
    impl AdaaShaper for SliceTanhShaper {
        fn tag(&self) -> u8 {
            31
        }
        fn value(&self, x: f64) -> f64 {
            x.tanh()
        }
        fn antiderivative(&self, x: f64) -> f64 {
            fast_ln_cosh_f64(x)
        }
        fn prefers_slice_antiderivative(&self) -> bool {
            true
        }
        fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
            crate::window::fast_ln_cosh_f64_slice(xs, out);
        }
    }

    let kernel = KaiserOversample8xKernel::shared();
    let partitions = [1, 3, 15, 16, 17, 63, 64, 65, 256, 257];
    let total: usize = partitions.iter().sum();
    // Mix active waveform, flat constant plateaus (triggering sparse `< ADAA_EPSILON`
    // fallback patching inside 4-frame blocks), and drained silence segments.
    let left_in: Vec<f32> = (0..total)
        .map(|i| {
            if (40..72).contains(&i) {
                0.42
            } else if (200..260).contains(&i) {
                0.0
            } else {
                0.75 * ((i as f32) * 0.19).sin()
            }
        })
        .collect();
    let right_in: Vec<f32> = (0..total)
        .map(|i| {
            if i < 120 {
                0.0
            } else if (180..215).contains(&i) {
                -0.33
            } else {
                -0.65 * ((i as f32) * 0.27).cos()
            }
        })
        .collect();

    let mut single_l = Oversampler8x::new();
    let mut single_r = Oversampler8x::new();
    let expected_l: Vec<f32> = left_in
        .iter()
        .map(|&s| single_l.process_sample(f64::from(s), 4.5, kernel, &SliceTanhShaper) as f32)
        .collect();
    let expected_r: Vec<f32> = right_in
        .iter()
        .map(|&s| single_r.process_sample(f64::from(s), 4.5, kernel, &SliceTanhShaper) as f32)
        .collect();

    let mut stereo_l = Oversampler8x::new();
    let mut stereo_r = Oversampler8x::new();
    let mut actual_l = left_in.clone();
    let mut actual_r = right_in.clone();
    let mut reused_scratch = Oversample8xScratch::new();
    let mut offset = 0;
    for len in partitions {
        Oversampler8x::process_stereo_block_with_scratch(
            [&mut stereo_l, &mut stereo_r],
            [
                &mut actual_l[offset..offset + len],
                &mut actual_r[offset..offset + len],
            ],
            4.5,
            kernel,
            &SliceTanhShaper,
            &mut reused_scratch,
        );
        offset += len;
    }

    assert_eq!(actual_l, expected_l, "stereo left output parity mismatch");
    assert_eq!(actual_r, expected_r, "stereo right output parity mismatch");
    assert_eq!(stereo_l, single_l, "stereo left state parity mismatch");
    assert_eq!(stereo_r, single_r, "stereo right state parity mismatch");

    // Verify shifted slice shaper (satisfying `f(0) = 0`) with caller-owned
    // scratch reused across blocks.
    struct ShiftedSliceShaper;
    const SHIFT_BIAS: f64 = 0.18;
    const SHIFT_TB: f64 = 0.178_080_868_117_330_2;
    impl AdaaShaper for ShiftedSliceShaper {
        fn tag(&self) -> u8 {
            32
        }
        fn value(&self, x: f64) -> f64 {
            (x + SHIFT_BIAS).tanh() - SHIFT_TB
        }
        fn antiderivative(&self, x: f64) -> f64 {
            fast_ln_cosh_f64(x + SHIFT_BIAS) - x * SHIFT_TB
        }
        fn prefers_slice_antiderivative(&self) -> bool {
            true
        }
        fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
            let mut abs_scratch = [0.0_f64; 128];
            self.antiderivative_slice_with_scratch(xs, out, &mut abs_scratch);
        }
        fn antiderivative_slice_with_scratch(
            &self,
            xs: &[f64],
            out: &mut [f64],
            abs_scratch: &mut [f64; 128],
        ) {
            crate::window::fast_ln_cosh_f64_shifted_slice_with_scratch(
                xs,
                SHIFT_BIAS,
                out,
                abs_scratch,
            );
            for (d, &x) in out.iter_mut().zip(xs) {
                *d -= x * SHIFT_TB;
            }
        }
    }

    let mut shifted_single_l = Oversampler8x::new();
    let mut shifted_single_r = Oversampler8x::new();
    let shifted_expected_l: Vec<f32> = left_in
        .iter()
        .map(|&s| {
            shifted_single_l.process_sample(f64::from(s), 4.5, kernel, &ShiftedSliceShaper) as f32
        })
        .collect();
    let shifted_expected_r: Vec<f32> = right_in
        .iter()
        .map(|&s| {
            shifted_single_r.process_sample(f64::from(s), 4.5, kernel, &ShiftedSliceShaper) as f32
        })
        .collect();

    let mut shifted_l = Oversampler8x::new();
    let mut shifted_r = Oversampler8x::new();
    let mut shifted_actual_l = left_in;
    let mut shifted_actual_r = right_in;
    let mut offset = 0;
    for len in partitions {
        Oversampler8x::process_stereo_block_with_scratch(
            [&mut shifted_l, &mut shifted_r],
            [
                &mut shifted_actual_l[offset..offset + len],
                &mut shifted_actual_r[offset..offset + len],
            ],
            4.5,
            kernel,
            &ShiftedSliceShaper,
            &mut reused_scratch,
        );
        offset += len;
    }

    assert_eq!(shifted_actual_l, shifted_expected_l);
    assert_eq!(shifted_actual_r, shifted_expected_r);
    assert_eq!(shifted_l, shifted_single_l);
    assert_eq!(shifted_r, shifted_single_r);
}

#[test]
fn shape_all_linear_speculative_matches_exact_across_active_quiet_and_zero_crossings() {
    type UpChunk = [[f32; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK];
    let cases: &[(&str, f64, f64, usize, UpChunk)] = &[
        (
            "active_non_quiet_fast_path",
            8.0,
            0.125,
            19,
            std::array::from_fn(|i| {
                std::array::from_fn(|p| {
                    let s = ((i * 8 + p) as f32 + 1.0) * 0.001;
                    if (i + p) % 2 == 0 { s } else { -s - 0.0003 }
                })
            }),
        ),
        (
            "exact_zero_crossing_triggers_replay",
            8.0,
            0.25,
            11,
            std::array::from_fn(|i| {
                std::array::from_fn(|p| {
                    if i == 3 && p == 4 {
                        0.03125
                    } else if i == 3 && p == 5 {
                        -0.03125
                    } else {
                        0.02 + (p as f32) * 0.001
                    }
                })
            }),
        ),
        (
            "sub_quiet_and_signed_zero_triggers_replay",
            8.0,
            -0.0,
            9,
            std::array::from_fn(|i| {
                std::array::from_fn(|p| match (i, p) {
                    (0, 0) => -0.0,
                    (1, 2) => 1.0e-22,
                    (2, 5) => -9.9e-22,
                    (4, 7) => crate::denormal::QUIET_FLOOR_F32 * 0.125,
                    _ => 0.01 * ((i + p + 1) as f32),
                })
            }),
        ),
        (
            "pow2_f32_full_chunk_and_tail_matches_exact",
            8.0,
            0.25,
            64,
            std::array::from_fn(|i| {
                std::array::from_fn(|p| {
                    let s = ((i * 8 + p) as f32 + 1.0) * 0.0007;
                    if (i + p) % 3 == 0 { -s - 0.0002 } else { s }
                })
            }),
        ),
        (
            "pow2_f32_odd_remainder_and_sub_unit_scale",
            0.5,
            -0.125,
            13,
            std::array::from_fn(|i| {
                std::array::from_fn(|p| {
                    let s = ((i * 8 + p) as f32 + 3.0) * 0.0021;
                    if p % 2 == 0 { s } else { -s * 0.75 }
                })
            }),
        ),
        (
            "pow2_f32_non_f32_prev_uses_general_f64_path",
            8.0,
            0.1,
            16,
            std::array::from_fn(|i| std::array::from_fn(|p| 0.015 + ((i * 8 + p) as f32) * 0.0003)),
        ),
        (
            "zero_scale_guard_falls_back_cleanly",
            0.0,
            0.1,
            8,
            [[0.05; OVERSAMPLE_8X_FACTOR]; OVERSAMPLE_BLOCK_CHUNK],
        ),
    ];

    for &(label, scale, prev_init, n, ref up_buf) in cases {
        let mut spec_prev = prev_init;
        let mut exact_prev = prev_init;
        let mut spec_phase = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];
        let mut exact_phase = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];

        let max_up = up_buf[..n]
            .as_flattened()
            .iter()
            .fold(0.0_f32, |acc, &v| acc.max(v.abs()));
        shape_all_linear_to_phase_buf(up_buf, n, scale, max_up, &mut spec_prev, &mut spec_phase);
        shape_all_linear_to_phase_buf_exact(up_buf, n, scale, &mut exact_prev, &mut exact_phase);

        assert_eq!(
            spec_prev.to_bits(),
            exact_prev.to_bits(),
            "{label}: prev mismatch"
        );
        for p in 0..OVERSAMPLE_8X_FACTOR {
            for r in 0..PHASE_ROWS {
                assert_eq!(
                    spec_phase[p][r].to_bits(),
                    exact_phase[p][r].to_bits(),
                    "{label}: phase[{p}][{r}] mismatch"
                );
            }
        }
    }
}

#[test]
fn adaa_tile_block4_small_delta_mask_and_patching_match_scalar_bit_for_bit() {
    let shaper = TanhShaper;
    let row_start = PHASE_PAD + PHASE_HIST;
    for target_mask in 0_u8..16 {
        let mut driven = [0.0_f64; 1 + ADAA_TILE_SAMPLES];
        let mut ad = [0.0_f64; 1 + ADAA_TILE_SAMPLES];
        for (i, slot) in driven.iter_mut().enumerate() {
            *slot = 0.03 * (i as f64) * if i % 2 == 0 { 1.0 } else { -1.0 } + 0.17;
        }
        for b in 0..4 {
            if (target_mask & (1_u8 << b)) != 0 {
                let idx = b * 32 + b * 7 + 3;
                driven[idx + 1] = driven[idx] + 1.0e-7;
            }
        }
        for (dst, &d) in ad.iter_mut().zip(&driven) {
            *dst = shaper.antiderivative(d);
        }

        let mut phase_buf = [[0.0_f32; PHASE_ROWS]; OVERSAMPLE_8X_FACTOR];
        let mask = adaa_tile_block4_to_phase_buf(&driven, &ad, 4, &mut phase_buf, row_start);
        assert_eq!(mask, target_mask, "small_mask mismatch");
        if mask != 0 {
            patch_adaa_small_deltas_to_phase_cold(
                &shaper,
                &driven,
                4,
                mask,
                &mut phase_buf,
                row_start,
            );
        }

        for f in 0..ADAA_TILE_FRAMES {
            for (p, row) in phase_buf.iter().enumerate() {
                let idx = f * OVERSAMPLE_8X_FACTOR + p;
                let expected = flush_quiet(adaa_step(
                    &shaper,
                    driven[idx + 1],
                    ad[idx + 1],
                    driven[idx],
                    ad[idx],
                )) as f32;
                assert_eq!(
                    row[row_start + f].to_bits(),
                    expected.to_bits(),
                    "mask={target_mask:#06b} f={f} p={p}"
                );
            }
        }
    }
}

#[test]
fn nan_and_inf_never_take_all_linear_fast_path_in_sample_or_block() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct LinearCountingShaper {
        calls: AtomicUsize,
    }
    impl AdaaShaper for LinearCountingShaper {
        fn tag(&self) -> u8 {
            42
        }
        fn linear_limit(&self) -> f64 {
            1.0
        }
        fn value(&self, x: f64) -> f64 {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if x.is_finite() {
                x.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
        fn antiderivative(&self, x: f64) -> f64 {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if x.is_finite() {
                0.5 * x.clamp(-1.0, 1.0).powi(2)
            } else {
                0.0
            }
        }
    }

    let kernel = KaiserOversample8xKernel::shared();
    let sample_shaper = LinearCountingShaper {
        calls: AtomicUsize::new(0),
    };
    let mut os_sample = Oversampler8x::new();
    let _ = os_sample.process_sample(f64::NAN, 0.5, kernel, &sample_shaper);
    assert!(
        sample_shaper.calls.load(Ordering::Relaxed) > 0,
        "process_sample must not take frame_linear fast path on NaN"
    );

    let block_shaper = LinearCountingShaper {
        calls: AtomicUsize::new(0),
    };
    let mut os_block = Oversampler8x::new();
    let mut block = [0.1_f32; 8];
    block[3] = f32::NAN;
    os_block.process_block(&mut block, 0.5, kernel, &block_shaper);
    assert!(
        block_shaper.calls.load(Ordering::Relaxed) > 0,
        "process_block must not take all_linear fast path on NaN"
    );

    // Also verify max_abs_frame_8 does not drop NaN.
    let mut driven = [0.25_f64; OVERSAMPLE_8X_FACTOR];
    driven[5] = f64::NAN;
    assert!(kernels::max_abs_frame_8(0.1, &driven).is_nan());
}

// Compare each channel with an independently advanced processor. After
// diverging, identical inputs must still preserve different filter tails.
#[test]
fn matching_channels_share_shaping_only_while_their_histories_agree() {
    struct Counted(std::cell::Cell<usize>);
    impl AdaaShaper for Counted {
        fn tag(&self) -> u8 {
            TanhShaper.tag()
        }
        fn value(&self, x: f64) -> f64 {
            TanhShaper.value(x)
        }
        fn antiderivative(&self, x: f64) -> f64 {
            self.0.set(self.0.get() + 1);
            TanhShaper.antiderivative(x)
        }
    }
    let kernel = KaiserOversample8xKernel::shared();
    let mut scratch = Oversample8xScratch::new();
    let mut stages = [Oversampler8x::new(); 2];
    let mut reference = stages;
    for (n, split, shared) in [
        (64, false, true),
        (128, false, true),
        (65, true, false),
        (7, false, false),
        (256, false, false),
        (128, false, true),
    ] {
        let signal: Vec<_> = (0..n).map(|i| (i as f32 * 0.1).cos() * 0.8).collect();
        let mut left = signal.clone();
        let mut right = signal;
        if split {
            right[n - 1] *= -1.0;
        }
        let (mut l, mut r) = (left.clone(), right.clone());
        let oracle = Counted(std::cell::Cell::new(0));
        reference[0].process_block(&mut l, 2.4, kernel, &oracle);
        let one = oracle.0.get();
        reference[1].process_block(&mut r, 2.4, kernel, &oracle);
        let observed = Counted(std::cell::Cell::new(0));
        let [a, b] = &mut stages;
        Oversampler8x::process_stereo_block_with_scratch(
            [a, b],
            [&mut left, &mut right],
            2.4,
            kernel,
            &observed,
            &mut scratch,
        );
        for (x, y) in left.iter().chain(&right).zip(l.iter().chain(&r)) {
            assert_eq!(x.to_bits(), y.to_bits());
        }
        assert_eq!(stages, reference);
        assert!(one > 0);
        assert_eq!(
            observed.0.get(),
            if shared { one } else { oracle.0.get() },
            "{n} frames"
        );
    }
}
