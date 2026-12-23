use super::{
    PreparedOutputKind, WorkerOutputProfile, callback_start_interval, copy_host_chunk,
    finish_host_chunk, mono_mean, negotiate_output_buffer_plan,
};
use crate::gain_recording::{AbortReason, Receipt, Target};
use crate::prepared;
use cpal::{FromSample, SizedSample};
use hex_devices::SineTable;
use hex_engine::{Audio, PlaybackCommand, PreparedRevision, playback::Playback};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering::Acquire},
    time::Instant,
};

#[test]
fn callback_timing_reports_start_intervals_and_resets_when_disabled() {
    use std::time::Duration;

    let start = Instant::now();
    let later = start + Duration::from_micros(5_805);
    let mut previous = None;
    assert_eq!(callback_start_interval(&mut previous, Some(start)), None);
    assert_eq!(
        callback_start_interval(&mut previous, Some(later)),
        Some(5_805_000)
    );
    assert_eq!(callback_start_interval(&mut previous, None), None);
    assert_eq!(callback_start_interval(&mut previous, Some(later)), None);
}

#[test]
fn finite_mono_extrema_have_representable_symmetric_means() {
    // The pre-fix sum overflows although both inputs and their mean fit.
    assert!(!((f32::MAX + f32::MAX) * 0.5).is_finite());
    let inputs = [
        f32::MAX,
        f32::from_bits(f32::MAX.to_bits() - 1),
        f32::MAX * 0.75,
        -f32::MAX,
        -f32::MAX * 0.75,
        1.0,
        -1.0,
        0.0,
        -0.0,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
    ];
    for left in inputs {
        for right in inputs {
            let actual = mono_mean(left, right);
            assert!(actual.is_finite(), "{left} / {right}");
            assert_eq!(actual, mono_mean(right, left));
            let sum = left + right;
            if sum.is_finite() {
                assert_eq!(actual.to_bits(), (sum * 0.5).to_bits());
            } else {
                // Independent wider mathematical oracle for overflow cases.
                let expected = ((f64::from(left) + f64::from(right)) * 0.5) as f32;
                assert_eq!(actual, expected);
            }
        }
    }
    assert_eq!(mono_mean(f32::MAX, -f32::MAX), 0.0);
    let mut mono = [0.0; 3];
    assert!(copy_host_chunk(
        &mut mono,
        &[[f32::MAX; 2], [-f32::MAX; 2], [f32::MAX, -f32::MAX]],
        1,
    ));
    assert_eq!(mono, [f32::MAX, -f32::MAX, 0.0]);
}

#[test]
fn ordinary_host_layout_and_sample_formats_retain_previous_values() {
    let source = [[0.25, -0.75], [-1.0, 1.0], [0.0, -0.0]];
    for channels in [1, 2, 4] {
        let mut floats = vec![9.0_f32; source.len() * channels];
        let mut signed = vec![9_i16; source.len() * channels];
        let mut unsigned = vec![9_u16; source.len() * channels];
        assert!(copy_host_chunk(&mut floats, &source, channels));
        assert!(copy_host_chunk(&mut signed, &source, channels));
        assert!(copy_host_chunk(&mut unsigned, &source, channels));
        for (index, stereo) in source.iter().enumerate() {
            for channel in 0..channels {
                let expected = if channels == 1 {
                    (stereo[0] + stereo[1]) * 0.5
                } else {
                    stereo.get(channel).copied().unwrap_or(0.0)
                };
                let sample = index * channels + channel;
                assert_eq!(floats[sample].to_bits(), expected.to_bits());
                assert_eq!(signed[sample], <i16 as cpal::Sample>::from_sample(expected));
                assert_eq!(
                    unsigned[sample],
                    <u16 as cpal::Sample>::from_sample(expected)
                );
            }
        }
    }
    // Integer endpoints keep their existing saturation; unsigned silence
    // uses midpoint rather than zero. Float endpoints are not clipped.
    let source = [[f32::MAX; 2], [-f32::MAX; 2], [0.0; 2]];
    let mut signed = [0_i16; 3];
    let mut unsigned = [0_u16; 3];
    assert!(copy_host_chunk(&mut signed, &source, 1));
    assert!(copy_host_chunk(&mut unsigned, &source, 1));
    assert_eq!(signed, [i16::MAX, i16::MIN, 0]);
    assert_eq!(unsigned, [u16::MAX, u16::MIN, 32_768]);
}

