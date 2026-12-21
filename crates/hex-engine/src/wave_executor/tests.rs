use super::uniform_clock::WaveUniformStageClock;
use super::*;
use crate::compensation::TransportStamp;
use hex_lattice::NativeInstrumentClock;
use std::num::NonZeroU64;

#[test]
fn serial_wave_executor_preserves_chain_ownership_and_enforces_bounds() {
    let mut exec = SerialWaveExecutor::new(2);
    assert_eq!(exec.worker_count(), 0);
    assert!(exec.prepare_clock().is_some());

    let audio = [[0.25_f32, -0.5_f32]; 16];
    let s0 = exec
        .push_task(
            &audio,
            crate::wave_executor::WaveSlotSpec {
                owner_index: 0,
                chain: NativeRuntimeChain::empty(),
                frame_offset: 0,
                stage_start: 0,
                stage_end: 0,
                compensated: false,
                stage_arrivals: &[],
            },
        )
        .ok()
        .unwrap();
    let s1 = exec
        .push_task(
            &audio,
            crate::wave_executor::WaveSlotSpec {
                owner_index: 1,
                chain: NativeRuntimeChain::empty(),
                frame_offset: 0,
                stage_start: 0,
                stage_end: 0,
                compensated: false,
                stage_arrivals: &[],
            },
        )
        .ok()
        .unwrap();
    // Capacity bound returns the chain safely without dropping it.
    assert!(
        exec.push_task(
            &audio,
            crate::wave_executor::WaveSlotSpec {
                owner_index: 2,
                chain: NativeRuntimeChain::empty(),
                frame_offset: 0,
                stage_start: 0,
                stage_end: 0,
                compensated: false,
                stage_arrivals: &[]
            }
        )
        .is_err()
    );
    exec.execute_staged();

    let mut out = [[0.0_f32; 2]; 16];
    let (owner0, _chain0, err0) = exec.reclaim_task(s0, &mut out);
    assert_eq!(owner0, 0);
    assert!(err0.is_none());
    assert_eq!(out, audio);

    let (owner1, _chain1, err1) = exec.reclaim_task(s1, &mut out);
    assert_eq!(owner1, 1);
    assert!(err1.is_none());
    exec.finish_wave();
    assert!(exec.prepare_clock().is_some());
}

#[test]
fn reclaim_task_in_place_matches_reclaim_and_skips_consume_on_error() {
    let mut exec = SerialWaveExecutor::new(2);
    assert!(exec.prepare_clock().is_some());
    let audio = [[0.25_f32, -0.5_f32]; 8];
    let s0 = exec
        .push_task(
            &audio,
            crate::wave_executor::WaveSlotSpec {
                owner_index: 7,
                chain: NativeRuntimeChain::empty(),
                frame_offset: 0,
                stage_start: 0,
                stage_end: 0,
                compensated: false,
                stage_arrivals: &[],
            },
        )
        .ok()
        .unwrap();
    exec.execute_staged();

    let mut fallback = [[0.0_f32; 2]; 8];
    let mut observed = [[0.0_f32; 2]; 8];
    let (owner, _chain, err) = exec.reclaim_task_in_place(s0, &mut fallback, &mut |frames| {
        observed.copy_from_slice(frames);
    });
    assert_eq!(owner, 7);
    assert!(err.is_none());
    assert_eq!(observed, audio);
    // Zero-copy override does not touch fallback.
    assert_eq!(fallback, [[0.0_f32; 2]; 8]);

    // Recorded slot error skips `consume` and surfaces the exact error.
    let mut slot = WaveTaskSlot::new_idle();
    slot.load(
        &audio,
        WaveSlotSpec {
            owner_index: 9,
            chain: NativeRuntimeChain::empty(),
            frame_offset: 0,
            stage_start: 0,
            stage_end: 0,
            compensated: false,
            stage_arrivals: &[],
        },
    );
    slot.error = Some(DeviceContractError::InvalidDescriptor);
    let mut called = false;
    let (err_owner, _chain, slot_err) = slot.take_result_in_place(&mut |_| {
        called = true;
    });
    assert_eq!(err_owner, 9);
    assert_eq!(slot_err, Some(DeviceContractError::InvalidDescriptor));
    assert!(!called);
    exec.finish_wave();
}

