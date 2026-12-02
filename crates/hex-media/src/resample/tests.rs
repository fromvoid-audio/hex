//! Unit tests for bounded sample-rate conversion and shared kernels.
use super::kernels::checked_sample;
use super::*;

const LIMITS: ResampleLimits = ResampleLimits {
    max_source_frames: 100_000,
    max_output_frames: 200_000,
};

fn audio(rate: u32, frames: Vec<[f32; 2]>) -> Audio {
    Audio::new(rate, frames).expect("valid source audio")
}

fn sine(rate: u32, frames: usize, frequency: f64, right: bool) -> Audio {
    let samples = (0..frames)
        .map(|index| {
            let value = (std::f64::consts::TAU * frequency * index as f64 / f64::from(rate)).sin()
                as f32
                * 0.8;
            if right { [0.0, value] } else { [value, 0.0] }
        })
        .collect();
    audio(rate, samples)
}

fn amplitude(frames: &[[f32; 2]], rate: u32, frequency: f64, channel: usize) -> f64 {
    let start = 256;
    let end = frames.len() - 256;
    let count = (end - start) as f64;
    let (mut sine, mut cosine) = (0.0, 0.0);
    for (index, frame) in frames.iter().enumerate().take(end).skip(start) {
        let phase = std::f64::consts::TAU * frequency * index as f64 / f64::from(rate);
        sine += f64::from(frame[channel]) * phase.sin();
        cosine += f64::from(frame[channel]) * phase.cos();
    }
    2.0 * sine.hypot(cosine) / count
}

#[test]
fn windowed_cancellable_conversion_matches_one_window_and_honours_cancel() {
    use std::sync::atomic::AtomicBool;
    // Several cancellation windows; the global phase must be continuous.
    let source = sine(44_100, 3 * CANCEL_CHECK_OUTPUT_FRAMES / 2, 997.0, false);
    let limits = ResampleLimits {
        max_source_frames: 1 << 20,
        max_output_frames: 1 << 20,
    };
    let running = AtomicBool::new(false);
    let windowed =
        resample_cancellable(&source, 48_000, limits, ResampleVersion::V1, &running).unwrap();
    let plan = ResamplePlan::with_kernel(
        ResampleKernel::with_version(44_100, 48_000, ResampleVersion::V1).unwrap(),
        source.frames().len() as u64,
        u64::MAX,
        u64::MAX,
        usize::MAX,
    )
    .unwrap();
    let mut whole = vec![[0.0; 2]; plan.output_frames() as usize];
    plan.render_window(0, source.frames(), 0, &mut whole)
        .unwrap();
    assert!(whole.len() > CANCEL_CHECK_OUTPUT_FRAMES);
    assert_eq!(windowed.frames(), whole.as_slice());
    let cancel = AtomicBool::new(true);
    assert!(matches!(
        resample_cancellable(&source, 48_000, limits, ResampleVersion::V1, &cancel),
        Err(ImportError::Cancelled)
    ));
}

#[test]
fn kernel_table_stays_below_the_documented_cap_at_extreme_rate_ratio() {
    let kernel = ResampleKernel::new(192_000, 8_000).expect("extreme ratio kernel");
    assert!(kernel.table_payload_bytes() <= 13 * 1_024 * 1_024);
}

#[test]
fn one_rate_pair_kernel_is_shared_across_many_source_plans() {
    let kernel = ResampleKernel::new(44_100, 48_000).expect("shared kernel");
    let kernel_bytes = kernel.table_payload_bytes();
    assert!(kernel_bytes > 0);
    let plans = (1..=100_u64)
        .map(|source_frames| {
            ResamplePlan::with_kernel(
                kernel.clone(),
                source_frames,
                source_frames,
                source_frames + 10,
                usize::try_from(source_frames).expect("frame count fits usize") + 64,
            )
            .expect("bounded source plan")
        })
        .collect::<Vec<_>>();

    assert_eq!(plans.len(), 100);
    assert!(
        plans
            .iter()
            .all(|plan| std::sync::Arc::ptr_eq(&kernel.inner, &plan.kernel.inner))
    );
    assert_eq!(kernel.table_payload_bytes(), kernel_bytes);
    assert!(plans.iter().all(|plan| plan.source_rate() == 44_100));
    assert!(plans.iter().all(|plan| plan.target_rate() == 48_000));
    assert!(
        plans
            .iter()
            .all(|plan| { plan.control_kernel_data_layout() == kernel.control_data_layout() })
    );
}

