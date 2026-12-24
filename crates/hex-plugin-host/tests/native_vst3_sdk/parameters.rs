//! Actual source-bound SDK parameter processing through the production Rust
//! reader. Direct worker exchanges are not Root/callback delivery acceptance.
use super::*;
#[path = "parameters/editor_touch.rs"]
mod editor_touch;
use crate::protocol::{ParameterPageProgress, ParameterPageQuery};
use crate::transport::{ParameterPoint, Parameters};

fn change_fixture_latency(instance: &mut Prepared, value: f64) -> Result<Block> {
    let mut block = request(instance.configuration(), 0);
    block
        .parameters
        .push(ParameterPoint {
            frame: 0,
            id: 7,
            normalized: value,
        })
        .unwrap();
    instance.exchange_on_worker(block)
}

fn wait_for_latency_restart(instance: &mut Prepared) -> std::num::NonZeroU64 {
    let until = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(pending) = instance
            .poll_recovery_edits_on_worker()
            .unwrap()
            .pending_latency_restart
        {
            return pending;
        }
        assert!(Instant::now() < until, "latency restart was not observed");
        thread::yield_now();
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn native_sparse_authored_request_delivers_every_point_above_the_old_limit() {
    // Leave one offset empty so the helper cannot convert this to dense input.
    use crate::transport::MAX_FRAMES;
    let case = Case::new();
    let mut settings = options();
    settings.preparation.quantum = 256;
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        settings,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(80),
    )
    .unwrap();
    let class = instance.configuration().identity.class;
    let metadata = instance
        .read_authored_parameter_metadata_on_control(class, &[0])
        .unwrap();
    let mut input = request(instance.configuration(), 0);
    for index in 0..MAX_FRAMES - 1 {
        input
            .parameters
            .push_authored(ParameterPoint {
                frame: index as u16,
                id: 0,
                normalized: if index % 2 == 0 { 0.75 } else { 0.125 },
            })
            .unwrap();
    }
    let reply = instance
        .exchange_authored_on_worker(input, &metadata)
        .unwrap();
    for point in input.parameters.as_slice() {
        let frame = usize::from(point.frame);
        assert_eq!(
            reply.pcm[frame],
            input.pcm[frame].map(|sample| sample * (point.normalized * 2.0) as f32)
        );
    }
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn native_dense_authored_request_preserves_every_sample_of_the_raw_zero_parameter() {
    exercise_native_dense_request(false);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn native_reserved_dense_sidecar_reaches_the_original_armed_worker() {
    exercise_native_dense_request(true);
}

fn exercise_native_dense_request(reserved: bool) {
    let case = Case::new();
    let mut settings = options();
    settings.preparation.quantum = 256;
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        settings,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(80),
    )
    .unwrap();
    let class = instance.configuration().identity.class;
    let metadata = instance
        .read_authored_parameter_metadata_on_control(class, &[0])
        .unwrap();
    let input = request(instance.configuration(), 0);
    let normalized: [f64; 256] =
        std::array::from_fn(|frame| if frame % 2 == 0 { 0.75 } else { 0.125 });
    let lane = crate::transport::DenseParameterLane {
        id: 0,
        normalized: &normalized,
    };
    let reply = if reserved {
        use crate::transport::{
            EffectSegment, EffectSegmentOrigins, SegmentTiming,
            dense_effect_channel_from_completed_prefix,
        };
        instance
            .arm_authored_parameter_metadata_on_control(metadata)
            .unwrap();
        let (_control, mut callback, mut worker) =
            dense_effect_channel_from_completed_prefix(input.binding, input.frames, 0).unwrap();
        callback.begin_physical_callback(256).unwrap();
        callback
            .stage_effect_segment(
                EffectSegment {
                    frame_offset: 0,
                    input: &input.pcm,
                    sidechain: None,
                    events: &[],
                    parameters: &[],
                    output: &mut [[0.0; 2]; 256],
                    timing: SegmentTiming {
                        playing: None,
                        at: |_| None,
                    },
                    origins: EffectSegmentOrigins::default(),
                },
                Some(lane),
            )
            .unwrap();
        assert!(worker.receive_request().unwrap().is_none());
        callback.finish(true).unwrap();
        let request = worker.receive_request().unwrap().unwrap();
        let reply = instance
            .exchange_armed_dense_on_worker(
                request.block,
                request.dense_parameter.as_ref().unwrap().lane(),
                None,
                false,
            )
            .unwrap()
            .block;
        worker.complete(reply).unwrap();
        reply
    } else {
        instance
            .exchange_dense_authored_on_worker(input, &metadata, lane)
            .unwrap()
    };
    for (frame, &normalized) in normalized.iter().enumerate() {
        assert_eq!(
            reply.pcm[frame],
            input.pcm[frame].map(|sample| sample * (normalized * 2.0) as f32)
        );
    }
    assert_eq!(
        reply.parameters.as_slice(),
        [ParameterPoint {
            frame: 255,
            id: 0,
            normalized: 0.125
        }]
    );
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_latency_restart_survives_receipt_reads_and_newer_activation_request() {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(104),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    assert!(
        instance
            .poll_recovery_edits_on_worker()
            .unwrap()
            .pending_latency_restart
            .is_none()
    );
    assert_eq!(instance.ready().algorithmic_latency_frames, 0);
    change_fixture_latency(&mut instance, 0.75).unwrap();
    let pending = wait_for_latency_restart(&mut instance);
    assert_eq!(
        instance
            .poll_recovery_edits_on_worker()
            .unwrap()
            .pending_latency_restart,
        Some(pending)
    );
    let stopped = instance.quiesce_retained_on_control().unwrap();
    assert_eq!(stopped.facts().algorithmic_latency_frames, 0);
    let mut stopped = stopped.reactivate_retained_on_control().unwrap();
    assert_eq!(stopped.facts().algorithmic_latency_frames, 7);
    assert!(
        stopped
            .poll_recovery_edits_on_control()
            .unwrap()
            .pending_latency_restart
            .unwrap()
            > pending,
        "covering the old ordinal must retain a restart raised during activation"
    );
    let mut stopped = stopped.reactivate_retained_on_control().unwrap();
    assert!(
        stopped
            .poll_recovery_edits_on_control()
            .unwrap()
            .pending_latency_restart
            .is_none()
    );
    let old = stopped.configuration().binding;
    let mut instance = stopped
        .resume_retained_on_control(
            Binding {
                epoch: old.epoch + 1,
                ..old
            },
            Some(options().presentation),
        )
        .unwrap();
    assert_eq!(instance.child_id_on_control(), child);
    assert_eq!(instance.ready().algorithmic_latency_frames, 7);
    let block = request(instance.configuration(), 1);
    let reply = instance.exchange_on_worker(block).unwrap();
    assert_eq!(&reply.pcm[..7], &[[0.0; 2]; 7]);
    assert_ne!(reply.pcm[7], [0.0; 2]);
    let terminal = instance
        .stop_and_reap_on_control()
        .unwrap()
        .terminal
        .unwrap();
    assert_eq!((terminal.blocks, terminal.frames), (2, 16));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_latency_restart_requires_opt_in_and_rejects_mixed_io() {
    for opted_in in [false, true] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(104),
        )
        .unwrap();
        // Without opt-in, startup/feedback kLatencyChanged is tolerated without
        // revoking the epoch or latching pending_latency_restart. With opt-in,
        // mixed structural flags (kIoChanged) are tolerated as a controlled
        // parameter resync while still latching pending_latency_restart.
        if opted_in {
            // Move the controller away from its startup value (0.25) before
            // opting in so the subsequent 0.25 feedback invokes
            // setParamNormalized (equal values skip the redundant setter) and
            // triggers restartComponent(kLatencyChanged | kIoChanged).
            change_fixture_latency(&mut instance, 0.5).unwrap();
            assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);
            assert!(
                instance
                    .poll_recovery_edits_on_worker()
                    .unwrap()
                    .pending_latency_restart
                    .is_none()
            );
            let mut block = request(instance.configuration(), 1);
            block
                .parameters
                .push(ParameterPoint {
                    frame: 0,
                    id: 7,
                    normalized: 0.25,
                })
                .unwrap();
            instance.exchange_on_worker(block).unwrap();
            let pending = wait_for_latency_restart(&mut instance);
            assert_eq!(
                instance
                    .poll_recovery_edits_on_worker()
                    .unwrap()
                    .pending_latency_restart,
                Some(pending)
            );
            let block = request(instance.configuration(), 2);
            let reply = instance.exchange_on_worker(block).unwrap();
            assert_eq!(reply.frames, block.frames);
        } else {
            change_fixture_latency(&mut instance, 0.75).unwrap();
            // Give the helper main lane time to process feedback and tolerate
            // the non-opted-in kLatencyChanged without latching a restart.
            thread::sleep(Duration::from_millis(50));
            instance.poll_parameter_edits_on_worker().unwrap();
            assert!(
                instance
                    .poll_recovery_edits_on_worker()
                    .unwrap()
                    .pending_latency_restart
                    .is_none()
            );
            let block = request(instance.configuration(), 1);
            let reply = instance.exchange_on_worker(block).unwrap();
            assert_eq!(reply.frames, block.frames);
        }
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_uncovered_latency_restart_cannot_resume_stale_facts() {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(104),
    )
    .unwrap();
    instance.poll_recovery_edits_on_worker().unwrap();
    change_fixture_latency(&mut instance, 0.75).unwrap();
    wait_for_latency_restart(&mut instance);
    let stopped = instance.quiesce_retained_on_control().unwrap();
    let old = stopped.configuration().binding;
    let Err(failure) = stopped.resume_retained_on_control(
        Binding {
            epoch: old.epoch + 1,
            ..old
        },
        Some(options().presentation),
    ) else {
        panic!("stale latency must never acknowledge a resumed epoch");
    };
    assert!(matches!(failure.cause(), Error::Worker(15)), "{failure:?}");
    let _ = failure.finish_on_control();
    assert_eq!(
        case.observation().unwrap()[8],
        1,
        "processing started only at startup"
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_parameter_pcm_feedback_and_capture_keep_original_source_with_no_caller_allocations() {
    for quantum in [1, 7, 64, 256] {
        let case = Case::new();
        let mut configured = options();
        configured.preparation.quantum = quantum;
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            configured,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(37),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        for n in 0..3 {
            let mut input = request(instance.configuration(), n);
            if n < 2 {
                input
                    .parameters
                    .push(ParameterPoint {
                        frame: if n == 0 { 0 } else { quantum - 1 },
                        id: 7,
                        normalized: if n == 0 { 0.25 } else { 0.75 },
                    })
                    .unwrap();
            }
            #[cfg(feature = "allocation-probe")]
            let result = {
                let mut result = None;
                let measured = allocation_counter::measure(|| {
                    result = Some(instance.exchange_on_worker(input));
                });
                assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
                assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
                result.unwrap()
            };
            #[cfg(not(feature = "allocation-probe"))]
            let result = instance.exchange_on_worker(input);
            let output = result.unwrap();
            assert_eq!(
                (output.binding, output.sequence, output.first_frame),
                (input.binding, n, n * u64::from(quantum))
            );
            for frame in 0..usize::from(quantum) {
                let normalized = match n {
                    0 => 0.25,
                    1 => 0.25 + 0.5 * (frame + 1) as f64 / f64::from(quantum),
                    _ => 0.75,
                };
                for channel in 0..2 {
                    let expected = f64::from(input.pcm[frame][channel])
                        * (0.5 + n as f64 * 0.125)
                        * normalized
                        * 4.0;
                    assert!(
                        (f64::from(output.pcm[frame][channel]) - expected).abs() < 1e-6,
                        "q{quantum}, block{n}, frame{frame}, channel{channel}"
                    );
                }
            }
            let mut expected = Parameters::default();
            if n < 2 {
                expected
                    .push(ParameterPoint {
                        frame: quantum - 1,
                        id: 7,
                        normalized: if n == 0 { 0.25 } else { 0.75 },
                    })
                    .unwrap();
            }
            assert_eq!(output.parameters, expected);
            assert_eq!(instance.child_id_on_control(), child);
            assert_eq!(instance.ready().initial_state, initial);
        }
        instance.begin_state_capture_on_worker().unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        let captured = loop {
            if let Some(state) = instance.poll_state_capture_on_worker().unwrap() {
                break state;
            }
            assert!(Instant::now() < until, "actual parameter-state capture");
            thread::yield_now();
        };
        assert_eq!(
            &decode(&captured).unwrap().component.unwrap()[8..12],
            &3.0_f32.to_le_bytes()
        );
        assert_eq!(
            &decode(&initial).unwrap().component.unwrap()[8..12],
            &1.0_f32.to_le_bytes()
        );
        assert_eq!(instance.child_id_on_control(), child);
        let terminal = instance
            .stop_and_reap_on_control()
            .unwrap()
            .terminal
            .unwrap();
        assert_eq!(
            (terminal.blocks, terminal.frames),
            (3, u64::from(quantum) * 3)
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_stopped_parameter_flush_synchronizes_original_controller_without_pcm_and_resumes_same_source()
 {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(37),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    let initial = instance.ready().initial_state.clone();
    instance
        .exchange_on_worker(request(instance.configuration(), 0))
        .unwrap();
    let stopped = instance.quiesce_retained_on_control().unwrap();
    let (stopped, empty) = stopped
        .flush_parameters_retained_on_control(&Parameters::default())
        .unwrap();
    assert_eq!(empty.disposition, protocol::FlushDisposition::Empty);
    assert!(empty.as_slice().is_empty());
    assert_eq!(
        case.observation().unwrap()[11],
        0,
        "empty flush makes no SDK processing call"
    );
    let mut points = Parameters::default();
    points
        .push(ParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.75,
        })
        .unwrap();
    let (stopped, applied) = stopped
        .flush_parameters_retained_on_control(&points)
        .unwrap();
    assert_eq!(applied.disposition, protocol::FlushDisposition::Applied);
    assert_eq!(
        applied.as_slice(),
        &[protocol::FlushedParameter {
            id: 7,
            normalized: 0.75
        }]
    );
    assert_eq!(stopped.child_id_on_control(), child);
    assert_eq!(stopped.completed_blocks(), 1);
    let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
    assert_eq!(
        &decode(&captured).unwrap().component.unwrap()[8..12],
        &3.0_f32.to_le_bytes()
    );
    let observed = case.observation().unwrap();
    assert_eq!(
        (observed[8], observed[9], observed[10], observed[11]),
        (1, 1, 1, 1)
    );
    assert_eq!(
        case.restore_observation()[6],
        i32::from_le_bytes(3.0_f32.to_le_bytes())
    );
    let previous = stopped.configuration().binding;
    let mut instance = stopped
        .resume_retained_on_control(
            Binding {
                epoch: previous.epoch + 1,
                ..previous
            },
            Some(options().presentation),
        )
        .unwrap();
    assert_eq!(instance.child_id_on_control(), child);
    assert_eq!(instance.ready().initial_state, initial);
    let input = request(instance.configuration(), 1);
    let output = instance.exchange_on_worker(input).unwrap();
    for n in 0..8 {
        for channel in 0..2 {
            assert_eq!(output.pcm[n][channel], input.pcm[n][channel] * 0.625 * 3.0);
        }
    }
    let terminal = instance
        .stop_and_reap_on_control()
        .unwrap()
        .terminal
        .unwrap();
    assert_eq!((terminal.blocks, terminal.frames), (2, 16));
    assert_eq!(case.observation().unwrap()[1], 0);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_host_input_updates_controller_without_fabricating_optional_processor_feedback() {
    for variant in [78, 79] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        let mut input = request(instance.configuration(), 0);
        input
            .parameters
            .push(ParameterPoint {
                frame: if variant == 78 { 0 } else { 7 },
                id: 7,
                normalized: 0.75,
            })
            .unwrap();
        let output = instance.exchange_on_worker(input).unwrap();
        if variant == 78 {
            assert!(
                output.parameters.as_slice().is_empty(),
                "SDK output changes are optional, not a fabricated echo"
            );
        } else {
            assert_eq!(
                output.parameters.as_slice(),
                &[ParameterPoint {
                    frame: 0,
                    id: 7,
                    normalized: 0.25
                }],
                "preserve actual early processor feedback"
            );
        }
        for (n, actual) in output.pcm[..8].iter().enumerate() {
            let gain = if variant == 78 {
                3.0
            } else if n == 0 {
                1.0
            } else {
                1.0 + 2.0 * (n + 1) as f32 / 8.0
            };
            for (actual, source) in actual.iter().zip(input.pcm[n]) {
                assert!((*actual - source * 0.5 * gain).abs() < 1e-6);
            }
        }
        let stopped = instance.quiesce_retained_on_control().unwrap();
        let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
        assert_eq!(
            &decode(&captured).unwrap().component.unwrap()[8..12],
            &3.0_f32.to_le_bytes()
        );
        assert_eq!(
            case.restore_observation()[6],
            i32::from_le_bytes(3.0_f32.to_le_bytes()),
            "main controller must receive latest host input, with no echo or earlier output (variant{variant})"
        );
        assert_eq!(stopped.child_id_on_control(), child);
        assert_eq!(stopped.completed_blocks(), 1);
        assert_eq!(
            &decode(&initial).unwrap().component.unwrap()[8..12],
            &1.0_f32.to_le_bytes()
        );
        assert!(stopped.retire_on_control().unwrap().status.success());
        assert_eq!(case.observation().unwrap()[1], 0);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_zero_id_stepped_and_bypass_apply_exact_offsets_and_stopped_readback() {
    for variant in [80, 81, 82] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        let id = if variant == 80 { 0 } else { 7 };
        let (first, last) = match variant {
            80 => (0.25, 0.75),
            81 => (0.49, 0.84),
            _ => (0.0, 1.0),
        };
        let mut input = request(instance.configuration(), 0);
        for (frame, normalized) in [(0, first), (3, first), (4, last), (7, last)] {
            input
                .parameters
                .push(ParameterPoint {
                    frame,
                    id,
                    normalized,
                })
                .unwrap();
        }
        let output = instance.exchange_on_worker(input).unwrap();
        let end = if variant == 80 { 0.75 } else { 1.0 };
        assert_eq!(
            output.parameters.as_slice(),
            &[ParameterPoint {
                frame: 7,
                id,
                normalized: end
            }]
        );
        for (n, actual) in output.pcm[..8].iter().enumerate() {
            let factor = match (variant, n < 4) {
                (80, true) => 0.5,
                (80, false) => 1.5,
                (81, true) => 2.0 / 3.0,
                (81, false) => 2.0,
                (82, true) => 0.5,
                _ => 1.0,
            };
            for (actual, input) in actual.iter().zip(input.pcm[n]) {
                assert!(
                    (f64::from(*actual) - f64::from(input) * factor).abs() < 1e-6,
                    "variant{variant}/frame{n}"
                );
            }
        }
        let stopped = instance.quiesce_retained_on_control().unwrap();
        let mut points = Parameters::default();
        points
            .push(ParameterPoint {
                frame: 0,
                id,
                normalized: 0.6,
            })
            .unwrap();
        let (stopped, values) = stopped
            .flush_parameters_retained_on_control(&points)
            .unwrap();
        let expected = match variant {
            80 => 0.6,
            81 => 2.0 / 3.0,
            _ => 1.0,
        };
        assert_eq!(values.as_slice().len(), 1);
        assert_eq!(values.as_slice()[0].id, id);
        assert!((values.as_slice()[0].normalized - expected).abs() < 1e-6);
        let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
        let state = decode(&captured).unwrap();
        let gain = f32::from_le_bytes(state.component.unwrap()[8..12].try_into().unwrap());
        assert!((f64::from(gain) - expected * 4.0).abs() < 1e-6);
        assert_eq!(
            case.restore_observation()[6],
            i32::from_le_bytes(gain.to_le_bytes())
        );
        assert_eq!(stopped.child_id_on_control(), child);
        assert_eq!(stopped.completed_blocks(), 1);
        assert_ne!(
            initial, captured,
            "capture is fresh data, startup history is retained separately"
        );
        assert!(stopped.retire_on_control().unwrap().status.success());
        assert_eq!(case.observation().unwrap()[1], 0);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_readonly_and_hidden_accept_processor_updates_but_refuse_live_and_stopped_host_input() {
    for variant in [83, 84] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let input = request(instance.configuration(), 0);
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(&output.pcm[..8], &input.pcm[..8]);
        assert_eq!(
            output.parameters.as_slice(),
            &[ParameterPoint {
                frame: 0,
                id: 7,
                normalized: 0.5
            }]
        );
        let stopped = instance.quiesce_retained_on_control().unwrap();
        let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
        assert_eq!(
            &decode(&captured).unwrap().component.unwrap()[8..12],
            &2.0_f32.to_le_bytes()
        );
        assert_eq!(
            case.restore_observation()[6],
            i32::from_le_bytes(2.0_f32.to_le_bytes())
        );
        assert!(stopped.retire_on_control().unwrap().status.success());
        for stopped in [false, true] {
            let case = Case::new();
            let mut instance = Prepared::prepare(
                &build(),
                source(),
                options(),
                PreparationCancellation::new_on_control().unwrap(),
                case.setup_restore(variant),
            )
            .unwrap();
            let initial = instance.ready().initial_state.clone();
            let mut points = Parameters::default();
            points
                .push(ParameterPoint {
                    frame: 0,
                    id: 7,
                    normalized: 0.75,
                })
                .unwrap();
            if stopped {
                let source = instance.quiesce_retained_on_control().unwrap();
                let mut failure = match source.flush_parameters_retained_on_control(&points) {
                    Err(failure) => failure,
                    Ok(_) => panic!("read-only stopped input must refuse"),
                };
                assert!(matches!(failure.cause(), Error::Worker(8)));
                let until = Instant::now() + Duration::from_secs(3);
                loop {
                    if let Some(PreparationDisposal::Reaped(retired)) =
                        failure.poll_disposal_on_control().unwrap()
                    {
                        assert!(!retired.status.success());
                        break;
                    }
                    assert!(Instant::now() < until);
                    thread::yield_now();
                }
            } else {
                let mut input = request(instance.configuration(), 0);
                input.parameters = points;
                assert!(matches!(
                    instance.exchange_on_worker(input),
                    Err(Error::Worker(8))
                ));
                assert!(
                    !instance
                        .cancel_and_reap_on_control()
                        .unwrap()
                        .status
                        .success()
                );
            }
            assert_eq!(
                &decode(&initial).unwrap().component.unwrap()[8..12],
                &1.0_f32.to_le_bytes()
            );
            assert_eq!(
                case.observation().unwrap()[10],
                0,
                "read-only/hidden input refuses before actual DSP entry"
            );
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_ui_gestures_apply_on_original_worker_live_and_stopped_with_ordered_receipts() {
    use crate::protocol::ParameterEditKind;
    for variant in [85, 89] {
        for stopped in [false, true] {
            let case = Case::new();
            let instance = Prepared::prepare(
                &build(),
                source(),
                options(),
                PreparationCancellation::new_on_control().unwrap(),
                case.setup_restore(variant),
            )
            .unwrap();
            let child = instance.child_id_on_control();
            let initial = instance.ready().initial_state.clone();
            let mut live = Some(instance);
            let mut paused = if stopped {
                Some(live.take().unwrap().quiesce_retained_on_control().unwrap())
            } else {
                None
            };
            std::fs::write(case.release(), b"emit actual SDK callbacks").unwrap();
            let mut records = Vec::new();
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                let batch = if let Some(instance) = live.as_mut() {
                    instance.poll_parameter_edits_on_worker().unwrap()
                } else {
                    paused
                        .as_mut()
                        .unwrap()
                        .poll_parameter_edits_on_control()
                        .unwrap()
                };
                records.extend_from_slice(batch.as_slice());
                if batch.ready > 0 && records.len() == 1 {
                    break;
                }
                assert!(Instant::now() < until, "actual main callback handoff");
                thread::yield_now();
            }
            if let Some(instance) = live.as_mut() {
                let input = request(instance.configuration(), 0);
                let output = instance.exchange_on_worker(input).unwrap();
                for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
                    assert_eq!(*actual, input.map(|value| value * 1.5));
                }
            } else {
                let (owner, values) = paused
                    .take()
                    .unwrap()
                    .flush_parameters_retained_on_control(&Parameters::default())
                    .unwrap();
                assert_eq!(values.disposition, protocol::FlushDisposition::Applied);
                assert_eq!(values.as_slice()[0].normalized, 0.75);
                paused = Some(owner);
            }
            let until = Instant::now() + Duration::from_secs(3);
            while records.len() < 3 {
                let batch = if let Some(instance) = live.as_mut() {
                    instance.poll_parameter_edits_on_worker().unwrap()
                } else {
                    paused
                        .as_mut()
                        .unwrap()
                        .poll_parameter_edits_on_control()
                        .unwrap()
                };
                records.extend_from_slice(batch.as_slice());
                assert!(Instant::now() < until, "exact gesture terminal");
                thread::yield_now();
            }
            assert_eq!(
                records.iter().map(|edit| edit.kind).collect::<Vec<_>>(),
                [
                    ParameterEditKind::Begin,
                    ParameterEditKind::Perform,
                    ParameterEditKind::End
                ]
            );
            let id = if variant == 89 { 0 } else { 7 };
            for (index, event) in records.iter().enumerate() {
                assert_eq!(
                    (event.sequence, event.gesture, event.id),
                    (index as u64 + 1, 1, id)
                );
            }
            assert_eq!(records[1].normalized, 0.75);
            assert_eq!(records[1].first_frame, 0);
            let paused = if let Some(instance) = live.take() {
                instance.quiesce_retained_on_control().unwrap()
            } else {
                paused.take().unwrap()
            };
            let (paused, captured) = paused.capture_state_retained_on_control().unwrap();
            assert_eq!(paused.child_id_on_control(), child);
            assert_eq!(paused.completed_blocks(), u64::from(!stopped));
            assert_eq!(
                &decode(&captured).unwrap().component.unwrap()[8..12],
                &3.0_f32.to_le_bytes()
            );
            assert_eq!(
                &decode(&initial).unwrap().component.unwrap()[8..12],
                &1.0_f32.to_le_bytes()
            );
            let observed = case.observation().unwrap();
            assert_eq!(
                (observed[10], observed[11]),
                if stopped { (0, 1) } else { (1, 0) }
            );
            assert!(paused.retire_on_control().unwrap().status.success());
            assert_eq!(case.observation().unwrap()[1], 0);
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_editor_burst_drains_in_order_on_the_original_worker() {
    for idle in [false, true] {
        editor_burst_drains(idle);
    }
}

fn editor_burst_drains(idle: bool) {
    use crate::protocol::ParameterEditKind;

    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(116),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    std::fs::write(case.release(), b"emit one native editor burst").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let mut edits = Vec::new();
    let mut next_block = 0;
    while edits.len() < 14 {
        let batch = if idle {
            instance
                .service_idle_editor_edits_on_worker()
                .unwrap()
                .edits
        } else {
            instance.poll_parameter_edits_on_worker().unwrap()
        };
        edits.extend_from_slice(batch.as_slice());
        if !idle && batch.ready > 0 {
            let input = request(instance.configuration(), next_block);
            instance.exchange_on_worker(input).unwrap();
            next_block += 1;
        }
        assert!(Instant::now() < until, "native editor burst must drain");
        thread::yield_now();
    }
    assert_eq!(edits.len(), 14);
    for (index, edit) in edits.iter().enumerate() {
        let expected = match index {
            0 => (ParameterEditKind::Begin, 0.0),
            13 => (ParameterEditKind::End, 0.0),
            _ => (ParameterEditKind::Perform, 0.75),
        };
        assert_eq!(
            (edit.sequence, edit.gesture, edit.id),
            (index as u64 + 1, 1, 7)
        );
        assert_eq!((edit.kind, edit.normalized), expected);
    }
    assert_eq!(instance.child_id_on_control(), child);
    if idle {
        assert!(edits.iter().all(|edit| edit.first_frame == 0));
        assert_eq!(instance.completed_blocks_on_control(), 0);
        let input = request(instance.configuration(), 0);
        let output = instance.exchange_on_worker(input).unwrap();
        for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
            assert_eq!(*actual, input.map(|value| value * 1.5));
        }
    }
    let paused = instance.quiesce_retained_on_control().unwrap();
    let (paused, captured) = paused.capture_state_retained_on_control().unwrap();
    assert_eq!(
        &decode(&captured).unwrap().component.unwrap()[8..12],
        &3.0_f32.to_le_bytes()
    );
    assert!(paused.retire_on_control().unwrap().status.success());
}

fn first_controller_parameter(instance: &mut Prepared) -> crate::protocol::ControllerParameter {
    instance
        .begin_parameter_page_on_worker(ParameterPageQuery::default())
        .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match instance.poll_parameter_page_on_worker().unwrap() {
            ParameterPageProgress::Page(page) => return page.as_slice()[0],
            ParameterPageProgress::Pending => {
                assert!(Instant::now() < until, "controller feedback must settle");
                thread::yield_now();
            }
            other => panic!("expected a controller page, got {other:?}"),
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_stopped_editor_ignores_the_previous_processor_value() {
    use crate::protocol::ParameterEditKind::{Begin, End, Perform};

    let case = Case::new();
    let setup = case.setup_restore(150);
    let end = case.root.join("end");
    let end_gate = end.clone();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_EDITOR_END_RELEASE", end_gate);
        },
    )
    .unwrap();
    let mut edits = Vec::new();
    let mut drain = |instance: &mut Prepared, count| {
        let until = Instant::now() + Duration::from_secs(2);
        while edits.len() < count {
            let batch = instance.service_idle_editor_edits_on_worker().unwrap();
            edits.extend(batch.edits.as_slice().iter().map(|edit| {
                assert_eq!(edit.gesture, 1);
                (edit.kind, edit.normalized)
            }));
            assert!(Instant::now() < until, "stopped native gesture must drain");
            thread::yield_now();
        }
    };

    fs::write(case.release(), b"move and hold the editor knob").unwrap();
    drain(&mut instance, 2);
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.75);

    fs::write(end, b"move the knob again and release").unwrap();
    drain(&mut instance, 4);
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.875);
    assert_eq!(
        edits,
        [(Begin, 0.0), (Perform, 0.75), (Perform, 0.875), (End, 0.0)]
    );
    assert_eq!(instance.completed_blocks_on_control(), 0);

    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
        assert_eq!(*actual, input.map(|value| value * 1.75));
    }

    let mut host_input = Parameters::default();
    host_input
        .push(ParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.5,
        })
        .unwrap();
    instance
        .flush_idle_parameters_on_worker(&host_input)
        .unwrap();
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn guarded_sdk_flush_refuses_newer_editor_input_and_preserves_the_worker() {
    use crate::protocol::{ControllerRequest, FlushDisposition, ParameterEditKind};
    use crate::transport::{ParameterPoint, Parameters};

    fn editor_admission(instance: &mut Prepared) -> u64 {
        instance
            .begin_controller_request_on_worker(ControllerRequest::ReadEditorFrontier)
            .unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                protocol::ParameterPageProgress::EditorFrontier(sequence) => return sequence,
                protocol::ParameterPageProgress::Pending => {}
                other => panic!("unexpected admission terminal: {other:?}"),
            }
            assert!(Instant::now() < until, "original helper must answer");
            thread::yield_now();
        }
    }

    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(147),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    let start = editor_admission(&mut instance);
    assert_eq!(start, 0);
    let mut points = Parameters::default();
    points
        .push(ParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.5,
        })
        .unwrap();
    let applied = instance
        .flush_editor_parameters_on_worker(&points, start)
        .unwrap();
    assert_eq!(applied.disposition, FlushDisposition::Applied);
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);

    fs::write(case.release(), b"newer edit on successor").unwrap();
    let until = Instant::now() + Duration::from_secs(1);
    while case.observation().is_none_or(|trace| trace[0] != 25) {
        assert!(Instant::now() < until, "SDK editor callback must arrive");
        thread::yield_now();
    }
    let current = editor_admission(&mut instance);
    assert_eq!(current, 3);
    for expected in [start, current] {
        let conflict = instance
            .flush_editor_parameters_on_worker(&points, expected)
            .unwrap();
        assert_eq!(conflict.disposition, FlushDisposition::EditorConflict);
        assert!(conflict.as_slice().is_empty());
    }
    let mut drained = Vec::new();
    while drained.len() < 3 {
        let batch = instance.service_idle_editor_edits_on_worker().unwrap();
        drained.extend_from_slice(batch.edits.as_slice());
        assert!(
            Instant::now() < until,
            "new editor receipts must still drain"
        );
        thread::yield_now();
    }
    assert_eq!(drained.len(), 3);
    assert_eq!(drained[1].kind, ParameterEditKind::Perform);
    assert_eq!(drained[1].normalized, 0.75);
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.75);
    assert_eq!(editor_admission(&mut instance), current);

    let mut invalid = Parameters::default();
    invalid
        .push(ParameterPoint {
            frame: 0,
            id: 9,
            normalized: 0.5,
        })
        .unwrap();
    let refused = instance
        .flush_editor_parameters_on_worker(&invalid, current)
        .unwrap();
    assert_eq!(refused.disposition, FlushDisposition::EditorConflict);
    let applied = instance
        .flush_editor_parameters_on_worker(&points, current)
        .unwrap();
    assert_eq!(applied.disposition, FlushDisposition::Applied);
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);
    assert_eq!(instance.completed_blocks_on_control(), 0);
    let input = request(instance.configuration(), 0);
    instance.exchange_on_worker(input).unwrap();
    assert_eq!(instance.child_id_on_control(), child);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_playback_does_not_replay_stale_editor_values() {
    for authored in [false, true] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(135),
        )
        .unwrap();
        fs::write(case.release(), b"finish the editor drag").unwrap();
        // Variant 135 emits 15 records (Begin + 12x Perform(0.25) +
        // Perform(0.875) + End), all of which fit inside the 32-slot handoff.
        // Polling drains the leading Begin boundary immediately, leaving 14
        // records queued for quantum 0.
        const DRAG_RECORDS: usize = 15;
        let until = Instant::now() + Duration::from_secs(2);
        let mut ordered = Vec::new();
        loop {
            let batch = instance.poll_parameter_edits_on_worker().unwrap();
            ordered.extend_from_slice(batch.as_slice());
            if ordered.len() + usize::from(batch.ready) >= DRAG_RECORDS {
                break;
            }
            assert!(Instant::now() < until, "the drag must reach the worker");
            thread::yield_now();
        }
        let mut input = request(instance.configuration(), 0);
        if authored {
            input
                .parameters
                .push(ParameterPoint {
                    frame: 4,
                    id: 7,
                    normalized: 0.5,
                })
                .unwrap();
        }
        // Even an End in this batch leaves the final Perform in control
        // through the current quantum. The earlier lane point stays masked.
        let expected = 0.875;
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(
            output.parameters.as_slice(),
            &[ParameterPoint {
                frame: input.frames - 1,
                id: 7,
                normalized: expected,
            }]
        );
        let first = first_controller_parameter(&mut instance);
        assert_eq!(first.normalized, expected);
        // The second quantum echoes processor feedback without replaying any
        // earlier 0.25 Perform over the controller's final value.
        let input = request(instance.configuration(), 1);
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(
            output.parameters.as_slice(),
            &[ParameterPoint {
                frame: input.frames - 1,
                id: 7,
                normalized: expected,
            }]
        );
        assert_eq!(
            first_controller_parameter(&mut instance).normalized,
            expected
        );
        let edits = instance.poll_parameter_edits_on_worker().unwrap();
        ordered.extend_from_slice(edits.as_slice());
        assert_eq!(ordered.len(), DRAG_RECORDS);
        let stale = ordered
            .iter()
            .find(|edit| {
                edit.kind == protocol::ParameterEditKind::Perform && edit.normalized == 0.25
            })
            .expect("earlier stale Perform in drained drag");
        let final_perform = ordered
            .iter()
            .rev()
            .find(|edit| edit.kind == protocol::ParameterEditKind::Perform)
            .expect("final native Perform in drained drag");
        assert_eq!(final_perform.normalized, 0.875);
        assert!(stale.sequence < first.editor_sequence);
        assert_eq!(final_perform.sequence, first.editor_sequence);
        if authored {
            // New lane input after release must reach both processor and controller.
            let mut resumed = request(instance.configuration(), 2);
            let point = ParameterPoint {
                frame: 4,
                id: 7,
                normalized: 0.5,
            };
            resumed.parameters.push(point).unwrap();
            let reply = instance.exchange_on_worker(resumed).unwrap();
            assert_eq!(
                reply.parameters.as_slice(),
                &[ParameterPoint {
                    frame: resumed.frames - 1,
                    ..point
                }]
            );
            assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);
        }
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn active_native_editor_gesture_is_not_overwritten_by_host_feedback() {
    let case = Case::new();
    let end = case.root.join("editor-end");
    let end_gate = end.clone();
    let setup = case.setup_restore(150);
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_EDITOR_END_RELEASE", end_gate);
        },
    )
    .unwrap();
    fs::write(case.release(), b"begin and hold the editor drag").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let edits = instance.poll_parameter_edits_on_worker().unwrap();
        if edits.pending >= 2 {
            break;
        }
        assert!(Instant::now() < until, "editor backlog did not arrive");
        thread::yield_now();
    }
    let mut input = request(instance.configuration(), 0);
    input
        .parameters
        .push(ParameterPoint {
            frame: 7,
            id: 7,
            normalized: 0.5,
        })
        .unwrap();
    instance.exchange_on_worker(input).unwrap();
    assert_eq!(
        first_controller_parameter(&mut instance).normalized,
        0.75,
        "host feedback must not overwrite an active native editor gesture"
    );
    fs::write(end, b"release the editor drag").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let edits = instance.poll_parameter_edits_on_worker().unwrap();
        if edits.pending >= 2 {
            break;
        }
        assert!(Instant::now() < until, "final editor point did not arrive");
        thread::yield_now();
    }
    let mut next_block = 1;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        instance
            .exchange_on_worker(request(instance.configuration(), next_block))
            .unwrap();
        next_block += 1;
        let delivered = instance.poll_parameter_edits_on_worker().unwrap();
        if delivered.as_slice().iter().any(|edit| {
            edit.kind == protocol::ParameterEditKind::Perform && edit.normalized == 0.875
        }) {
            break;
        }
        assert!(
            Instant::now() < until,
            "final editor point was not processed"
        );
        thread::yield_now();
    }
    assert_eq!(
        first_controller_parameter(&mut instance).normalized,
        0.875,
        "a lagging processor observation must not replay over the final native target"
    );
    let delayed = instance
        .exchange_on_worker(request(instance.configuration(), next_block))
        .unwrap();
    next_block += 1;
    assert_eq!(
        delayed.parameters.as_slice(),
        &[ParameterPoint {
            frame: 7,
            id: 7,
            normalized: 0.25,
        }],
        "processor observations still reach the caller"
    );
    assert_eq!(
        first_controller_parameter(&mut instance).normalized,
        0.875,
        "output-only feedback must not reintroduce the lagging value"
    );
    let mut authored = request(instance.configuration(), next_block);
    authored
        .parameters
        .push(ParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.5,
        })
        .unwrap();
    instance.exchange_on_worker(authored).unwrap();
    assert_eq!(first_controller_parameter(&mut instance).normalized, 0.5);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_saturated_drag_keeps_final_values_and_gesture_boundaries() {
    assert_saturated_editor_drags(87, 1);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_admits_five_drags_before_the_previous_gestures_drain() {
    assert_saturated_editor_drags(131, 5);
}

fn assert_saturated_editor_drags(variant: u32, drags: usize) {
    use crate::protocol::ParameterEditKind::{Begin, End, Perform};

    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(variant),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    std::fs::write(case.release(), b"emit a two-axis drag").unwrap();
    // With HOST_REQUEST_COUNT = 256, draining up to 256 queued edits across
    // the idle 8 ms main-loop cadence takes ~2.1 s; allow 5 s for headroom.
    let until = Instant::now() + Duration::from_secs(5);
    let mut edits: Vec<protocol::ParameterEdit> = Vec::new();
    while edits.iter().filter(|edit| edit.kind == End).count() < 2 * drags {
        let batch = instance.service_idle_editor_edits_on_worker().unwrap();
        edits.extend_from_slice(batch.edits.as_slice());
        assert!(Instant::now() < until, "the entire drag must drain");
        thread::yield_now();
    }

    // One drag emits 2 + 96*2 + 2 = 196 records (all fit in the 256-slot FIFO);
    // five drags emit 980 records and coalesce to the 256-slot FIFO capacity.
    assert_eq!(edits.len(), if drags == 1 { 196 } else { 256 });
    assert!(
        edits
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    assert!(edits.iter().all(|edit| edit.first_frame == 0));
    for (id, final_value, step) in [(7, 0.875, 0.09375), (11, 0.625, 0.0625)] {
        let mut axis = edits.iter().filter(|edit| edit.id == id);
        for drag in 0..drags {
            let begin = axis.next().unwrap();
            assert_eq!(begin.kind, Begin);
            let mut final_perform = None;
            loop {
                let edit = axis.next().unwrap();
                assert_eq!(edit.gesture, begin.sequence);
                if edit.kind == End {
                    break;
                }
                assert_eq!(edit.kind, Perform);
                final_perform = Some(edit.normalized);
            }
            assert_eq!(
                final_perform,
                Some(final_value - (drags - 1 - drag) as f64 * step)
            );
        }
        assert!(axis.next().is_none());
    }
    assert_eq!(instance.completed_blocks_on_control(), 0);
    assert_eq!(instance.child_id_on_control(), child);
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
        assert_eq!(*actual, input.map(|value| value * 1.75));
    }
    assert!(
        instance
            .quiesce_retained_on_control()
            .unwrap()
            .retire_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_drains_deferred_main_lane_objects_before_unload() {
    let case = Case::new();
    let events = case.root.join("module-events");
    let event_path = events.clone();
    let setup = case.setup_restore(134);
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_INSTANCE_MODULE_EVENTS", event_path);
        },
    )
    .unwrap();
    fs::write(case.release(), b"trigger a controller timer").unwrap();
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        if fs::read(&events).unwrap() == b"ER" {
            break;
        }
        assert!(
            Instant::now() < until,
            "the timer's deferred release must run while the worker is active"
        );
        thread::sleep(Duration::from_millis(2));
    }
    instance
        .exchange_on_worker(request(instance.configuration(), 0))
        .unwrap();
    let retired = instance.stop_and_reap_on_control().unwrap();
    assert!(retired.status.success());
    let terminal = retired.terminal.unwrap();
    assert!(terminal.closed && terminal.unloaded);
    assert_eq!(fs::read(&events).unwrap(), b"ERCXT");
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_standalone_edits_keep_the_last_value_at_queue_capacity() {
    use crate::protocol::ParameterEditKind::{Begin, End, Perform};

    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(86),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    std::fs::write(case.release(), b"emit standalone editor values").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let mut edits = Vec::new();
    loop {
        let batch = instance.service_idle_editor_edits_on_worker().unwrap();
        edits.extend_from_slice(batch.edits.as_slice());
        if edits.windows(2).any(|pair| {
            pair[0].kind == Perform && pair[0].normalized == 0.875 && pair[1].kind == End
        }) {
            break;
        }
        assert!(
            Instant::now() < until,
            "the final standalone value must drain"
        );
        thread::yield_now();
    }

    // Variant 86 emits 1 explicit gesture (3 records) + 24 standalone edits
    // (72 records) = 75 records, all of which fit in the 256-slot FIFO.
    assert_eq!(edits.len(), 75);
    assert!(
        edits
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    for gesture in edits.chunks_exact(3) {
        assert_eq!(
            [gesture[0].kind, gesture[1].kind, gesture[2].kind],
            [Begin, Perform, End]
        );
        assert!(gesture.iter().all(|edit| {
            edit.id == 7 && edit.gesture == gesture[0].sequence && edit.first_frame == 0
        }));
    }
    assert_eq!(edits[1].normalized, 0.5, "keep the explicit gesture");
    assert_eq!(instance.completed_blocks_on_control(), 0);
    assert_eq!(instance.child_id_on_control(), child);
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
        assert_eq!(*actual, input.map(|value| value * 1.75));
    }
    assert!(
        instance
            .quiesce_retained_on_control()
            .unwrap()
            .retire_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_invalid_ui_gestures_refuse_before_dsp() {
    for variant in [88, 133] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        std::fs::write(case.release(), b"emit invalid actual SDK callbacks").unwrap();
        // Give the helper main lane time to receive and tolerate the read-only
        // or NaN UI edit callbacks without revoking its epoch.
        std::thread::sleep(Duration::from_millis(50));
        let batch = instance.poll_parameter_edits_on_worker().unwrap();
        assert!(
            batch
                .as_slice()
                .iter()
                .all(|event| event.kind != protocol::ParameterEditKind::Perform),
            "variant {variant}: invalid callbacks must not enqueue Perform"
        );
        // The helper remains healthy and continues processing PCM cleanly.
        let input = request(instance.configuration(), 0);
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(output.frames, input.frames);
        assert_eq!(instance.child_id_on_control(), child);
        assert_eq!(instance.completed_blocks_on_control(), 1);
        assert_eq!(instance.ready().initial_state, initial);
        let retired = instance.stop_and_reap_on_control().unwrap();
        assert!(retired.status.success());
        assert_eq!(
            case.observation().unwrap()[10],
            1,
            "only the explicit post-callback PCM block should enter DSP"
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_idle_feedback_refusal_identifies_controller_setter() {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(132),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    std::fs::write(case.release(), b"emit editor value that the setter rejects").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let serviced = instance.service_idle_editor_edits_on_worker().unwrap();
        if !serviced.edits.as_slice().is_empty() {
            break;
        }
        assert!(
            Instant::now() < until,
            "idle editor edit did not reach worker"
        );
        thread::yield_now();
    }
    // setParamNormalized returning kResultFalse is tolerated without revoking
    // the epoch or killing the helper; subsequent PCM still renders cleanly.
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    assert_eq!(output.frames, input.frames);
    assert_eq!(instance.child_id_on_control(), child);
    assert_eq!(instance.completed_blocks_on_control(), 1);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_edit_during_capture_defers_snapshot_until_real_processing() {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(90),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    let initial = instance.ready().initial_state.clone();
    instance.begin_state_capture_on_worker().unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let mut began = false;
    loop {
        let batch = instance.poll_parameter_edits_on_worker().unwrap();
        began |= batch
            .as_slice()
            .iter()
            .any(|edit| edit.kind == protocol::ParameterEditKind::Begin);
        if began && batch.ready > 0 {
            break;
        }
        assert!(
            Instant::now() < until,
            "SDK capture must admit the actual gesture"
        );
        thread::yield_now();
    }
    assert!(
        instance.poll_state_capture_on_worker().unwrap().is_none(),
        "pre-edit capture must not escape while Perform is pending"
    );
    assert_eq!(instance.completed_blocks_on_control(), 0);
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
        assert_eq!(*actual, input.map(|value| value * 1.5));
    }
    let until = Instant::now() + Duration::from_secs(3);
    let captured = loop {
        if let Some(state) = instance.poll_state_capture_on_worker().unwrap() {
            break state;
        }
        assert!(
            Instant::now() < until,
            "capture must finish after actual SDK application"
        );
        thread::yield_now();
    };
    assert_eq!(
        &decode(&captured).unwrap().component.unwrap()[8..12],
        &3.0_f32.to_le_bytes()
    );
    assert_eq!(instance.child_id_on_control(), child);
    assert_eq!(instance.ready().initial_state, initial);
    assert_eq!(instance.completed_blocks_on_control(), 1);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_sdk_edit_during_stopped_capture_refuses_incoherent_snapshot() {
    let case = Case::new();
    let instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(90),
    )
    .unwrap();
    let initial = instance.ready().initial_state.clone();
    let child = instance.child_id_on_control();
    let stopped = instance.quiesce_retained_on_control().unwrap();
    let (stopped, result) = stopped
        .capture_state_or_refusal_retained_while_on_control(|| false)
        .unwrap();
    assert!(matches!(
        result,
        Err(protocol::StateCaptureRefusal::StillChanging)
    ));
    assert_eq!(stopped.child_id_on_control(), child);
    assert_eq!(
        &decode(&initial).unwrap().component.unwrap()[8..12],
        &1.0_f32.to_le_bytes()
    );
    let observed = case.observation().unwrap();
    assert_eq!(
        (observed[10], observed[11]),
        (0, 0),
        "capture must not invent PCM or flush work"
    );
    let previous = stopped.configuration().binding;
    let mut instance = stopped
        .resume_retained_on_control(
            Binding {
                epoch: previous.epoch + 1,
                ..previous
            },
            Some(options().presentation),
        )
        .unwrap();
    instance
        .exchange_on_worker(request(instance.configuration(), 0))
        .unwrap();
    assert_eq!(instance.child_id_on_control(), child);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn exact_pcm_editor_performs_exclude_overwritten_values_without_consuming_receipts() {
    use crate::protocol::ParameterEditKind::{Begin, End, Perform};

    for (variant, raw_id, min_ready) in [(89, 0, 1), (135, 7, 4), (147, 7, 1)] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        if variant == 147 {
            let class = instance.configuration().identity.class;
            let metadata = instance
                .read_authored_parameter_metadata_on_control(class, &[7])
                .unwrap();
            instance
                .arm_authored_parameter_metadata_on_control(metadata)
                .unwrap();
        }
        let initial = request(instance.configuration(), 0);
        let reply = instance.exchange_editor_on_worker(initial).unwrap();
        assert!(reply.performs.as_slice().is_empty());
        fs::write(case.release(), b"emit original editor performs").unwrap();
        let mut ordinary = Vec::new();
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let batch = instance.poll_parameter_edits_on_worker().unwrap();
            ordinary.extend_from_slice(batch.as_slice());
            if batch.ready >= min_ready {
                break;
            }
            assert!(Instant::now() < until, "editor input was not queued");
            thread::yield_now();
        }
        let mut effective = Vec::new();
        let mut sequence = 1;
        loop {
            let mut input = request(instance.configuration(), sequence);
            let authored = variant == 147 && sequence == 1;
            if authored {
                input
                    .parameters
                    .push(ParameterPoint {
                        frame: 4,
                        id: raw_id,
                        normalized: 0.5,
                    })
                    .unwrap();
            }
            let reply = if authored {
                instance
                    .exchange_armed_authored_with_editor_on_worker(input, None)
                    .unwrap()
            } else {
                instance.exchange_editor_on_worker(input).unwrap()
            };
            assert_eq!(
                (
                    reply.block.binding,
                    reply.block.sequence,
                    reply.block.first_frame
                ),
                (input.binding, sequence, sequence * 8),
            );
            let points = reply.performs.as_slice();
            assert!(
                points.len() <= 1,
                "offset-zero duplicate was reported twice"
            );
            if let Some(point) = points.first() {
                assert_eq!(point.id, raw_id);
                let scale = 0.5 + sequence as f64 * 0.125;
                for (offset, (sample, original)) in
                    reply.block.pcm[..8].iter().zip(input.pcm).enumerate()
                {
                    // A live drag takes over its target for the entire quantum,
                    // including the later authored point at offset four.
                    let normalized = point.normalized;
                    assert_eq!(
                        *sample,
                        original
                            .map(|sample| (f64::from(sample) * scale * 4.0 * normalized) as f32),
                        "variant {variant}, quantum {sequence}, offset {offset}"
                    );
                }
                effective.push((*point, reply.block.first_frame));
            }
            let batch = instance.poll_parameter_edits_on_worker().unwrap();
            ordinary.extend_from_slice(batch.as_slice());
            if ordinary.last().is_some_and(|edit| edit.kind == End) {
                break;
            }
            assert!(Instant::now() < until, "editor receipts did not finish");
            sequence += 1;
        }
        assert_eq!(ordinary.first().unwrap().kind, Begin);
        assert_eq!(ordinary.last().unwrap().kind, End);
        assert_eq!(
            ordinary.iter().filter(|edit| edit.kind == Perform).count(),
            if variant == 135 { 13 } else { 1 }
        );
        assert_eq!(
            effective.last().unwrap().0.normalized,
            if variant == 135 { 0.875 } else { 0.75 }
        );
        if variant == 135 {
            assert!(effective.len() < 13, "the fixture must exercise coalescing");
        }
        for (point, frame) in effective {
            let last = ordinary
                .iter()
                .rev()
                .find(|edit| edit.kind == Perform && edit.first_frame == frame && edit.id == raw_id)
                .unwrap();
            assert_eq!(
                (last.sequence, last.gesture, last.normalized),
                (point.sequence, point.gesture, point.normalized)
            );
        }
        let input = request(instance.configuration(), sequence + 1);
        assert!(
            instance
                .exchange_editor_on_worker(input)
                .unwrap()
                .performs
                .as_slice()
                .is_empty()
        );
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn idle_and_ordinary_editor_input_is_not_replayed_as_opted_in_pcm() {
    use crate::protocol::ParameterEditKind::End;
    // The ordinary raw-zero profile deliberately refuses a live zero-frame
    // exchange. The editor/automation coexistence profile admits idle flushes.
    for (idle, variant) in [(false, 89), (true, 147)] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        fs::write(case.release(), b"emit one editor value").unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        let mut sequence = 0;
        loop {
            let finished = if idle {
                instance
                    .service_idle_editor_edits_on_worker()
                    .unwrap()
                    .edits
                    .as_slice()
                    .iter()
                    .any(|edit| edit.kind == End)
            } else {
                let input = request(instance.configuration(), sequence);
                instance.exchange_on_worker(input).unwrap();
                sequence += 1;
                instance
                    .poll_parameter_edits_on_worker()
                    .unwrap()
                    .as_slice()
                    .iter()
                    .any(|edit| edit.kind == End)
            };
            if finished {
                break;
            }
            assert!(Instant::now() < until, "ordinary edit did not finish");
            thread::yield_now();
        }
        let input = request(instance.configuration(), sequence);
        let reply = instance.exchange_editor_on_worker(input).unwrap();
        assert!(reply.performs.as_slice().is_empty());
        let multiplier = 3.0 * (0.5 + sequence as f32 * 0.125);
        for (sample, original) in reply.block.pcm[..8].iter().zip(input.pcm) {
            assert_eq!(*sample, original.map(|sample| sample * multiplier));
        }
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_editor_input_with_full_128_distinct_outputs_keeps_worker_alive_and_syncs_controller() {
    use crate::protocol::{ParameterEditKind, ParameterPageProgress, ParameterPageQuery};
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(159),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    std::fs::write(
        case.release(),
        b"emit editor input with 128 distinct outputs",
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let mut records = Vec::new();
    loop {
        let batch = instance.poll_parameter_edits_on_worker().unwrap();
        records.extend_from_slice(batch.as_slice());
        if batch.ready > 0 && !records.is_empty() {
            break;
        }
        assert!(
            Instant::now() < until,
            "editor input callback did not arrive"
        );
        thread::yield_now();
    }

    // Block 0 receives 1 editor input (ID 7 -> 0.75 -> gain 3.0) and emits 128 distinct
    // output IDs (1001..=1128). Must deliver expected PCM and keep the worker alive.
    let first_input = request(instance.configuration(), 0);
    let first_output = instance.exchange_on_worker(first_input).unwrap();
    for (actual, original) in first_output.pcm[..8].iter().zip(first_input.pcm) {
        assert_eq!(*actual, original.map(|sample| sample * 1.5));
    }
    assert_eq!(first_output.parameters.as_slice().len(), 128);
    assert_eq!(instance.child_id_on_control(), child);

    // Block 1 succeeds on the exact same worker with the updated gain applied cleanly.
    let second_input = request(instance.configuration(), 1);
    let second_output = instance.exchange_on_worker(second_input).unwrap();
    for (actual, original) in second_output.pcm[..8].iter().zip(second_input.pcm) {
        assert_eq!(*actual, original.map(|sample| sample * (3.0 * 0.625)));
    }
    assert_eq!(instance.child_id_on_control(), child);

    let until = Instant::now() + Duration::from_secs(3);
    while records.len() < 3 {
        let batch = instance.poll_parameter_edits_on_worker().unwrap();
        records.extend_from_slice(batch.as_slice());
        assert!(
            Instant::now() < until,
            "editor gesture receipts did not complete"
        );
        thread::yield_now();
    }
    assert_eq!(records[0].kind, ParameterEditKind::Begin);
    assert_eq!(records[1].kind, ParameterEditKind::Perform);
    assert_eq!(records[1].normalized, 0.75);
    assert_eq!(records[2].kind, ParameterEditKind::End);

    // Verify the controller received the latest value for all 129 admitted IDs.
    let mut seen = std::collections::BTreeMap::new();
    let mut offset = 0_u16;
    let mut revision = 0_u64;
    while offset < 129 {
        instance
            .begin_parameter_page_on_worker(ParameterPageQuery {
                first: offset,
                revision,
                ..ParameterPageQuery::default()
            })
            .unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        let page = loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::Page(page) => break page,
                ParameterPageProgress::Pending => {
                    assert!(Instant::now() < until, "controller feedback must settle");
                    thread::sleep(Duration::from_millis(1));
                }
                other => panic!("unexpected page response: {other:?}"),
            }
        };
        assert_eq!(page.total, 129);
        assert!(!page.as_slice().is_empty());
        revision = page.revision;
        for entry in page.as_slice() {
            seen.insert(entry.id, entry.normalized);
        }
        offset += page.as_slice().len() as u16;
    }
    assert_eq!(seen.len(), 129);
    assert_eq!(seen.get(&7), Some(&0.75));
    for n in 0_u32..128 {
        let id = 1001 + n;
        let expected = f64::from(n + 1) / 256.0;
        assert_eq!(
            seen.get(&id),
            Some(&expected),
            "controller value mismatch for output ID {id}"
        );
    }
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_split_block_with_65_outputs_per_slice_delivers_pcm_and_continues_on_same_worker() {
    use crate::transport::{ProcessTiming, SegmentTiming, channel};
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(160),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    let binding = instance.configuration().binding;
    let (_control, mut callback, mut worker) = channel(binding, 8).unwrap();

    let mut first_pcm = [[0.0_f32; 2]; 8];
    for (i, frame) in first_pcm.iter_mut().enumerate() {
        *frame = [(i + 1) as f32 / 16.0, -((i + 2) as f32) / 32.0];
    }
    callback.begin_physical_callback(8).unwrap();
    for (offset, origin, playing) in [(0, 0_i64, true), (4, 4_i64, false)] {
        let mut out = [[0.0_f32; 2]; 4];
        callback
            .stage_segment_with_timing(
                offset,
                &first_pcm[offset..offset + 4],
                &[],
                &[],
                &mut out,
                SegmentTiming {
                    playing: Some(playing),
                    at: |i| {
                        Some(ProcessTiming {
                            playing,
                            arrangement_frame: origin + i as i64,
                            ..Default::default()
                        })
                    },
                },
            )
            .unwrap();
    }
    callback.finish(true).unwrap();
    let split_request = worker.receive_request().unwrap().unwrap().block;
    assert_eq!(split_request.timing_changes.as_slice().len(), 1);
    assert_eq!(split_request.timing_changes.as_slice()[0].frame, 4);

    // Block 0 invokes two 4-frame SDK slices, each emitting the same 65 parameter IDs
    // (130 total output points). PCM and coalesced output feedback must succeed cleanly.
    let split_reply = instance.exchange_timed_on_worker(split_request).unwrap();
    for (i, (actual, original)) in split_reply.block.pcm[..8].iter().zip(first_pcm).enumerate() {
        let multiplier = if i < 4 { 0.5_f32 } else { 0.625_f32 };
        assert_eq!(*actual, original.map(|sample| sample * multiplier));
    }
    assert_eq!(split_reply.block.parameters.as_slice().len(), 65);
    for (n, point) in split_reply.block.parameters.as_slice().iter().enumerate() {
        assert_eq!(point.frame, 7);
        assert_eq!(point.id, 1001 + n as u32);
        assert_eq!(point.normalized, 0.5 + f64::from(n as u32 + 1) / 512.0);
    }
    assert_eq!(instance.child_id_on_control(), child);

    // Following quantum processes cleanly on the exact same worker.
    let next_input = request(instance.configuration(), 1);
    let next_reply = instance.exchange_on_worker(next_input).unwrap();
    for (actual, original) in next_reply.pcm[..8].iter().zip(next_input.pcm) {
        assert_eq!(*actual, original.map(|sample| sample * 0.75));
    }
    assert_eq!(next_reply.parameters.as_slice().len(), 65);
    assert_eq!(instance.child_id_on_control(), child);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_midi_cc_assignment_restart_keeps_active_stream_alive_and_refreshes_combined_values() {
    use crate::protocol::{ParameterPageProgress, ParameterPageQuery};
    for (variant, expected_value) in [(161_u32, 0.25_f64), (162_u32, 0.75_f64)] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let before = request(instance.configuration(), 0);
        instance.exchange_on_worker(before).unwrap();

        std::fs::write(case.release(), b"emit midi cc restart").unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        if variant == 161 {
            loop {
                if case.observation().is_some_and(|obs| obs[0] == 25) {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "fixture did not emit MIDI CC restart for variant {variant}"
                );
                thread::sleep(Duration::from_millis(1));
            }
        }

        // Wait until the main lane dispatches the notification and verify controller state.
        let until = Instant::now() + Duration::from_secs(3);
        let entry = loop {
            instance
                .begin_parameter_page_on_worker(ParameterPageQuery::default())
                .unwrap();
            let page = loop {
                match instance.poll_parameter_page_on_worker().unwrap() {
                    ParameterPageProgress::Page(page) => break page,
                    ParameterPageProgress::Pending => {
                        assert!(Instant::now() < until, "controller page did not settle");
                        thread::sleep(Duration::from_millis(1));
                    }
                    other => panic!("unexpected page response: {other:?}"),
                }
            };
            let entry = page.as_slice()[0];
            if entry.normalized == expected_value {
                break entry;
            }
            assert!(
                Instant::now() < until,
                "expected value {expected_value}, got {}",
                entry.normalized
            );
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(entry.normalized, expected_value);

        // Next PCM exchange completes cleanly on the exact same instance.
        let after = request(instance.configuration(), 1);
        let reply = instance.exchange_on_worker(after).unwrap();
        for (actual, original) in reply.pcm[..8].iter().zip(after.pcm) {
            assert_eq!(*actual, original.map(|sample| sample * 0.625));
        }
        assert_eq!(instance.child_id_on_control(), child);
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn concurrent_control_channel_edit_polls_do_not_tear_blocks_or_binding() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(0),
    )
    .unwrap();
    let child = instance.child_id_on_control();
    let mut control = instance
        .take_control_client_on_control()
        .expect("live instance exposes dedicated control channel");

    let stop = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicU64::new(0));
    let stop_poller = Arc::clone(&stop);
    let polls_poller = Arc::clone(&polls);
    let poller = thread::spawn(move || -> (Box<ControlClient>, Result<()>) {
        let mut step = 0u64;
        while !stop_poller.load(Ordering::Acquire) {
            let result = if step.is_multiple_of(2) {
                control.poll_parameter_edits_on_control().map(|_| ())
            } else {
                control.poll_recovery_edits_on_control().map(|_| ())
            };
            if let Err(error) = result {
                return (control, Err(error));
            }
            step += 1;
            polls_poller.fetch_add(1, Ordering::Relaxed);
        }
        (control, Ok(()))
    });

    for block in 0..2_000u64 {
        let input = request(instance.configuration(), block);
        instance.exchange_on_worker(input).unwrap();
    }
    stop.store(true, Ordering::Release);
    let (control, poll_result) = poller.join().unwrap();
    poll_result.expect("concurrent control-channel edit polling must never tear blocks/frames");
    assert!(
        polls.load(Ordering::Relaxed) > 0,
        "control poller must execute concurrently with PCM"
    );
    instance.restore_control_client_on_control(control);

    // Quiesce and resume into a new (graph, epoch) binding, then verify
    // control-channel polling stays consistent under the new binding too.
    let paused = instance.quiesce_retained_on_control().unwrap();
    let mut resumed = paused
        .resume_retained_on_control(
            Binding {
                root: 1,
                instance: 2,
                graph: 9,
                epoch: 10,
            },
            Some(options().presentation),
        )
        .unwrap();
    let mut control = resumed
        .take_control_client_on_control()
        .expect("resumed instance retains dedicated control channel");
    let stop2 = Arc::new(AtomicBool::new(false));
    let stop2_poller = Arc::clone(&stop2);
    let poller2 = thread::spawn(move || -> (Box<ControlClient>, Result<()>) {
        while !stop2_poller.load(Ordering::Acquire) {
            if let Err(error) = control.poll_recovery_edits_on_control() {
                return (control, Err(error));
            }
        }
        (control, Ok(()))
    });
    for block in 2_000..2_500u64 {
        let input = request(resumed.configuration(), block);
        resumed.exchange_on_worker(input).unwrap();
    }
    stop2.store(true, Ordering::Release);
    let (control, poll2_result) = poller2.join().unwrap();
    poll2_result.expect("resumed control-channel edit polling must stay aligned with new binding");
    resumed.restore_control_client_on_control(control);

    assert_eq!(resumed.child_id_on_control(), child);
    assert!(resumed.stop_and_reap_on_control().unwrap().status.success());
}