#[test]
fn wave_stage_clock_matches_transport_stamp_history_and_incoming() {
    let mut window = WaveClockWindow {
        history_len: 2,
        incoming_len: 2,
        ..Default::default()
    };
    // delay=0 is newest history sample (frame 99), delay=1 is frame 98.
    window.history[0] = WaveStamp {
        present: true,
        transport_is_running: true,
        tempo_micro_bpm: Some(120_000_000),
        performance_frame: 99,
        arrangement_frame: 99,
        loop_pass: Some(0),
        performance_beat_raw: Some(1000),
        arrangement_beat_raw: Some(1000),
        meter: Some((4, 4)),
        cycle_beats_raw: None,
        authored_clock_epoch: None,
    };
    window.history[1] = WaveStamp {
        present: true,
        transport_is_running: true,
        tempo_micro_bpm: Some(120_000_000),
        performance_frame: 98,
        arrangement_frame: 98,
        loop_pass: Some(0),
        performance_beat_raw: Some(900),
        arrangement_beat_raw: Some(900),
        meter: Some((4, 4)),
        cycle_beats_raw: None,
        authored_clock_epoch: None,
    };
    window.incoming[0] = WaveStamp {
        present: true,
        transport_is_running: true,
        tempo_micro_bpm: Some(120_000_000),
        performance_frame: 100,
        arrangement_frame: 100,
        loop_pass: Some(0),
        performance_beat_raw: Some(1100),
        arrangement_beat_raw: Some(1100),
        meter: Some((4, 4)),
        cycle_beats_raw: None,
        authored_clock_epoch: None,
    };
    window.incoming[1] = WaveStamp {
        present: true,
        transport_is_running: true,
        tempo_micro_bpm: Some(120_000_000),
        performance_frame: 101,
        arrangement_frame: 101,
        loop_pass: Some(0),
        performance_beat_raw: Some(1200),
        arrangement_beat_raw: Some(1200),
        meter: Some((4, 4)),
        cycle_beats_raw: None,
        authored_clock_epoch: None,
    };
    let clock = WaveStageClock {
        window: &window,
        delay: 2,
    };
    assert_eq!(clock.arrangement_frame_at_offset(0), Some(98));
    assert_eq!(clock.arrangement_frame_at_offset(1), Some(99));
    assert_eq!(clock.arrangement_frame_at_offset(2), Some(100));
    assert_eq!(clock.arrangement_frame_at_offset(3), Some(101));
    assert_eq!(clock.contiguous_running_frames(0, 4), Some((98, 98)));
    assert_eq!(clock.constant_tempo_micro_bpm(0, 4), Some(120_000_000));
    assert_eq!(clock.arrangement_meter_at_offset(0), Some((4, 4)));
}

#[test]
fn wave_clock_window_serves_high_pdc_delays_above_256_frames() {
    use crate::compensation::{
        CompensationLimits, CompensationRuntime, LatencyEdge, LatencyNode, LatencyPlan,
    };

    let plan = LatencyPlan::build(
        &[
            LatencyNode {
                key: 0,
                latency_frames: Some(4096),
            },
            LatencyNode {
                key: 1,
                latency_frames: Some(0),
            },
        ],
        &[LatencyEdge {
            key: 0,
            from: 0,
            to: 1,
        }],
        CompensationLimits::default(),
    )
    .unwrap();
    let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
    runtime.begin_transaction().unwrap();
    for frame in 0..4096u64 {
        runtime
            .push_transport_stamp(TransportStamp {
                authored_clock_epoch: None,
                tempo_micro_bpm: Some(120_000_000),
                performance_frame: frame,
                transport_is_running: true,
                arrangement_frame: frame,
                loop_pass: 0,
                performance_beat_raw: frame,
                arrangement_beat_raw: Some(frame),
                meter: None,
                cycle_beats_raw: None,
            })
            .unwrap();
    }
    let incoming: Vec<Option<TransportStamp>> = (4096..4160u64)
        .map(|frame| {
            Some(TransportStamp {
                authored_clock_epoch: None,
                tempo_micro_bpm: Some(120_000_000),
                performance_frame: frame,
                transport_is_running: true,
                arrangement_frame: frame,
                loop_pass: 0,
                performance_beat_raw: frame,
                arrangement_beat_raw: Some(frame),
                meter: None,
                cycle_beats_raw: None,
            })
        })
        .collect();

    let mut window = WaveClockWindow::default();
    // Mix overlapping and disjoint high PDC arrival delays (>= 512 frames).
    let mut high = [4096, 512, 600, 2048, 512];
    window.fill_from_compensated_delays(
        &runtime,
        crate::compensation::IncomingStamps::Slice(&incoming),
        64,
        &mut high,
    );
    assert!(window.high_delay_len >= 3);

    for delay in [64u32, 512, 600, 2048, 4096] {
        let clock = WaveStageClock {
            window: &window,
            delay,
        };
        let origin = crate::compensation::OriginWindow::new(&runtime, &incoming, delay);
        for offset in 0..incoming.len() {
            assert_eq!(
                clock.arrangement_frame_at_offset(offset),
                origin.arrangement_frame_at_offset(offset),
                "delay={delay} offset={offset}"
            );
            assert_eq!(
                clock.performance_frame_at_offset(offset),
                origin.performance_frame_at_offset(offset),
                "delay={delay} offset={offset}"
            );
        }
        assert_eq!(
            clock.contiguous_running_frames(0, incoming.len()),
            origin.contiguous_running_frames(0, incoming.len()),
            "delay={delay}"
        );
    }
}

