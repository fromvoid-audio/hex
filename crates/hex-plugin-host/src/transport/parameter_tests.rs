//! Copied transport oracles only. Native SDK parameter application has separate
//! integration evidence; these tests do not claim that processing boundary.
use super::*;
const BINDING: Binding = Binding {
    root: 1,
    instance: 2,
    graph: 3,
    epoch: 4,
};

#[test]
fn dense_endpoint_reserves_only_its_original_input_source() {
    let ordinal = NonZeroU64::new(1).unwrap();
    let (control, callback, _worker) =
        dense_effect_channel_from_completed_prefix(BINDING, 8, 0).unwrap();
    let (other, other_callback, _other_worker) =
        dense_effect_channel_from_completed_prefix(BINDING, 8, 0).unwrap();
    control
        .reserve_parameter_input_on_control(ordinal)
        .unwrap()
        .publish();
    other
        .reserve_parameter_input_on_control(ordinal)
        .unwrap()
        .publish();
    let source = control.observe_parameter_input_on_control(ordinal).unwrap();
    assert!(
        other_callback
            .reserve_observed_parameter_input_on_callback(&source)
            .is_none()
    );
    let mut fence = callback
        .reserve_observed_parameter_input_on_callback(&source)
        .unwrap();
    assert!(fence.try_order_before_revocation());
    control.revoke();
    assert!(!fence.is_live());
    drop(fence);
    assert!(
        callback
            .reserve_observed_parameter_input_on_callback(&source)
            .is_none()
    );
}

#[test]
fn dense_effect_conceals_one_reply_without_dropping_input_parameters() {
    let (control, mut callback, mut worker) =
        dense_effect_channel_from_completed_prefix(BINDING, 4, 0).unwrap();
    let mut output = [[0.0; 2]; 4];
    for block in 0..4 {
        callback.begin_physical_callback(4).unwrap();
        let reply = callback
            .stage_effect_segment(
                EffectSegment {
                    frame_offset: 0,
                    input: &[[block as f32 + 1.0; 2]; 4],
                    sidechain: None,
                    events: &[],
                    parameters: &[],
                    output: &mut output,
                    timing: SegmentTiming {
                        playing: None,
                        at: |_| None,
                    },
                    origins: EffectSegmentOrigins::default(),
                },
                Some(DenseParameterLane {
                    id: 7,
                    normalized: &[block as f64 * 0.25; 4],
                }),
            )
            .unwrap();
        callback.finish(true).unwrap();
        assert_eq!(reply.concealed_output, (block == 2).then_some((0, 4)));
        assert_eq!(
            output,
            if block == 3 {
                [[2.0; 2]; 4]
            } else {
                [[0.0; 2]; 4]
            }
        );
        if block == 2 {
            for sequence in 0..=2 {
                let request = worker.receive_request().unwrap().unwrap();
                assert_eq!(request.block.sequence, sequence);
                let lane = request.dense_parameter.as_ref().unwrap().lane();
                assert_eq!(lane.normalized, &[sequence as f64 * 0.25; 4]);
                worker.complete(request.block).unwrap();
            }
        }
    }
    assert!(!control.is_revoked());
}

#[test]
fn dense_input_retains_each_sample_through_physical_and_timing_cuts() {
    let (control, mut callback, mut worker) =
        dense_effect_channel_from_completed_prefix(BINDING, MAX_FRAMES as u16, 0).unwrap();
    assert_eq!(
        callback.constructor_storage_on_control(&control),
        dense_channel_storage_bound()
    );
    let values: [f64; MAX_FRAMES] =
        std::array::from_fn(|index| if index % 2 == 0 { 0.125 } else { 0.75 });
    let cut = 96;
    let mut stage = || {
        for (start, end, playing) in [(0, cut, true), (cut, MAX_FRAMES, false)] {
            let frames = end - start;
            callback.begin_physical_callback(frames).unwrap();
            callback
                .stage_effect_segment(
                    EffectSegment {
                        frame_offset: 0,
                        input: &[[0.25; 2]; MAX_FRAMES][..frames],
                        sidechain: None,
                        events: &[],
                        parameters: &[ParameterPoint {
                            frame: 3,
                            id: 11,
                            normalized: 0.5,
                        }],
                        output: &mut [[0.0; 2]; MAX_FRAMES][..frames],
                        timing: SegmentTiming {
                            playing: Some(playing),
                            at: |_: usize| {
                                Some(ProcessTiming {
                                    arrangement_frame: start as i64,
                                    playing,
                                    arrangement_beat_raw: None,
                                    tempo_micro_bpm: None,
                                    meter: None,
                                    cycle_beats_raw: None,
                                })
                            },
                        },
                        origins: EffectSegmentOrigins::default(),
                    },
                    Some(DenseParameterLane {
                        id: 0,
                        normalized: &values[start..end],
                    }),
                )
                .unwrap();
            assert!(worker.receive_request().unwrap().is_none());
            callback.finish(true).unwrap();
        }
    };
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(&mut stage);
        assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
        assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    }
    #[cfg(not(feature = "allocation-probe"))]
    stage();
    let request = worker.receive_request().unwrap().unwrap();
    let lane = request.dense_parameter.as_ref().unwrap().lane();
    let block = request.block;
    assert_eq!(lane.id, 0);
    assert_eq!(lane.normalized, &values);
    assert_eq!(block.timing_changes.as_slice()[0].frame, cut as u16);
    assert_eq!(
        block
            .parameters
            .as_slice()
            .iter()
            .map(|point| point.frame)
            .collect::<Vec<_>>(),
        [3, cut as u16 + 3]
    );
}

