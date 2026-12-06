use super::*;

#[test]
fn short_bins_check_cancellation_in_bounded_groups() {
    let bins = 2048;
    for width in [1, 4, 16] {
        let frames = bins * width;
        let audio = Audio::new(48_000, vec![[0.25, -0.5]; frames]).unwrap();
        let mut polls = 0;
        let wave = summarize_with_cancel(&audio, bins, || {
            polls += 1;
            false
        })
        .unwrap();
        assert_eq!(wave.bins().len(), bins);
        assert!(
            polls >= frames.div_ceil(1024),
            "only {polls} checks for {frames} frames"
        );
        assert!(
            polls <= bins / 32 + 3,
            "{polls} checks for {bins} short bins"
        );
        let mut remaining = polls / 2;
        assert!(matches!(
            summarize_with_cancel(&audio, bins, || {
                remaining -= 1;
                remaining == 0
            }),
            Err(ImportError::Cancelled)
        ));
    }
}

#[test]
fn peak_scan_cancellation_interrupts_one_large_bin() {
    let frames = vec![[0.25, -0.5]; 4 * crate::CANCEL_CHECK_FRAMES + 7];
    let cancel = AtomicBool::new(false);
    let mut checks = 0;
    let result = summarize_slice_with_check(&frames, 1, || {
        checks += 1;
        // Entry, bin and two scan windows have been admitted. Cancel at
        // the next window, independently of thread scheduling or clocks.
        if checks == 5 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        crate::cancelled(&cancel)
    });
    assert!(matches!(result, Err(ImportError::Cancelled)));
    assert_eq!(checks, 5, "no partial result or further scan after refusal");

    let audio = Audio::new(48_000, frames).unwrap();
    assert!(matches!(
        summarize_peaks_cancellable(&audio, 1, &cancel),
        Err(ImportError::Cancelled)
    ));
    assert!(matches!(
        summarize_cancellable(&audio, 1, &cancel),
        Err(ImportError::Cancelled)
    ));
}

#[test]
fn uninterrupted_cancellable_peaks_preserve_bits_and_range_queries() {
    let mut frames = vec![[-0.0, 0.0]; 2 * crate::CANCEL_CHECK_FRAMES + 7];
    frames[crate::CANCEL_CHECK_FRAMES - 1] = [0.75, -0.5];
    frames[crate::CANCEL_CHECK_FRAMES] = [-0.25, 0.875];
    *frames.last_mut().unwrap() = [1.0, -1.0];
    let audio = Audio::new(48_000, frames).unwrap();
    let cancel = AtomicBool::new(false);
    let bits = |peaks: Option<[Peak; 2]>| {
        peaks.map(|peaks| peaks.map(|peak| (peak.min.to_bits(), peak.max.to_bits())))
    };
    for bins in [1, 17, 4096, MAX_BINS] {
        let expected = summarize_peaks(&audio, bins).unwrap();
        let actual = summarize_peaks_cancellable(&audio, bins, &cancel).unwrap();
        assert_eq!(actual.source_frames, audio.frames().len());
        assert_eq!(actual.bins.len(), expected.bins.len());
        assert!(actual.samples.is_none());
        for (&actual, &expected) in actual.bins.iter().zip(&expected.bins) {
            assert_eq!(bits(Some(actual)), bits(Some(expected)));
        }
        for (start, end) in [
            (0, 1),
            (
                crate::CANCEL_CHECK_FRAMES - 1,
                crate::CANCEL_CHECK_FRAMES + 1,
            ),
            (0, audio.frames().len()),
        ] {
            assert_eq!(
                bits(actual.peaks_for_frames(start, end)),
                bits(expected.peaks_for_frames(start, end))
            );
        }
    }
}

#[test]
fn cancellable_resident_summary_retains_exact_pcm_and_stereo_energy() {
    let audio = Audio::new(44_100, vec![[0.0, 0.0], [0.125, -0.5], [-0.75, 1.0]]).unwrap();
    let result = summarize_cancellable(&audio, 1, &AtomicBool::new(false)).unwrap();
    let expected = summarize(&audio, 1).unwrap();
    assert!(result.shares_audio_with(&audio));
    assert!(!result.has_identical_channels());
    assert_eq!(result.bins, expected.bins);
    assert_eq!(result.rms_for_frames(0, 3), expected.rms_for_frames(0, 3));
    assert_eq!(
        result.bounded_exact_peaks_for_frames(1, 2, 1),
        Some([
            Peak {
                min: 0.125,
                max: 0.125
            },
            Peak {
                min: -0.5,
                max: -0.5
            }
        ])
    );
}

