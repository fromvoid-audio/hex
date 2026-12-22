//! Unit tests for the CLAP realtime bridge.

use super::worker::{
    WORKER_ACTIVE_POLL, WORKER_ACTIVE_WINDOW, WORKER_IDLE_BACKOFF_SCHEDULE, WorkerIdleBackoff,
};
use hex_lattice_contract::{MAX_DEVICE_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE};
use hex_plugin_host::clap::{
    CLAP_MAX_BLOCK_FRAMES, CLAP_MAX_LATENCY_FRAMES, CLAP_MAX_TAIL_FRAMES, ClapInputEvent,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use hex_plugin_host::clap::ClapOutputEvent;
use std::sync::atomic::AtomicU64;

fn test_config() -> ClapBridgeConfig {
    ClapBridgeConfig {
        sample_rate: 48_000,
        max_block_frames: 64,
        processing_latency_frames: 16,
        tail_frames: 128,
        slot_capacity: 4,
    }
}

fn wait_for_worker_blocks(control: &ClapBridgeControl, expected: u64) {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while control.diagnostics().worker_processed < expected {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for worker_processed >= {expected} (actual {})",
            control.diagnostics().worker_processed
        );
        thread::sleep(Duration::from_micros(100));
    }
}

#[test]
fn config_validation_and_truthful_buffering_latency() {
    let cfg = test_config();
    let report = cfg.validate().expect("valid config");
    assert_eq!(report.processing_latency_frames, 16);
    assert_eq!(report.one_quantum_bridge_frames, 64);
    assert_eq!(report.buffered_latency_frames, 80);
    assert_eq!(report.tail_frames, 128);
    assert!(
        report.buffered_latency_frames > report.processing_latency_frames,
        "bridge must never claim zero-latency IPC"
    );
    let meta = report.to_latency_metadata();
    assert_eq!(meta.plugin_processing_samples, 16);
    assert_eq!(meta.bridge_buffering_samples, Some(64));
    assert_eq!(meta.max_tail_frames, 128);

    // Negative bounds checks.
    assert_eq!(
        ClapBridgeConfig {
            sample_rate: 4_000,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidSampleRate(4_000))
    );
    assert_eq!(
        ClapBridgeConfig {
            sample_rate: 384_000,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidSampleRate(384_000))
    );
    assert_eq!(
        ClapBridgeConfig {
            max_block_frames: 0,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidBlockFrames(0))
    );
    assert_eq!(
        ClapBridgeConfig {
            max_block_frames: CLAP_MAX_BLOCK_FRAMES + 1,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidBlockFrames(
            CLAP_MAX_BLOCK_FRAMES + 1
        ))
    );
    assert_eq!(
        ClapBridgeConfig {
            processing_latency_frames: CLAP_MAX_LATENCY_FRAMES + 1,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::LatencyExceedsLimit {
            requested: CLAP_MAX_LATENCY_FRAMES + 1,
            max: CLAP_MAX_LATENCY_FRAMES,
        })
    );
    assert_eq!(
        ClapBridgeConfig {
            tail_frames: CLAP_MAX_TAIL_FRAMES + 1,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::TailExceedsLimit {
            requested: CLAP_MAX_TAIL_FRAMES + 1,
            max: CLAP_MAX_TAIL_FRAMES,
        })
    );
    assert_eq!(
        ClapBridgeConfig {
            slot_capacity: 1,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidSlotCapacity(1))
    );
    assert_eq!(
        ClapBridgeConfig {
            slot_capacity: CLAP_BRIDGE_MAX_SLOT_CAPACITY + 1,
            ..cfg
        }
        .validate(),
        Err(ClapBridgeError::InvalidSlotCapacity(
            CLAP_BRIDGE_MAX_SLOT_CAPACITY + 1
        ))
    );
}