#[test]
fn dense_input_refuses_a_changed_parameter_before_dispatch() {
    let (_control, mut callback, mut worker) =
        dense_effect_channel_from_completed_prefix(BINDING, 8, 0).unwrap();
    for id in [7, 8] {
        callback.begin_physical_callback(4).unwrap();
        let staged = callback.stage_effect_segment(
            EffectSegment {
                frame_offset: 0,
                input: &[[0.25; 2]; 4],
                sidechain: None,
                events: &[],
                parameters: &[],
                output: &mut [[0.0; 2]; 4],
                timing: SegmentTiming {
                    playing: None,
                    at: |_| None,
                },
                origins: EffectSegmentOrigins::default(),
            },
            Some(DenseParameterLane {
                id,
                normalized: &[0.5; 4],
            }),
        );
        if id == 7 {
            staged.unwrap();
            callback.finish(true).unwrap();
        } else {
            assert!(matches!(staged, Err(Fault::InvalidParameters)));
        }
        assert!(worker.requests.pop().is_err());
    }
    assert!(callback.is_revoked());
}

#[test]
fn dense_sidecar_refusal_and_saturation_publish_no_unpaired_request() {
    let reserve = || dense_effect_channel_from_completed_prefix(BINDING, 8, 0).unwrap();
    let stage = |callback: &mut DenseEffectCallback| {
        callback.begin_physical_callback(8).unwrap();
        callback.stage_effect_segment(
            EffectSegment {
                frame_offset: 0,
                input: &[[0.25; 2]; 8],
                sidechain: None,
                events: &[],
                parameters: &[],
                output: &mut [[0.0; 2]; 8],
                timing: SegmentTiming {
                    playing: None,
                    at: |_| None,
                },
                origins: EffectSegmentOrigins::default(),
            },
            Some(DenseParameterLane {
                id: 17,
                normalized: &[0.5; 8],
            }),
        )
    };

    let (_control, mut callback, worker) = reserve();
    stage(&mut callback).unwrap();
    assert_eq!(callback.finish(false), Err(Fault::Protocol));
    assert!(worker.requests.is_empty());
    assert!(worker.dense_requests.as_ref().unwrap().is_empty());

    let (_control, mut callback, mut worker) = reserve();
    callback.replace_dense_ring_for_test(&mut worker, 1);
    stage(&mut callback).unwrap();
    callback.finish(true).unwrap();
    assert_eq!(worker.pending_requests_for_test(), 1);
    stage(&mut callback).unwrap();
    assert_eq!(callback.finish(true), Err(Fault::Saturated));
    assert_eq!(worker.pending_requests_for_test(), 1);
    assert!(matches!(worker.receive_request(), Err(Fault::Revoked)));
}

