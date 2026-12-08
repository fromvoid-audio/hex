use super::true_peak::{measure_true_peak_4x, measure_true_peak_4x_with_hook};
use super::*;

fn sine_stereo(sample_rate: u32, frames: usize, hz: f64, amplitude: f32) -> Vec<Frame> {
    (0..frames)
        .map(|i| {
            let s = ((2.0 * PI * hz * i as f64) / f64::from(sample_rate)).sin() as f32 * amplitude;
            [s, s]
        })
        .collect()
}

#[test]
fn peak_normalization_hits_target_and_reports_exact_gain() {
    let mut frames = sine_stereo(48_000, 4800, 1000.0, 0.25);
    let gain = apply_normalization(
        &mut frames,
        48_000,
        ExportNormalization::Peak { target_dbfs: -6.0 },
        &ExportControl::default(),
    )
    .unwrap();
    let expected_peak = db_to_linear(-6.0);
    let actual_peak = frames
        .iter()
        .flat_map(|f| [f[0].abs(), f[1].abs()])
        .fold(0.0_f32, f32::max);
    assert!((f64::from(actual_peak) - expected_peak).abs() < 1e-4);
    assert!((gain.db - (20.0 * gain.linear.log10())).abs() < 1e-12);
    assert!((gain.linear - expected_peak / 0.25).abs() < 1e-3);
}

#[test]
fn fractional_loudness_hops_include_the_last_sample_without_drift() {
    for rate in [11_025, 44_101, 48_000] {
        for last_hop in [4, 39, 100] {
            let end = rate * last_hop / 10;
            let start = rate * (last_hop - 4) / 10;
            let mut frames = vec![[0.0; 2]; end as usize];
            frames[end as usize - 1] = [1.0, 0.0];
            // Only the last complete window passes the absolute gate.
            let (mut shelf, mut hp) = k_weighting_filters(rate);
            let weighted = hp.process(shelf.process([1.0, 0.0]))[0];
            let expected = -0.691 + 10.0 * (weighted * weighted / f64::from(end - start)).log10();
            let actual = measure_integrated_lufs(&frames, rate, &ExportControl::default())
                .unwrap()
                .unwrap();
            assert!((actual - expected).abs() < 1e-10);
        }
    }
}

#[test]
fn loudness_normalization_hits_lufs_target_and_respects_peak_ceiling() {
    // ITU-R BS.1770-4 calibrates a stereo 1 kHz 0 dBFS sine to ~0.0 LUFS
    // (+0.65 dB K-weighting boost at 1 kHz cancels the -0.691 dB offset), so
    // amplitude 0.1 (-20 dBFS) measures ~ -20.04 LUFS.
    let mut frames = sine_stereo(48_000, 48_000, 1000.0, 0.1);
    let control = ExportControl::default();
    let initial_lufs = measure_integrated_lufs(&frames, 48_000, &control)
        .unwrap()
        .unwrap();
    assert!((initial_lufs - (-20.0)).abs() < 0.15, "got {initial_lufs}");

    let norm_control = ExportControl::default();
    let gain = apply_normalization(
        &mut frames,
        48_000,
        ExportNormalization::Loudness {
            target_lufs: -14.0,
            true_peak_ceiling_dbfs: Some(-1.0),
        },
        &norm_control,
    )
    .unwrap();
    let progress = norm_control.progress();
    assert_eq!(progress.processed_frames, progress.total_frames);
    // Peak, loudness and gain. The filter proves the ceiling cannot bind.
    assert_eq!(progress.processed_frames, 3 * 48_000);
    let after_lufs = measure_integrated_lufs(&frames, 48_000, &ExportControl::default())
        .unwrap()
        .unwrap();
    assert!((after_lufs - (-14.0)).abs() < 0.05, "got {after_lufs}");
    assert!((gain.db - (-14.0 - initial_lufs)).abs() < 1e-6);

    // Now push target to -1 LUFS with a -6 dBFS ceiling -> ceiling clamps gain.
    let mut clamped = sine_stereo(48_000, 48_000, 1000.0, 0.1);
    let clamped_gain = apply_normalization(
        &mut clamped,
        48_000,
        ExportNormalization::Loudness {
            target_lufs: -1.0,
            true_peak_ceiling_dbfs: Some(-6.0),
        },
        &ExportControl::default(),
    )
    .unwrap();
    let peak = clamped
        .iter()
        .flat_map(|f| [f[0].abs(), f[1].abs()])
        .fold(0.0_f32, f32::max);
    assert!((f64::from(peak) - db_to_linear(-6.0)).abs() < 1e-4);
    assert!(clamped_gain.db < 19.0);
}