#[test]
fn repeated_summary_matches_materialized_loop_without_copying_pcm() {
    let root: Vec<_> = (0..97)
        .map(|i| [((i * 37) % 53) as f32, -(((i * 29) % 41) as f32)])
        .collect();
    let audio = Audio::new(48_000, root.clone()).unwrap();
    let repeat = Repeat {
        offset: 11,
        period: 60,
        phase: 17,
    };
    let frames = 1_013;
    let tiled: Vec<_> = (0..frames)
        .map(|f| root[repeat.offset + (repeat.phase + f) % repeat.period])
        .collect();
    let expected = summarize(&Audio::new(48_000, tiled).unwrap(), 37).unwrap();
    let actual = summarize_repeated(&audio, repeat, frames, 37).unwrap();
    assert_eq!(actual.source_frames, frames);
    assert_eq!(actual.bins, expected.bins);
    for (start, end) in [(0, 5), (55, 70), (1_000, 1_013), (40, 900), (0, frames)] {
        assert_eq!(
            actual.peaks_for_frames(start, end),
            expected.peaks_for_frames(start, end),
            "{start}..{end}"
        );
        assert_eq!(
            actual.bounded_exact_peaks_for_frames(start, end, 64),
            expected.bounded_exact_peaks_for_frames(start, end, 64),
            "exact {start}..{end}"
        );
    }
    // Loop geometry is part of identity; plain root reuse never matches it.
    assert!(actual.shares_repeat_with(&audio, repeat, frames));
    assert!(!actual.shares_repeat_with(
        &audio,
        Repeat {
            phase: 18,
            ..repeat
        },
        frames
    ));
    assert!(!actual.shares_repeat_with(&audio, repeat, frames - 1));
    assert!(!actual.shares_audio_with(&audio));
    for invalid in [
        Repeat {
            period: 0,
            ..repeat
        },
        Repeat {
            phase: 60,
            ..repeat
        },
        Repeat {
            offset: 38,
            ..repeat
        },
    ] {
        assert!(summarize_repeated(&audio, invalid, frames, 37).is_err());
    }
    assert!(summarize_repeated(&audio, repeat, 0, 37).is_err());
}

#[test]
fn long_repeated_summary_queries_the_cycle_with_phase_and_wrap() {
    let mut pcm = vec![[0.0, 0.0]; 16_020];
    pcm[10 + 2_010] = [1.0, -0.75];
    pcm[10 + 15_990] = [-0.25, 0.5];
    let audio = Audio::new(48_000, pcm).unwrap();
    let repeat = Repeat {
        offset: 10,
        period: 16_000,
        phase: 100,
    };
    let waveform = summarize_repeated(&audio, repeat, 8_000_000, 1_024).unwrap();
    assert!(waveform.is_repeated());
    let zero = [Peak { min: 0.0, max: 0.0 }; 2];
    for cycle in [0, 249, 498] {
        let start = cycle * repeat.period;
        assert_eq!(
            waveform.peaks_for_frames(start + 6_000, start + 10_097),
            Some(zero)
        );
        let peak = waveform
            .peaks_for_frames(start + 1_900, start + 2_060)
            .unwrap();
        assert_eq!(peak[0].max, 1.0);
        assert_eq!(peak[1].min, -0.75);
        let seam = waveform
            .peaks_for_frames(start + 15_800, start + 16_100)
            .unwrap();
        assert_eq!(seam[0].min, -0.25);
        assert_eq!(seam[1].max, 0.5);
    }
    assert!(
        waveform.cached_bin_count() > waveform.bins.len() * 2,
        "both pyramids count toward retained budget"
    );
}

#[test]
fn bounded_exact_peaks_respect_residency_limits_and_ranges() {
    let mut frames = vec![[0.0, 0.0]; 1_000];
    frames[300] = [0.75, -0.5];
    let audio = Audio::new(48_000, frames).unwrap();
    let resident = summarize(&audio, 1).unwrap();
    let peak_only = summarize_peaks(&audio, 1).unwrap();
    let zero = [Peak { min: 0.0, max: 0.0 }; 2];
    assert_eq!(resident.exact_peaks_for_frames(200, 300, 100), Some(zero));
    assert_eq!(resident.exact_peaks_for_frames(200, 301, 100), None);
    assert_eq!(
        resident.exact_peaks_for_frames(300, 301, 1).unwrap()[0].max,
        0.75
    );
    assert_eq!(
        resident.exact_peaks_for_frames(900, usize::MAX, 100),
        Some(zero)
    );
    assert_eq!(resident.exact_peaks_for_frames(1_000, 1_001, 100), None);
    assert_eq!(peak_only.exact_peaks_for_frames(200, 300, 100), None);
}