#[test]
fn dense_sidecar_is_read_only_by_its_matching_pcm_request() {
    let (_control, mut callback, mut worker) =
        dense_effect_channel_from_completed_prefix(BINDING, 8, 0).unwrap();
    let dense = DenseParameterLane {
        id: 0,
        normalized: &[0.5; 8],
    };
    for lane in [None, Some(dense)] {
        callback.begin_physical_callback(8).unwrap();
        callback
            .stage_effect_segment(
                EffectSegment {
                    frame_offset: 0,
                    input: &[[0.25; 2]; 8],
                    sidechain: None,
                    events: &[],
                    parameters: &[],
                    output: &mut [[0.0; 2]; 8],
                    timing: SegmentTiming {
                        playing: None,
                        at: |_| None,
                    },
                    origins: EffectSegmentOrigins::default(),
                },
                lane,
            )
            .unwrap();
        callback.finish(true).unwrap();
    }
    let ordinary = worker.receive_request().unwrap().unwrap();
    assert_eq!(ordinary.block.sequence, 0);
    assert!(ordinary.dense_parameter.is_none());
    worker.complete(ordinary.block).unwrap();
    let reserved = worker.receive_request().unwrap().unwrap();
    assert_eq!(reserved.block.sequence, 1);
    assert_eq!(
        reserved.dense_parameter.unwrap().lane().normalized,
        dense.normalized
    );
}

#[test]
fn control_input_capacity_follows_whole_physical_callback_across_quantum_and_segment_boundaries() {
    let (_control, mut callback, mut worker) = channel(BINDING, 8).unwrap();
    callback
        .stage(&[[0.25; 2]; 3], &[], &mut [[0.0; 2]; 3])
        .unwrap();
    callback.finish(true).unwrap();
    assert!(worker.receive_with_parameter_capacity().unwrap().is_none());
    // This physical callback fills one old quantum and starts a new partial
    // one. All but one point lands in the completed quantum. Counting only
    // that block would wrongly permit one more physical-callback point.
    let first: Vec<_> = (1..MAX_PARAMETER_POINTS as u32)
        .map(|id| ParameterPoint {
            frame: 0,
            id,
            normalized: 0.25,
        })
        .collect();
    callback.begin_physical_callback(8).unwrap();
    callback
        .stage_segment_with_parameters(0, &[[0.25; 2]; 4], &[], &first, &mut [[0.0; 2]; 4])
        .unwrap();
    callback
        .stage_segment_with_parameters(
            4,
            &[[0.25; 2]; 4],
            &[],
            &[ParameterPoint {
                frame: 3,
                id: MAX_PARAMETER_POINTS as u32,
                normalized: 0.25,
            }],
            &mut [[0.0; 2]; 4],
        )
        .unwrap();
    assert!(
        worker.receive_with_parameter_capacity().unwrap().is_none(),
        "staging is not host acceptance"
    );
    callback.finish(true).unwrap();
    let (mut block, capacity) = worker.receive_with_parameter_capacity().unwrap().unwrap();
    assert_eq!(
        (block.sequence, block.parameters.as_slice().len(), capacity),
        (0, MAX_PARAMETER_POINTS - 1, 0)
    );
    assert!(
        block
            .parameters
            .as_slice()
            .iter()
            .all(|point| point.frame == 3)
    );
    block.parameters = Parameters::default();
    worker.complete(block).unwrap();
    callback
        .stage(&[[0.25; 2]; 5], &[], &mut [[0.0; 2]; 5])
        .unwrap();
    callback.finish(true).unwrap();
    let (mut block, capacity) = worker.receive_with_parameter_capacity().unwrap().unwrap();
    assert_eq!(
        (block.sequence, block.parameters.as_slice().len(), capacity),
        (1, 1, 0),
        "partial quantum retains its contributor's exhausted budget"
    );
    block.parameters = Parameters::default();
    worker.complete(block).unwrap();
    callback
        .stage(&[[0.25; 2]; 8], &[], &mut [[0.0; 2]; 8])
        .unwrap();
    callback.finish(true).unwrap();
    let (block, capacity) = worker.receive_with_parameter_capacity().unwrap().unwrap();
    assert_eq!(
        (block.sequence, block.parameters.as_slice().len(), capacity),
        (2, 0, MAX_PARAMETER_POINTS),
        "fresh quantum gets fresh physical budget"
    );
    worker.complete(block).unwrap();
}