#[test]
fn silence_never_modifies_samples_and_reports_unity_gain() {
    let mut silent = vec![[0.0, 0.0]; 48_000];
    for mode in [
        ExportNormalization::Peak { target_dbfs: -1.0 },
        ExportNormalization::Loudness {
            target_lufs: -14.0,
            true_peak_ceiling_dbfs: Some(-1.0),
        },
    ] {
        let gain =
            apply_normalization(&mut silent, 48_000, mode, &ExportControl::default()).unwrap();
        assert_eq!(gain, AppliedGain::UNITY);
        assert!(silent.iter().all(|&f| f == [0.0, 0.0]));
    }
}

#[test]
fn loudness_refuses_invalid_samples_in_short_full_and_partial_hops() {
    for length in [13, 24_001] {
        let mut frames = sine_stereo(48_000, length, 440.0, 0.25);
        for (pos, value) in [
            (0, f32::NAN),
            (length / 2, f32::INFINITY),
            (length - 1, f32::NEG_INFINITY),
        ] {
            let old = frames[pos][0];
            frames[pos][0] = value;
            assert!(measure_integrated_lufs(&frames, 48_000, &ExportControl::default()).is_err());
            frames[pos][0] = old;
        }
        assert!(
            measure_integrated_lufs(&frames, 48_000, &ExportControl::default())
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn nonbinding_ceiling_matches_full_measurement_without_an_extra_pass() {
    let frames = sine_stereo(48_000, 48_000, 1000.0, 0.5);
    let peak = scan_finite_peak(&frames).unwrap();
    let reference = ExportControl::default();
    let lufs = measure_integrated_lufs(&frames, 48_000, &reference)
        .unwrap()
        .unwrap();
    let true_peak = measure_true_peak_4x(&frames, f64::from(peak), &reference).unwrap();
    for (target_lufs, passes) in [(-30.0, 1), (-1.0, 2)] {
        let control = ExportControl::default();
        let actual = compute_normalization_gain_with_peak(
            &frames,
            48_000,
            ExportNormalization::Loudness {
                target_lufs,
                true_peak_ceiling_dbfs: Some(-6.0),
            },
            Some(peak),
            &control,
        )
        .unwrap();
        assert_eq!(
            actual.linear,
            db_to_linear(target_lufs - lufs).min(db_to_linear(-6.0) / true_peak)
        );
        assert_eq!(
            control.progress().processed_frames,
            passes * frames.len() as u64
        );
    }
}

#[test]
fn peak_ceiling_still_applies_to_a_transient_after_the_last_loudness_block() {
    let mut frames = vec![[0.0; 2]; 21_600];
    frames[21_000] = [1.0, -1.0];
    let control = ExportControl::default();
    assert_eq!(
        measure_integrated_lufs(&frames, 48_000, &control).unwrap(),
        None
    );
    let mode = |ceiling| ExportNormalization::Loudness {
        target_lufs: -14.0,
        true_peak_ceiling_dbfs: ceiling,
    };
    assert_eq!(
        apply_normalization(&mut frames, 48_000, mode(None), &control).unwrap(),
        AppliedGain::UNITY
    );
    let gain = apply_normalization(&mut frames, 48_000, mode(Some(-6.0)), &control).unwrap();
    assert!(gain.linear < 1.0);
    let peak = f64::from(scan_finite_peak(&frames).unwrap());
    let actual = measure_true_peak_4x(&frames, peak, &control).unwrap();
    assert!((actual - db_to_linear(-6.0)).abs() < 1e-6);
}

#[test]
fn invalid_options_are_refused() {
    assert!(
        ExportOptions {
            target_sample_rate: Some(1_000),
            normalization: ExportNormalization::Off,
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportNormalization::Peak { target_dbfs: 1.0 }
            .validate()
            .is_err()
    );
    assert!(
        ExportNormalization::Loudness {
            target_lufs: f64::NAN,
            true_peak_ceiling_dbfs: None,
        }
        .validate()
        .is_err()
    );
}

#[test]
fn source_and_converted_pcm_fill_only_complete_requested_windows() {
    let n = SRC_CANCEL_CHUNK_FRAMES;
    let control = ExportControl::default();
    let mut windows = Vec::new();
    let out = fill_pcm(n + 3, &control, |start, frames| {
        windows.push((start, frames.len()));
        frames.fill([start as f32; 2]);
        Ok(())
    })
    .unwrap();
    assert_eq!(windows, [(0, n), (n, 3)]);
    assert_eq!(out[n..], [[n as f32; 2]; 3]);
    let result = fill_pcm(n * 8, &control, |start, frames| {
        assert_eq!((start, frames.len()), (0, n));
        control.cancel();
        Ok(())
    });
    assert!(matches!(result, Err(ExportError::Cancelled)));
}

#[test]
fn conversion_budget_projects_output_before_rendering() {
    let limit = MAX_POST_PROCESSED_FRAMES as u64;
    assert!(plan_export_conversion(48000, 96000, limit / 2 + 1).is_err());
    let plan = plan_export_conversion(48000, 96000, limit / 2)
        .unwrap()
        .unwrap();
    assert_eq!(plan.output_frames(), limit);
    assert_eq!(plan.version(), ResampleVersion::V2);
    assert!(
        plan_export_conversion(48000, 48000, limit)
            .unwrap()
            .is_none()
    );
    assert!(plan_export_conversion(48000, 96000, 0).unwrap().is_none());
}

#[test]
fn resample_export_frames_honors_live_cancellation_mid_conversion() {
    let frames = sine_stereo(48_000, 40_000, 440.0, 0.25);
    let control = ExportControl::default();
    let mut chunks_completed = 0_usize;
    let plan = plan_export_conversion(48_000, 44_100, frames.len() as u64)
        .unwrap()
        .unwrap();
    let result = resample_export_frames(plan, frames, &control, |_| {
        chunks_completed += 1;
        control.cancel();
        Ok(())
    });
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(chunks_completed, 1);
}

#[test]
fn loudness_true_peak_ceiling_clamps_intersample_peaks_above_sample_peak() {
    // Fs/4 alternating pairs [+0.5, +0.5, -0.5, -0.5] have sample peak 0.5
    // (-6.02 dBFS) but 4x oversampled true peak ~0.707 (-3.01 dBTP).
    let pattern = [0.5_f32, 0.5, -0.5, -0.5];
    let mut frames: Vec<Frame> = (0..48_000)
        .map(|i| {
            let s = pattern[i % 4];
            [s, s]
        })
        .collect();
    let initial_tp = measure_true_peak_4x(&frames, 0.5, &ExportControl::default()).unwrap();
    assert!(
        initial_tp > 0.68,
        "expected ~0.707 true peak, got {initial_tp}"
    );

    apply_normalization(
        &mut frames,
        48_000,
        ExportNormalization::Loudness {
            target_lufs: -1.0,
            true_peak_ceiling_dbfs: Some(-6.0),
        },
        &ExportControl::default(),
    )
    .unwrap();
    let after_sample_peak = frames
        .iter()
        .flat_map(|f| [f[0].abs(), f[1].abs()])
        .fold(0.0_f64, |acc, s| acc.max(f64::from(s)));
    let after_true_peak =
        measure_true_peak_4x(&frames, after_sample_peak, &ExportControl::default()).unwrap();
    let ceiling = db_to_linear(-6.0);
    assert!(
        (after_true_peak - ceiling).abs() < 1e-3,
        "expected true peak near {ceiling}, got {after_true_peak}"
    );
    assert!(
        after_sample_peak < ceiling - 0.1,
        "sample peak {after_sample_peak} should be well below true-peak ceiling {ceiling}"
    );
}

#[test]
fn measure_integrated_lufs_and_true_peak_honor_mid_pass_cancellation() {
    let frames = sine_stereo(48_000, POST_CANCEL_CHUNK_FRAMES * 6, 1000.0, 0.25);

    let lufs_control = ExportControl::default();
    let mut lufs_chunks = 0_usize;
    let lufs_result =
        measure_integrated_lufs_with_hook(&frames, 48_000, &lufs_control, |chunk_index| {
            lufs_chunks += 1;
            if chunk_index == 0 {
                lufs_control.cancel();
            }
        });
    assert!(matches!(lufs_result, Err(ExportError::Cancelled)));
    assert_eq!(lufs_chunks, 1);
    assert_eq!(
        lufs_control.progress().processed_frames,
        POST_CANCEL_CHUNK_FRAMES as u64
    );
    assert_eq!(lufs_control.progress().total_frames, frames.len() as u64);

    let tp_control = ExportControl::default();
    let mut tp_chunks = 0_usize;
    let tp_result = measure_true_peak_4x_with_hook(&frames, 0.25, &tp_control, |chunk_index| {
        tp_chunks += 1;
        if chunk_index == 0 {
            tp_control.cancel();
        }
    });
    assert!(matches!(tp_result, Err(ExportError::Cancelled)));
    assert_eq!(tp_chunks, 1);
    assert_eq!(
        tp_control.progress().processed_frames,
        POST_CANCEL_CHUNK_FRAMES as u64
    );
    assert_eq!(tp_control.progress().total_frames, frames.len() as u64);

    let mut untouched = frames.clone();
    let pre_cancelled = ExportControl::default();
    pre_cancelled.cancel();
    let norm_result = apply_normalization(
        &mut untouched,
        48_000,
        ExportNormalization::Loudness {
            target_lufs: -14.0,
            true_peak_ceiling_dbfs: Some(-1.0),
        },
        &pre_cancelled,
    );
    assert!(matches!(norm_result, Err(ExportError::Cancelled)));
    assert_eq!(untouched, frames);
}

fn naive_true_peak_4x(frames: &[Frame], sample_peak: f64) -> f64 {
    if frames.len() < 2 {
        return sample_peak;
    }
    let phases: [[f64; 12]; 3] = std::array::from_fn(|p| {
        let frac = (p + 1) as f64 * 0.25;
        let mut taps = [0.0_f64; 12];
        let mut sum = 0.0_f64;
        for (j, tap) in taps.iter_mut().enumerate() {
            let t = (j as i32 - 5) as f64 - frac;
            let u = (t + 6.0) / 12.0;
            let window = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
            let sinc = (PI * t).sin() / (PI * t);
            let value = sinc * window;
            *tap = value;
            sum += value;
        }
        if sum != 0.0 {
            for tap in &mut taps {
                *tap /= sum;
            }
        }
        taps
    });
    let len = frames.len();
    let mut true_peak = sample_peak;
    for i in 0..len {
        for taps in &phases {
            let mut acc_l = 0.0_f64;
            let mut acc_r = 0.0_f64;
            for (j, &coeff) in taps.iter().enumerate() {
                let offset = j as isize - 5;
                let idx = i as isize + offset;
                if idx >= 0 && (idx as usize) < len {
                    let [l, r] = frames[idx as usize];
                    acc_l += f64::from(l) * coeff;
                    acc_r += f64::from(r) * coeff;
                }
            }
            true_peak = true_peak.max(acc_l.abs()).max(acc_r.abs());
        }
    }
    true_peak
}

#[test]
fn true_peak_4x_matches_naive_reference_bit_for_bit_across_edges_and_signals() {
    let cases: Vec<Vec<Frame>> = vec![
        {
            let mut frames = vec![[0.0; 2]; 160];
            frames[24..26].fill([f32::MAX, 0.0]);
            for (frame, tap) in frames[100..112]
                .iter_mut()
                .zip([-1, 1, -1, 1, -1, 1, 1, -1, 1, -1, 1, -1])
            {
                frame[1] = f32::MAX.copysign(tap as f32);
            }
            frames
        },
        // Short / edge-only buffers (len < 12, peaks at leading and trailing edges)
        vec![[0.9, -0.9], [0.9, 0.9]],
        vec![
            [0.1, -0.8],
            [0.9, 0.9],
            [-0.9, 0.2],
            [0.4, -0.4],
            [0.95, 0.95],
        ],
        (0..15)
            .map(|i| {
                let s = if i == 2 || i == 3 || i == 12 || i == 13 {
                    0.95
                } else {
                    -0.15
                };
                [s, -s * 0.7]
            })
            .collect(),
        // Dense inter-sample-overshooting multi-tone spanning multiple tiles & chunks
        (0..POST_CANCEL_CHUNK_FRAMES + 137)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                let l = 0.52 * (2.0 * PI * 997.0 * t).sin()
                    + 0.44 * (2.0 * PI * 11_800.0 * t + 0.7).sin();
                let r = 0.48 * (2.0 * PI * 1_231.0 * t + 0.4).sin()
                    + 0.48 * (2.0 * PI * 12_000.0 * t + 0.8).sin();
                [l as f32, r as f32]
            })
            .collect(),
        // Dynamic sparse-transient signal exercising tile skips + channel-asymmetric peaks
        (0..POST_CANCEL_CHUNK_FRAMES + 211)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                let body = 0.05 * (2.0 * PI * 310.0 * t).sin();
                let burst_l = if (1020..1030).contains(&i) {
                    if i % 2 == 0 { 0.85 } else { -0.85 }
                } else {
                    0.0
                };
                let burst_r = if (3500..3512).contains(&i) {
                    if i % 4 < 2 { 0.92 } else { -0.92 }
                } else {
                    0.0
                };
                [(body + burst_l) as f32, (body + burst_r) as f32]
            })
            .collect(),
        // Tiny near-subnormal signal verifying margin scaling
        (0..256)
            .map(|i| {
                let s = 1.0e-12 * ((i as f64) * 1.1).sin();
                [s as f32, -s as f32]
            })
            .collect(),
    ];

    for (case_idx, frames) in cases.iter().enumerate() {
        let sample_peak = frames
            .iter()
            .flat_map(|&[l, r]| [f64::from(l).abs(), f64::from(r).abs()])
            .fold(0.0_f64, f64::max);
        let expected = naive_true_peak_4x(frames, sample_peak);
        let actual = measure_true_peak_4x(frames, sample_peak, &ExportControl::default()).unwrap();
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "case {case_idx}: actual={actual} expected={expected}"
        );
    }
}