#[test]
fn shared_kernel_windows_match_resident_v1_conversion_bits() {
    let frames = (0..257)
        .map(|index| {
            [
                ((index * 37 + 11) % 101) as f32 / 128.0 - 0.375,
                ((index * 19 + 7) % 67) as f32 / 64.0 - 0.5,
            ]
        })
        .collect::<Vec<_>>();
    let source = audio(48_000, frames);
    let expected = resample(&source, 44_100, LIMITS).expect("resident conversion");
    let kernel = ResampleKernel::new(48_000, 44_100).expect("shared kernel");
    let plan = ResamplePlan::with_kernel(
        kernel,
        source.frames().len() as u64,
        100_000,
        200_000,
        200_000,
    )
    .expect("shared plan");
    let mut actual = vec![[0.0; 2]; expected.frames().len()];
    plan.render_window(0, source.frames(), 0, &mut actual)
        .expect("shared plan render");
    assert_eq!(actual.len(), expected.frames().len());
    for (actual, expected) in actual
        .iter()
        .flatten()
        .zip(expected.frames().iter().flatten())
    {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
}

#[test]
fn shared_kernel_lives_until_the_last_plan_is_dropped() {
    let kernel = ResampleKernel::new(48_000, 44_100).expect("kernel");
    let weak = std::sync::Arc::downgrade(&kernel.inner);
    let plan =
        ResamplePlan::with_kernel(kernel.clone(), 48_000, 48_000, 44_100, 512).expect("plan");
    drop(kernel);
    assert!(weak.upgrade().is_some());
    drop(plan);
    assert!(weak.upgrade().is_none());
}

#[test]
fn identity_kernel_has_no_weight_payload_and_plan_rates_come_from_kernel() {
    let kernel = ResampleKernel::new(48_000, 48_000).expect("identity kernel");
    assert_eq!(kernel.table_payload_bytes(), 0);
    let plan = ResamplePlan::with_kernel(kernel.clone(), 16, 16, 16, 16).expect("plan");
    assert_eq!((plan.source_rate(), plan.target_rate()), (48_000, 48_000));
    assert!(std::sync::Arc::ptr_eq(&kernel.inner, &plan.kernel.inner));
}

#[test]
fn shared_kernel_plan_rejects_source_and_output_budgets() {
    let kernel = ResampleKernel::new(44_100, 48_000).expect("kernel");
    assert!(matches!(
        ResamplePlan::with_kernel(kernel.clone(), 0, 100, 200, 128),
        Err(ImportError::Invalid("source audio must contain frames"))
    ));
    assert!(matches!(
        ResamplePlan::with_kernel(kernel.clone(), 101, 100, 200, 128),
        Err(ImportError::LimitExceeded("source frames"))
    ));
    assert!(matches!(
        ResamplePlan::with_kernel(kernel, 100, 100, 108, 128),
        Err(ImportError::LimitExceeded("output frames"))
    ));
    assert!(matches!(
        ResampleKernel::new(7_999, 48_000),
        Err(ImportError::Invalid(_))
    ));
}

#[test]
fn identity_conversion_preserves_bits_and_shares_pcm_storage() {
    let source = audio(48_000, vec![[0.0, -0.0], [0.125, -0.75], [1.0, -1.0]]);
    let converted = resample(&source, 48_000, LIMITS).expect("identity conversion");
    assert_eq!(source.frames().as_ptr(), converted.frames().as_ptr());
    assert_eq!(source.frames().len(), converted.frames().len());
    for (source, converted) in source.frames().iter().zip(converted.frames()) {
        assert_eq!(source[0].to_bits(), converted[0].to_bits());
        assert_eq!(source[1].to_bits(), converted[1].to_bits());
    }
}

#[test]
fn output_lengths_use_project_rounding_and_keep_tiny_sources_nonempty() {
    let source = audio(44_100, vec![[0.25, -0.25]; 441]);
    let converted = resample(&source, 48_000, LIMITS).expect("44.1 to 48 khz");
    assert_eq!(converted.frames().len(), 480);
    let tiny = audio(192_000, vec![[0.75, -0.75]]);
    let converted = resample(&tiny, 8_000, LIMITS).expect("tiny downsample");
    assert_eq!(converted.frames().len(), 1);
}

#[test]
fn enforces_rate_and_source_output_frame_limits_before_filter_allocation() {
    let source = audio(48_000, vec![[0.0, 0.0]; 10]);
    assert!(matches!(
        resample(
            &source,
            48_000,
            ResampleLimits {
                max_source_frames: 9,
                max_output_frames: 10,
            }
        ),
        Err(ImportError::LimitExceeded("source frames"))
    ));
    assert!(matches!(
        resample(
            &source,
            96_000,
            ResampleLimits {
                max_source_frames: 10,
                max_output_frames: 19,
            }
        ),
        Err(ImportError::LimitExceeded("output frames"))
    ));
    let unsupported = audio(7_999, vec![[0.0, 0.0]; 2]);
    assert!(matches!(
        resample(&unsupported, 48_000, LIMITS),
        Err(ImportError::Invalid(
            "sample rates must be within 8000..192000 hz"
        ))
    ));
    assert!(matches!(
        resample(&source, 192_001, LIMITS),
        Err(ImportError::Invalid(
            "sample rates must be within 8000..192000 hz"
        ))
    ));
}

#[test]
fn centered_impulse_keeps_its_expected_output_position() {
    let mut input = vec![[0.0, 0.0]; 256];
    input[128] = [1.0, -0.5];
    let converted = resample(&audio(48_000, input), 96_000, LIMITS).expect("upsample impulse");
    let peak = converted
        .frames()
        .iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| left[0].abs().total_cmp(&right[0].abs()))
        .map(|(index, _)| index)
        .expect("peak");
    assert_eq!(peak, 256);
    let left = converted.frames()[256][0];
    let right = converted.frames()[256][1];
    assert!(left > 0.8);
    assert!((right / left + 0.5).abs() < 1.0e-6);
}