#[test]
fn bounded_hierarchy_matches_pcm_for_partial_and_whole_bins() {
    let frames: Vec<_> = (0..257)
        .map(|i| [((i * 37) % 97) as f32, -(((i * 29) % 89) as f32)])
        .collect();
    let audio = Audio::new(48_000, frames).unwrap();
    let resident = summarize(&audio, 17).unwrap();
    let peak_only = summarize_peaks(&audio, 17).unwrap();
    for start in 0..257 {
        for end in (start + 1)..=257 {
            assert_eq!(
                resident.bounded_exact_peaks_for_frames(start, end, 64),
                resident.exact_peaks_for_frames(start, end, 257),
                "range {start}..{end}"
            );
        }
    }
    // The first bin contains 16 frames. Aligned whole bins need no PCM
    // boundary reads; a partial range must respect the supplied budget.
    assert!(resident.bounded_exact_peaks_for_frames(0, 16, 0).is_some());
    assert!(resident.bounded_exact_peaks_for_frames(1, 31, 1).is_none());
    assert!(
        peak_only
            .bounded_exact_peaks_for_frames(0, 16, 64)
            .is_none()
    );
    let mut malformed = resident.clone();
    malformed.bins.clear();
    assert!(
        malformed
            .bounded_exact_peaks_for_frames(0, 16, 64)
            .is_none()
    );
}

#[test]
#[ignore = "manual optimized waveform query comparison"]
fn event_detail_query_profile() {
    use std::{hint::black_box, time::Instant};
    let frames: Vec<_> = (0..4_194_000)
        .map(|i| {
            let v = ((i % 257) as f32 / 128.0) - 1.0;
            [v, -v]
        })
        .collect();
    let audio = Audio::new(48_000, frames).unwrap();
    let waveform = summarize(&audio, 1_024).unwrap();
    let run = |exact: bool| {
        let start = Instant::now();
        for _ in 0..50 {
            for column in 0..2_000 {
                let left = column * 2_097;
                let right = left + 2_097;
                let peaks = if exact {
                    waveform.bounded_exact_peaks_for_frames(left, right, 2_097)
                } else {
                    waveform.peaks_for_frames(left, right)
                };
                black_box(peaks);
            }
        }
        start.elapsed()
    };
    // Warm both paths; each pass queries 4,194,000 frames.
    black_box(run(false));
    black_box(run(true));
    println!(
        "summary={:?} exact={:?} passes=50 frames_per_pass=4194000 columns=2000",
        run(false),
        run(true)
    );
}
#[test]
fn nondivisible_source_keeps_every_transient_and_stereo_extrema() {
    let audio = Audio::new(
        48_000,
        vec![
            [0.5, -0.5],
            [-0.8, 0.2],
            [0.0, 0.9],
            [2.0, -2.0],
            [-0.2, 0.1],
        ],
    )
    .unwrap();
    let waveform = summarize(&audio, 2).unwrap();
    assert_eq!(waveform.source_frames, 5);
    assert_eq!(
        waveform.bins,
        vec![
            [
                Peak {
                    min: -0.8,
                    max: 0.5
                },
                Peak {
                    min: -0.5,
                    max: 0.9
                }
            ],
            [
                Peak {
                    min: -0.2,
                    max: 2.0
                },
                Peak {
                    min: -2.0,
                    max: 0.1
                }
            ],
        ]
    );
}
#[test]
fn detailed_browser_summary_keeps_impulses_and_releases_pcm() {
    let mut frames = vec![[0.125, -0.25]; 8195];
    frames[4097] = [-1.0, 0.875];
    frames[8194] = [0.75, -0.9];
    let audio = Audio::new(48_000, frames).unwrap();
    let summary = summarize_peaks(&audio, 4096).unwrap();
    assert_eq!(summary.bins.len(), 4096);
    assert!(
        summary.samples.is_none(),
        "browser cache must not retain decoded PCM"
    );
    assert!(!summary.shares_audio_with(&audio));
    assert_eq!(
        summary.peaks_for_frames(4097, 4098),
        Some([
            Peak {
                min: -1.0,
                max: 0.125
            },
            Peak {
                min: -0.25,
                max: 0.875
            }
        ])
    );
    assert_eq!(
        summary.peaks_for_frames(8193, 8195),
        Some([
            Peak {
                min: 0.125,
                max: 0.75
            },
            Peak {
                min: -0.9,
                max: -0.25
            }
        ])
    );
    drop(audio);
    assert_eq!(
        summary.peaks_for_frames(0, 2),
        Some([
            Peak {
                min: 0.125,
                max: 0.125
            },
            Peak {
                min: -0.25,
                max: -0.25
            }
        ])
    );
    let silence = Audio::new(8000, vec![[0.0; 2]; 3]).unwrap();
    let tiny = summarize_peaks(&silence, 4096).unwrap();
    assert_eq!(tiny.bins.len(), 3);
    assert_eq!(
        tiny.peaks_for_frames(0, 3),
        Some([Peak { min: 0.0, max: 0.0 }; 2])
    );
}

