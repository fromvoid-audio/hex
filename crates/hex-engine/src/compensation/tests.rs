use super::*;
use std::collections::VecDeque;

fn node(key: u64, latency: u32) -> LatencyNode {
    LatencyNode {
        key,
        latency_frames: Some(latency),
    }
}

fn edge(key: u64, from: u64, to: u64) -> LatencyEdge {
    LatencyEdge { key, from, to }
}

fn plan(nodes: &[LatencyNode], edges: &[LatencyEdge]) -> LatencyPlan {
    LatencyPlan::build(nodes, edges, CompensationLimits::default()).unwrap()
}

fn pair(delay: u32) -> DelayPair {
    DelayPair::new(delay, CompensationLimits::default()).unwrap()
}

#[test]
fn delay_quiescence_follows_committed_pcm_across_transfer_and_rollback() {
    let mut source = pair(2);
    let mut target = pair(2);
    let impulse = [0.5, -0.25];
    let silence = [0.0; 2];
    source.begin_transaction().unwrap();
    source.process_in_place(&mut [impulse]).unwrap();
    assert!(source.history_is_silent());
    source.commit_transaction().unwrap();
    assert!(!source.history_is_silent());
    assert!(target.can_copy_history_from(&source));
    target.copy_history_from(&source);

    target.begin_transaction().unwrap();
    target.process_in_place(&mut [silence; 2]).unwrap();
    target.rollback_transaction().unwrap();
    assert!(!target.history_is_silent());
    target.begin_transaction().unwrap();
    let mut tail = [silence; 2];
    target.process_in_place(&mut tail).unwrap();
    target.commit_transaction().unwrap();
    assert_eq!(tail, [silence, impulse]);
    assert!(target.history_is_silent());
    source.reset_epoch();
    assert!(source.history_is_silent());
}

fn sample(index: usize) -> Frame {
    [index as f32 + 1.0, -(index as f32) - 0.25]
}

#[test]
fn planner_sums_serial_latency_and_aligns_each_reconvergence() {
    // source -> a(3) -> c(4) -> merge(2) -> sink
    //       \-> b(5) ---------/    \----------> sink
    let nodes = [
        node(1, 0),
        node(2, 3),
        node(3, 5),
        node(4, 4),
        node(5, 2),
        node(6, 0),
    ];
    let edges = [
        edge(1, 1, 2),
        edge(2, 1, 3),
        edge(3, 2, 4),
        edge(4, 4, 5),
        edge(5, 3, 5),
        edge(6, 5, 6),
        edge(7, 3, 6),
    ];
    let compiled = plan(&nodes, &edges);
    assert_eq!(compiled.try_clone().unwrap(), compiled);
    assert_eq!(compiled.max_latency_frames(), 9);
    assert_eq!(compiled.nodes()[4].input_arrival_frames, 7);
    assert_eq!(compiled.nodes()[4].output_arrival_frames, 9);
    assert_eq!(compiled.edges()[4].delay_frames, 2);
    assert_eq!(compiled.edges()[6].delay_frames, 4);
    let mut reversed_nodes = nodes;
    let mut reversed_edges = edges;
    reversed_nodes.reverse();
    reversed_edges.reverse();
    let reversed = plan(&reversed_nodes, &reversed_edges);
    assert_eq!(compiled.nodes(), reversed.nodes());
    assert_eq!(compiled.edges(), reversed.edges());
    assert_eq!(compiled.topological_order(), reversed.topological_order());
}

#[test]
fn planner_rejects_unknown_duplicate_missing_cyclic_and_overlimit_graphs() {
    let limits = CompensationLimits::default();
    assert!(matches!(
        LatencyPlan::build(
            &[LatencyNode {
                key: 1,
                latency_frames: None
            }],
            &[],
            limits
        ),
        Err(CompensationError::UnknownLatency)
    ));
    assert!(matches!(
        LatencyPlan::build(&[node(1, 0), node(1, 0)], &[], limits),
        Err(CompensationError::DuplicateNode)
    ));
    assert!(matches!(
        LatencyPlan::build(&[node(1, 0)], &[edge(1, 1, 2)], limits),
        Err(CompensationError::MissingNode)
    ));
    assert!(matches!(
        LatencyPlan::build(
            &[node(1, 0), node(2, 0)],
            &[edge(1, 1, 2), edge(1, 1, 2)],
            limits
        ),
        Err(CompensationError::DuplicateEdge)
    ));
    assert!(matches!(
        LatencyPlan::build(&[node(1, 0)], &[edge(1, 1, 1)], limits),
        Err(CompensationError::Cycle)
    ));
    assert!(matches!(
        LatencyPlan::build(
            &[node(1, 0), node(2, 0)],
            &[edge(1, 1, 2), edge(2, 2, 1)],
            limits
        ),
        Err(CompensationError::Cycle)
    ));
    assert!(matches!(
        LatencyPlan::build(&[node(1, 65_536), node(2, 1)], &[edge(1, 1, 2)], limits),
        Err(CompensationError::LatencyLimit)
    ));
    assert!(matches!(
        LatencyPlan::build(&[node(1, u32::MAX)], &[], limits),
        Err(CompensationError::LatencyLimit)
    ));
    assert!(matches!(
        LatencyPlan::build(&vec![node(1, 0); MAX_COMPENSATION_NODES + 1], &[], limits),
        Err(CompensationError::GraphLimit)
    ));
    assert!(matches!(
        LatencyPlan::build(
            &[],
            &vec![edge(1, 1, 1); MAX_COMPENSATION_EDGES + 1],
            limits
        ),
        Err(CompensationError::GraphLimit)
    ));
}

#[test]
fn stereo_delay_matches_fifo_oracle_over_partitions_and_repeated_transactions() {
    for delay in [0, 1, 7, 257, 1024] {
        let mut delayed = pair(delay);
        let mut oracle = VecDeque::from(vec![[0.0; 2]; delay as usize]);
        let mut source_index = 0;
        for count in [1, 13, 256, 907, 2, 1027] {
            delayed.begin_transaction().unwrap();
            let mut frames = (source_index..source_index + count)
                .map(sample)
                .collect::<Vec<_>>();
            let expected = frames
                .iter()
                .map(|&frame| {
                    oracle.push_back(frame);
                    oracle.pop_front().unwrap()
                })
                .collect::<Vec<_>>();
            // Arbitrary subchunks share one transaction, including >256 frames.
            for chunk in frames.chunks_mut(73) {
                delayed.process_in_place(chunk).unwrap();
            }
            assert_eq!(frames, expected, "delay {delay}, request {count}");
            delayed.commit_transaction().unwrap();
            source_index += count;
        }
    }
}

