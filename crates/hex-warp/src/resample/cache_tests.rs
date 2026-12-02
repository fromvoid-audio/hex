//! Boundary and bit-exact oracle tests for `resample`.

use super::super::*;
use super::tables::bessel_i0;
use super::{Bandlimited, FrameCache, PHASES, RepitchWindow, Resampler, TAPS, V2_STOPBAND_DB};
use crate::GainPoint;

fn segmented_map(rates: &[(u64, u64)], frames_per_segment: u64) -> TimeMap {
    let mut source = 0_i128;
    let segments = rates
        .iter()
        .enumerate()
        .map(|(i, &(numerator, denominator))| {
            let start = source;
            source += i128::from(frames_per_segment) * i128::from(numerator) * Q32
                / i128::from(denominator);
            MapSegment {
                output_start: i as u64 * frames_per_segment,
                output_end: (i as u64 + 1) * frames_per_segment,
                source_start_q32: start,
                source_end_q32: source,
            }
        })
        .collect();
    TimeMap::new_streamed(segments, rates.len() as u64 * frames_per_segment).unwrap()
}

#[test]
fn repitch_rate_changes_match_independently_rebuilt_filters() {
    let map = segmented_map(&[(1, 2), (3, 4), (1, 1), (3, 2), (1, 2), (3, 4)], 32);
    let source: Vec<_> = (0..512)
        .map(|i| [(i as f32 * 0.031).sin(), (i as f32 * 0.047).cos()])
        .collect();
    for law in [Resampler::V1, Resampler::V2] {
        let mut window =
            RepitchWindow::new(source.len() as u64, map.clone(), law, &mut || false).unwrap();
        let range = window.required_source_range(0, 192).unwrap();
        let mut actual = [[0.0; 2]; 192];
        window
            .render(
                0,
                range.start,
                &source[range.start as usize..range.end as usize],
                &mut actual,
                &mut || false,
            )
            .unwrap();
        let mut bank = None;
        for (i, actual) in actual.iter().enumerate() {
            if i % 32 == 0 {
                let mut cancel = || false;
                let mut work = Work {
                    cancel: &mut cancel,
                    used: 0,
                    limit: MAX_WORK_UNITS,
                    scratch: 0,
                    base_scratch: 0,
                    resampler: law,
                };
                bank = Some(Bandlimited::new(map.rate_at(i as u64), &mut work).unwrap());
            }
            let bank = bank.as_ref().unwrap();
            let expected = finite(
                bank.sample_with(map.position_q32(i as i128).unwrap(), |at| {
                    usize::try_from(at)
                        .ok()
                        .and_then(|at| source.get(at))
                        .map_or([0.0; 2], |frame| [f64::from(frame[0]), f64::from(frame[1])])
                }),
            )
            .unwrap();
            assert_eq!(*actual, expected, "law {law:?}, frame {i}");
        }
        // Cancellation on a changed segment must leave that segment
        // untouched, and the same prepared window must remain reusable.
        let mut interrupted =
            RepitchWindow::new(source.len() as u64, map.clone(), law, &mut || false).unwrap();
        let mut partial = [[-9.0; 2]; 192];
        let mut checks = 0;
        let error = interrupted
            .render(
                0,
                range.start,
                &source[range.start as usize..range.end as usize],
                &mut partial,
                &mut || {
                    checks += 1;
                    checks == 2
                },
            )
            .unwrap_err();
        assert_eq!(error, Error::Cancelled);
        assert!(partial[32..].iter().all(|frame| *frame == [-9.0; 2]));
        interrupted
            .render(
                0,
                range.start,
                &source[range.start as usize..range.end as usize],
                &mut partial,
                &mut || false,
            )
            .unwrap();
        assert_eq!(partial, actual);
    }
}