#[test]
fn tiny_sources_and_limits_are_explicit() {
    let audio = Audio::new(48_000, vec![[0.25, -0.25]]).unwrap();
    assert_eq!(summarize(&audio, 1024).unwrap().bins.len(), 1);
    assert!(summarize(&audio, 0).is_err());
    assert!(summarize(&audio, MAX_BINS + 1).is_err());
}
#[test]
fn cached_range_tree_matches_direct_signed_extrema_for_odd_leaf_counts() {
    let bins: Vec<_> = (0..97)
        .map(|i| {
            let x = ((i * 37) % 97) as f32 / 97.0;
            [
                Peak {
                    min: -x,
                    max: x / 2.0,
                },
                Peak {
                    min: -x / 3.0,
                    max: x,
                },
            ]
        })
        .collect();
    let waveform = Waveform::from_peaks(97, bins.clone()).expect("cache");
    for start in 0..97 {
        for end in start + 1..=97 {
            let mut expected = bins[start];
            for bin in &bins[start + 1..end] {
                merge(&mut expected, *bin);
            }
            assert_eq!(waveform.peaks_for_frames(start, end), Some(expected));
        }
    }
    assert!(waveform.peaks_for_frames(97, usize::MAX).is_none());
    assert!(waveform.cached_bin_count() <= 2 * 97 + 16);
}

#[test]
fn evenly_grouped_peaks_match_disjoint_base_bins() {
    let frames: Vec<_> = (0..24).map(|i| [(i % 7) as f32, -(i as f32)]).collect();
    let audio = Audio::new(48_000, frames).unwrap();
    let waveform = summarize(&audio, 24).unwrap();
    for count in [24, 12, 6, 3] {
        let cached = waveform.evenly_grouped_peaks(count).unwrap();
        assert_eq!(cached.len(), count);
        for (peak, range) in cached.iter().zip(waveform.bins().chunks_exact(24 / count)) {
            let mut expected = range[0];
            for &bin in &range[1..] {
                merge(&mut expected, bin);
            }
            assert_eq!(*peak, expected);
        }
    }
    for count in [0, 1, 5, 8, 25, usize::MAX] {
        assert!(waveform.evenly_grouped_peaks(count).is_none());
    }
}

#[test]
fn deep_zoom_reads_real_samples_without_bleeding_neighboring_transients() {
    let mut frames = vec![[0.0; 2]; 257];
    frames[10] = [-1.0, 0.75];
    let audio = Audio::new(48_000, frames).expect("audio");
    let waveform = summarize(&audio, 2).expect("summary");
    assert_eq!(
        waveform.peaks_for_frames(10, 11),
        Some([
            Peak {
                min: -1.0,
                max: -1.0
            },
            Peak {
                min: 0.75,
                max: 0.75
            }
        ])
    );
    assert_eq!(
        waveform.peaks_for_frames(11, 12),
        Some([Peak { min: 0.0, max: 0.0 }; 2])
    );
    let full = waveform.peaks_for_frames(0, 257).expect("overview");
    assert_eq!(full[0].min, -1.0);
    assert_eq!(full[1].max, 0.75);
}

#[test]
fn peak_fixture_validation_refuses_invalid_numbers_and_extents() {
    assert!(Waveform::from_peaks(0, Vec::new()).is_err());
    assert!(
        Waveform::from_peaks(
            1,
            vec![
                [Peak {
                    min: f32::NAN,
                    max: 1.0
                }; 2]
            ]
        )
        .is_err()
    );
    assert!(
        Waveform::from_peaks(
            1,
            vec![
                [Peak {
                    min: 1.0,
                    max: -1.0
                }; 2]
            ]
        )
        .is_err()
    );
}