#[test]
fn rollback_after_prior_chunks_restores_partial_wrapped_and_full_rings() {
    for delay in [0, 1, 7, 513] {
        for failed_count in [1, 4, 255, 256, 257, 1029] {
            let mut delayed = pair(delay);
            let mut reference = pair(delay);
            for runtime in [&mut delayed, &mut reference] {
                runtime.begin_transaction().unwrap();
                runtime
                    .process_in_place(&mut (0..11).map(sample).collect::<Vec<_>>())
                    .unwrap();
                runtime.commit_transaction().unwrap();
            }
            delayed.begin_transaction().unwrap();
            let mut failed = (11..11 + failed_count).map(sample).collect::<Vec<_>>();
            for chunk in failed.chunks_mut(127) {
                delayed.process_in_place(chunk).unwrap();
            }
            delayed.rollback_transaction().unwrap();
            let mut actual = (11..1051).map(sample).collect::<Vec<_>>();
            let mut expected = actual.clone();
            delayed.begin_transaction().unwrap();
            reference.begin_transaction().unwrap();
            delayed.process_in_place(&mut actual).unwrap();
            reference.process_in_place(&mut expected).unwrap();
            assert_eq!(
                actual, expected,
                "delay {delay}, failed request {failed_count}"
            );
            delayed.commit_transaction().unwrap();
            reference.commit_transaction().unwrap();
        }
    }
}

#[test]
fn retained_arrival_respects_mixer_boundaries_and_limits() {
    // The single-input node sorts before its source. Its output then meets
    // an independent input and a processor with a further two frames of delay.
    let limits = CompensationLimits::default();
    let graph = plan(
        &[node(4, 2), node(3, 5), node(2, 0), node(1, 0)],
        &[edge(8, 3, 1), edge(6, 1, 4), edge(7, 2, 4)],
    );
    let (held, index) = graph.with_serial_input_delay(0, 7, limits).unwrap();
    assert_eq!(index, 2);
    assert_eq!(held.nodes()[0].input_arrival_frames, 12);
    assert_eq!(held.edges()[1].delay_frames, 12);
    assert_eq!(held.max_latency_frames(), 14);
    assert_eq!(graph.max_latency_frames(), 7);
    for (node, delay) in [(0, 0), (1, 3), (3, 3)] {
        assert_eq!(
            graph.with_serial_input_delay(node, delay, limits),
            Err(CompensationError::NonSerialInput)
        );
    }
    assert_eq!(
        held.with_serial_input_delay(0, 7, limits),
        Err(CompensationError::NonSerialInput)
    );
    assert_eq!(
        graph.with_serial_input_delay(4, 1, limits),
        Err(CompensationError::InvalidIndex)
    );
    assert_eq!(
        graph.with_serial_input_delay(0, u32::MAX, limits),
        Err(CompensationError::ArithmeticOverflow)
    );
    assert_eq!(
        graph.with_serial_input_delay(
            0,
            7,
            CompensationLimits {
                max_cumulative_frames: 13,
                ..limits
            }
        ),
        Err(CompensationError::LatencyLimit)
    );
    assert_eq!(
        graph.with_serial_input_delay(
            0,
            7,
            CompensationLimits {
                max_storage_bytes: 0,
                ..limits
            }
        ),
        Err(CompensationError::StorageLimit)
    );
}

#[test]
fn priming_one_input_requires_exact_closed_history_and_preserves_its_neighbors() {
    let limits = CompensationLimits::default();
    let graph = plan(
        &[node(1, 0), node(2, 0), node(3, 257), node(4, 0)],
        &[edge(1, 1, 4), edge(2, 2, 4), edge(3, 3, 4)],
    );
    let pcm: [_; 257] = std::array::from_fn(sample);
    let sibling: [_; 257] = std::array::from_fn(|i| sample(i + 500));
    for direct in [false, true] {
        let mut runtime = CompensationRuntime::new(graph.try_clone().unwrap(), limits).unwrap();
        runtime.set_direct_commit(direct);
        runtime.prime_edge_history(1, &[], &sibling).unwrap();
        runtime
            .prime_edge_history(0, &pcm[..129], &pcm[129..])
            .unwrap();
        assert_eq!(
            runtime.prime_edge_history(0, &pcm[1..], &[]),
            Err(CompensationError::BufferLength)
        );
        assert_eq!(
            runtime.prime_edge_history(0, &pcm, &pcm[..1]),
            Err(CompensationError::BufferLength)
        );
        assert_eq!(
            runtime.prime_edge_history(2, &[], &[]),
            Err(CompensationError::BufferLength)
        );
        assert_eq!(
            runtime.prime_edge_history(3, &pcm, &[]),
            Err(CompensationError::InvalidIndex)
        );
        runtime.begin_transaction().unwrap();
        assert_eq!(
            runtime.prime_edge_history(0, &sibling, &[]),
            Err(CompensationError::TransactionActive)
        );
        let mut audio = [[0.; 2]; 257];
        runtime.process_edge_in_place(0, &mut audio).unwrap();
        assert_eq!(audio, pcm);
        runtime.process_edge_in_place(1, &mut audio).unwrap();
        assert_eq!(audio, sibling);
        runtime.commit_transaction().unwrap();
    }
}

#[test]
fn impulses_align_through_serial_processors_and_parallel_runtime_edges() {
    let graph = plan(
        &[node(1, 3), node(2, 4), node(3, 2), node(4, 0)],
        &[edge(1, 1, 2), edge(2, 2, 4), edge(3, 3, 4)],
    );
    let mut runtime = CompensationRuntime::new(graph, CompensationLimits::default()).unwrap();
    let mut first = pair(3);
    let mut second = pair(4);
    let mut parallel = pair(2);
    let mut impulse = [[0.0; 2]; 31];
    impulse[0] = [1.0, -0.5];
    let mut serial_audio = impulse;
    let mut parallel_audio = impulse;
    first.begin_transaction().unwrap();
    second.begin_transaction().unwrap();
    parallel.begin_transaction().unwrap();
    first.process_in_place(&mut serial_audio).unwrap();
    second.process_in_place(&mut serial_audio).unwrap();
    parallel.process_in_place(&mut parallel_audio).unwrap();
    runtime.begin_transaction().unwrap();
    runtime.process_edge_in_place(1, &mut serial_audio).unwrap();
    runtime
        .process_edge_in_place(2, &mut parallel_audio)
        .unwrap();
    assert_eq!(serial_audio, parallel_audio);
    assert_eq!(serial_audio[7], [1.0, -0.5]);
    assert_eq!(
        serial_audio
            .iter()
            .filter(|&&frame| frame != [0.0; 2])
            .count(),
        1
    );
    runtime.commit_transaction().unwrap();
}

#[test]
fn silence_advances_pending_impulse_and_epoch_reset_removes_old_content() {
    let graph = plan(
        &[node(1, 0), node(2, 5), node(3, 0)],
        &[edge(1, 1, 3), edge(2, 2, 3)],
    );
    let mut runtime = CompensationRuntime::new(graph, CompensationLimits::default()).unwrap();
    runtime.begin_transaction().unwrap();
    runtime
        .process_edge_in_place(0, &mut [[1.0, -1.0]])
        .unwrap();
    runtime.commit_transaction().unwrap();
    runtime.begin_transaction().unwrap();
    let mut silence = [[99.0; 2]; 6];
    runtime.process_edge_silence(0, &mut silence).unwrap();
    assert_eq!(silence[4], [1.0, -1.0]);
    assert_eq!(
        silence.iter().filter(|&&frame| frame != [0.0; 2]).count(),
        1
    );
    runtime.rollback_transaction().unwrap();
    runtime.reset_epoch();
    runtime.begin_transaction().unwrap();
    runtime.process_edge_silence(0, &mut silence).unwrap();
    assert_eq!(silence, [[0.0; 2]; 6]);
    assert!(!runtime.history_ready());
}

