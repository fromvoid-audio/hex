use super::analysis::{AnchorSearch, PERIOD_SCRATCH_BYTES, period, similarity_anchor};
use super::*;
use crate::MAX_WORK_UNITS;
use crate::resample::bank_bytes;

#[test]
fn bounded_overlap_matches_existing_accumulator_sample_for_sample() {
    let mut cancel = || false;
    let mut work = Work {
        cancel: &mut cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    let mut previous = Accumulator::new(1024, 64, &mut work, 0).unwrap();
    let mut bounded = GranularOverlap::new(1024, 64).unwrap();
    let mut output = [[0.0; 2]; 1024];
    for start in (0..1024).step_by(8) {
        for i in 0..32 {
            let frame = (start + i) as i128;
            let sample = [(frame as f64 * 0.017).sin(), (frame as f64 * 0.031).cos()];
            let weight = (i + 1) as f64 / 33.0;
            previous.add(frame, sample, weight).unwrap();
            bounded.add(frame, sample, weight).unwrap();
        }
        let end = (start + 8).min(output.len());
        previous.finish_until(end).unwrap();
        bounded.drain(&mut output[start..end]).unwrap();
    }
    assert_eq!(output.as_slice(), previous.finish().unwrap());
}

#[test]
fn incremental_reference_matches_resident_loop_phase_and_gain() {
    let frames: Vec<_> = (0..8192)
        .map(|i| [(i as f32 * 0.021).sin(), (i as f32 * 0.037).cos() * 0.8])
        .collect();
    let envelope = [
        GainPoint {
            source_frame: 0,
            gain_q16: 32_768,
        },
        GainPoint {
            source_frame: 4000,
            gain_q16: 98_304,
        },
    ];
    for (length, looping, phase) in [(31, false, 0), (4096, false, 0), (8000, true, 97)] {
        let input = Input {
            frames: &frames,
            sample_rate: 16_000,
            region_start: 8,
            region_length: length,
            phase,
            looping,
            envelope: &envelope,
        };
        let count = length.min(4096);
        let stride = (length / count).max(1);
        let mut energy = [0.0; 2];
        for index in 0..count {
            let frame = input.frame(i128::from(index * stride));
            for channel in 0..2 {
                energy[channel] += frame[channel] * frame[channel];
            }
        }
        assert_eq!(
            input.reference_channel().unwrap(),
            usize::from(energy[1] > energy[0])
        );
    }
}

#[test]
#[ignore = "explicit optimized reference-scan and PCM profile"]
fn reference_scan_and_granular_pcm_profile() {
    use std::hint::black_box;
    use std::time::Instant;
    let frames: Vec<_> = (0..8192)
        .map(|i| {
            [
                (i as f32 * 0.021).sin() * 0.25,
                (i as f32 * 0.037).cos() * 0.75,
            ]
        })
        .collect();
    let envelope = [
        GainPoint {
            source_frame: 0,
            gain_q16: 32_768,
        },
        GainPoint {
            source_frame: 4096,
            gain_q16: 65_536,
        },
    ];
    let input = Input {
        frames: &frames,
        sample_rate: 16_000,
        region_start: 8,
        region_length: 8000,
        phase: 97,
        looping: true,
        envelope: &envelope,
    };
    let map = TimeMap::new(
        vec![MapSegment {
            output_start: 0,
            output_end: 1024,
            source_start_q32: 0,
            source_end_q32: 768 * Q32,
        }],
        1024,
    )
    .unwrap();
    for law in [Resampler::V1, Resampler::V2] {
        for mode in [
            Mode::Tones { grain_ms: 8 },
            Mode::Texture {
                grain_ms: 8,
                fluctuation: 35,
                seed: 42,
            },
        ] {
            let request = Request {
                input,
                map: &map,
                output_frames: 1024,
                pitch_cents: 300,
                mode,
                attacks: &[],
            };
            let mut samples = Vec::new();
            let mut pcm = Vec::new();
            for iteration in 0..8 {
                let started = Instant::now();
                pcm = render_with_resampler(&request, law, &mut || false)
                    .unwrap()
                    .frames;
                if iteration >= 3 {
                    samples.push(started.elapsed().as_nanos());
                }
            }
            samples.sort_unstable();
            let hash = pcm
                .iter()
                .flatten()
                .fold(0xcbf29ce484222325u64, |h, sample| {
                    (h ^ u64::from(sample.to_bits())).wrapping_mul(0x100000001b3)
                });
            eprintln!(
                "granular_pcm law={law:?} mode={mode:?} frames=1024 warmup=3 samples=5 p50_ns={} hash={hash:016x}",
                samples[2]
            );
        }
    }
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..100 {
            black_box(input.reference_channel().unwrap());
        }
        eprintln!(
            "reference_scan rate=16000 region=8000 samples=4096 iterations=100 elapsed_ns={}",
            start.elapsed().as_nanos()
        );
    }
}