#[test]
fn normalized_kernel_preserves_interior_dc_and_zero_pads_edges() {
    let source = audio(48_000, vec![[1.0, 1.0]; 1_000]);
    let converted = resample(&source, 96_000, LIMITS).expect("upsample dc");
    assert!(converted.frames()[0][0] < 0.99);
    for frame in &converted.frames()[128..1_872] {
        assert!((frame[0] - 1.0).abs() < 1.0e-5);
        assert!((frame[1] - 1.0).abs() < 1.0e-5);
    }
}

#[test]
fn stereo_channels_remain_isolated() {
    let source = sine(44_100, 1_000, 1_000.0, false);
    let converted = resample(&source, 48_000, LIMITS).expect("resample left-only signal");
    assert!(converted.frames().iter().any(|frame| frame[0].abs() > 0.1));
    assert!(converted.frames().iter().all(|frame| frame[1] == 0.0));
}

#[test]
fn downsampling_preserves_passband_and_rejects_alias_band() {
    let passband = resample(&sine(48_000, 48_000, 1_000.0, false), 16_000, LIMITS)
        .expect("downsample passband signal");
    let stopband = resample(&sine(48_000, 48_000, 12_000.0, false), 16_000, LIMITS)
        .expect("downsample stopband signal");
    let passband_amplitude = amplitude(passband.frames(), 16_000, 1_000.0, 0);
    let alias_amplitude = amplitude(stopband.frames(), 16_000, 4_000.0, 0);
    assert!(
        passband_amplitude > 0.79,
        "passband amplitude {passband_amplitude}"
    );
    assert!(
        alias_amplitude <= 1.0e-3,
        "alias amplitude {alias_amplitude}"
    );
}

#[test]
fn non_integer_and_extreme_rate_conversions_remain_finite() {
    let non_integer =
        resample(&sine(44_100, 4_410, 997.0, true), 48_000, LIMITS).expect("44.1 to 48 khz");
    let extreme =
        resample(&sine(192_000, 4_096, 997.0, true), 8_000, LIMITS).expect("192 to 8 khz");
    assert!(
        non_integer
            .frames()
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert!(
        extreme
            .frames()
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
}

#[test]
fn non_finite_or_out_of_range_accumulators_are_rejected() {
    assert!(checked_sample(f64::INFINITY).is_err());
    assert!(checked_sample(f64::NAN).is_err());
    assert!(checked_sample(f64::from(f32::MAX) * 1.01).is_err());
    assert!(checked_sample(-f64::from(f32::MAX) * 1.01).is_err());
}

#[test]
fn batched_interior_windows_match_single_frame_rendering_bit_for_bit() {
    for version in [ResampleVersion::V1, ResampleVersion::V2] {
        for (source_rate, target_rate, frame_count) in [
            (44_100, 48_000, 409),
            (48_000, 44_100, 413),
            (48_000, 16_000, 777),
        ] {
            let frames = (0..frame_count)
                .map(|index| {
                    let t = index as f64 / f64::from(source_rate);
                    [
                        ((std::f64::consts::TAU * 997.0 * t).sin() * 0.7) as f32,
                        ((std::f64::consts::TAU * 1_501.0 * t).cos() * 0.6) as f32,
                    ]
                })
                .collect::<Vec<_>>();
            let kernel =
                ResampleKernel::with_version(source_rate, target_rate, version).expect("kernel");
            let plan =
                ResamplePlan::with_kernel(kernel, frames.len() as u64, 100_000, 200_000, 200_000)
                    .expect("plan");
            let output_len = plan.output_frames() as usize;
            let mut batched = vec![[0.0; 2]; output_len];
            plan.render_window(0, &frames, 0, &mut batched)
                .expect("batched render");

            let mut single = vec![[0.0; 2]; output_len];
            for (index, slot) in single.iter_mut().enumerate() {
                plan.render_window(0, &frames, index as u64, std::slice::from_mut(slot))
                    .expect("single-frame render");
            }
            for (index, (actual, expected)) in batched.iter().zip(single.iter()).enumerate() {
                assert_eq!(
                    actual[0].to_bits(),
                    expected[0].to_bits(),
                    "{version:?} {source_rate}->{target_rate} frame {index} left mismatch"
                );
                assert_eq!(
                    actual[1].to_bits(),
                    expected[1].to_bits(),
                    "{version:?} {source_rate}->{target_rate} frame {index} right mismatch"
                );
            }
        }
    }
}