fn stamp(index: usize) -> TransportStamp {
    TransportStamp {
        authored_clock_epoch: NonZeroU64::new((index / 4) as u64 + 1),
        tempo_micro_bpm: Some(123_000_000),
        performance_frame: index as u64,
        transport_is_running: !index.is_multiple_of(3),
        arrangement_frame: (index % 4) as u64,
        loop_pass: (index / 4) as u64,
        performance_beat_raw: (index as u64) << 30,
        arrangement_beat_raw: Some(((index % 4) as u64) << 30),
        meter: None,
        cycle_beats_raw: None,
    }
}

#[test]
fn transport_origins_preserve_loop_identity_and_rollback_long_requests() {
    let graph = plan(&[node(1, 3), node(2, 2)], &[edge(1, 1, 2)]);
    let mut runtime = CompensationRuntime::new(graph, CompensationLimits::default()).unwrap();
    runtime.begin_transaction().unwrap();
    for index in 0..19 {
        runtime.push_transport_stamp(stamp(index)).unwrap();
        assert_eq!(
            runtime.node_input_stamp(1).unwrap(),
            index.checked_sub(3).map(stamp)
        );
        assert_eq!(
            runtime.node_output_stamp(1).unwrap(),
            index.checked_sub(5).map(stamp)
        );
        assert_eq!(runtime.history_ready(), index >= 5);
    }
    runtime.commit_transaction().unwrap();
    runtime.begin_transaction().unwrap();
    for index in 19..1027 {
        runtime.push_transport_stamp(stamp(index)).unwrap();
    }
    runtime.rollback_transaction().unwrap();
    assert_eq!(runtime.node_input_stamp(1).unwrap(), Some(stamp(15)));
    assert_eq!(runtime.node_output_stamp(1).unwrap(), Some(stamp(13)));
    runtime.begin_transaction().unwrap();
    runtime.push_transport_stamp(stamp(19)).unwrap();
    assert_eq!(runtime.node_output_stamp(1).unwrap(), Some(stamp(14)));
    runtime.reset_epoch();
    assert!(!runtime.transaction_active());
    assert_eq!(runtime.node_input_stamp(1).unwrap(), None);
    assert_eq!(runtime.stamp_at_delay(u32::MAX), None);
}

#[test]
fn stage_origin_preview_matches_actual_pushes_and_rollback() {
    let graph = plan(&[node(1, 3), node(2, 2)], &[edge(1, 1, 2)]);
    let mut runtime = CompensationRuntime::new(graph, CompensationLimits::default()).unwrap();
    let preview = |runtime: &CompensationRuntime, delay, offset, start| {
        CompensationRuntime::preview_stage_frame(Some(runtime), delay, offset, |i| {
            Ok::<_, ()>(Some(stamp((start + i) as usize).arrangement_frame))
        })
        .unwrap()
    };
    assert_eq!(preview(&runtime, 5, 0, 0), None);
    assert_eq!(preview(&runtime, 5, 5, 0), Some(stamp(0).arrangement_frame));
    runtime.begin_transaction().unwrap();
    for index in 0..7 {
        runtime.push_transport_stamp(stamp(index)).unwrap();
    }
    runtime.commit_transaction().unwrap();
    let incoming = std::array::from_fn::<_, 9, _>(|index| Some(stamp(7 + index)));
    for delay in [0, 3, 5] {
        let predicted: Vec<_> = (0..9)
            .map(|offset| preview(&runtime, delay, offset, 7))
            .collect();
        let window = OriginWindow::new(&runtime, &incoming, delay);
        let projected = std::array::from_fn::<_, 9, _>(|index| window.stamp(index));
        runtime.begin_transaction().unwrap();
        for (offset, expected) in predicted.into_iter().enumerate() {
            runtime.push_transport_stamp(stamp(7 + offset)).unwrap();
            assert_eq!(runtime.stamp_at_delay(delay), projected[offset]);
            assert_eq!(
                runtime
                    .stamp_at_delay(delay)
                    .map(|stamp| stamp.arrangement_frame),
                expected
            );
        }
        runtime.rollback_transaction().unwrap();
        assert_eq!(runtime.stamp_at_delay(0), Some(stamp(6)));
    }
    runtime.reset_epoch();
    assert_eq!(preview(&runtime, 3, 0, 100), None);
    assert_eq!(
        preview(&runtime, 3, 3, 100),
        Some(stamp(100).arrangement_frame)
    );
}

#[test]
fn authored_origins_use_running_content_after_compensation_and_epoch_reset() {
    use crate::signal_graph::OriginClock;
    use hex_lattice::NativeInstrumentClock;

    let graph = plan(&[node(1, 3), node(2, 0)], &[edge(1, 1, 2)]);
    let mut runtime = CompensationRuntime::new(graph, CompensationLimits::default()).unwrap();
    let incoming = std::array::from_fn::<_, 8, _>(|index| Some(stamp(index)));
    let window = OriginWindow::new(&runtime, &incoming, 3);
    let expected = [None, None, None, None, Some(1), Some(2), None, Some(0)];
    assert_eq!(
        std::array::from_fn(|offset| window.authored_arrangement_frame_at_offset(offset)),
        expected
    );

    assert_eq!(
        std::array::from_fn::<_, 8, _>(|offset| window.authored_clock_epoch_at_offset(offset)),
        std::array::from_fn(|offset| offset
            .checked_sub(3)
            .and_then(|source| stamp(source).authored_clock_epoch)),
    );

    runtime.begin_transaction().unwrap();
    for (index, expected) in expected.into_iter().enumerate() {
        runtime.push_transport_stamp(stamp(index)).unwrap();
        let stamp = runtime.node_input_stamp(1).unwrap();
        let clock = OriginClock(stamp.as_ref());
        assert_eq!(clock.authored_arrangement_frame_at_offset(0), expected);
        assert_eq!(clock.authored_arrangement_frame_at_offset(1), None);
        assert_eq!(
            clock.authored_clock_epoch_at_offset(0),
            index
                .checked_sub(3)
                .and_then(|source| self::stamp(source).authored_clock_epoch)
        );
        assert_eq!(clock.authored_clock_epoch_at_offset(1), None);
    }
    runtime.commit_transaction().unwrap();
    runtime.reset_epoch();
    runtime.begin_transaction().unwrap();
    for index in 101..105 {
        runtime.push_transport_stamp(stamp(index)).unwrap();
        let stamp = runtime.node_input_stamp(1).unwrap();
        let clock = OriginClock(stamp.as_ref());
        assert_eq!(
            clock.authored_arrangement_frame_at_offset(0),
            (index == 104).then_some(1)
        );
    }
}