#[test]
fn scan_finite_peak_and_apply_gain_match_scalar_bit_for_bit() {
    for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 33, 131] {
        let frames: Vec<Frame> = (0..len)
            .map(|i| {
                if i == 0 {
                    [-0.0_f32, 0.0_f32]
                } else if i % 9 == 0 {
                    [f32::from_bits(1), -f32::from_bits(1)]
                } else {
                    let a = ((i as f32) * 0.37).sin() * 0.91;
                    let b = -((i as f32) * 0.61).cos() * 0.97;
                    [a, b]
                }
            })
            .collect();
        let expected_peak = frames
            .iter()
            .flat_map(|&[l, r]| [l.abs(), r.abs()])
            .fold(0.0_f32, f32::max);
        let actual_peak = scan_finite_peak(&frames).expect("finite frames");
        assert_eq!(actual_peak.to_bits(), expected_peak.to_bits(), "len={len}");

        let linear = 0.713_921_45_f64;
        let mut out = vec![[0.0_f32; 2]; len];
        apply_gain_into(&frames, &mut out, linear);
        let mut in_place = frames.clone();
        apply_gain_in_place(&mut in_place, linear);
        for (i, &[l, r]) in frames.iter().enumerate() {
            let exp = [
                (f64::from(l) * linear) as f32,
                (f64::from(r) * linear) as f32,
            ];
            assert_eq!(
                out[i][0].to_bits(),
                exp[0].to_bits(),
                "out L len={len} i={i}"
            );
            assert_eq!(
                out[i][1].to_bits(),
                exp[1].to_bits(),
                "out R len={len} i={i}"
            );
            assert_eq!(
                in_place[i][0].to_bits(),
                exp[0].to_bits(),
                "in_place L len={len} i={i}"
            );
            assert_eq!(
                in_place[i][1].to_bits(),
                exp[1].to_bits(),
                "in_place R len={len} i={i}"
            );
        }
    }

    // Both NaN signs and payloads must outrank even the largest finite magnitude.
    assert_eq!(scan_finite_peak(&[[-f32::MAX, -0.0]]).unwrap(), f32::MAX);
    for bad in [
        f32::NAN,
        f32::from_bits(0xff80_0001),
        f32::from_bits(0x7fff_ffff),
        f32::INFINITY,
        f32::NEG_INFINITY,
    ] {
        for pos in [0usize, 7, 8, 17] {
            let mut frames = vec![[f32::MAX, -f32::MAX]; 19];
            frames[pos][pos % 2] = bad;
            assert!(
                scan_finite_peak(&frames).is_err(),
                "must reject {bad:?} at frame {pos}"
            );
        }
    }
}