#[test]
fn invalid_late_sample_silences_only_its_chunk_in_every_host_format() {
    for channels in [1, 2, 4] {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for lane in 0..2 {
                let mut source = [[0.25, -0.75]; 2];
                source[1][lane] = invalid;
                let count = channels * source.len();
                let mut floats = vec![0.0; count * 2];
                let mut signed = vec![0_i16; count * 2];
                let mut unsigned = vec![0_u16; count * 2];
                assert!(copy_host_chunk(
                    &mut floats[..count],
                    &[[0.5; 2]; 2],
                    channels
                ));
                assert!(copy_host_chunk(
                    &mut signed[..count],
                    &[[0.5; 2]; 2],
                    channels
                ));
                assert!(copy_host_chunk(
                    &mut unsigned[..count],
                    &[[0.5; 2]; 2],
                    channels
                ));
                let previous = (
                    floats[..count].to_vec(),
                    signed[..count].to_vec(),
                    unsigned[..count].to_vec(),
                );
                assert!(!copy_host_chunk(&mut floats[count..], &source, channels));
                assert!(!copy_host_chunk(&mut signed[count..], &source, channels));
                assert!(!copy_host_chunk(&mut unsigned[count..], &source, channels));
                assert_eq!(floats[..count], previous.0);
                assert_eq!(signed[..count], previous.1);
                assert_eq!(unsigned[..count], previous.2);
                assert!(floats[count..].iter().all(|value| *value == 0.0));
                assert!(signed[count..].iter().all(|value| *value == 0));
                assert!(unsigned[count..].iter().all(|value| *value == 32_768));
            }
        }
    }
}

#[test]
fn invalid_host_shape_is_refused_before_copy() {
    let mut output = [9.0; 3];
    assert!(!copy_host_chunk(&mut output, &[[0.5; 2]; 2], 2));
    assert_eq!(output, [0.0; 3]);
    assert!(!copy_host_chunk(&mut output, &[], 0));
    assert!(!copy_host_chunk(&mut output, &[[0.0; 2]], usize::MAX));
}

fn recording_callback() -> (prepared::Control, prepared::Callback, Target) {
    recording_callback_with_main_limiter(false)
}

fn recording_callback_with_main_limiter(
    main_limiter: bool,
) -> (prepared::Control, prepared::Callback, Target) {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "host conversion".into(),
                path: "memory.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected imported track");
    };
    if main_limiter {
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
        let definition = &hex_devices::limiter::DEFINITION;
        let state = definition
            .patch_parameter(
                &definition.default_state().unwrap(),
                hex_devices::limiter::parameter::LOOKAHEAD,
                ParameterValue::Choice(2),
            )
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                },
            ))
            .unwrap();
    }
    let revision = Arc::new(
        PreparedRevision::prepare_for_gain_recording(
            editor.project(),
            &BTreeMap::from([(asset, Audio::new(48_000, vec![[0.25, -0.5]; 4096]).unwrap())]),
            Arc::new(SineTable::new()),
            None,
            track,
        )
        .unwrap(),
    );
    if main_limiter {
        assert_eq!(revision.arrangement().main_latency_frames(), 288);
    }
    let playback = Playback::try_from_prepared_with_session(revision).unwrap();
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    let revision = control.publish(playback).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let mut source = [[0.0; 2]; 16];
    callback.render(&mut source).unwrap();
    let mut output = [0.0; 32];
    assert!(checked_host_finish(
        &mut callback,
        &mut output,
        &mut source,
        2,
        &Ok(()),
        0,
        Instant::now(),
    ));
    assert!(control.status.gain_recording_ready.load(Acquire));
    let target = Target {
        track_id: track.value(),
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: 0,
        canonical_revision: 1,
        audio_revision: revision,
        recording_epoch: 1,
        transport_epoch: control.status.transport_epoch.load(Acquire),
        gesture_serial: 1,
        sample_rate: 48_000,
    };
    (control, callback, target)
}