#[test]
fn invalid_calls_refuse_before_mutating_ring_state() {
    let mut delayed = pair(2);
    assert_eq!(
        delayed.process_in_place(&mut [[1.0; 2]]),
        Err(CompensationError::TransactionInactive)
    );
    delayed.begin_transaction().unwrap();
    assert_eq!(
        delayed.begin_transaction(),
        Err(CompensationError::TransactionActive)
    );
    assert_eq!(
        delayed.process(&[[1.0; 2]], &mut []),
        Err(CompensationError::BufferLength)
    );
    let mut frames = [[3.0; 2]; 3];
    delayed.process_in_place(&mut frames).unwrap();
    assert_eq!(frames, [[0.0; 2], [0.0; 2], [3.0; 2]]);
    delayed.rollback_transaction().unwrap();
    assert_eq!(
        delayed.commit_transaction(),
        Err(CompensationError::TransactionInactive)
    );
    let mut runtime =
        CompensationRuntime::new(plan(&[node(1, 0)], &[]), CompensationLimits::default()).unwrap();
    runtime.begin_transaction().unwrap();
    assert_eq!(
        runtime.process_edge_in_place(0, &mut []),
        Err(CompensationError::InvalidIndex)
    );
    assert_eq!(
        runtime.node_output_stamp(9),
        Err(CompensationError::InvalidIndex)
    );
    assert!(!runtime.history_ready());
    let exact = TransportStamp {
        performance_beat_raw: u64::MAX,
        ..stamp(0)
    };
    runtime.push_transport_stamp(exact).unwrap();
    assert_eq!(runtime.stamp_at_delay(0), Some(exact));
    assert!(runtime.history_ready());
    runtime.rollback_transaction().unwrap();
    assert!(!runtime.history_ready());
}

#[test]
fn storage_counts_actual_twin_capacities_and_enforces_exact_budget() {
    let zero = DelayPair::new(
        0,
        CompensationLimits {
            max_cumulative_frames: 0,
            max_storage_bytes: 0,
        },
    )
    .unwrap();
    assert_eq!(zero.storage_bytes(), 0);
    assert!(zero.history_ready());
    let delay = pair(513);
    assert_eq!(delay.storage_bytes(), 2 * 513 * size_of::<Frame>());
    assert!(matches!(
        DelayPair::new(
            513,
            CompensationLimits {
                max_storage_bytes: delay.storage_bytes() - 1,
                ..CompensationLimits::default()
            }
        ),
        Err(CompensationError::StorageLimit)
    ));
    assert!(matches!(
        DelayPair::new(MAX_COMPENSATION_FRAMES + 1, CompensationLimits::default()),
        Err(CompensationError::LatencyLimit)
    ));
    assert!(matches!(
        DelayPair::new(
            1,
            CompensationLimits {
                max_cumulative_frames: u32::MAX,
                ..CompensationLimits::default()
            }
        ),
        Err(CompensationError::PolicyLimit)
    ));
    let graph = || {
        plan(
            &[node(1, 0), node(2, 7), node(3, 0)],
            &[edge(1, 1, 3), edge(2, 2, 3)],
        )
    };
    let runtime = CompensationRuntime::new(graph(), CompensationLimits::default()).unwrap();
    let actual = runtime.plan.storage_bytes().unwrap()
        + vector_bytes(&runtime.edges).unwrap()
        + runtime.stamps.storage_bytes().unwrap()
        + runtime
            .edges
            .iter()
            .map(DelayPair::storage_bytes)
            .sum::<usize>();
    assert_eq!(runtime.storage_bytes(), actual);
    assert!(
        CompensationRuntime::new(
            graph(),
            CompensationLimits {
                max_storage_bytes: actual,
                ..CompensationLimits::default()
            }
        )
        .is_ok()
    );
    assert!(matches!(
        CompensationRuntime::new(
            graph(),
            CompensationLimits {
                max_storage_bytes: actual - 1,
                ..CompensationLimits::default()
            }
        ),
        Err(CompensationError::StorageLimit)
    ));
}

#[test]
fn runtime_rejects_combined_ring_storage_exceeding_its_policy() {
    let mut nodes = vec![node(100, MAX_COMPENSATION_FRAMES), node(101, 0)];
    let mut edges = vec![edge(100, 100, 101)];
    for key in 0..14 {
        nodes.push(node(key, 0));
        edges.push(edge(key, key, 101));
    }
    assert!(matches!(
        CompensationRuntime::new(plan(&nodes, &edges), CompensationLimits::default()),
        Err(CompensationError::StorageLimit)
    ));
}

#[test]
fn bounded_history_copy_keeps_wrapped_full_origins_and_transaction_rollback() {
    for count in [2, 11] {
        let mut source = delay::RingPair::<Option<TransportStamp>>::new(4).unwrap();
        source.begin();
        for frame in 0..count {
            source.push(Some(TransportStamp {
                authored_clock_epoch: NonZeroU64::new(frame + 1),
                tempo_micro_bpm: Some(123_000_000),
                performance_frame: 900 + frame,
                transport_is_running: frame % 2 == 0,
                arrangement_frame: frame % 3,
                loop_pass: frame / 3,
                performance_beat_raw: (frame << 30) + 27,
                arrangement_beat_raw: (frame % 2 == 0).then_some(frame << 28),
                meter: Some(hex_project::Meter::COMMON_TIME),
                cycle_beats_raw: Some((0, 4 << 32)),
            }));
        }
        source.commit();
        let mut target = delay::RingPair::<Option<TransportStamp>>::new(7).unwrap();
        target.begin();
        for _ in 0..7 {
            target.push(Some(TransportStamp {
                authored_clock_epoch: None,
                tempo_micro_bpm: Some(123_000_000),
                performance_frame: 1,
                transport_is_running: false,
                arrangement_frame: 1,
                loop_pass: 0,
                performance_beat_raw: 0,
                arrangement_beat_raw: None,
                meter: None,
                cycle_beats_raw: None,
            }));
        }
        target.commit();
        let expected: Vec<_> = (0..7).map(|offset| source.at_delay(offset)).collect();
        target.copy_history_from(&source);
        for (offset, stamp) in expected.iter().enumerate() {
            assert_eq!(
                target.at_delay(offset),
                *stamp,
                "all origin fields and unavailable history"
            );
        }
        target.begin();
        for _ in 0..9 {
            target.push(None);
        }
        target.rollback();
        for (offset, stamp) in expected.iter().enumerate() {
            assert_eq!(target.at_delay(offset), *stamp);
            assert_eq!(source.at_delay(offset), *stamp, "copy cannot mutate donor");
        }
        target.reset();
        assert_eq!(target.at_delay(0), None);
        assert!(source.at_delay(0).unwrap().is_some());
    }
}