#[test]
#[ignore = "explicit optimized window timing profile"]
fn segmented_repitch_window_profile() {
    use std::time::Instant;
    let rates: Vec<_> = (0..32)
        .map(|i| if i % 2 == 0 { (1, 2) } else { (3, 4) })
        .collect();
    let map = segmented_map(&rates, 128);
    let source: Vec<_> = (0..4096)
        .map(|i| [(i as f32 * 0.013).sin(), (i as f32 * 0.017).cos()])
        .collect();
    let mut window =
        RepitchWindow::new(source.len() as u64, map, Resampler::V2, &mut || false).unwrap();
    let range = window.required_source_range(0, 4096).unwrap();
    let source_window = &source[range.start as usize..range.end as usize];
    let mut output = [[0.0; 2]; 4096];
    let mut samples = Vec::new();
    for iteration in 0..8 {
        let start = Instant::now();
        window
            .render(0, range.start, source_window, &mut output, &mut || false)
            .unwrap();
        if iteration >= 3 {
            samples.push(start.elapsed().as_nanos());
        }
    }
    samples.sort_unstable();
    let checksum = output
        .iter()
        .flatten()
        .fold(0u64, |n, value| n.wrapping_add(u64::from(value.to_bits())));
    eprintln!(
        "repitch_window rate=48000 output=4096 segments=32 slopes=0.5,0.75 law=v2 warmup=3 samples=5 p50_ns={} checksum={checksum}",
        samples[2]
    );
}

#[test]
fn cached_samples_match_uncached_for_loops_edges_collisions_and_envelopes() {
    let frames: Vec<_> = (0..300)
        .map(|i| [i as f32 / 300.0, -(i as f32) / 500.0])
        .collect();
    let envelope = [
        GainPoint {
            source_frame: 0,
            gain_q16: 12000,
        },
        GainPoint {
            source_frame: 200,
            gain_q16: 90000,
        },
    ];
    for resampler in [Resampler::V1, Resampler::V2] {
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler,
        };
        let bank = Bandlimited::new(1.3, &mut work).unwrap();
        for looping in [false, true] {
            let input = Input {
                frames: &frames,
                sample_rate: 16000,
                region_start: 11,
                region_length: 270,
                phase: if looping { 17 } else { 0 },
                looping,
                envelope: &envelope,
            };
            let mut cache = FrameCache::try_new(input).unwrap();
            for position in [-129.5, -1.25, 0.0, 1.75, 127.5, 255.5, 127.5, 269.75, 300.0] {
                let expected = bank.sample_float(input, position).map(f64::to_bits);
                assert_eq!(
                    bank.sample_float_cached(position, &mut cache)
                        .map(f64::to_bits),
                    expected
                );
            }
        }
    }
}

#[test]
fn symmetric_v1_and_v2_tables_match_direct_oracle_bit_for_bit() {
    for rate in [0.5_f64, 1.0, 1.5, 2.5] {
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        let v1 = Bandlimited::new(rate, &mut work).unwrap();
        let cutoff1 = rate.recip().min(1.0);
        for phase in 0..PHASES {
            let fraction = phase as f64 / PHASES as f64;
            let mut row = [0.0_f64; TAPS];
            let mut sum = 0.0;
            for (tap, slot) in row.iter_mut().enumerate() {
                let x = tap as f64 - (TAPS / 2 - 1) as f64 - fraction;
                let sinc = if x.abs() < 1e-12 {
                    cutoff1
                } else {
                    (std::f64::consts::PI * x * cutoff1).sin() / (std::f64::consts::PI * x)
                };
                let radius = (x / (TAPS as f64 * 0.5)).clamp(-1.0, 1.0);
                let window = 0.42
                    + 0.5 * (std::f64::consts::PI * radius).cos()
                    + 0.08 * (2.0 * std::f64::consts::PI * radius).cos();
                *slot = sinc * window;
                sum += *slot;
            }
            for (tap, expected) in row.into_iter().enumerate() {
                let actual = v1.coefficients[phase * TAPS + tap];
                assert_eq!(
                    actual.to_bits(),
                    (expected / sum).to_bits(),
                    "V1 rate={rate} phase={phase} tap={tap}"
                );
            }
        }

        work.resampler = Resampler::V2;
        let v2 = Bandlimited::new(rate, &mut work).unwrap();
        let taps = v2.taps;
        let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
        let transition = (V2_STOPBAND_DB - 7.95) / (2.285 * taps as f64 * std::f64::consts::PI);
        let cutoff2 = if rate <= 1.0 {
            1.0
        } else {
            rate.recip() - transition / 2.0
        };
        let half = taps as f64 * 0.5;
        let norm = bessel_i0(beta);
        for phase in 0..=PHASES {
            let fraction = phase as f64 / PHASES as f64;
            let mut row = vec![0.0_f64; taps];
            let mut sum = 0.0;
            for (tap, slot) in row.iter_mut().enumerate() {
                let x = tap as f64 - (taps / 2 - 1) as f64 - fraction;
                let sinc = if x.abs() < 1e-12 {
                    cutoff2
                } else {
                    (std::f64::consts::PI * x * cutoff2).sin() / (std::f64::consts::PI * x)
                };
                let r = (x / half).clamp(-1.0, 1.0);
                let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
                *slot = sinc * window;
                sum += *slot;
            }
            for (tap, expected) in row.into_iter().enumerate() {
                let actual = v2.coefficients[phase * taps + tap];
                assert_eq!(
                    actual.to_bits(),
                    (expected / sum).to_bits(),
                    "V2 rate={rate} phase={phase} tap={tap}"
                );
            }
        }
    }
}