fn checked_host_finish<T: SizedSample + FromSample<f32>>(
    callback: &mut prepared::Callback,
    output: &mut [T],
    source: &mut [hex_engine::Frame],
    channels: usize,
    rendered: &Result<(), hex_engine::Invalid>,
    block_start_frame: u64,
    capture_start: Instant,
) -> bool
where
    f32: FromSample<T>,
{
    #[cfg(feature = "allocation-probe")]
    {
        let mut accepted = false;
        let measured = allocation_counter::measure(|| {
            accepted = finish_host_chunk(
                callback,
                output,
                source,
                channels,
                rendered,
                block_start_frame,
                capture_start,
            );
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        accepted
    }
    #[cfg(not(feature = "allocation-probe"))]
    {
        finish_host_chunk(
            callback,
            output,
            source,
            channels,
            rendered,
            block_start_frame,
            capture_start,
        )
    }
}

// Rendering and final conversion are independently instrumented. Construction,
// assertions, receipt collection and reclamation remain outside both scopes.
fn checked_recording_render(
    callback: &mut prepared::Callback,
    source: &mut [hex_engine::Frame],
) -> Result<(), hex_engine::Invalid> {
    #[cfg(feature = "allocation-probe")]
    {
        let mut result = Ok(());
        let info = allocation_counter::measure(|| {
            callback.begin_block();
            result = callback.render(source);
        });
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0)
        );
        result
    }
    #[cfg(not(feature = "allocation-probe"))]
    {
        callback.begin_block();
        callback.render(source)
    }
}

#[test]
fn gain_begin_racing_fault_and_prequeued_recovery_keeps_failure_cause() {
    let (mut control, mut callback, target) = recording_callback();
    let replacement =
        hex_engine::playback::Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap());
    control.publish(replacement).unwrap();
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    control.gain_recording.begin_gate = Some(gate.clone());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            gate.wait();
            callback.report_render_fault(Some(&hex_engine::Invalid("injected failure")), 16);
            callback.begin_block();
            gate.wait();
        });
        control.gain_recording.begin(target, 0.8).unwrap();
    });
    control.gain_recording.begin_gate = None;
    let mut source = [[0.0; 2]; 8];
    checked_recording_render(&mut callback, &mut source).unwrap();
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    assert!(!control.status.render_fault.load(Acquire));
    assert!(control.status.reserve_midi_begin().is_ok());
    control.status.midi_end();
}

#[test]
fn render_fault_aborts_a_racing_gain_take() {
    let (mut control, mut callback, target) = recording_callback();
    control.gain_recording.begin(target, 0.8).unwrap();
    control
        .status
        .render_fault
        .store(true, std::sync::atomic::Ordering::Release);
    let mut source = [[0.0; 2]; 8];
    checked_recording_render(&mut callback, &mut source).unwrap();
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
}

#[test]
fn device_error_aborts_a_queued_gain_take() {
    let (mut control, mut callback, target) = recording_callback();
    control.gain_recording.begin(target, 0.8).unwrap();
    control
        .status
        .device_fault
        .store(true, std::sync::atomic::Ordering::Release);
    let mut source = [[1.0; 2]; 8];
    assert!(checked_recording_render(&mut callback, &mut source).is_ok());
    assert_eq!(source, [[0.0; 2]; 8]);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    assert!(control.gain_recording.begin(target, 0.8).is_err());
}