#[test]
fn csr_heap_topological_plan_matches_smallest_index_reference_across_branching_and_parallel_edges()
{
    // Build a layered 128-node DAG with unsorted keys, tied zero-indegree roots,
    // reconverging paths, varying latencies, and parallel edges between the same pair.
    let node_count = 128_u64;
    let mut nodes = Vec::with_capacity(node_count as usize);
    for i in 0..node_count {
        // Permute keys so sorted node order differs from insertion order.
        let key = ((i * 37 + 11) % node_count) + 1;
        let latency = ((key * 13) % 29) as u32;
        nodes.push(node(key, latency));
    }
    let mut edges = Vec::new();
    let mut edge_key = 1_u64;
    for src in 1..=node_count {
        // Connect forward in key order (guaranteed acyclic) with branching + ties.
        for step in [1_u64, 3, 7, 15] {
            let dst = src + step;
            if dst <= node_count {
                edges.push(edge(edge_key, src, dst));
                edge_key += 1;
            }
        }
        // Add parallel edge on every 11th node to verify duplicate-pair handling.
        if src % 11 == 0 && src + 2 <= node_count {
            edges.push(edge(edge_key, src, src + 2));
            edge_key += 1;
            edges.push(edge(edge_key, src, src + 2));
            edge_key += 1;
        }
    }

    let built = LatencyPlan::build(&nodes, &edges, CompensationLimits::default()).unwrap();

    // Independent O(N^2 + N*E) smallest-index-first reference oracle.
    let mut ref_nodes: Vec<(u64, u32, u32, u32)> = nodes
        .iter()
        .map(|n| (n.key, n.latency_frames.unwrap(), 0, 0))
        .collect();
    ref_nodes.sort_unstable_by_key(|n| n.0);
    let mut ref_edges: Vec<(u64, usize, usize)> = edges
        .iter()
        .map(|e| {
            let from = ref_nodes.binary_search_by_key(&e.from, |n| n.0).unwrap();
            let to = ref_nodes.binary_search_by_key(&e.to, |n| n.0).unwrap();
            (e.key, from, to)
        })
        .collect();
    ref_edges.sort_unstable_by_key(|e| e.0);
    let mut indegree = vec![0_usize; ref_nodes.len()];
    for &(_, _, to) in &ref_edges {
        indegree[to] += 1;
    }
    let mut ref_order = Vec::with_capacity(ref_nodes.len());
    while ref_order.len() < ref_nodes.len() {
        let next = indegree.iter().position(|&d| d == 0).unwrap();
        indegree[next] = usize::MAX;
        ref_nodes[next].3 = ref_nodes[next].2 + ref_nodes[next].1;
        let out_arr = ref_nodes[next].3;
        ref_order.push(next);
        for &(_, from, to) in &ref_edges {
            if from == next {
                ref_nodes[to].2 = ref_nodes[to].2.max(out_arr);
                indegree[to] -= 1;
            }
        }
    }

    assert_eq!(built.topological_order(), ref_order.as_slice());
    for (actual, &(key, lat, in_arr, out_arr)) in built.nodes().iter().zip(&ref_nodes) {
        assert_eq!(actual.key, key);
        assert_eq!(actual.latency_frames, lat);
        assert_eq!(actual.input_arrival_frames, in_arr);
        assert_eq!(actual.output_arrival_frames, out_arr);
    }
    for (actual, &(key, from, to)) in built.edges().iter().zip(&ref_edges) {
        assert_eq!(actual.key, key);
        assert_eq!(actual.from_index, from);
        assert_eq!(actual.to_index, to);
        assert_eq!(actual.delay_frames, ref_nodes[to].2 - ref_nodes[from].3);
    }
}

fn reset_filled_delay(delay: &mut DelayPair) {
    let mut old = vec![[0.25, -0.5]; delay.delay_frames() as usize];
    delay.begin_transaction().unwrap();
    delay.process_in_place(&mut old).unwrap();
    delay.commit_transaction().unwrap();
    delay.reset_epoch();
}

#[test]
fn silent_handoff_after_reset_cannot_revive_discarded_pcm() {
    let mut target = pair(7);
    reset_filled_delay(&mut target);
    let mut source = pair(7);
    source.begin_transaction().unwrap();
    source.process_in_place(&mut [[0.0; 2]; 7]).unwrap();
    source.commit_transaction().unwrap();
    target.copy_history_from(&source);
    let (pcm, _) = target.committed_main_pass_pcm().unwrap();
    assert_eq!(pcm, &[[0.0; 2]; 7]);
    target.begin_transaction().unwrap();
    let mut probe = [[1.0; 2]; 7];
    target.process_in_place(&mut probe).unwrap();
    assert_eq!(probe, [[0.0; 2]; 7]);
}

#[test]
fn delay_pair_chunked_paths_match_fifo_oracle_across_turns_special_floats_and_rollback() {
    let limits = CompensationLimits::default();
    let special_inputs: Vec<Frame> = (0..180)
        .map(|i| match i % 11 {
            0 => [0.0, 0.0],
            1 => [-0.0, 0.0],
            2 => [0.0, -0.0],
            3 => [f32::from_bits(1), 0.0],
            4 => [f32::NAN, 0.25],
            _ => [(i as f32) * 0.01, -(i as f32) * 0.02],
        })
        .collect();
    let partitions = [1, 5, 13, 17, 34, 72, 23, 15];

    for delay_frames in [0_u32, 1, 7, 17, 72] {
        let mut in_place = DelayPair::new(delay_frames, limits).unwrap();
        let mut out_of_place = DelayPair::new(delay_frames, limits).unwrap();
        reset_filled_delay(&mut in_place);
        reset_filled_delay(&mut out_of_place);
        let mut fifo = vec![[0.0_f32; 2]; delay_frames as usize];

        let mut offset = 0_usize;
        let mut part_idx = 0_usize;
        while offset < special_inputs.len() {
            let chunk_len =
                partitions[part_idx % partitions.len()].min(special_inputs.len() - offset);
            part_idx += 1;
            let src = &special_inputs[offset..offset + chunk_len];

            // Exercise a rolled-back speculative chunk before committing the real one.
            let mut rolled_ip = vec![[9.0_f32, -9.0]; chunk_len];
            in_place.begin_transaction().unwrap();
            in_place.process_in_place(&mut rolled_ip).unwrap();
            in_place.rollback_transaction().unwrap();

            let mut rolled_oop = vec![[0.0_f32; 2]; chunk_len];
            out_of_place.begin_transaction().unwrap();
            out_of_place
                .process(&vec![[9.0_f32, -9.0]; chunk_len], &mut rolled_oop)
                .unwrap();
            out_of_place.rollback_transaction().unwrap();

            // Commit the real chunk and compare bit-for-bit against the FIFO oracle.
            let mut got_ip = src.to_vec();
            in_place.begin_transaction().unwrap();
            in_place.process_in_place(&mut got_ip).unwrap();
            in_place.commit_transaction().unwrap();

            let mut got_oop = vec![[0.0_f32; 2]; chunk_len];
            out_of_place.begin_transaction().unwrap();
            out_of_place.process(src, &mut got_oop).unwrap();
            out_of_place.commit_transaction().unwrap();

            let mut expected = Vec::with_capacity(chunk_len);
            for &frame in src {
                if delay_frames == 0 {
                    expected.push(frame);
                } else {
                    expected.push(fifo.remove(0));
                    fifo.push(frame);
                }
            }
            for i in 0..chunk_len {
                assert_eq!(
                    got_ip[i].map(f32::to_bits),
                    expected[i].map(f32::to_bits),
                    "in_place mismatch delay={delay_frames} frame={}",
                    offset + i
                );
                assert_eq!(
                    got_oop[i].map(f32::to_bits),
                    expected[i].map(f32::to_bits),
                    "out_of_place mismatch delay={delay_frames} frame={}",
                    offset + i
                );
            }
            let expected_silent = fifo.iter().all(|&f| f == [0.0, 0.0]);
            assert_eq!(in_place.history_is_silent(), expected_silent);
            assert_eq!(out_of_place.history_is_silent(), expected_silent);

            offset += chunk_len;
        }
    }
}