#[test]
fn steady_state_stereo_audio_and_events_round_trip_with_one_quantum_latency() {
    let cfg = test_config();
    let (control, mut callback) = ClapBridgePair::spawn(cfg, |req, resp| {
        let frames = req.frame_count;
        for i in 0..frames {
            resp.left[i] = req.left[i] * 0.5;
            resp.right[i] = req.right[i] * -0.25;
        }
        for &event in req.events.as_slice() {
            match event {
                ClapInputEvent::ParamValue {
                    sample_offset,
                    param_id,
                    value,
                } => {
                    let _ = resp.events.push(ClapOutputEvent::ParamAck {
                        sample_offset,
                        param_id,
                        value,
                    });
                }
                ClapInputEvent::NoteOn {
                    sample_offset,
                    port_index,
                    channel,
                    key,
                    note_id,
                    ..
                } => {
                    let _ = resp.events.push(ClapOutputEvent::NoteOut {
                        sample_offset,
                        port_index,
                        channel,
                        key,
                        note_id,
                        is_note_on: true,
                    });
                }
                _ => {}
            }
        }
        ClapWorkerResult::Ok
    })
    .expect("spawn bridge");

    let in_l1 = [0.8f32; 64];
    let in_r1 = [0.4f32; 64];
    let events1 = [
        ClapInputEvent::NoteOn {
            sample_offset: 4,
            port_index: 0,
            channel: 1,
            key: 60,
            note_id: 7,
            velocity: 0.75,
        },
        ClapInputEvent::ParamValue {
            sample_offset: 12,
            param_id: 42,
            value: 0.5,
        },
    ];
    let mut out_l = [1.0f32; 64];
    let mut out_r = [1.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Block 1: truthful 1-quantum prime latency (exact silence, zero underruns).
    let o1 = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_l1,
            in_right: &in_r1,
            in_events: &events1,
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(o1.status, ClapResponseStatus::Ok);
    assert!(!o1.faulted);
    assert_eq!(o1.sample_position, 64);
    assert_eq!(out_l, [0.0; 64]);
    assert_eq!(out_r, [0.0; 64]);
    assert!(out_events.is_empty());
    assert_eq!(control.diagnostics().underruns, 0);

    wait_for_worker_blocks(&control, 1);

    // Block 2 receives Block 1's exact processed stereo PCM & output events.
    let in_l2 = [0.2f32; 64];
    let in_r2 = [-0.8f32; 64];
    let o2 = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_l2,
            in_right: &in_r2,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(o2.status, ClapResponseStatus::Ok);
    assert_eq!(o2.sample_position, 128);
    assert_eq!(o2.output_event_count, 2);
    assert_eq!(out_l, [0.4f32; 64]);
    assert_eq!(out_r, [-0.1f32; 64]);
    assert_eq!(
        out_events.as_slice(),
        &[
            ClapOutputEvent::NoteOut {
                sample_offset: 4,
                port_index: 0,
                channel: 1,
                key: 60,
                note_id: 7,
                is_note_on: true,
            },
            ClapOutputEvent::ParamAck {
                sample_offset: 12,
                param_id: 42,
                value: 0.5,
            },
        ]
    );

    wait_for_worker_blocks(&control, 2);

    // Block 3 receives Block 2's exact output.
    let o3 = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.0; 64],
            in_right: &[0.0; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(o3.status, ClapResponseStatus::Ok);
    assert_eq!(out_l, [0.1f32; 64]);
    assert_eq!(out_r, [0.2f32; 64]);
    assert!(out_events.is_empty());

    let retired = callback.retire_for_control();
    let report = control.into_retirement(retired).join_and_reclaim();
    assert!(report.worker_joined);
    assert_eq!(report.reclaimed_slots, cfg.slot_capacity);
}

#[test]
fn transport_discontinuities_fence_stale_outputs_and_stop_wins_under_full_queue() {
    let cfg = ClapBridgeConfig {
        slot_capacity: 2,
        ..test_config()
    };
    let (mut control, mut callback, mut worker) =
        ClapBridgePair::new(cfg).expect("create bridge").split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Fill the entire 2-slot queue so `to_worker` is 100% full and `free_slots` is empty.
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.9; 64],
            in_right: &[0.9; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.9; 64],
            in_right: &[0.9; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(control.diagnostics().blocks_submitted, 2);

    // Now Stop arrives while queue is completely full!
    let stop_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.9; 64],
            in_right: &[0.9; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Stop,
    );
    assert_eq!(stop_out.generation, 2);
    assert_eq!(stop_out.sample_position, 0);
    assert!(
        callback.has_pending_discontinuity(),
        "Stop must remain latched when queue is full"
    );
    assert_eq!(out_l, [0.0; 64]);

    // Worker drains the 2 stale gen-1 requests and returns loud 0.9 audio.
    let mut saw_events = Vec::new();
    while worker.step_once(|req, resp| {
        saw_events.push((req.generation, req.transport_event));
        resp.left[..req.frame_count].fill(0.9);
        resp.right[..req.frame_count].fill(0.9);
        ClapWorkerResult::Ok
    }) {}
    assert_eq!(
        saw_events,
        vec![(1, TransportEvent::Continue), (1, TransportEvent::Continue)]
    );

    // Next callback (still stopped) fences both stale gen-1 responses, routes stale slots
    // without mixing 0.9 into output, and delivers the latched Stop marker to worker!
    let after_stop = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(after_stop.stale_discarded_in_block, 2);
    assert_eq!(control.diagnostics().stale_dropped, 2);
    assert!(
        !callback.has_pending_discontinuity(),
        "latched Stop delivered once slots freed"
    );
    assert_eq!(
        out_l, [0.0; 64],
        "stale gen-1 audio must never mix into output"
    );
    assert!(control.retired_stale_slot_count() >= 1);
    assert_eq!(control.recycle_retired_slots(), 1);

    // Verify worker receives the latched Stop marker on gen 2!
    let mut delivered_event = None;
    assert!(worker.step_once(|req, _resp| {
        delivered_event = Some((req.generation, req.transport_event));
        ClapWorkerResult::Ok
    }));
    assert_eq!(delivered_event, Some((2, TransportEvent::Stop)));

    // Exercise Seek, LoopWrap, Pause, and SampleRateChanged fencing & state updates.
    let seek_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Seek {
            target_sample: 4_096,
        },
    );
    assert_eq!(seek_out.generation, 3);
    assert_eq!(seek_out.sample_position, 4_160);
    // Pump the gen-2 stale Stop slot retired during Seek so LoopWrap has a free slot to submit.
    let _ = control.recycle_retired_slots();

    let loop_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::LoopWrap { target_sample: 512 },
    );
    assert_eq!(loop_out.generation, 4);
    assert_eq!(loop_out.sample_position, 576);

    let pause_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Pause,
    );
    assert_eq!(pause_out.generation, 5);
    assert_eq!(pause_out.sample_position, 576);

    let rate_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::SampleRateChanged { new_rate: 96_000 },
    );
    assert_eq!(rate_out.generation, 6);
    assert_eq!(callback.sample_rate(), 96_000);

    let retired = callback.retire_for_control();
    let report = control.into_retirement(retired).join_and_reclaim();
    let worker_reclaimed = worker.drain_all_slots_on_control();
    assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);
}