#[test]
fn gain_recording_receipt_waits_for_serial_main_limiter_sample_to_be_written() {
    const DELAY: usize = 288;
    const TOUCH: usize = 16;
    const FIRST_WRITTEN: usize = TOUCH + DELAY;
    let (mut control, mut callback, target) = recording_callback_with_main_limiter(true);
    // The fixture has actually written sixteen initial zero frames. The
    // Limiter is transparent for this signal, with precisely 288 delay frames.
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut source = [[0.0; 2]; 128];
    let mut output = [0.0_f32; 256];
    let mut frame = TOUCH;
    for length in [16, 7, 63, 1, 31, 128].into_iter().cycle() {
        if frame == FIRST_WRITTEN {
            break;
        }
        let length = length.min(FIRST_WRITTEN - frame);
        let rendered = checked_recording_render(&mut callback, &mut source[..length]);
        assert!(rendered.is_ok());
        assert!(
            control.gain_recording.try_receipt().is_none(),
            "rendering alone is not sink delivery"
        );
        assert!(checked_host_finish(
            &mut callback,
            &mut output[..length * 2],
            &mut source[..length],
            2,
            &rendered,
            frame as u64,
            Instant::now()
        ));
        // Independent PCM oracle: Main retains every dry source frame for
        // 288 frames. None of the touched content is in this delivered prefix.
        for (offset, actual) in output[..length * 2].chunks_exact(2).enumerate() {
            let expected = if frame + offset < DELAY {
                [0.0, 0.0]
            } else {
                [0.25, -0.5]
            };
            assert_eq!(actual, expected);
        }
        assert!(
            control.gain_recording.try_receipt().is_none(),
            "gain must not be acknowledged before output frame 304 is written"
        );
        frame += length;
    }
    // The half-open delivered prefix ends at 304. Only this next successful
    // native write contains source frame 16 with the new fader gain.
    let rendered = checked_recording_render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(control.gain_recording.try_receipt().is_none());
    assert!(checked_host_finish(
        &mut callback,
        &mut output[..2],
        &mut source[..1],
        2,
        &rendered,
        FIRST_WRITTEN as u64,
        Instant::now()
    ));
    let first_gain = 1.0 - 0.2 / 240.0;
    assert!((output[0] - 0.25 * first_gain).abs() < 1e-6);
    assert!((output[1] + 0.5 * first_gain).abs() < 1e-6);
    assert_eq!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Applied {
            target,
            sequence: 1,
            gain: 0.8,
            performance_frame: TOUCH as u64,
            content_frame: TOUCH as u64,
            loop_pass: 0,
        })
    );
    assert!(control.gain_recording.try_receipt().is_none());
    control.request_shutdown();
    let rendered = checked_recording_render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(checked_host_finish(
        &mut callback,
        &mut output[..2],
        &mut source[..1],
        2,
        &rendered,
        (FIRST_WRITTEN + 1) as u64,
        Instant::now()
    ));
    control.reclaim();
}

fn host_copy_receipt_regression<T: SizedSample + FromSample<f32> + std::fmt::Debug>()
where
    f32: FromSample<T>,
{
    for channels in [1, 2, 4] {
        // Nonfinite conversion input, a render error with finite PCM, and
        // a refused final layout must all abort delivery identically.
        for refusal in 0..3 {
            let (mut control, mut callback, target) = recording_callback();
            control.gain_recording.begin(target, 0.8).unwrap();
            callback.begin_block();
            let mut source = [[0.0; 2]; 16];
            let rendered = callback.render(&mut source);
            assert!(rendered.is_ok());
            assert!(control.gain_recording.try_receipt().is_none());
            // Inject extremes after real engine rendering to exercise the
            // actual adapter's representable mean and delivery receipt.
            source[0] = [f32::MAX; 2];
            let count = channels * source.len();
            let mut output = vec![T::from_sample(0.0); count * 2];
            assert!(checked_host_finish(
                &mut callback,
                &mut output[..count],
                &mut source,
                channels,
                &rendered,
                16,
                Instant::now(),
            ));
            assert_eq!(output[0], T::from_sample(f32::MAX));
            assert!(matches!(control.gain_recording.try_receipt(),
                Some(Receipt::Applied { target: actual, sequence: 1, gain: 0.8, .. })
                if actual == target));
            let prefix = output[..count].to_vec();

            control.gain_recording.change(0.5).unwrap();
            callback.begin_block();
            let rendered = callback.render(&mut source);
            assert!(rendered.is_ok());
            assert!(source.iter().flatten().all(|sample| sample.is_finite()));
            assert!(control.gain_recording.try_receipt().is_none());
            let rendered = if refusal == 1 {
                Err(hex_engine::Invalid(
                    "host conversion regression render refusal",
                ))
            } else {
                if refusal == 0 {
                    source[15][1] = f32::NAN;
                }
                rendered
            };
            let output_end = if refusal == 2 {
                count * 2 - 1
            } else {
                count * 2
            };
            assert!(!checked_host_finish(
                &mut callback,
                &mut output[count..output_end],
                &mut source,
                channels,
                &rendered,
                32,
                Instant::now(),
            ));
            assert_eq!(output[..count], prefix);
            assert!(
                output[count..]
                    .iter()
                    .all(|value| *value == T::from_sample(0.0))
            );
            assert_eq!(source, [[0.0; 2]; 16]);
            assert!(control.status.render_fault.load(Acquire));
            assert!(!control.status.playing.load(Acquire));
            assert!(matches!(control.gain_recording.try_receipt(),
                Some(Receipt::Superseded { target: actual, sequence: 2 })
                if actual == target));
            assert!(matches!(control.gain_recording.try_receipt(),
                Some(Receipt::Aborted { target: actual, reason: AbortReason::OutputFailed })
                if actual == target));
            assert!(control.gain_recording.try_receipt().is_none());
            assert!(control.gain_recording.target().is_none());

            // A later successful silent copy must never acknowledge the
            // aborted value or alter samples in the committed prefix.
            callback.begin_block();
            let rendered = callback.render(&mut source);
            assert!(rendered.is_ok());
            assert_eq!(source, [[0.0; 2]; 16]);
            assert!(checked_host_finish(
                &mut callback,
                &mut output[count..],
                &mut source,
                channels,
                &rendered,
                48,
                Instant::now(),
            ));
            assert!(control.gain_recording.try_receipt().is_none());
            assert_eq!(output[..count], prefix);
        }
    }
}