#[test]
fn delay_pair_stack_staged_boundaries_match_fifo_oracle_and_rollback_across_capacities() {
    let limits = CompensationLimits::default();
    for delay_frames in [1_u32, 11, 16, 17, 64, 65] {
        let cap = delay_frames as usize;
        let mut in_place = DelayPair::new(delay_frames, limits).unwrap();
        let mut out_of_place = DelayPair::new(delay_frames, limits).unwrap();
        let mut fifo = VecDeque::from(vec![[0.0_f32; 2]; cap]);

        // Seed with a partial turn so `next != 0` before entering `len >= capacity`.
        let seed_len = (cap / 2).max(1);
        let seed: Vec<Frame> = (0..seed_len).map(sample).collect();
        let mut seed_ip = seed.clone();
        let mut seed_oop = vec![[0.0_f32; 2]; seed_len];
        in_place.begin_transaction().unwrap();
        in_place.process_in_place(&mut seed_ip).unwrap();
        in_place.commit_transaction().unwrap();
        out_of_place.begin_transaction().unwrap();
        out_of_place.process(&seed, &mut seed_oop).unwrap();
        out_of_place.commit_transaction().unwrap();
        for &f in &seed {
            fifo.push_back(f);
            let expected = fifo.pop_front().unwrap();
            assert_eq!(expected, [0.0; 2]);
        }

        for (step, chunk_len) in [cap, cap + 1, 256, 3, 256].into_iter().enumerate() {
            let base = 1_000 + step * 500;
            let src: Vec<Frame> = (base..base + chunk_len).map(sample).collect();

            // Roll back a full-ring overwrite and verify committed history survives intact.
            let mut poison_ip = vec![[-99.0_f32, 99.0]; chunk_len];
            in_place.begin_transaction().unwrap();
            in_place.process_in_place(&mut poison_ip).unwrap();
            in_place.rollback_transaction().unwrap();

            let mut poison_oop = vec![[0.0_f32; 2]; chunk_len];
            out_of_place.begin_transaction().unwrap();
            out_of_place
                .process(&vec![[-99.0_f32, 99.0]; chunk_len], &mut poison_oop)
                .unwrap();
            out_of_place.rollback_transaction().unwrap();

            // Commit the real chunk and compare output + committed ring order.
            let mut got_ip = src.clone();
            in_place.begin_transaction().unwrap();
            in_place.process_in_place(&mut got_ip).unwrap();
            in_place.commit_transaction().unwrap();

            let mut got_oop = vec![[0.0_f32; 2]; chunk_len];
            out_of_place.begin_transaction().unwrap();
            out_of_place.process(&src, &mut got_oop).unwrap();
            out_of_place.commit_transaction().unwrap();

            let expected: Vec<Frame> = src
                .iter()
                .map(|&f| {
                    fifo.push_back(f);
                    fifo.pop_front().unwrap()
                })
                .collect();
            assert_eq!(got_ip, expected, "in_place delay={cap} len={chunk_len}");
            assert_eq!(
                got_oop, expected,
                "out_of_place delay={cap} len={chunk_len}"
            );

            let (ring_frames, next) = in_place.committed_main_pass_pcm().unwrap();
            let ordered: Vec<Frame> = ring_frames[next..]
                .iter()
                .chain(&ring_frames[..next])
                .copied()
                .collect();
            let expected_ring: Vec<Frame> = fifo.iter().copied().collect();
            assert_eq!(
                ordered, expected_ring,
                "committed ring delay={cap} len={chunk_len}"
            );
        }
    }
}

#[test]
fn delay_pair_process_add_and_scaled_add_match_process_in_place_bitwise() {
    for cap in [0_u32, 1, 7, 11, 16, 64] {
        let mut ref_add = DelayPair::new(cap, CompensationLimits::default()).unwrap();
        let mut opt_add = DelayPair::new(cap, CompensationLimits::default()).unwrap();
        let mut ref_scaled = DelayPair::new(cap, CompensationLimits::default()).unwrap();
        let mut opt_scaled = DelayPair::new(cap, CompensationLimits::default()).unwrap();
        let mut opt_write = DelayPair::new(cap, CompensationLimits::default()).unwrap();
        for delay in [&mut opt_add, &mut opt_scaled, &mut opt_write] {
            reset_filled_delay(delay);
        }
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut next_sample = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            match seed & 7 {
                0 => 0.0,
                1 => -0.0,
                _ => ((seed >> 40) as i32 - (1 << 23)) as f32 * 1e-7,
            }
        };
        for &(chunk_len, gain) in &[
            (1_usize, 0.25_f32),
            (5, 0.0),
            (11, -0.5),
            (16, 1.0),
            (128, 0.375),
            (7, 0.125),
            (128, 0.0),
        ] {
            let input: Vec<Frame> = (0..chunk_len)
                .map(|_| [next_sample(), next_sample()])
                .collect();
            let init_out: Vec<Frame> = (0..chunk_len)
                .map(|_| [next_sample(), next_sample()])
                .collect();

            // Verify rollback leaves committed state untouched.
            opt_add.begin_transaction().unwrap();
            let mut poison = vec![[1.0_f32, -1.0]; chunk_len];
            opt_add.process_add(&input, &mut poison).unwrap();
            opt_add.rollback_transaction().unwrap();
            opt_scaled.begin_transaction().unwrap();
            opt_scaled
                .process_scaled_add(&input, gain, &mut poison)
                .unwrap();
            opt_scaled.rollback_transaction().unwrap();
            opt_write.begin_transaction().unwrap();
            opt_write
                .process_scaled_write(&input, gain, &mut poison)
                .unwrap();
            opt_write.rollback_transaction().unwrap();

            // Reference vs opt for process_add.
            let mut ref_buf = input.clone();
            let mut ref_out = init_out.clone();
            ref_add.begin_transaction().unwrap();
            ref_add.process_in_place(&mut ref_buf).unwrap();
            ref_add.commit_transaction().unwrap();
            for (dst, &src) in ref_out.iter_mut().zip(&ref_buf) {
                dst[0] += src[0];
                dst[1] += src[1];
            }

            let mut opt_out = init_out.clone();
            opt_add.begin_transaction().unwrap();
            opt_add.process_add(&input, &mut opt_out).unwrap();
            opt_add.commit_transaction().unwrap();
            assert_eq!(
                opt_out
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                ref_out
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                "process_add cap={cap} len={chunk_len}"
            );
            assert_eq!(opt_add.history_is_silent(), ref_add.history_is_silent());

            // Reference vs opt for process_scaled_add.
            let mut ref_sbuf: Vec<Frame> =
                input.iter().map(|&f| [f[0] * gain, f[1] * gain]).collect();
            let mut ref_sout = init_out.clone();
            ref_scaled.begin_transaction().unwrap();
            ref_scaled.process_in_place(&mut ref_sbuf).unwrap();
            ref_scaled.commit_transaction().unwrap();
            for (dst, &src) in ref_sout.iter_mut().zip(&ref_sbuf) {
                dst[0] += src[0];
                dst[1] += src[1];
            }

            let mut opt_sout = init_out.clone();
            opt_scaled.begin_transaction().unwrap();
            opt_scaled
                .process_scaled_add(&input, gain, &mut opt_sout)
                .unwrap();
            opt_scaled.commit_transaction().unwrap();
            assert_eq!(
                opt_sout
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                ref_sout
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                "process_scaled_add cap={cap} len={chunk_len} gain={gain}"
            );
            assert_eq!(
                opt_scaled.history_is_silent(),
                ref_scaled.history_is_silent()
            );

            // Reference (zeroed buffer + scaled add) vs opt for process_scaled_write.
            let ref_wout: Vec<Frame> = ref_sbuf
                .iter()
                .map(|&src| [0.0 + src[0], 0.0 + src[1]])
                .collect();
            let mut opt_wout = vec![[123.0_f32, -456.0_f32]; chunk_len];
            opt_write.begin_transaction().unwrap();
            opt_write
                .process_scaled_write(&input, gain, &mut opt_wout)
                .unwrap();
            opt_write.commit_transaction().unwrap();
            assert_eq!(
                opt_wout
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                ref_wout
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                "process_scaled_write cap={cap} len={chunk_len} gain={gain}"
            );
            assert_eq!(
                opt_write.history_is_silent(),
                ref_scaled.history_is_silent()
            );
        }
    }
}