#[test]
fn underrun_timeout_crash_and_non_finite_pcm_fail_closed_with_declick() {
    let cfg = test_config();
    let (control, mut callback, mut worker) =
        ClapBridgePair::new(cfg).expect("create bridge").split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Prime + play steady 0.8 output so last_out = [0.8, 0.8].
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.8; 64],
            in_right: &[0.8; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].copy_from_slice(req.left_slice());
        resp.right[..req.frame_count].copy_from_slice(req.right_slice());
        ClapWorkerResult::Ok
    }));
    let ok = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.8; 64],
            in_right: &[0.8; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(ok.status, ClapResponseStatus::Ok);
    assert_eq!(out_l[63], 0.8);

    // 1. Underrun: worker does NOT step before next callback -> de-clicked silence!
    let underrun = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.8; 64],
            in_right: &[0.8; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(underrun.status, ClapResponseStatus::Underrun);
    assert!(!underrun.faulted);
    assert_eq!(control.diagnostics().underruns, 1);
    // Smooth linear fade from 0.8 to 0.0 across first 32 frames, exact 0.0 afterwards.
    assert!(out_l[0] < 0.8 && out_l[0] > 0.7);
    assert!(out_l[15] < out_l[0] && out_l[15] > 0.3);
    assert_eq!(out_l[31], 0.0);
    assert_eq!(&out_l[32..], &[0.0; 32]);

    // Worker catches up (late seq 2 + current seq 3): callback drops late seq 2 and
    // smoothly fades back in with seq 3!
    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].fill(0.4);
        resp.right[..req.frame_count].fill(0.4);
        ClapWorkerResult::Ok
    }));
    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].fill(0.6);
        resp.right[..req.frame_count].fill(0.6);
        ClapWorkerResult::Ok
    }));
    let recovered = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.6; 64],
            in_right: &[0.6; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(recovered.status, ClapResponseStatus::Ok);
    assert_eq!(recovered.stale_discarded_in_block, 1);
    assert!(out_l[0] > 0.0 && out_l[0] < 0.1, "smooth fade-in from 0.0");
    assert_eq!(out_l[31], 0.6);
    assert_eq!(out_l[63], 0.6);

    // 2. Non-finite PCM fault -> fail-closed de-clicked silence + fault counter!
    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].fill(f32::NAN);
        resp.right[..req.frame_count].fill(f32::INFINITY);
        ClapWorkerResult::Ok
    }));
    let nan_fault = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.6; 64],
            in_right: &[0.6; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert!(nan_fault.faulted);
    assert_eq!(nan_fault.status, ClapResponseStatus::Crashed);
    assert_eq!(control.diagnostics().faults, 1);
    assert!(out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()));
    assert!(out_l[0] > 0.5 && out_l[0] < 0.6);
    assert_eq!(&out_l[31..], &[0.0; 33]);

    let retired = callback.retire_for_control();
    let report = control.into_retirement(retired).join_and_reclaim();
    let worker_reclaimed = worker.drain_all_slots_on_control();
    assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);

    // 3. Explicit Timeout & Crashed worker results fail closed cleanly.
    for injected in [ClapWorkerResult::Timeout, ClapWorkerResult::Crashed] {
        let (ctrl, mut cb, mut wk) = ClapBridgePair::new(cfg).expect("create bridge").split();
        let _ = cb.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert!(wk.step_once(|_req, _resp| injected));
        let res = cb.process_block(
            ClapBlockBuffers {
                in_left: &[0.5; 64],
                in_right: &[0.5; 64],
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert!(res.faulted);
        assert_eq!(
            res.status,
            match injected {
                ClapWorkerResult::Timeout => ClapResponseStatus::Timeout,
                ClapWorkerResult::Crashed => ClapResponseStatus::Crashed,
                _ => ClapResponseStatus::Ok,
            }
        );
        assert_eq!(ctrl.diagnostics().faults, 1);
        assert_eq!(out_l, [0.0; 64]);
        let retired = cb.retire_for_control();
        let r = ctrl.into_retirement(retired).join_and_reclaim();
        let wr = wk.drain_all_slots_on_control();
        assert_eq!(r.reclaimed_slots + wr, cfg.slot_capacity);
    }
}

#[test]
fn finite_tail_drain_enforces_budget_and_negative_retrigger_control() {
    let cfg = ClapBridgeConfig {
        max_block_frames: 64,
        tail_frames: 128,
        ..test_config()
    };
    let (control, mut callback, mut worker) =
        ClapBridgePair::new(cfg).expect("create bridge").split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Drain block 1 (submits 64 drain frames -> 64 remaining).
    let d1 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d1.drain_remaining_frames, 64);
    assert!(!d1.faulted);

    let mut saw_drain = Vec::new();
    assert!(worker.step_once(|req, resp| {
        saw_drain.push((req.drain, req.left_slice().iter().all(|&s| s == 0.0)));
        resp.left[..req.frame_count].fill(0.25);
        resp.right[..req.frame_count].fill(-0.25);
        ClapWorkerResult::TailDrain
    }));
    assert_eq!(saw_drain, vec![(true, true)]);

    // Drain block 2 (receives block 1's 0.25 tail, submits 64 more -> 0 remaining).
    let d2 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d2.status, ClapResponseStatus::TailDrain);
    assert_eq!(d2.drain_remaining_frames, 0);
    assert_eq!(out_l, [0.25; 64]);
    assert_eq!(out_r, [-0.25; 64]);

    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].fill(0.125);
        resp.right[..req.frame_count].fill(-0.125);
        ClapWorkerResult::TailDrain
    }));

    // Drain block 3 receives block 2's 0.125 tail; tail ceiling blocks submitting block 3.
    let d3 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d3.status, ClapResponseStatus::TailDrain);
    assert_eq!(d3.drain_remaining_frames, 0);
    assert_eq!(out_l, [0.125; 64]);
    assert!(!worker.step_once(|_, _| ClapWorkerResult::TailDrain));

    // Drain block 4: ceiling exhausted, ramps down with de-click without underrun or fault.
    let d4 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d4.status, ClapResponseStatus::TailDrain);
    assert!(!d4.faulted);
    assert_eq!(control.diagnostics().underruns, 0);
    assert!(out_l[0] > 0.0 && out_l[0] < 0.125);
    assert_eq!(&out_l[CLAP_BRIDGE_DECLICK_FRAMES..], &[0.0; 32]);

    // Drain block 5: post-declick steady silence without underrun or fault.
    let d5 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d5.status, ClapResponseStatus::TailDrain);
    assert!(!d5.faulted);
    assert_eq!(out_l, [0.0; 64]);

    // Negative re-trigger control: calling Continue mid-drain without a discontinuity
    // must be rejected (DrainOrderViolation -> fail-closed fault).
    let retrigger = callback.process_block(
        ClapBlockBuffers {
            in_left: &[0.5; 64],
            in_right: &[0.5; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert!(retrigger.faulted);
    assert_eq!(control.diagnostics().faults, 1);

    let retired = callback.retire_for_control();
    let report = control.into_retirement(retired).join_and_reclaim();
    let worker_reclaimed = worker.drain_all_slots_on_control();
    assert_eq!(report.reclaimed_slots + worker_reclaimed, cfg.slot_capacity);
}

#[test]
fn live_replacement_commit_rollback_and_off_callback_slot_drop_ownership() {
    let cfg = test_config();
    let gen1_drops = Arc::new(AtomicUsize::new(0));
    let gen2_drops = Arc::new(AtomicUsize::new(0));
    let gen3_drops = Arc::new(AtomicUsize::new(0));
    let worker_runs = Arc::new(AtomicU64::new(0));
    let runs1 = Arc::clone(&worker_runs);

    let (mut control, mut callback) = ClapBridgePair::spawn_with_drop_counter(
        cfg,
        Some(Arc::clone(&gen1_drops)),
        move |req, resp| {
            runs1.fetch_add(1, Ordering::Relaxed);
            resp.left[..req.frame_count].fill(0.4);
            resp.right[..req.frame_count].fill(0.4);
            ClapWorkerResult::Ok
        },
    )
    .expect("spawn gen1");

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Run gen 1 steady state.
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &[1.0; 64],
            in_right: &[1.0; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    wait_for_worker_blocks(&control, 1);
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &[1.0; 64],
            in_right: &[1.0; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(out_l, [0.4; 64]);

    // 1. Failed preparation leaves active gen 1 completely untouched.
    let failed = control.prepare_replacement::<fn(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult, _, &str>(
        cfg,
        |_| Err("simulated plugin init failure"),
    );
    assert_eq!(
        failed,
        Err(ClapReplacementError::Prepare(
            "simulated plugin init failure"
        ))
    );
    assert_eq!(callback.active_generation(), 1);

    // 2. Prepared replacement rolled back cleanly on control (zero leaked slots/threads).
    let _ = control
        .prepare_replacement_with_drop_counter(
            cfg,
            Some(Arc::clone(&gen2_drops)),
            |_latency| -> Result<_, &'static str> {
                Ok(|req: &ClapBridgeRequest, resp: &mut ClapBridgeResponse| {
                    resp.left[..req.frame_count].fill(0.9);
                    resp.right[..req.frame_count].fill(0.9);
                    ClapWorkerResult::Ok
                })
            },
        )
        .expect("prepare rollback candidate");
    assert_eq!(gen2_drops.load(Ordering::Acquire), 0);
    let rollback_report = control.rollback_replacement().expect("rollback");
    assert!(rollback_report.worker_joined);
    assert_eq!(rollback_report.reclaimed_slots, cfg.slot_capacity);
    assert_eq!(gen2_drops.load(Ordering::Acquire), cfg.slot_capacity);
    assert_eq!(callback.active_generation(), 1);

    // 3. Prepare and commit replacement gen 3!
    let _ = control
        .prepare_replacement_with_drop_counter(
            cfg,
            Some(Arc::clone(&gen3_drops)),
            |_latency| -> Result<_, &'static str> {
                Ok(|req: &ClapBridgeRequest, resp: &mut ClapBridgeResponse| {
                    resp.left[..req.frame_count].fill(-0.6);
                    resp.right[..req.frame_count].fill(-0.6);
                    ClapWorkerResult::Ok
                })
            },
        )
        .expect("prepare commit candidate");
    let committed_gen = control.commit_replacement().expect("commit replacement");
    assert!(committed_gen > 1);

    // Callback swaps on next block with zero drops on callback and de-click fade-out.
    let swap_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[1.0; 64],
            in_right: &[1.0; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(swap_out.generation, committed_gen);
    assert_eq!(
        gen1_drops.load(Ordering::Acquire),
        0,
        "gen 1 slots must NOT drop on the audio callback thread"
    );
    assert!(
        out_l[0] < 0.4 && out_l[0] > 0.3,
        "de-click fade-out from 0.4"
    );
    assert_eq!(out_l[31], 0.0);

    // Control reclaims retired gen 1 off-callback.
    let gen1_retirement = control.take_retired().expect("retired gen 1 ready");
    let gen1_report = gen1_retirement.join_and_reclaim();
    assert!(gen1_report.worker_joined);
    assert_eq!(gen1_report.reclaimed_slots, cfg.slot_capacity);
    assert_eq!(
        gen1_drops.load(Ordering::Acquire),
        cfg.slot_capacity,
        "100% of gen 1 slots dropped on control"
    );

    // New gen 3 produces audio smoothly with de-click fade-in.
    wait_for_worker_blocks(&control, 1);
    let gen3_out = callback.process_block(
        ClapBlockBuffers {
            in_left: &[1.0; 64],
            in_right: &[1.0; 64],
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(gen3_out.status, ClapResponseStatus::Ok);
    assert!(
        out_l[0] < 0.0 && out_l[0] > -0.1,
        "de-click fade-in to -0.6"
    );
    assert_eq!(out_l[31], -0.6);
    assert_eq!(out_l[63], -0.6);

    // Final teardown: 0 drops on retire_for_control, 100% drops on control join_and_reclaim.
    let retired_cb = callback.retire_for_control();
    assert_eq!(gen3_drops.load(Ordering::Acquire), 0);
    let final_report = control.into_retirement(retired_cb).join_and_reclaim();
    assert!(final_report.worker_joined);
    assert_eq!(final_report.reclaimed_slots, cfg.slot_capacity);
    assert_eq!(gen3_drops.load(Ordering::Acquire), cfg.slot_capacity);
}

#[test]
fn worker_drop_joins_live_thread_and_error_messages_are_lowercase() {
    let cfg = test_config();
    let (_, _callback, worker_endpoint) = ClapBridgePair::new(cfg).expect("create pair").split();
    let exited = Arc::new(AtomicBool::new(false));
    struct ExitFlag(Arc<AtomicBool>);
    impl Drop for ExitFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let guard = ExitFlag(Arc::clone(&exited));
    let worker = ClapBridgeWorker::spawn(worker_endpoint, move |_req, _resp| {
        let _keep = &guard;
        ClapWorkerResult::Ok
    })
    .expect("spawn worker");
    assert!(!exited.load(Ordering::Acquire));
    drop(worker);
    assert!(
        exited.load(Ordering::Acquire),
        "Drop on ClapBridgeWorker must shut down and join the worker thread"
    );

    let errors = [
        ClapBridgeError::InvalidSampleRate(1),
        ClapBridgeError::InvalidBlockFrames(0),
        ClapBridgeError::LatencyExceedsLimit {
            requested: 99_999,
            max: CLAP_MAX_LATENCY_FRAMES,
        },
        ClapBridgeError::TailExceedsLimit {
            requested: 999_999,
            max: CLAP_MAX_TAIL_FRAMES,
        },
        ClapBridgeError::InvalidSlotCapacity(1),
        ClapBridgeError::EventCapacityExceeded,
        ClapBridgeError::WorkerSpawnFailed,
        ClapBridgeError::ReplacementAlreadyPrepared,
        ClapBridgeError::NoReplacementPrepared,
        ClapBridgeError::RetirementCapacityReached,
        ClapBridgeError::GenerationExhausted,
    ];
    for err in errors {
        let text = err.to_string();
        assert!(
            !text.chars().any(char::is_uppercase),
            "bridge error text must be lowercase: {text:?}"
        );
    }
}

#[test]
fn callback_signaling_advances_epoch_without_unparking_worker() {
    let cfg = test_config();
    let (_control, mut callback, worker_endpoint) =
        ClapBridgePair::new(cfg).expect("create pair").split();
    let shared = Arc::clone(&worker_endpoint.shared);
    assert_eq!(shared.signal_epoch.load(Ordering::Acquire), 0);

    // Register a parked dummy thread to prove callback submission and
    // discontinuity signaling never call Thread::unpark().
    let woke_early = Arc::new(AtomicBool::new(false));
    let woke_clone = Arc::clone(&woke_early);
    let shared_clone = Arc::clone(&shared);
    let probe = thread::spawn(move || {
        let _ = shared_clone.worker_thread.set(thread::current());
        thread::park_timeout(Duration::from_millis(80));
        if !shared_clone.shutdown_requested.load(Ordering::Acquire) {
            woke_clone.store(true, Ordering::Release);
        }
    });
    while shared.worker_thread.get().is_none() {
        std::hint::spin_loop();
    }

    let in_l = [0.25_f32; 64];
    let in_r = [0.25_f32; 64];
    let mut out_l = [0.0_f32; 64];
    let mut out_r = [0.0_f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_l,
            in_right: &in_r,
            out_left: &mut out_l,
            out_right: &mut out_r,
            in_events: &[],
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(shared.signal_epoch.load(Ordering::Acquire), 1);

    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_l,
            in_right: &in_r,
            out_left: &mut out_l,
            out_right: &mut out_r,
            in_events: &[],
            out_events: &mut out_events,
        },
        TransportEvent::Stop,
    );
    assert!(shared.signal_epoch.load(Ordering::Acquire) >= 2);

    shared.shutdown_requested.store(true, Ordering::SeqCst);
    shared.unpark_for_shutdown_on_control();
    probe.join().expect("join probe");
    assert!(
        !woke_early.load(Ordering::Acquire),
        "audio callback must never unpark worker thread"
    );
}

#[test]
fn worker_idle_backoff_escalates_and_resets_on_activity() {
    let start = Instant::now();
    let mut backoff = WorkerIdleBackoff::new_at(
        WORKER_ACTIVE_WINDOW,
        WORKER_ACTIVE_POLL,
        WORKER_IDLE_BACKOFF_SCHEDULE,
        start,
    );
    assert_eq!(backoff.next_wait_at(start), WORKER_ACTIVE_POLL);
    assert_eq!(
        backoff.next_wait_at(start + Duration::from_millis(249)),
        WORKER_ACTIVE_POLL
    );
    let idle = start + WORKER_ACTIVE_WINDOW;
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(1));
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(2));
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(4));
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(8));
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(16));
    assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(16));

    backoff.record_activity_at(idle);
    assert_eq!(backoff.next_wait_at(idle), WORKER_ACTIVE_POLL);
}