#[test]
fn wave_clock_window_uniform_fast_path_matches_materialized_stamps() {
    use crate::compensation::{
        CompensationLimits, CompensationRuntime, IncomingStamps, LatencyEdge, LatencyNode,
        LatencyPlan, UniformBeatFormula, UniformStampRun,
    };

    let plan = LatencyPlan::build(
        &[
            LatencyNode {
                key: 0,
                latency_frames: Some(128),
            },
            LatencyNode {
                key: 1,
                latency_frames: Some(0),
            },
        ],
        &[LatencyEdge {
            key: 0,
            from: 0,
            to: 1,
        }],
        CompensationLimits::default(),
    )
    .unwrap();
    let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
    runtime.begin_transaction().unwrap();

    let beats = UniformBeatFormula {
        factor_u64: 48_000,
        step_q: 2,
        step_r: 0,
        base_q: 0,
        base_r: 0,
    };
    let hist_run = UniformStampRun {
        len: 129,
        authored_clock_epoch: NonZeroU64::new(7),
        tempo_micro_bpm: 120_000_000,
        transport_is_running: true,
        meter: hex_project::Meter::new(4, 4).unwrap(),
        cycle_beats_raw: Some((0, 4_000)),
        loop_pass: 2,
        start_frame: 0,
        beats,
        start_perf_frame: 0,
        perf_base_q: beats.base_q,
        perf_base_r: beats.base_r,
    };
    runtime
        .push_incoming_stamps(IncomingStamps::Uniform(hist_run), Some(hist_run.summary()))
        .unwrap();

    let inc_beats = beats.shifted(129);
    let inc_run = UniformStampRun {
        len: 64,
        start_frame: 129,
        beats: inc_beats,
        start_perf_frame: 129,
        perf_base_q: inc_beats.base_q,
        perf_base_r: inc_beats.base_r,
        ..hist_run
    };
    let materialized: Vec<Option<TransportStamp>> =
        (0..inc_run.len).map(|i| inc_run.stamp(i)).collect();

    let mut fast = WaveClockWindow::default();
    fast.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc_run), 128, &mut []);
    assert!(fast.uniform_incoming.is_some());
    assert!(fast.uniform_history.is_some());

    let mut slow = WaveClockWindow::default();
    slow.fill_from_compensated_delays(&runtime, IncomingStamps::Slice(&materialized), 128, &mut []);
    assert!(slow.uniform_incoming.is_none());

    let before_history = WaveStageClock::for_test(&fast, 130);
    assert_eq!(before_history.transport_is_running(), None);
    for delay in [0u32, 32, 64, 128] {
        let cf = WaveStageClock {
            window: &fast,
            delay,
        };
        let cs = WaveStageClock {
            window: &slow,
            delay,
        };
        assert_eq!(cf.transport_is_running(), cs.transport_is_running());
        assert_eq!(
            cf.contiguous_running_frames(0, inc_run.len),
            cs.contiguous_running_frames(0, inc_run.len),
            "delay={delay}"
        );
        assert_eq!(
            cf.constant_tempo_micro_bpm(0, inc_run.len),
            cs.constant_tempo_micro_bpm(0, inc_run.len),
            "delay={delay}"
        );
        assert_eq!(
            cf.arrangement_beat_range(0, inc_run.len),
            cs.arrangement_beat_range(0, inc_run.len),
            "delay={delay}"
        );
        for offset in 0..inc_run.len {
            assert_eq!(
                cf.arrangement_frame_at_offset(offset),
                cs.arrangement_frame_at_offset(offset)
            );
            assert_eq!(
                cf.performance_frame_at_offset(offset),
                cs.performance_frame_at_offset(offset)
            );
            assert_eq!(
                cf.authored_arrangement_frame_at_offset(offset),
                cs.authored_arrangement_frame_at_offset(offset)
            );
            assert_eq!(
                cf.arrangement_beat_at_offset(offset),
                cs.arrangement_beat_at_offset(offset)
            );
            assert_eq!(cf.beat_at_offset(offset), cs.beat_at_offset(offset));
            assert_eq!(
                cf.tempo_micro_bpm_at_offset(offset),
                cs.tempo_micro_bpm_at_offset(offset)
            );
            assert_eq!(
                cf.arrangement_meter_at_offset(offset),
                cs.arrangement_meter_at_offset(offset)
            );
            assert_eq!(
                cf.arrangement_cycle_at_offset(offset),
                cs.arrangement_cycle_at_offset(offset)
            );
            assert_eq!(
                cf.loop_pass_at_offset(offset),
                cs.loop_pass_at_offset(offset)
            );
            assert_eq!(
                cf.authored_clock_epoch_at_offset(offset),
                cs.authored_clock_epoch_at_offset(offset)
            );
        }
    }
}