#[test]
fn delay_pair_direct_commit_matches_transactional_and_resyncs_on_disable() {
    let limits = CompensationLimits::default();
    for cap in [0_u32, 1, 7, 16, 64] {
        let mut tx = DelayPair::new(cap, limits).unwrap();
        let mut direct = DelayPair::new(cap, limits).unwrap();
        direct.set_direct_commit(true);
        reset_filled_delay(&mut direct);

        let chunks = [5_usize, 13, 64, 19, 128];
        for (step, &chunk_len) in chunks.iter().enumerate() {
            let base = step * 200;
            let src: Vec<Frame> = (base..base + chunk_len).map(sample).collect();
            let mut tx_out = vec![[0.25_f32, -0.5]; chunk_len];
            let mut dir_out = tx_out.clone();

            tx.begin_transaction().unwrap();
            tx.process_scaled_add(&src, 0.75, &mut tx_out).unwrap();
            tx.commit_transaction().unwrap();

            direct.begin_transaction().unwrap();
            direct.process_scaled_add(&src, 0.75, &mut dir_out).unwrap();
            direct.commit_transaction().unwrap();

            assert_eq!(
                dir_out, tx_out,
                "direct_commit output cap={cap} step={step}"
            );
            assert_eq!(direct.history_is_silent(), tx.history_is_silent());
            assert_eq!(
                direct.committed_main_pass_pcm(),
                tx.committed_main_pass_pcm(),
                "committed_main_pass_pcm cap={cap} step={step}"
            );
        }

        // Copying history directly out of a direct-commit source must match.
        let mut copied = DelayPair::new(cap, limits).unwrap();
        copied.copy_history_from(&direct);
        assert_eq!(
            copied.committed_main_pass_pcm(),
            tx.committed_main_pass_pcm()
        );

        // Disabling direct_commit resynchronizes the shadow bank so rollback works again.
        direct.set_direct_commit(false);
        let mut poison = vec![[99.0_f32, -99.0]; 17];
        direct.begin_transaction().unwrap();
        direct.process_in_place(&mut poison).unwrap();
        direct.rollback_transaction().unwrap();

        let probe: Vec<Frame> = (10_000..10_000 + 32).map(sample).collect();
        let mut tx_probe = probe.clone();
        let mut dir_probe = probe;
        tx.begin_transaction().unwrap();
        tx.process_in_place(&mut tx_probe).unwrap();
        tx.commit_transaction().unwrap();
        direct.begin_transaction().unwrap();
        direct.process_in_place(&mut dir_probe).unwrap();
        direct.commit_transaction().unwrap();
        assert_eq!(
            dir_probe, tx_probe,
            "resynced rollback after direct_commit disable cap={cap}"
        );
    }
}