#[test]
fn rms_pyramid_merges_accurately_and_accounts_for_fifty_percent_memory_growth() {
    // Non-power-of-two frame count (1,003) and bin count (19) with asymmetric stereo.
    let mut frames = Vec::with_capacity(1_003);
    for i in 0..1_003 {
        let t = i as f32 * 0.07;
        let left = (t.sin() * 0.8).clamp(-1.0, 1.0);
        let right = if i < 400 { 0.25 } else { -0.6 };
        frames.push([left, right]);
    }
    let audio = Audio::new(48_000, frames.clone()).unwrap();
    let summary = summarize(&audio, 19).unwrap();

    // Direct RMS over full extent vs pyramid merge.
    let direct_rms = |start: usize, end: usize| -> [f32; 2] {
        let mut sq = [0.0_f64; 2];
        for frame in &frames[start..end] {
            sq[0] += f64::from(frame[0]).powi(2);
            sq[1] += f64::from(frame[1]).powi(2);
        }
        let n = (end - start) as f64;
        [(sq[0] / n).sqrt() as f32, (sq[1] / n).sqrt() as f32]
    };

    let full = summary.rms_for_frames(0, 1_003).expect("full rms");
    let expected_full = direct_rms(0, 1_003);
    assert!((full[0] - expected_full[0]).abs() < 1e-4);
    assert!((full[1] - expected_full[1]).abs() < 1e-4);

    // Exact deep-zoom query (<= 64 frames).
    let detail = summary.rms_for_frames(100, 140).expect("detail rms");
    let expected_detail = direct_rms(100, 140);
    assert!((detail[0] - expected_detail[0]).abs() < 1e-5);
    assert!((detail[1] - expected_detail[1]).abs() < 1e-5);

    // Peak-only summary reports None for RMS and 16 bytes/bin; RMS summary reports 24 bytes/bin (+50%).
    let peak_only = Waveform::from_peaks(1_003, summary.bins().to_vec()).unwrap();
    assert_eq!(peak_only.rms_for_frames(0, 1_003), None);
    assert_eq!(
        peak_only.summary_bytes().unwrap(),
        peak_only.cached_bin_count() * 16
    );
    assert_eq!(
        summary.summary_bytes().unwrap(),
        summary.cached_bin_count() * 24
    );
}

#[test]
fn repeated_summary_multi_and_sub_period_match_materialized_peaks_and_rms() {
    let root: Vec<[f32; 2]> = (0..180)
        .map(|i| {
            let t = i as f32 * 0.13;
            [
                (t.sin() * 0.75).clamp(-1.0, 1.0),
                (t.cos() * -0.6).clamp(-1.0, 1.0),
            ]
        })
        .collect();
    let audio = Audio::new(48_000, root.clone()).unwrap();
    let repeat = Repeat {
        offset: 13,
        period: 127,
        phase: 59,
    };
    // Exercise multi-period (exact & remainder), sub-period tree, and single-bin paths.
    for (frames, bins) in [(2_540, 5), (2_500, 7), (2_500, 64), (300, 1)] {
        let tiled: Vec<[f32; 2]> = (0..frames)
            .map(|f| root[repeat.offset + (repeat.phase + f) % repeat.period])
            .collect();
        let expected = summarize(&Audio::new(48_000, tiled).unwrap(), bins).unwrap();
        let actual = summarize_repeated(&audio, repeat, frames, bins).unwrap();
        assert_eq!(actual.bins, expected.bins, "frames={frames} bins={bins}");
        let actual_rms = actual.rms_bins.as_ref().unwrap();
        let expected_rms = expected.rms_bins.as_ref().unwrap();
        assert_eq!(actual_rms.len(), expected_rms.len());
        for (idx, (a, e)) in actual_rms.iter().zip(expected_rms).enumerate() {
            assert!(
                (a[0] - e[0]).abs() < 1e-6 && (a[1] - e[1]).abs() < 1e-6,
                "rms_bin[{idx}] frames={frames} bins={bins}: {a:?} vs {e:?}"
            );
        }
        // Deep-zoom (<= 64 frames) reads exact retained PCM on both summaries.
        for &(s, e) in &[(0, 31), (100, 150), (frames - 19, frames)] {
            assert_eq!(
                actual.peaks_for_frames(s, e),
                expected.peaks_for_frames(s, e),
                "peaks {s}..{e} frames={frames} bins={bins}"
            );
            let ar = actual.rms_for_frames(s, e).unwrap();
            let er = expected.rms_for_frames(s, e).unwrap();
            assert!(
                (ar[0] - er[0]).abs() < 1e-5 && (ar[1] - er[1]).abs() < 1e-5,
                "rms {s}..{e} frames={frames} bins={bins}: {ar:?} vs {er:?}"
            );
        }
        if frames % repeat.period == 0 {
            let ar = actual.rms_for_frames(0, frames).unwrap();
            let er = expected.rms_for_frames(0, frames).unwrap();
            assert!(
                (ar[0] - er[0]).abs() < 1e-5 && (ar[1] - er[1]).abs() < 1e-5,
                "full rms frames={frames} bins={bins}: {ar:?} vs {er:?}"
            );
        }
    }
}