#[test]
fn a_late_peak_that_would_overflow_is_rejected_before_applying_gain() {
    let mut frames = sine_stereo(48_000, 21_600, 1000.0, 0.01);
    frames[21_000] = [0.0, -f32::MAX];
    let before = frames.clone();
    let control = ExportControl::default();
    let mode = |ceiling| ExportNormalization::Loudness {
        target_lufs: -14.0,
        true_peak_ceiling_dbfs: ceiling,
    };
    assert!(matches!(
        apply_normalization(&mut frames, 48_000, mode(None), &control),
        Err(ExportError::Invalid(
            "normalization would overflow a sample"
        ))
    ));
    assert_eq!(frames, before);
    apply_normalization(&mut frames, 48_000, mode(Some(-6.0)), &control).unwrap();
    assert!(scan_finite_peak(&frames).unwrap() <= db_to_linear(-6.0) as f32);
}

#[test]
fn measure_integrated_lufs_rejects_sub_nyquist_sample_rates() {
    let frames = vec![[0.5_f32, 0.5_f32]; 64];
    let control = ExportControl::default();
    for rate in [1_u32, 1_000, 3_363, MIN_TARGET_SAMPLE_RATE - 1] {
        assert!(
            matches!(
                measure_integrated_lufs(&frames, rate, &control),
                Err(ExportError::Invalid(_))
            ),
            "expected sub-Nyquist rate {rate} Hz to be rejected"
        );
    }
}