#[test]
fn latency_plan_forward_dense_fast_path_matches_general_fallback_and_rejects_errors() {
    let limits = CompensationLimits::default();
    // Dense 1..=N sorted forward-grouped DAG (hits all fast paths).
    let dense_nodes = vec![
        LatencyNode {
            key: 1,
            latency_frames: Some(12),
        },
        LatencyNode {
            key: 2,
            latency_frames: Some(5),
        },
        LatencyNode {
            key: 3,
            latency_frames: Some(20),
        },
        LatencyNode {
            key: 4,
            latency_frames: Some(0),
        },
        LatencyNode {
            key: 5,
            latency_frames: Some(7),
        },
    ];
    let dense_edges = vec![
        LatencyEdge {
            key: 1,
            from: 1,
            to: 3,
        },
        LatencyEdge {
            key: 2,
            from: 1,
            to: 4,
        },
        LatencyEdge {
            key: 3,
            from: 2,
            to: 4,
        },
        LatencyEdge {
            key: 4,
            from: 3,
            to: 5,
        },
        LatencyEdge {
            key: 5,
            from: 4,
            to: 5,
        },
    ];
    let fast = LatencyPlan::build(&dense_nodes, &dense_edges, limits).unwrap();

    // Same DAG with shuffled/sparse keys (forces full sort + binary search + CSR/BinaryHeap).
    let sparse_nodes = vec![
        LatencyNode {
            key: 50,
            latency_frames: Some(7),
        },
        LatencyNode {
            key: 20,
            latency_frames: Some(5),
        },
        LatencyNode {
            key: 40,
            latency_frames: Some(0),
        },
        LatencyNode {
            key: 10,
            latency_frames: Some(12),
        },
        LatencyNode {
            key: 30,
            latency_frames: Some(20),
        },
    ];
    let sparse_edges = vec![
        LatencyEdge {
            key: 500,
            from: 40,
            to: 50,
        },
        LatencyEdge {
            key: 200,
            from: 10,
            to: 40,
        },
        LatencyEdge {
            key: 400,
            from: 30,
            to: 50,
        },
        LatencyEdge {
            key: 100,
            from: 10,
            to: 30,
        },
        LatencyEdge {
            key: 300,
            from: 20,
            to: 40,
        },
    ];
    let general = LatencyPlan::build(&sparse_nodes, &sparse_edges, limits).unwrap();
    assert_eq!(fast.topological_order(), general.topological_order());
    assert_eq!(fast.max_latency_frames(), general.max_latency_frames());
    assert_eq!(
        fast.nodes()
            .iter()
            .map(|n| (
                n.latency_frames,
                n.input_arrival_frames,
                n.output_arrival_frames
            ))
            .collect::<Vec<_>>(),
        general
            .nodes()
            .iter()
            .map(|n| (
                n.latency_frames,
                n.input_arrival_frames,
                n.output_arrival_frames
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fast.edges()
            .iter()
            .map(|e| (e.from_index, e.to_index, e.delay_frames))
            .collect::<Vec<_>>(),
        general
            .edges()
            .iter()
            .map(|e| (e.from_index, e.to_index, e.delay_frames))
            .collect::<Vec<_>>()
    );

    // Dense 1..=N keys with a backward edge falls back to general Kahn and preserves exact order.
    let backward_edges = vec![
        LatencyEdge {
            key: 1,
            from: 4,
            to: 2,
        },
        LatencyEdge {
            key: 2,
            from: 2,
            to: 5,
        },
    ];
    let backward = LatencyPlan::build(&dense_nodes, &backward_edges, limits).unwrap();
    assert_eq!(backward.topological_order(), &[0, 2, 3, 1, 4]);
    assert_eq!(backward.nodes()[1].input_arrival_frames, 0);
    assert_eq!(backward.nodes()[4].input_arrival_frames, 5);

    // Error paths on dense 1..=N node inputs remain strictly enforced.
    assert_eq!(
        LatencyPlan::build(
            &dense_nodes,
            &[LatencyEdge {
                key: 1,
                from: 1,
                to: 99
            }],
            limits,
        ),
        Err(CompensationError::MissingNode)
    );
    assert_eq!(
        LatencyPlan::build(
            &dense_nodes,
            &[LatencyEdge {
                key: 1,
                from: 0,
                to: 1
            }],
            limits,
        ),
        Err(CompensationError::MissingNode)
    );
    assert_eq!(
        LatencyPlan::build(
            &dense_nodes,
            &[
                LatencyEdge {
                    key: 1,
                    from: 1,
                    to: 2
                },
                LatencyEdge {
                    key: 1,
                    from: 2,
                    to: 3
                },
            ],
            limits,
        ),
        Err(CompensationError::DuplicateEdge)
    );
    assert_eq!(
        LatencyPlan::build(
            &dense_nodes,
            &[
                LatencyEdge {
                    key: 1,
                    from: 1,
                    to: 2
                },
                LatencyEdge {
                    key: 2,
                    from: 2,
                    to: 1
                },
            ],
            limits,
        ),
        Err(CompensationError::Cycle)
    );
}

#[test]
fn ring_pair_and_delay_pair_copy_history_preserve_wrapped_partial_full_and_silent_state() {
    let limits = CompensationLimits::default();
    // 1. RingPair::copy_history_from_bank across partial, wrapped-full, direct_commit, and larger target.
    for (src_cap, dst_cap, writes) in [
        (8_usize, 8_usize, 0_usize),
        (8, 8, 3),
        (8, 8, 8),
        (8, 8, 13),
        (8, 16, 11),
        (16, 8, 19),
    ] {
        let mut src = delay::RingPair::<u32>::new(src_cap).unwrap();
        let mut history = Vec::new();
        src.begin();
        for i in 1..=(writes as u32) {
            src.push(i * 10);
            history.push(i * 10);
        }
        src.commit();
        let mut dst = delay::RingPair::<u32>::new(dst_cap).unwrap();
        // Pre-dirty dst so tail zeroing is verified.
        dst.begin();
        for _ in 0..dst_cap {
            dst.push(999_999);
        }
        dst.commit();
        dst.copy_history_from_bank(&src, false);
        let expected_valid = writes.min(src_cap).min(dst_cap);
        assert_eq!(dst.valid_len(), expected_valid);
        for delay in 0..expected_valid {
            let expected = history[history.len() - 1 - delay];
            assert_eq!(
                dst.at_delay(delay),
                Some(expected),
                "src={src_cap} dst={dst_cap} writes={writes} delay={delay}"
            );
        }
        assert_eq!(dst.at_delay(expected_valid), None);
    }

    // 2. DelayPair silent zero-skip fast path vs non-silent copy.
    for cap in [1_u32, 7, 16] {
        let mut silent_src = DelayPair::new(cap, limits).unwrap();
        silent_src.begin_transaction().unwrap();
        let mut zeros = vec![[0.0_f32; 2]; cap as usize + 3];
        silent_src.process_in_place(&mut zeros).unwrap();
        silent_src.commit_transaction().unwrap();
        assert!(silent_src.history_ready());
        assert!(silent_src.history_is_silent());

        let mut silent_dst = DelayPair::new(cap, limits).unwrap();
        silent_dst.copy_history_from(&silent_src);
        assert!(silent_dst.history_ready());
        assert!(silent_dst.history_is_silent());
        let mut probe = vec![[1.0_f32, -1.0]; cap as usize];
        silent_dst.begin_transaction().unwrap();
        silent_dst.process_in_place(&mut probe).unwrap();
        silent_dst.commit_transaction().unwrap();
        assert!(probe.iter().all(|&f| f == [0.0; 2]));

        // Non-silent wrapped copy (including -0.0 bit preservation).
        let mut live_src = DelayPair::new(cap, limits).unwrap();
        let mut fifo = VecDeque::from(vec![[0.0_f32; 2]; cap as usize]);
        let frames: Vec<Frame> = (0..(cap as usize + 5))
            .map(|i| {
                if i == 0 {
                    [-0.0_f32, 0.0]
                } else {
                    [i as f32 * 0.25, -(i as f32) * 0.125]
                }
            })
            .collect();
        let mut scratch = frames.clone();
        live_src.begin_transaction().unwrap();
        live_src.process_in_place(&mut scratch).unwrap();
        live_src.commit_transaction().unwrap();
        for &f in &frames {
            fifo.push_back(f);
            fifo.pop_front();
        }
        let mut live_dst = DelayPair::new(cap, limits).unwrap();
        live_dst.copy_history_from(&live_src);
        let mut drain = vec![[0.0_f32; 2]; cap as usize];
        live_dst.begin_transaction().unwrap();
        live_dst.process_in_place(&mut drain).unwrap();
        live_dst.commit_transaction().unwrap();
        let expected: Vec<Frame> = fifo.into_iter().collect();
        assert_eq!(drain, expected, "wrapped DelayPair copy cap={cap}");
    }
}