#[test]
fn stage_task_in_place_matches_push_and_preserves_slot_on_abort() {
    let mut exec = SerialWaveExecutor::new(2);
    let mut fallback = [[0.0_f32; 2]; 4];
    // Aborted fill must return Err(chain) without consuming a slot.
    let aborted = exec.stage_task_in_place(
        &mut fallback,
        crate::wave_executor::WaveSlotSpec {
            owner_index: 7,
            chain: NativeRuntimeChain::empty(),
            frame_offset: 0,
            stage_start: 0,
            stage_end: 0,
            compensated: false,
            stage_arrivals: &[],
        },
        &mut |_| false,
    );
    assert!(aborted.is_err());

    // Subsequent in-place stage takes slot 0 and writes directly into the slot buffer.
    let slot = exec
        .stage_task_in_place(
            &mut fallback,
            crate::wave_executor::WaveSlotSpec {
                owner_index: 7,
                chain: NativeRuntimeChain::empty(),
                frame_offset: 0,
                stage_start: 0,
                stage_end: 0,
                compensated: false,
                stage_arrivals: &[],
            },
            &mut |buf| {
                for (i, frame) in buf.iter_mut().enumerate() {
                    *frame = [i as f32 * 0.25, -(i as f32) * 0.5];
                }
                true
            },
        )
        .ok()
        .expect("slot 0 available after aborted fill");
    assert_eq!(slot, 0);
    // `SerialWaveExecutor::stage_task_in_place` bypassed `fallback`.
    assert_eq!(fallback, [[0.0; 2]; 4]);

    exec.execute_staged();
    let mut out = [[0.0_f32; 2]; 4];
    let (owner, _chain, err) = exec.reclaim_task(slot, &mut out);
    assert_eq!(owner, 7);
    assert!(err.is_none());
    assert_eq!(out, [[0.0, 0.0], [0.25, -0.5], [0.5, -1.0], [0.75, -1.5]]);
    exec.finish_wave();
}

