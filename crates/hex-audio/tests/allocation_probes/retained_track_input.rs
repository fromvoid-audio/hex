//! A held track still feeds both its own recorder and a parallel mix when
//! the last effect retires. Only the missing transit belongs before the tap.
use allocation_counter::measure;
use hex_engine::compensation::{
    CompensationLimits, CompensationRuntime, LatencyEdge, LatencyNode, LatencyPlan,
};

#[test]
fn retained_input_replays_stereo_history_once_even_after_rollback() {
    let limits = CompensationLimits::default();
    for parallel in [0, 8] {
        let nodes = [3, 0, parallel, 0, 0]
            .into_iter()
            .enumerate()
            .map(|(i, latency)| LatencyNode {
                key: i as u64 + 1,
                latency_frames: Some(latency),
            })
            .collect::<Vec<_>>();
        let edges = [(1, 2), (2, 4), (3, 4), (2, 5)]
            .into_iter()
            .enumerate()
            .map(|(i, (from, to))| LatencyEdge {
                key: i as u64 + 1,
                from,
                to,
            })
            .collect::<Vec<_>>();
        let normal = LatencyPlan::build(&nodes, &edges, limits).unwrap();
        let (held, input) = normal.with_serial_input_delay(1, 5, limits).unwrap();
        assert_eq!(input, 0);
        assert_eq!(
            held.edges()[0].delay_frames,
            5,
            "keep the five frames already in flight before the fader"
        );
        assert_eq!(held.nodes()[1].input_arrival_frames, 8);
        assert_eq!(held.nodes()[3].input_arrival_frames, 8);
        assert_eq!(held.nodes()[4].input_arrival_frames, 8);
        assert_eq!(held.edges()[1].delay_frames, 0);
        assert_eq!(held.edges()[2].delay_frames, 8 - parallel);
        assert_eq!(normal.edges()[0].delay_frames, 0);
        assert_eq!(normal.max_latency_frames(), parallel.max(3));
        let mut runtime = CompensationRuntime::new(held, limits).unwrap();
        let stereo = |i: usize| [i as f32, -(i as f32) - 0.25];
        let history: [_; 5] = std::array::from_fn(stereo);
        let mut audio: [_; 11] = std::array::from_fn(|i| stereo(i + 5));
        let info = measure(|| {
            runtime
                .prime_edge_history(input, &history[..3], &history[3..])
                .unwrap();
            let mut rollback = [[0.; 2]; 4];
            runtime.begin_transaction().unwrap();
            runtime.process_edge_in_place(input, &mut rollback).unwrap();
            runtime.rollback_transaction().unwrap();
            assert_eq!(rollback, history[..4]);
            for block in audio.chunks_mut(3) {
                runtime.begin_transaction().unwrap();
                runtime.process_edge_in_place(input, block).unwrap();
                runtime.commit_transaction().unwrap();
            }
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
        assert_eq!(audio, std::array::from_fn(stereo));
    }
}