#[test]
fn sample_batch4_matches_scalar_sample_bit_for_bit() {
    let frames: Vec<_> = (0..1_200)
        .map(|i| {
            [
                (i as f32 * 0.037).sin() * 0.7,
                (i as f32 * 0.053).cos() * 0.6,
            ]
        })
        .collect();
    let input = Input {
        frames: &frames,
        sample_rate: 48_000,
        region_start: 17,
        region_length: 1_100,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    let f64_source: Vec<[f64; 2]> = frames
        .iter()
        .map(|f| [f64::from(f[0]), f64::from(f[1])])
        .collect();
    for resampler in [Resampler::V1, Resampler::V2] {
        for rate in [1.0, 1.4] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler,
            };
            let bank = Bandlimited::new(rate, &mut work).unwrap();
            for positions in [
                [300.33, 301.33, 302.33, 303.33],
                [300.125, 301.475, 302.825, 304.175],
                [-2.5, 0.0, 31.25, 1099.5],
            ] {
                let q32 = positions.map(|p| (p * Q32 as f64).round() as i128);
                let batch = bank.sample_batch4(input, q32);
                for k in 0..4 {
                    let scalar = bank.sample(input, q32[k]);
                    assert_eq!(
                        batch[k].map(f64::to_bits),
                        scalar.map(f64::to_bits),
                        "f32 batch4 mismatch law={resampler:?} rate={rate} k={k}"
                    );
                }
                if positions[0] >= 256.0 && positions[3] <= 800.0 {
                    let slice_batch = bank.sample_batch4_slice_f64(q32, 0, &f64_source).unwrap();
                    for k in 0..4 {
                        let slice_scalar = bank.sample_slice_f64(q32[k], 0, &f64_source).unwrap();
                        assert_eq!(
                            slice_batch[k].map(f64::to_bits),
                            slice_scalar.map(f64::to_bits),
                            "f64 batch4 mismatch law={resampler:?} rate={rate} k={k}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn contiguous_slice_fast_path_is_bit_exact_to_sample_with() {
    let frames: Vec<_> = (0..1_200)
        .map(|i| {
            [
                (i as f32 * 0.037).sin() * 0.7,
                (i as f32 * 0.053).cos() * 0.6,
            ]
        })
        .collect();
    for resampler in [Resampler::V1, Resampler::V2] {
        for rate in [0.75, 1.0, 1.5] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler,
            };
            let bank = Bandlimited::new(rate, &mut work).unwrap();
            for (looping, phase) in [(false, 0), (true, 0), (true, 37)] {
                let input = Input {
                    frames: &frames,
                    sample_rate: 48_000,
                    region_start: 17,
                    region_length: 1_100,
                    phase,
                    looping,
                    envelope: &[],
                };
                for position in [
                    -10.25, 0.0, 31.5, 100.0, 400.375, 512.0, 700.125, 1060.75, 1099.5,
                ] {
                    let q32 = (position * Q32 as f64).round() as i128;
                    let fast = bank.sample(input, q32).map(f64::to_bits);
                    let slow = bank
                        .sample_with(q32, |at| input.frame(at))
                        .map(f64::to_bits);
                    assert_eq!(
                        fast, slow,
                        "law={resampler:?} rate={rate} loop={looping} pos={position}"
                    );
                    let clamped_fast = bank
                        .sample_segment(input, position, 120, 820)
                        .map(f64::to_bits);
                    let clamped_slow = bank
                        .sample_with(q32, |at| input.frame(at.clamp(120, 820)))
                        .map(f64::to_bits);
                    assert_eq!(
                        clamped_fast, clamped_slow,
                        "clamped law={resampler:?} rate={rate} loop={looping} pos={position}"
                    );
                }
            }
        }
    }
}

#[test]
fn f64_to_q32_matches_direct_i128_cast_across_normal_and_large_positions() {
    for position in [
        0.0,
        -0.0,
        0.5,
        -0.5,
        1.25,
        -1.25,
        12_345.678_9,
        -12_345.678_9,
        (1_u64 << 21) as f64 + 0.375,
        -((1_u64 << 21) as f64) - 0.625,
        (1_u64 << 31) as f64 + 0.25,
        -((1_u64 << 31) as f64) - 0.75,
    ] {
        let fast = super::f64_to_q32(position);
        let oracle = (position * Q32 as f64).round() as i128;
        assert_eq!(fast, oracle, "position={position}");
    }
}

#[test]
fn sample_batch4_interval_and_unit_step_window_match_scalar_bit_for_bit() {
    let frames: Vec<_> = (0..1_500)
        .map(|i| {
            [
                (i as f32 * 0.041).sin() * 0.65,
                (i as f32 * 0.067).cos() * 0.55,
            ]
        })
        .collect();
    let input = Input {
        frames: &frames,
        sample_rate: 48_000,
        region_start: 13,
        region_length: 1_200,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    let n = 512_usize;
    let half = n / 2;
    let window: Vec<f64> = (0..n)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (n - 1) as f64).cos())
        .collect();
    for resampler in [Resampler::V1, Resampler::V2] {
        for rate in [0.75, 1.0, 1.5] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler,
            };
            let bank = Bandlimited::new(rate, &mut work).unwrap();
            let interval = (120_i128, 820_i128);
            for positions in [
                [200.0, 201.0, 202.0, 203.0],
                [200.25, 201.5, 202.75, 204.0],
                [118.5, 120.0, 150.33, 819.75],
                [400.375, 401.375, 402.375, 403.375],
            ] {
                let q32 = positions.map(super::f64_to_q32);
                let batch = bank.sample_batch4_interval(input, q32, Some(interval));
                for k in 0..4 {
                    let scalar = bank.sample_segment(input, positions[k], interval.0, interval.1);
                    assert_eq!(
                        batch[k].map(f64::to_bits),
                        scalar.map(f64::to_bits),
                        "interval batch4 mismatch law={resampler:?} rate={rate} k={k}"
                    );
                }
            }
            for source_center in [0.0, 256.0, 500.0, 500.375, 682.666_666_666_666_6, 1180.25] {
                let mut fast_l = vec![fft::Complex::default(); n];
                let mut fast_r = vec![fft::Complex::default(); n];
                bank.sample_unit_step_window(
                    input,
                    source_center,
                    half,
                    &window,
                    &mut fast_l,
                    &mut fast_r,
                );
                for idx in 0..n {
                    let pos = source_center + idx as f64 - half as f64;
                    let expected = bank.sample_float(input, pos);
                    let w = window[idx];
                    assert_eq!(
                        fast_l[idx].re.to_bits(),
                        (expected[0] * w).to_bits(),
                        "unit_step L mismatch law={resampler:?} rate={rate} center={source_center} idx={idx}"
                    );
                    assert_eq!(
                        fast_r[idx].re.to_bits(),
                        (expected[1] * w).to_bits(),
                        "unit_step R mismatch law={resampler:?} rate={rate} center={source_center} idx={idx}"
                    );
                    assert_eq!(fast_l[idx].im.to_bits(), 0.0_f64.to_bits());
                    assert_eq!(fast_r[idx].im.to_bits(), 0.0_f64.to_bits());
                }
            }
        }
    }
}