#[test]
fn fast_div_and_bin_layout_match_exact_integer_division() {
    use super::scan::{BinLayout, FastDiv};

    for divisor in [
        1_usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 117, 468, 469, 1024, 65_537,
    ] {
        let max_n = divisor.saturating_mul(500).saturating_add(divisor - 1);
        let fast = FastDiv::new(divisor, max_n);
        for n in [
            0,
            1,
            divisor.saturating_sub(1),
            divisor,
            divisor + 1,
            divisor * 2 - 1,
            divisor * 2,
            max_n / 2,
            max_n.saturating_sub(1),
            max_n,
        ] {
            assert_eq!(fast.div(n), n / divisor, "n={n} d={divisor}");
        }
    }
    // Large synthetic extent (>= 2^63) uses exact fallback without overflow.
    let huge = BinLayout::new(usize::MAX, 17);
    let width = usize::MAX / 17;
    let extra = usize::MAX % 17;
    let wide_frames = (width + 1).saturating_mul(extra);
    for frame in [
        0,
        1,
        wide_frames.saturating_sub(1),
        wide_frames,
        usize::MAX - 1,
    ] {
        let expected = if frame < wide_frames {
            frame / (width + 1)
        } else {
            extra + (frame - wide_frames) / width
        };
        assert_eq!(huge.bin_at(frame), expected, "huge frame={frame}");
    }
}

#[test]
fn vectorized_peak_scan_and_summary_validation_cover_remainders_and_non_finite_inputs() {
    // Exercise every remainder mod 8 and mod 2 in `scan_peaks_slice`.
    for len in 1..=25_usize {
        let frames: Vec<[f32; 2]> = (0..len)
            .map(|i| {
                let x = ((i * 29) % 19) as f32 - 9.0;
                let y = 7.0 - ((i * 13) % 17) as f32;
                [x / 10.0, y / 10.0]
            })
            .collect();
        let mut expected = [
            Peak {
                min: frames[0][0],
                max: frames[0][0],
            },
            Peak {
                min: frames[0][1],
                max: frames[0][1],
            },
        ];
        for &f in &frames[1..] {
            expected[0].min = expected[0].min.min(f[0]);
            expected[0].max = expected[0].max.max(f[0]);
            expected[1].min = expected[1].min.min(f[1]);
            expected[1].max = expected[1].max.max(f[1]);
        }
        assert_eq!(scan_peaks_slice(&frames), Some(expected), "len={len}");
    }
    assert_eq!(scan_peaks_slice(&[]), None);

    // Non-finite samples in any bin must be rejected; large finite samples stay finite.
    for bad_pos in [0_usize, 13, 36] {
        for bad_val in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut frames = vec![[0.25_f32, -0.25_f32]; 37];
            frames[bad_pos][bad_pos % 2] = bad_val;
            assert!(
                summarize_slice_with_check(&frames, 19, || Ok(())).is_err(),
                "expected rejection for bad_val={bad_val:?} at {bad_pos}"
            );
        }
    }
}

#[test]
fn preview_scans_peaks_and_rms_and_preserves_source_bins_at_converted_lengths() {
    let cancel = AtomicBool::new(false);
    for stereo in [false, true] {
        let mut frames = vec![[0.25, 0.25]; crate::CANCEL_CHECK_FRAMES + 13];
        frames[8] = [-1.0, -1.0];
        frames[9] = [1.0, 1.0];
        if stereo {
            frames[10] = [-0.0, 0.0];
        }
        let audio = Audio::new(48_000, frames).unwrap();
        for extent in [1, 97, 2 * audio.frames().len()] {
            let old = summarize_peaks_cancellable(&audio, 4096.min(extent), &cancel).unwrap();
            let new = summarize_preview(&audio, extent, 4096, &cancel).unwrap();
            assert_eq!(new.bins, old.bins);
            assert_eq!(new.identical_channels, !stereo);
            assert_eq!(new.source_frames, extent);
            assert!(new.rms_bins.is_some() && new.samples.is_none());
            assert_eq!(
                new.rms_bins.as_ref().map(Vec::len),
                old.rms_bins.as_ref().map(Vec::len)
            );
        }
        assert!(matches!(
            summarize_preview(&audio, 1, 1, &AtomicBool::new(true)),
            Err(ImportError::Cancelled)
        ));
    }
}