#[test]
fn wave_uniform_clock_delta_and_stage_queries_match_full_window() {
    use crate::compensation::{
        CompensationLimits, CompensationRuntime, IncomingStamps, LatencyEdge, LatencyNode,
        LatencyPlan, UniformBeatFormula, UniformStampRun,
    };

    let plan = LatencyPlan::build(
        &[
            LatencyNode {
                key: 0,
                latency_frames: Some(128),
            },
            LatencyNode {
                key: 1,
                latency_frames: Some(0),
            },
        ],
        &[LatencyEdge {
            key: 0,
            from: 0,
            to: 1,
        }],
        CompensationLimits::default(),
    )
    .unwrap();
    let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
    runtime.set_direct_commit(true);
    runtime.begin_transaction().unwrap();

    let beats = UniformBeatFormula {
        factor_u64: 48_000,
        step_q: 2,
        step_r: 7,
        base_q: 10,
        base_r: 3,
    };
    let hist_run = UniformStampRun {
        len: 129,
        authored_clock_epoch: NonZeroU64::new(3),
        tempo_micro_bpm: 120_000_000,
        transport_is_running: true,
        meter: hex_project::Meter::new(4, 4).unwrap(),
        cycle_beats_raw: Some((0, 4_000)),
        loop_pass: 1,
        start_frame: 0,
        beats,
        start_perf_frame: 0,
        perf_base_q: beats.base_q,
        perf_base_r: beats.base_r,
    };
    runtime
        .push_incoming_stamps(IncomingStamps::Uniform(hist_run), Some(hist_run.summary()))
        .unwrap();
    runtime.commit_transaction().unwrap();

    let inc0_beats = beats.shifted(129);
    let inc0 = UniformStampRun {
        len: 64,
        start_frame: 129,
        beats: inc0_beats,
        start_perf_frame: 129,
        perf_base_q: inc0_beats.base_q,
        perf_base_r: inc0_beats.base_r,
        ..hist_run
    };
    let mut w0 = WaveClockWindow::default();
    w0.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc0), 128, &mut []);
    let u0 = w0.uniform_clock().expect("pure uniform clock");

    // At a cold boundary the consumed prefix is the only available history.
    let cold = WaveUniformClock {
        uniform_history: None,
        ..u0
    };
    for start in [0, 7, 16] {
        let window = cold.startup_window(start);
        for delay in [0, 7, 16] {
            let stage = WaveUniformStageClock {
                uniform: &window,
                delay,
            };
            for offset in 0..inc0.len - start {
                let expected = (start + offset).checked_sub(delay as usize);
                assert_eq!(
                    stage.arrangement_frame_at_offset(offset),
                    expected.map(|i| inc0.start_frame + i as u64)
                );
                assert_eq!(
                    stage.beat_at_offset(offset),
                    expected.map(|i| inc0.perf_beats().beat_raw_at(i))
                );
            }
        }
    }

    // Advance one block of 64 frames in compensation history + incoming.
    runtime.begin_transaction().unwrap();
    runtime
        .push_incoming_stamps(IncomingStamps::Uniform(inc0), Some(inc0.summary()))
        .unwrap();
    runtime.commit_transaction().unwrap();
    let inc1_beats = beats.shifted(193);
    let inc1 = UniformStampRun {
        len: 64,
        start_frame: 193,
        beats: inc1_beats,
        start_perf_frame: 193,
        perf_base_q: inc1_beats.base_q,
        perf_base_r: inc1_beats.base_r,
        ..hist_run
    };
    let mut w1 = WaveClockWindow::default();
    w1.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc1), 128, &mut []);
    let u1 = w1.uniform_clock().expect("advanced uniform clock");

    assert_eq!(u1.frame_delta_from(&u0), Some(64));
    let advanced = u0.advanced(64).expect("advance by 64");
    assert_eq!(advanced, u1);

    // Non-matching tempo or length must reject delta reuse.
    let mut diff_tempo = u1;
    diff_tempo.uniform_incoming.tempo_micro_bpm = 128_000_000;
    assert_eq!(diff_tempo.frame_delta_from(&u0), None);
    let mut diff_len = u1;
    diff_len.incoming_len = 32;
    assert_eq!(diff_len.frame_delta_from(&u0), None);

    // Every NativeInstrumentClock query on WaveUniformStageClock must match WaveStageClock.
    for delay in [0u32, 32, 64, 128] {
        let cu = WaveUniformStageClock {
            uniform: &advanced,
            delay,
        };
        let cw = WaveStageClock { window: &w1, delay };
        assert_eq!(cu.transport_is_running(), cw.transport_is_running());
        assert_eq!(
            cu.contiguous_running_frames(0, inc1.len),
            cw.contiguous_running_frames(0, inc1.len)
        );
        assert_eq!(
            cu.constant_tempo_micro_bpm(0, inc1.len),
            cw.constant_tempo_micro_bpm(0, inc1.len)
        );
        assert_eq!(
            cu.arrangement_beat_range(0, inc1.len),
            cw.arrangement_beat_range(0, inc1.len)
        );
        for offset in 0..inc1.len {
            assert_eq!(
                cu.arrangement_frame_at_offset(offset),
                cw.arrangement_frame_at_offset(offset)
            );
            assert_eq!(
                cu.performance_frame_at_offset(offset),
                cw.performance_frame_at_offset(offset)
            );
            assert_eq!(
                cu.authored_arrangement_frame_at_offset(offset),
                cw.authored_arrangement_frame_at_offset(offset)
            );
            assert_eq!(
                cu.arrangement_beat_at_offset(offset),
                cw.arrangement_beat_at_offset(offset)
            );
            assert_eq!(cu.beat_at_offset(offset), cw.beat_at_offset(offset));
            assert_eq!(
                cu.tempo_micro_bpm_at_offset(offset),
                cw.tempo_micro_bpm_at_offset(offset)
            );
            assert_eq!(
                cu.arrangement_meter_at_offset(offset),
                cw.arrangement_meter_at_offset(offset)
            );
            assert_eq!(
                cu.arrangement_cycle_at_offset(offset),
                cw.arrangement_cycle_at_offset(offset)
            );
            assert_eq!(
                cu.loop_pass_at_offset(offset),
                cw.loop_pass_at_offset(offset)
            );
            assert_eq!(
                cu.authored_clock_epoch_at_offset(offset),
                cw.authored_clock_epoch_at_offset(offset)
            );
        }
    }
}