#[test]
fn variable_callbacks_and_segments_keep_parameter_pcm_and_feedback_at_exact_pipeline_offsets() {
    let (_control, mut callback, mut worker) = channel(BINDING, 8).unwrap();
    let timeline = [
        (3, 0.25),
        (7, 0.75),
        (8, 0.5),
        (15, 1.0),
        (23, 0.0),
        (32, 0.625),
    ];
    let mut gain = 0.125_f64;
    let mut actual = Vec::new();
    let mut feedback = Vec::new();
    let mut first = 0;
    for length in [3, 5, 1, 7, 4, 4, 2, 6, 8, 3, 5, 8, 8] {
        callback.begin_physical_callback(length).unwrap();
        let split = length.min(1);
        for (offset, count) in [(0, split), (split, length - split)] {
            if count == 0 {
                continue;
            }
            let begin = first + offset;
            let points: Vec<_> = timeline
                .iter()
                .copied()
                .filter(|(frame, _)| (begin..begin + count).contains(frame))
                .map(|(frame, normalized)| ParameterPoint {
                    frame: (frame - begin) as u16,
                    id: 0,
                    normalized,
                })
                .collect();
            let mut output = [[9.0; 2]; 8];
            let reply = callback
                .stage_segment_with_parameters(
                    offset,
                    &[[1.0; 2]; 8][..count],
                    &[],
                    &points,
                    &mut output[..count],
                )
                .unwrap();
            actual.extend_from_slice(&output[..count]);
            feedback.extend(
                reply
                    .parameters
                    .as_slice()
                    .iter()
                    .map(|point| (begin + usize::from(point.frame), point.normalized)),
            );
        }
        callback.finish(true).unwrap();
        if let Some(mut block) = worker.receive().unwrap() {
            let input = block.parameters;
            block.parameters = Parameters::default();
            for frame in 0..usize::from(block.frames) {
                for point in input
                    .as_slice()
                    .iter()
                    .filter(|point| usize::from(point.frame) == frame)
                {
                    gain = point.normalized;
                    block
                        .parameters
                        .push(ParameterPoint { id: 1, ..*point })
                        .unwrap();
                }
                block.pcm[frame] = [gain as f32, -(gain as f32)];
            }
            worker.complete(block).unwrap();
        }
        first += length;
    }
    assert_eq!(first, 64);
    let expected: Vec<_> = (0..64)
        .map(|frame| {
            if frame < 16 {
                return [0.0; 2];
            }
            let value = timeline
                .iter()
                .rev()
                .find(|(at, _)| *at <= frame - 16)
                .map_or(0.125, |(_, value)| *value) as f32;
            [value, -value]
        })
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        feedback,
        timeline
            .iter()
            .map(|(frame, value)| (frame + 16, *value))
            .collect::<Vec<_>>()
    );
}

#[test]
fn parameter_overflow_and_final_host_refusal_never_publish_partial_input() {
    for host_refusal in [false, true] {
        let (_control, mut callback, mut worker) = channel(BINDING, 8).unwrap();
        let points: Vec<_> = (0..MAX_PARAMETER_POINTS)
            .map(|id| ParameterPoint {
                frame: 0,
                id: id as u32,
                normalized: 0.5,
            })
            .collect();
        callback
            .begin_physical_callback(if host_refusal { 8 } else { 1 })
            .unwrap();
        callback
            .stage_segment_with_parameters(
                0,
                &[[1.0; 2]; 8][..if host_refusal { 8 } else { 1 }],
                &[],
                &points,
                &mut [[0.0; 2]; 8][..if host_refusal { 8 } else { 1 }],
            )
            .unwrap();
        if host_refusal {
            assert_eq!(callback.finish(false), Err(Fault::Protocol));
        } else {
            callback.finish(true).unwrap();
            callback.begin_physical_callback(1).unwrap();
            assert!(matches!(
                callback.stage_segment_with_parameters(
                    0,
                    &[[1.0; 2]],
                    &[],
                    &[ParameterPoint {
                        frame: 0,
                        id: 64,
                        normalized: 1.0
                    }],
                    &mut [[0.0; 2]]
                ),
                Err(Fault::InvalidParameters)
            ));
        }
        assert!(callback.is_revoked());
        assert!(worker.requests.pop().is_err());
        assert!(matches!(worker.receive(), Err(Fault::Revoked)));
    }
}

#[cfg(feature = "allocation-probe")]
#[test]
fn parameter_exchange_keeps_zero_total_and_signed_net_allocations() {
    let (control, mut callback, mut worker) = channel(BINDING, 8).unwrap();
    let points = [ParameterPoint {
        frame: 7,
        id: 0,
        normalized: 0.5,
    }];
    let measured = allocation_counter::measure(|| {
        for _ in 0..32 {
            callback.begin_physical_callback(8).unwrap();
            callback
                .stage_segment_with_parameters(0, &[[1.0; 2]; 8], &[], &points, &mut [[0.0; 2]; 8])
                .unwrap();
            callback.finish(true).unwrap();
            let reply = worker.receive().unwrap().unwrap();
            worker.complete(reply).unwrap();
        }
        control.revoke();
    });
    assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
    assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    drop((control, callback, worker));
}