#[test]
fn config_sample_rate_matches_lattice_contract_bounds() {
    assert_eq!(CLAP_BRIDGE_MIN_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE);
    assert_eq!(CLAP_BRIDGE_MAX_SAMPLE_RATE, MAX_DEVICE_SAMPLE_RATE);
    for rate in [
        MIN_DEVICE_SAMPLE_RATE.saturating_sub(1),
        MAX_DEVICE_SAMPLE_RATE.saturating_add(1),
    ] {
        let mut cfg = test_config();
        cfg.sample_rate = rate;
        assert_eq!(
            cfg.validate(),
            Err(ClapBridgeError::InvalidSampleRate(rate))
        );
    }
    for rate in [MIN_DEVICE_SAMPLE_RATE, MAX_DEVICE_SAMPLE_RATE] {
        let mut cfg = test_config();
        cfg.sample_rate = rate;
        assert!(cfg.validate().is_ok());
    }
}

#[test]
fn variable_block_size_shrink_and_regrow_preserve_continuity_and_cold_growth_declicks() {
    let mut cfg = test_config();
    cfg.max_block_frames = 128;
    let (control, mut callback) = ClapBridgePair::spawn(cfg, |req, resp| {
        let n = req.frame_count;
        resp.left[..n].copy_from_slice(&req.left[..n]);
        resp.right[..n].copy_from_slice(&req.right[..n]);
        for &event in req.events.as_slice() {
            if let ClapInputEvent::ParamValue {
                sample_offset,
                param_id,
                value,
            } = event
            {
                let _ = resp.events.push(ClapOutputEvent::ParamAck {
                    sample_offset,
                    param_id,
                    value,
                });
            }
        }
        ClapWorkerResult::Ok
    })
    .expect("spawn");

    // Block 1 (128 frames): prime latency, submits 128 tagged samples + 2 events (offset 10 & 80).
    let in1: Vec<f32> = (0..128).map(|i| (i + 1) as f32 * 0.005).collect();
    let mut out_l = vec![0.0f32; 128];
    let mut out_r = vec![0.0f32; 128];
    let mut out_events = ClapBridgeOutputEvents::new();
    let ev1 = [
        ClapInputEvent::ParamValue {
            sample_offset: 10,
            param_id: 1,
            value: 0.25,
        },
        ClapInputEvent::ParamValue {
            sample_offset: 80,
            param_id: 2,
            value: 0.75,
        },
    ];
    let r1 = callback.process_block(
        ClapBlockBuffers {
            in_left: &in1,
            in_right: &in1,
            in_events: &ev1,
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(r1.status, ClapResponseStatus::Ok);
    wait_for_worker_blocks(&control, 1);

    // Block 2 shrinks to 64 frames: must NOT crash; outputs first 64 samples of Block 1 & event @ 10.
    let in2: Vec<f32> = (128..192).map(|i| (i + 1) as f32 * 0.005).collect();
    let mut out_l64 = vec![0.0f32; 64];
    let mut out_r64 = vec![0.0f32; 64];
    let r2 = callback.process_block(
        ClapBlockBuffers {
            in_left: &in2,
            in_right: &in2,
            in_events: &[],
            out_left: &mut out_l64,
            out_right: &mut out_r64,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(r2.status, ClapResponseStatus::Ok);
    assert!(!callback.is_faulted());
    assert_eq!(out_l64, in1[..64]);
    assert_eq!(
        out_events.as_slice(),
        &[ClapOutputEvent::ParamAck {
            sample_offset: 10,
            param_id: 1,
            value: 0.25,
        }]
    );
    wait_for_worker_blocks(&control, 2);

    // Block 3 grows back to 128 frames: combines remaining 64 frames of Block 1 + 64 frames of Block 2!
    let in3: Vec<f32> = (192..320).map(|i| (i + 1) as f32 * 0.005).collect();
    let r3 = callback.process_block(
        ClapBlockBuffers {
            in_left: &in3,
            in_right: &in3,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(r3.status, ClapResponseStatus::Ok);
    assert!(!callback.is_faulted());
    assert_eq!(&out_l[..64], &in1[64..128]);
    assert_eq!(&out_l[64..128], &in2[..64]);
    assert_eq!(
        out_events.as_slice(),
        &[ClapOutputEvent::ParamAck {
            sample_offset: 16, // 80 - 64
            param_id: 2,
            value: 0.75,
        }]
    );

    // Cold growth (64 -> 128 with only 64 frames in flight) after Stop/resume:
    // must report honest Underrun and de-click the gap instead of hard-cutting to 0.0.
    wait_for_worker_blocks(&control, 3);
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in2,
            in_right: &in2,
            in_events: &[],
            out_left: &mut out_l64,
            out_right: &mut out_r64,
            out_events: &mut out_events,
        },
        TransportEvent::Stop,
    );
    wait_for_worker_blocks(&control, 4);
    let hot64 = [0.8f32; 64];
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &hot64,
            in_right: &hot64,
            in_events: &[],
            out_left: &mut out_l64,
            out_right: &mut out_r64,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    wait_for_worker_blocks(&control, 5);
    let hot128 = [0.8f32; 128];
    let r_grow = callback.process_block(
        ClapBlockBuffers {
            in_left: &hot128,
            in_right: &hot128,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(r_grow.status, ClapResponseStatus::Underrun);
    assert!(!callback.is_faulted());
    // Sample 64 must ramp down smoothly from ~0.8 instead of hard-stepping to 0.0.
    assert!(
        out_l[64] > 0.5 && out_l[64] < out_l[63],
        "expected de-click fade at cold growth boundary, got out[63]={} out[64]={}",
        out_l[63],
        out_l[64]
    );
    assert_eq!(out_l[127], 0.0);
}

#[test]
fn tail_drain_declicks_on_non_multiple_ceiling_exhaustion() {
    let mut cfg = test_config();
    cfg.max_block_frames = 64;
    cfg.tail_frames = 100; // Not a multiple of 64: 1 drain block (64), then DrainCeilingExceeded.
    let (control, mut callback) = ClapBridgePair::spawn(cfg, |req, resp| {
        let n = req.frame_count;
        let level = if req.drain { 0.6f32 } else { 0.8f32 };
        resp.left[..n].fill(level);
        resp.right[..n].fill(level);
        if req.drain {
            ClapWorkerResult::TailDrain
        } else {
            ClapWorkerResult::Ok
        }
    })
    .expect("spawn");

    let input = [0.5f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Prime live block.
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &input,
            in_right: &input,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    wait_for_worker_blocks(&control, 1);

    // Drain block 1: receives live block (0.8), submits drain block 1 (64/100 used).
    let d1 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d1.status, ClapResponseStatus::Ok);
    wait_for_worker_blocks(&control, 2);

    // Drain block 2: receives drain block 1 (0.6), hits DrainCeilingExceeded (64 + 64 > 100).
    let d2 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d2.status, ClapResponseStatus::TailDrain);
    assert!((out_l[63] - 0.6).abs() < 1e-6);

    // Drain block 3: no submitted blocks remain and remaining_tail_frames() == 36 != 0;
    // must still report TailDrain AND smoothly de-click from 0.6 down to 0.0.
    let d3 = callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
    assert_eq!(d3.status, ClapResponseStatus::TailDrain);
    assert!(
        out_l[0] > 0.5 && out_l[0] < 0.6,
        "expected de-click ramp from 0.6 on DrainCeilingExceeded, got {}",
        out_l[0]
    );
    assert_eq!(out_l[63], 0.0);
}

#[test]
fn control_only_discontinuity_crash_latches_fault_in_stopped_and_resumed_paths() {
    let mut cfg = test_config();
    cfg.max_block_frames = 64;
    let (control, mut callback) = ClapBridgePair::spawn(cfg, |req, _| {
        if req.frame_count == 0
            && matches!(
                req.transport_event,
                TransportEvent::SampleRateChanged { .. }
            )
        {
            return ClapWorkerResult::Crashed;
        }
        ClapWorkerResult::Ok
    })
    .expect("spawn");

    let input = [0.2f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Stop, then trigger SampleRateChanged while stopped (sends frame_count == 0 marker).
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &input,
            in_right: &input,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Stop,
    );
    wait_for_worker_blocks(&control, 1);

    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &input,
            in_right: &input,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::SampleRateChanged { new_rate: 96_000 },
    );
    wait_for_worker_blocks(&control, 2);

    // Next callback (resuming on the same generation) drains the Crashed
    // frame_count == 0 response and must latch faulted.
    let outcome = callback.process_block(
        ClapBlockBuffers {
            in_left: &input,
            in_right: &input,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert!(callback.is_faulted());
    assert_eq!(outcome.status, ClapResponseStatus::Crashed);
    assert!(control.diagnostics().faults >= 1);
}

#[test]
fn shrinking_block_sizes_drain_completed_slots_without_starving_or_jumping_sample_position() {
    let cfg = ClapBridgeConfig {
        max_block_frames: 512,
        slot_capacity: 2,
        ..test_config()
    };
    let (control, mut callback, mut worker) =
        ClapBridgePair::new(cfg).expect("create bridge").split();

    let mut out_l = [0.0f32; 512];
    let mut out_r = [0.0f32; 512];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Prime with one full 512-frame block.
    let in_512 = [0.5f32; 512];
    let first = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_512,
            in_right: &in_512,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(first.status, ClapResponseStatus::Ok);
    assert_eq!(callback.sample_position(), 512);
    assert!(worker.step_once(|req, resp| {
        resp.left[..req.frame_count].copy_from_slice(&req.left[..req.frame_count]);
        resp.right[..req.frame_count].copy_from_slice(&req.right[..req.frame_count]);
        ClapWorkerResult::Ok
    }));

    // Shrink to 8 consecutive 64-frame blocks (more blocks than `slot_capacity == 2`).
    // Opportunistic draining must recycle completed slots while `out_fifo` still has >= 64 frames.
    let in_64 = [0.25f32; 64];
    for i in 0..8usize {
        let mut small_l = [0.0f32; 64];
        let mut small_r = [0.0f32; 64];
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_64,
                in_right: &in_64,
                in_events: &[],
                out_left: &mut small_l,
                out_right: &mut small_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(
            outcome.status,
            ClapResponseStatus::Ok,
            "shrinking block {i} must not underrun or starve free_slots"
        );
        assert_eq!(callback.sample_position(), 512 + ((i + 1) as u64) * 64);
        assert!(worker.step_once(|req, resp| {
            resp.left[..req.frame_count].copy_from_slice(&req.left[..req.frame_count]);
            resp.right[..req.frame_count].copy_from_slice(&req.right[..req.frame_count]);
            ClapWorkerResult::Ok
        }));
    }
    assert_eq!(control.diagnostics().underruns, 0);
    assert_eq!(control.diagnostics().blocks_submitted, 9);

    // Now deliberately stall the worker so `free_slots` is exhausted: submission
    // backpressure must report Underrun and NOT advance `sample_position`.
    let mut small_l = [0.0f32; 64];
    let mut small_r = [0.0f32; 64];
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_64,
            in_right: &in_64,
            in_events: &[],
            out_left: &mut small_l,
            out_right: &mut small_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_64,
            in_right: &in_64,
            in_events: &[],
            out_left: &mut small_l,
            out_right: &mut small_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    let pos_before_backpressure = callback.sample_position();
    let backpressured = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_64,
            in_right: &in_64,
            in_events: &[],
            out_left: &mut small_l,
            out_right: &mut small_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    assert_eq!(backpressured.status, ClapResponseStatus::Underrun);
    assert_eq!(
        callback.sample_position(),
        pos_before_backpressure,
        "backpressured unsubmitted block must not advance sample_position"
    );
}

#[test]
fn growing_read_delivers_two_dense_worker_blocks_including_note_offs() {
    use hex_plugin_host::clap::CLAP_MAX_OUTPUT_EVENTS;

    fn note(note_id: usize, sample_offset: u32, is_note_on: bool) -> ClapOutputEvent {
        ClapOutputEvent::NoteOut {
            sample_offset,
            port_index: 0,
            channel: 0,
            key: (note_id % 128) as u8,
            note_id: note_id as i32,
            is_note_on,
        }
    }

    let (control, mut callback) = ClapBridgePair::spawn(test_config(), |req, resp| {
        let last = req.frame_count as u32 - 1;
        for id in 0..CLAP_MAX_OUTPUT_EVENTS {
            resp.events
                .push(note(id, last, req.sample_position == 0))
                .unwrap();
        }
        ClapWorkerResult::Ok
    })
    .unwrap();

    // Consume half of the first response, leaving every note-on in the FIFO.
    let mut events = ClapBridgeOutputEvents::new();
    for (index, frames) in [64, 32, 64].into_iter().enumerate() {
        let result = callback.process_block(
            ClapBlockBuffers {
                in_left: &[0.0; 64][..frames],
                in_right: &[0.0; 64][..frames],
                in_events: &[],
                out_left: &mut [0.0; 64][..frames],
                out_right: &mut [0.0; 64][..frames],
                out_events: &mut events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(result.status, ClapResponseStatus::Ok);
        if index < 2 {
            assert!(events.is_empty());
            wait_for_worker_blocks(&control, index as u64 + 1);
        }
    }

    assert_eq!(events.len(), 2 * CLAP_MAX_OUTPUT_EVENTS);
    let mut copy = ClapBridgeOutputEvents::new();
    copy.copy_from(&events);
    assert_eq!(copy.as_slice(), events.as_slice());
    for id in 0..CLAP_MAX_OUTPUT_EVENTS {
        assert_eq!(events.as_slice()[id], note(id, 31, true));
        assert_eq!(
            events.as_slice()[CLAP_MAX_OUTPUT_EVENTS + id],
            note(id, 63, false)
        );
    }
}