#[test]
fn cache_falls_back_when_original_scratch_budget_is_full() {
    let frames: Vec<_> = (0..256)
        .map(|i| [i as f32 / 256.0, -(i as f32) / 256.0])
        .collect();
    let input = Input {
        frames: &frames,
        sample_rate: 8000,
        region_start: 0,
        region_length: 256,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    let map = TimeMap::new(
        vec![MapSegment {
            output_start: 0,
            output_end: 256,
            source_start_q32: 0,
            source_end_q32: 256 * Q32,
        }],
        256,
    )
    .unwrap();
    let request = Request {
        attacks: &[],
        input,
        map: &map,
        output_frames: 256,
        pitch_cents: 0,
        mode: Mode::Texture {
            grain_ms: 20,
            fluctuation: 10,
            seed: 4,
        },
    };
    let baseline = (160 * 2 + 40 + 4) * 24 + bank_bytes(Resampler::V1) + PERIOD_SCRATCH_BYTES;
    let mut cancel = || false;
    let mut cached = Work {
        cancel: &mut cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    let expected = grains(&request, 1.0, &mut cached).unwrap();
    let mut cancel = || false;
    let mut fallback = Work {
        cancel: &mut cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: MAX_SCRATCH_BYTES - baseline,
        resampler: Resampler::V1,
    };
    let actual = grains(&request, 1.0, &mut fallback).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(cached.used, fallback.used);
    assert_eq!(fallback.scratch, MAX_SCRATCH_BYTES);
}

#[test]
fn period_analysis_tracks_pitch_without_cancelling_antiphase_stereo() {
    for (sample_rate, frequency) in [
        (8_000, 220.0),
        (16_000, 880.0),
        (48_000, 220.0),
        (192_000, 880.0),
    ] {
        let frames: Vec<_> = (0..4_000)
            .map(|i| {
                let sample = (2.0 * std::f64::consts::PI * frequency * i as f64
                    / f64::from(sample_rate))
                .sin() as f32;
                [sample, -sample]
            })
            .collect();
        let input = Input {
            frames: &frames,
            sample_rate,
            region_start: 0,
            region_length: 4_000,
            phase: 0,
            looping: false,
            envelope: &[],
        };
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        let mut reads = 0;
        let measured = period(
            input.sample_rate,
            &mut |position| {
                reads += 1;
                Ok::<_, Error>(input.frame(position))
            },
            2_000.0,
            input.reference_channel().unwrap(),
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!((f64::from(sample_rate) / measured - frequency).abs() < frequency * 0.01);
        assert!(
            reads <= 456,
            "period analysis reread source samples: {reads}"
        );
    }
}

#[test]
fn similarity_anchor_fast_path_matches_direct_oracle_and_bounds_reads() {
    let frames: Vec<_> = (0..4_000)
        .map(|i| {
            let l = (i as f64 * 0.043).sin() * 0.6 + (i as f64 * 0.131).cos() * 0.3;
            let r = (i as f64 * 0.029).cos() * 0.5;
            [l as f32, r as f32]
        })
        .collect();
    let input = Input {
        frames: &frames,
        sample_rate: 48_000,
        region_start: 0,
        region_length: 4_000,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    let oracle = |desired: f64, expected: f64, window: usize, sample_rate: u32| -> f64 {
        let range = (window / 4).min(256) as i64;
        let step = (sample_rate / 8_000).max(1) as i64;
        let mut best = desired;
        let mut score = f64::NEG_INFINITY;
        for offset in (-range..=range).step_by(step as usize) {
            let candidate = desired + offset as f64;
            let mut xy = 0.0;
            let mut xx = 0.0;
            let mut yy = 0.0;
            for i in 0..64 {
                let delta = (i as i128 - 32) * i128::from(step);
                let x = input.frame(candidate.round() as i128 + delta)[0];
                let y = input.frame(expected.round() as i128 + delta)[0];
                xy += x * y;
                xx += x * x;
                yy += y * y;
            }
            let correlation = if xx * yy > 1e-20 {
                xy / (xx * yy).sqrt()
            } else {
                -1.0
            };
            let penalty = offset.unsigned_abs() as f64 * 1e-7;
            if correlation - penalty > score {
                score = correlation - penalty;
                best = candidate;
            }
        }
        best
    };
    // Cover positive fast path, sign-crossing half-integer fallback, and negative fast path.
    for (sample_rate, desired, expected, window, expect_bounded) in [
        (48_000, 1_500.5, 1_480.25, 1_920, true),
        (16_000, 1_200.25, 1_195.75, 640, true),
        (8_000, 900.5, 892.5, 1_024, true),
        (48_000, -0.5, 40.0, 1_920, false),
        (48_000, 100.5, 120.5, 1_920, false),
        (48_000, -400.5, 100.0, 1_920, true),
    ] {
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        let mut reads = 0usize;
        let actual = similarity_anchor(
            AnchorSearch {
                sample_rate,
                desired,
                expected,
                channel: 0,
                window,
            },
            &mut |pos| {
                reads += 1;
                Ok::<_, Error>(input.frame(pos))
            },
            &mut work,
        )
        .unwrap();
        let expected_anchor = oracle(desired, expected, window, sample_rate);
        assert_eq!(
            actual.to_bits(),
            expected_anchor.to_bits(),
            "rate={sample_rate} desired={desired} expected={expected}"
        );
        if expect_bounded {
            let range = (window / 4).min(256) as i64;
            let step = (sample_rate / 8_000).max(1) as i64;
            let steps = (range * 2 / step + 1) as usize;
            assert_eq!(reads, 64 + steps + 63);
        }
    }
}

#[test]
fn resident_source_adapter_matches_sequential_granular_bit_for_bit() {
    let frames: Vec<_> = (0..512)
        .map(|i| {
            let v = (std::f64::consts::TAU * i as f64 / 73.0).sin() as f32;
            [v * 0.65, v * -0.35]
        })
        .collect();
    let envelope = [
        GainPoint {
            source_frame: 0,
            gain_q16: 65_536,
        },
        GainPoint {
            source_frame: 512,
            gain_q16: 32_768,
        },
    ];
    let map = TimeMap::new(
        vec![MapSegment {
            output_start: 0,
            output_end: 256,
            source_start_q32: 0,
            source_end_q32: 256 * Q32,
        }],
        256,
    )
    .unwrap();
    for (looping, env) in [(false, &[][..]), (true, &envelope[..])] {
        let input = Input {
            frames: &frames,
            sample_rate: 16_000,
            region_start: 0,
            region_length: frames.len() as u64,
            phase: if looping { 41 } else { 0 },
            looping,
            envelope: env,
        };
        let reference_channel = input.reference_channel().unwrap();
        for law in [Resampler::V1, Resampler::V2] {
            for mode in [
                Mode::Tones { grain_ms: 8 },
                Mode::Texture {
                    grain_ms: 8,
                    fluctuation: 30,
                    seed: 7,
                },
            ] {
                let request = Request {
                    attacks: &[],
                    input,
                    map: &map,
                    output_frames: 256,
                    pitch_cents: 250,
                    mode,
                };
                let resident = render_with_resampler(&request, law, &mut || false)
                    .unwrap()
                    .frames;
                let mut seq = SequentialGranular::new(
                    SequentialGranularConfig {
                        map: map.clone(),
                        sample_rate: 16_000,
                        mode,
                        pitch_cents: 250,
                        resampler: law,
                        reference_channel,
                    },
                    &mut || false,
                )
                .unwrap();
                let mut source = ResidentSource::new(input, None);
                let mut scratch = vec![[0.0; 2]; seq.max_source_frames()];
                let mut actual = vec![[0.0; 2]; 256];
                while !seq.is_complete() {
                    if seq.available() == 0 {
                        assert!(
                            seq.advance(&mut source, &mut scratch, &mut || false)
                                .unwrap()
                        );
                    }
                    let start = seq.position() as usize;
                    let count = seq.available();
                    seq.drain(&mut actual[start..start + count]).unwrap();
                }
                assert_eq!(actual, resident, "{looping} {law:?} {mode:?}");
            }
        }
    }
}