#[test]
fn zero_frame_zero_rate_and_overflow_callbacks_do_not_record_spurious_deadline_misses() {
    use std::sync::atomic::Ordering::Relaxed;

    let (control, _callback) = prepared::channel(48_000).unwrap();
    let status = &control.status;

    assert_eq!(
        super::record_callback_timing(status, 50_000, 0, 48_000),
        None
    );
    assert_eq!(super::record_callback_timing(status, 50_000, 256, 0), None);
    assert_eq!(
        super::record_callback_timing(status, 50_000, usize::MAX, 48_000),
        None
    );
    assert_eq!(status.deadline_misses.load(Relaxed), 0);

    // Normal callback under deadline does not miss; over deadline increments once.
    let deadline = super::record_callback_timing(status, 1_000_000, 480, 48_000);
    assert_eq!(deadline, Some(10_000_000));
    assert_eq!(status.deadline_misses.load(Relaxed), 0);
    assert_eq!(
        super::record_callback_timing(status, 10_000_001, 480, 48_000),
        Some(10_000_000)
    );
    assert_eq!(status.deadline_misses.load(Relaxed), 1);
}

#[test]
fn actual_host_finish_commits_extrema_but_refused_chunks_never_acknowledge_gain() {
    host_copy_receipt_regression::<f32>();
    host_copy_receipt_regression::<i16>();
    host_copy_receipt_regression::<cpal::I24>();
    host_copy_receipt_regression::<i32>();
    host_copy_receipt_regression::<u16>();
}