#[test]
fn preview_maps_playback_ranges_to_source_bins_without_moving_transients() {
    let mut pcm = vec![[0.0; 2]; 8192];
    pcm[4096] = [1.0; 2];
    let audio = Audio::new(48_000, pcm).unwrap();
    for extent in [6144, 8192, 10240] {
        let summary = summarize_preview(&audio, extent, 4096, &AtomicBool::new(false)).unwrap();
        let mid = extent / 2;
        let peak = |a, b| summary.peaks_for_frames(a, b).unwrap()[0].max;
        assert_eq!(peak(0, mid), 0.0);
        assert_eq!(peak(mid, mid + 1), 1.0);
        assert_eq!(peak(mid + 3, extent), 0.0);
        assert_eq!(peak(0, extent), 1.0);
    }
}

#[test]
fn invalid_peak_blocks_leave_the_partial_summary_unchanged() {
    let mut summary = PeakBuilder::new(4, 4, 1).unwrap();
    summary.observe(&[[0.; 2]]).unwrap();
    assert!(summary.observe(&[[1.; 2], [f32::INFINITY; 2]]).is_err());
    assert_eq!(summary.processed(), 1);
    summary.observe(&[[0.; 2]; 3]).unwrap();
    assert_eq!(summary.finish().unwrap().bins()[0][0].max, 0.);
    assert!(PeakBuilder::new(4, 4, 2).unwrap().finish().is_err());
}

#[test]
fn peak_builder_completed_bins_grow_monotonically_without_partial_or_fabricated_peaks() {
    let total_frames = 1000;
    let total_bins = 25; // 40 frames per bin
    let mut builder = PeakBuilder::new(total_frames, total_frames, total_bins).unwrap();
    assert_eq!(builder.total_bins(), total_bins);
    assert!(builder.completed_bins().is_empty());
    assert!(builder.is_identical_channels());

    let mut all_frames = Vec::with_capacity(total_frames);
    for i in 0..total_frames {
        let phase = (i as f32 / total_frames as f32) * 2.0 - 1.0;
        let left = (phase * 0.8).clamp(-1.0, 1.0);
        // Diverge right channel starting at frame 500 (halfway through).
        let right = if i < 500 { left } else { -left * 0.5 };
        all_frames.push([left, right]);
    }

    let mut snapshots: Vec<Vec<[Peak; 2]>> = Vec::new();
    let mut prev_len = 0;
    // Feed uneven 17-frame chunks so most calls land mid-bin.
    for chunk in all_frames.chunks(17) {
        builder.observe(chunk).unwrap();
        let bins = builder.completed_bins();
        assert!(bins.len() >= prev_len);
        assert!(bins.len() <= total_bins);
        // Only completed bins are exposed: floor(processed / 40).
        assert_eq!(bins.len(), builder.processed() / 40);
        if builder.processed() <= 500 {
            assert!(builder.is_identical_channels());
        } else {
            assert!(!builder.is_identical_channels());
        }
        if bins.len() > prev_len {
            if let Some(last) = snapshots.last() {
                assert_eq!(&bins[..last.len()], last.as_slice());
            }
            snapshots.push(bins.to_vec());
            prev_len = bins.len();
        }
    }

    assert_eq!(builder.completed_bins().len(), total_bins);
    assert!(!builder.is_identical_channels());
    let expected = builder.completed_bins().to_vec();
    let waveform = builder.finish().unwrap();
    assert_eq!(waveform.bins(), expected.as_slice());
    assert!(!waveform.has_identical_channels());
}

#[test]
fn peak_builder_populates_rms_matching_summarize_peaks_and_scales_preview_rms() {
    let frames: Vec<[f32; 2]> = (0..1_003)
        .map(|i| {
            let t = i as f32 * 0.037;
            [t.sin() * 0.85, (t * 0.5).cos() * 0.4]
        })
        .collect();
    let audio = Audio::new(48_000, frames.clone()).unwrap();
    let reference = summarize_peaks(&audio, 64).unwrap();

    let mut builder = PeakBuilder::new(frames.len(), frames.len(), 64).unwrap();
    for chunk in frames.chunks(19) {
        builder.observe(chunk).unwrap();
    }
    let built = builder.finish().unwrap();

    assert_eq!(built.bins(), reference.bins());
    let built_rms = built
        .rms_bins()
        .expect("PeakBuilder must populate rms_bins");
    let ref_rms = reference
        .rms_bins()
        .expect("summarize_peaks must populate rms_bins");
    assert_eq!(built_rms.len(), ref_rms.len());
    for (a, b) in built_rms.iter().zip(ref_rms.iter()) {
        assert!((a[0] - b[0]).abs() <= 1e-6);
        assert!((a[1] - b[1]).abs() <= 1e-6);
    }
    for (s, e) in [(0, 1_003), (0, 17), (100, 350), (980, 1_003)] {
        let a = built.rms_for_frames(s, e).expect("built rms range");
        let b = reference.rms_for_frames(s, e).expect("reference rms range");
        assert!((a[0] - b[0]).abs() <= 1e-5);
        assert!((a[1] - b[1]).abs() <= 1e-5);
    }

    // Preview waveforms with playback_frames != original_frames must map RMS queries safely.
    for extent in [600, 1_003, 1_500] {
        let preview = summarize_preview(&audio, extent, 64, &AtomicBool::new(false)).unwrap();
        let full = preview.rms_for_frames(0, extent).expect("full preview rms");
        let tail = preview
            .rms_for_frames(extent - 1, extent)
            .expect("tail preview rms");
        assert!(full[0] > 0.1 && full[0].is_finite());
        assert!(tail[0].is_finite() && tail[1].is_finite());
    }
}