#[test]
fn output_buffer_negotiation_supports_explicit_sizes_plugin_bridge_subslicing_and_refusals() {
    let range = cpal::SupportedBufferSize::Range { min: 64, max: 1024 };

    // DeviceDefault with explicit buffer size accepts valid range and refuses out-of-range.
    let plan = negotiate_output_buffer_plan(
        range,
        Some(128),
        PreparedOutputKind::WorkerReliable(WorkerOutputProfile::DeviceDefault),
        48_000,
        48_000,
    )
    .unwrap();
    assert_eq!(plan.hardware_buffer, Some(128));
    assert_eq!(plan.bridge, None);

    let err = negotiate_output_buffer_plan(
        cpal::SupportedBufferSize::Range { min: 128, max: 512 },
        Some(64),
        PreparedOutputKind::WorkerReliable(WorkerOutputProfile::DeviceDefault),
        48_000,
        48_000,
    )
    .unwrap_err();
    assert!(err.contains("64") && err.contains("128..=512"));

    let unknown_err = negotiate_output_buffer_plan(
        cpal::SupportedBufferSize::Unknown,
        Some(256),
        PreparedOutputKind::WorkerReliable(WorkerOutputProfile::DeviceDefault),
        48_000,
        48_000,
    )
    .unwrap_err();
    assert!(unknown_err.contains("configurable buffer sizes"));

    // PluginBridge with buffer <= plugin quantum (128) keeps 1:1 quantum.
    let bridge_small = negotiate_output_buffer_plan(
        range,
        Some(128),
        PreparedOutputKind::WorkerReliable(WorkerOutputProfile::PluginBridge),
        48_000,
        48_000,
    )
    .unwrap();
    assert_eq!(bridge_small.hardware_buffer, Some(128));
    assert_eq!(bridge_small.bridge.unwrap().project_quantum, 128);
    assert_eq!(bridge_small.bridge.unwrap().device_frames, Some(128));

    // PluginBridge with larger buffer (512 or 1024) opens hardware at requested size
    // while keeping plugin quantum bounded for safe callback sub-slicing.
    let bridge_large = negotiate_output_buffer_plan(
        range,
        Some(1024),
        PreparedOutputKind::WorkerReliable(WorkerOutputProfile::PluginBridge),
        48_000,
        48_000,
    )
    .unwrap();
    assert_eq!(bridge_large.hardware_buffer, Some(1024));
    assert_eq!(
        bridge_large.bridge.unwrap().project_quantum,
        hex_plugin_host::transport::MAX_FRAMES as u16
    );
    assert_eq!(bridge_large.bridge.unwrap().device_frames, None);

    // Explicit 64, 128, and 256-frame plugin bridge quanta configure matching
    // hardware buffers when no buffer size is forced, and sub-slice larger
    // hardware buffers (e.g. 512) cleanly down to the selected quantum.
    use super::PluginBridgeQuantum;
    for quantum in [
        PluginBridgeQuantum::Frames64,
        PluginBridgeQuantum::Frames128,
        PluginBridgeQuantum::Frames256,
    ] {
        let profile = WorkerOutputProfile::PluginBridgeQuantum(quantum);
        assert_eq!(
            PluginBridgeQuantum::from_frames(quantum.frames()),
            Some(quantum)
        );
        let default_plan = negotiate_output_buffer_plan(
            range,
            None,
            PreparedOutputKind::WorkerReliable(profile),
            48_000,
            48_000,
        )
        .unwrap();
        assert_eq!(
            default_plan.hardware_buffer,
            Some(u32::from(quantum.frames()))
        );
        assert_eq!(
            default_plan.bridge.unwrap().project_quantum,
            quantum.frames()
        );
        assert_eq!(
            default_plan.bridge.unwrap().device_frames,
            Some(quantum.frames())
        );

        let subsliced_plan = negotiate_output_buffer_plan(
            range,
            Some(512),
            PreparedOutputKind::WorkerReliable(profile),
            48_000,
            48_000,
        )
        .unwrap();
        assert_eq!(subsliced_plan.hardware_buffer, Some(512));
        assert_eq!(
            subsliced_plan.bridge.unwrap().project_quantum,
            quantum.frames()
        );
        assert_eq!(subsliced_plan.bridge.unwrap().device_frames, None);
    }
    assert_eq!(PluginBridgeQuantum::from_frames(96), None);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn successful_and_failed_host_conversion_allocate_nothing() {
    let source = [[f32::MAX; 2]; 256];
    let mut invalid = source;
    invalid[255][1] = f32::NAN;
    let mut floats = [0.0; 1024];
    let mut signed = [0_i16; 1024];
    let mut unsigned = [0_u16; 1024];
    let mut outcomes = [false; 6];
    let measured = allocation_counter::measure(|| {
        for channels in [1, 2, 4] {
            let samples = 256 * channels;
            outcomes[0] = copy_host_chunk(&mut floats[..samples], &source, channels);
            outcomes[1] = copy_host_chunk(&mut signed[..samples], &source, channels);
            outcomes[2] = copy_host_chunk(&mut unsigned[..samples], &source, channels);
            outcomes[3] = copy_host_chunk(&mut floats[..samples], &invalid, channels);
            outcomes[4] = copy_host_chunk(&mut signed[..samples], &invalid, channels);
            outcomes[5] = copy_host_chunk(&mut unsigned[..samples], &invalid, channels);
        }
    });
    assert_eq!(outcomes, [true, true, true, false, false, false]);
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn explicit_bridge_quantum_survives_smaller_hardware_buffers() {
    use super::PluginBridgeQuantum;
    let fixed = WorkerOutputProfile::PluginBridgeQuantum(PluginBridgeQuantum::Frames256);
    for frames in [64, 128] {
        let supported = cpal::SupportedBufferSize::Range {
            min: 64,
            max: frames,
        };
        for request in [None, Some(frames)] {
            for (profile, expected) in [
                (WorkerOutputProfile::PluginBridge, frames as u16),
                (fixed, 256),
            ] {
                let plan = negotiate_output_buffer_plan(
                    supported,
                    request,
                    PreparedOutputKind::WorkerReliable(profile),
                    44_100,
                    44_100,
                )
                .unwrap();
                assert_eq!(plan.hardware_buffer, Some(frames));
                let bridge = plan.bridge.unwrap();
                assert_eq!(bridge.device_frames, Some(frames as u16));
                assert_eq!(bridge.project_quantum, expected);
            }
        }
    }
}

#[test]
fn late_callbacks_keep_only_complete_recent_misses_since_reset() {
    use std::sync::atomic::Ordering::Relaxed;
    let status = prepared::Status::default();
    status.playing.store(true, Relaxed);
    status.applied_revision.store(52, Relaxed);
    for n in 1..=12 {
        status.position.store(100 + n, Relaxed);
        status.performance_frame.store(500 + n, Relaxed);
        super::record_callback_timing(&status, 10_000_000 + n, 480, 48_000);
        super::record_callback_timing(&status, 10_000_000, 480, 48_000);
    }
    let count = status.deadline_misses.load(Relaxed);
    assert_eq!(count, 12);
    let history = status.cpu_meter.recent_misses(count, count);
    assert_eq!(history.len(), 8);
    for (number, miss) in (5..=12).rev().zip(&history) {
        assert_eq!(
            *miss,
            crate::cpu_meter::DeadlineMiss {
                number,
                elapsed_ns: 10_000_000 + number,
                deadline_ns: 10_000_000,
                frames: 480,
                rate: 48_000,
                revision: 52,
                playing: true,
                arrangement_frame: 100 + number,
                performance_frame: 500 + number,
            }
        );
    }
    assert_eq!(status.cpu_meter.recent_misses(count, 2), history[..2]);
    assert!(status.cpu_meter.recent_misses(count, 0).is_empty());
    assert!(status.cpu_meter.recent_misses(4, 4).is_empty());
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| {
            for _ in 0..16 {
                super::record_callback_timing(&status, 4_000_000, 128, 44_100);
            }
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
}

#[test]
fn stereo_float_output_preserves_bits_and_rejects_nonfinite_vector_and_tail_samples() {
    let mut source = [[f32::from_bits(1), -0.0]; 129];
    source[127] = [f32::MAX, f32::MIN];
    let mut output = [0.0_f32; 258];
    assert!(copy_host_chunk(&mut output, &source, 2));
    for (sample, expected) in output.iter().zip(source.as_flattened()) {
        assert_eq!(sample.to_bits(), expected.to_bits());
    }
    for index in [0, 15, 16, 255, 257] {
        let mut invalid = source;
        invalid.as_flattened_mut()[index] = f32::INFINITY;
        output.fill(1.0);
        assert!(!copy_host_chunk(&mut output, &invalid, 2));
        assert_eq!(output, [0.0; 258]);
    }
}

#[test]
fn dsp_worker_period_respects_fixed_output_buffer_and_device_clock() {
    use std::time::Duration;
    assert_eq!(
        crate::worker_pool::worker_period(44_100, 48_000, None),
        Duration::from_nanos(5_804_989)
    );
    let supported = cpal::SupportedBufferSize::Range { min: 32, max: 1024 };
    let kind = PreparedOutputKind::WorkerReliable(WorkerOutputProfile::PluginBridge);
    for (device_rate, frames, expected_ns) in [
        (44_100, 128, 2_902_494),
        (48_000, 64, 1_333_333),
        (44_100, 512, 5_804_989),
    ] {
        let plan = negotiate_output_buffer_plan(supported, Some(frames), kind, device_rate, 44_100)
            .unwrap();
        assert_eq!(
            crate::worker_pool::worker_period(44_100, device_rate, plan.hardware_buffer),
            Duration::from_nanos(expected_ns)
        );
    }
}