#[test]
fn single_frame_preview_bins_preserve_partial_progress_and_exact_channel_bits() {
    let frames = [[0.25, 0.25], [-0.0, 0.0], [-0.75, 0.5]];
    let mut peaks = PeakBuilder::new(frames.len(), 7, 4096).unwrap();
    peaks.observe(&frames[..1]).unwrap();
    assert_eq!(peaks.completed_bins().len(), 1);
    assert!(peaks.is_identical_channels());
    peaks.observe(&frames[1..]).unwrap();
    assert_eq!(peaks.processed(), frames.len());
    let waveform = peaks.finish().unwrap();
    assert!(!waveform.has_identical_channels());
    assert_eq!(waveform.source_frames(), 7);
    for ((frame, bin), squares) in frames
        .iter()
        .zip(waveform.bins())
        .zip(waveform.rms_bins().unwrap())
    {
        for ((sample, peak), square) in frame.iter().zip(bin).zip(squares) {
            assert_eq!(peak.min.to_bits(), sample.to_bits());
            assert_eq!(peak.max.to_bits(), sample.to_bits());
            assert_eq!(
                square.to_bits(),
                (f64::from(*sample).powi(2) as f32).to_bits()
            );
        }
    }
}

#[test]
fn large_finite_samples_above_sqrt_f32_max_do_not_overflow_mean_squares() {
    let large = 1.0e20_f32;
    // 1. Small-bin summarize path (bin_len <= 16)
    let small_audio = Audio::new(
        48_000,
        vec![
            [large, -large],
            [f32::MAX, 0.0],
            [1.0, -1.0],
            [large, large],
        ],
    )
    .unwrap();
    let small_wf = summarize(&small_audio, 4).unwrap();
    assert!(
        small_wf
            .rms_bins()
            .unwrap()
            .iter()
            .flatten()
            .all(|v| v.is_finite() && *v >= 0.0)
    );

    // 2. Large-bin summarize path (bin_len > 16)
    let large_frames = vec![[large, -large]; 64];
    let large_audio = Audio::new(48_000, large_frames.clone()).unwrap();
    let large_wf = summarize(&large_audio, 2).unwrap();
    assert!(
        large_wf
            .rms_bins()
            .unwrap()
            .iter()
            .flatten()
            .all(|v| v.is_finite() && *v >= 0.0)
    );

    // 3. PeakBuilder single-frame bin path (bin_count == original)
    let mut single_pb = PeakBuilder::new(2, 2, 16).unwrap();
    single_pb
        .observe(&[[large, -large], [f32::MAX, -f32::MAX]])
        .unwrap();
    let single_wf = single_pb.finish().unwrap();
    assert!(
        single_wf
            .rms_bins()
            .unwrap()
            .iter()
            .flatten()
            .all(|v| v.is_finite() && *v >= 0.0)
    );

    // 4. PeakBuilder multi-frame bin path (bin_count < original)
    let mut multi_pb = PeakBuilder::new(large_frames.len(), large_frames.len(), 4).unwrap();
    multi_pb.observe(&large_frames).unwrap();
    let multi_wf = multi_pb.finish().unwrap();
    assert!(
        multi_wf
            .rms_bins()
            .unwrap()
            .iter()
            .flatten()
            .all(|v| v.is_finite() && *v >= 0.0)
    );

    // 5. Truly non-finite samples remain rejected.
    let mut bad_pb = PeakBuilder::new(2, 2, 2).unwrap();
    assert!(bad_pb.observe(&[[f32::INFINITY, 0.0]]).is_err());
    assert!(bad_pb.observe(&[[f32::NAN, 0.0]]).is_err());
}
