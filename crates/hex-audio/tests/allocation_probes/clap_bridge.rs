//! Zero-allocation and zero-callback-drop probes for `hex_audio::clap_bridge` (`M29 #2533`).
use hex_audio::clap_bridge::{
    ClapBlockBuffers, ClapBridgeConfig, ClapBridgeOutputEvents, ClapBridgePair, ClapBridgeRequest,
    ClapBridgeResponse, ClapResponseStatus, ClapWorkerResult, TransportEvent,
};
use hex_plugin_host::clap::{CLAP_MAX_INPUT_EVENTS, ClapInputEvent, ClapOutputEvent};
use std::hint::black_box;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

fn probe_config() -> ClapBridgeConfig {
    ClapBridgeConfig {
        sample_rate: 48_000,
        max_block_frames: 64,
        processing_latency_frames: 16,
        tail_frames: 192,
        slot_capacity: 4,
    }
}

fn assert_zero_alloc_and_drop(info: allocation_counter::AllocationInfo, label: &str) {
    assert_eq!(
        (
            info.count_total,
            info.bytes_total,
            info.count_current,
            info.bytes_current,
        ),
        (0, 0, 0, 0),
        "{label}: expected zero callback allocations and zero callback drops"
    );
}

fn wait_worker(control: &hex_audio::clap_bridge::ClapBridgeControl, target: u64) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while control.diagnostics().worker_processed < target {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for worker_processed >= {target}"
        );
        std::thread::sleep(Duration::from_micros(100));
    }
}

#[test]
fn clap_bridge_callback_is_allocation_and_drop_free_across_all_lifecycle_paths() {
    let cfg = probe_config();
    let gen1_drops = Arc::new(AtomicUsize::new(0));
    let gen2_drops = Arc::new(AtomicUsize::new(0));
    let gen3_drops = Arc::new(AtomicUsize::new(0));

    let (mut control, mut callback) =
        ClapBridgePair::spawn_with_drop_counter(cfg, Some(Arc::clone(&gen1_drops)), |req, resp| {
            let frames = req.frame_count;
            for i in 0..frames {
                resp.left[i] = req.left[i] * 0.5;
                resp.right[i] = req.right[i] * 0.5;
            }
            for &event in req.events.as_slice().iter().take(4) {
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
            if req.drain {
                ClapWorkerResult::TailDrain
            } else {
                ClapWorkerResult::Ok
            }
        })
        .expect("spawn gen 1 bridge");

    // Preallocate all caller stack/test buffers outside measured callback scopes.
    let in_l = [0.6f32; 64];
    let in_r = [-0.4f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    // Build a full max-capacity event burst (256 input events) outside the measured scope.
    let burst_events: Vec<ClapInputEvent> = (0..CLAP_MAX_INPUT_EVENTS)
        .map(|idx| ClapInputEvent::ParamValue {
            sample_offset: (idx / 4) as u32,
            param_id: idx as u32,
            value: 0.25,
        })
        .collect();

    // 1. Steady-state blocks + maximum event burst.
    let steady_prime = allocation_counter::measure(|| {
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &burst_events,
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        black_box(outcome);
    });
    assert_zero_alloc_and_drop(steady_prime, "steady-state prime + 256-event burst");

    wait_worker(&control, 1);

    let steady_recv = allocation_counter::measure(|| {
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &burst_events,
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        black_box(outcome);
    });
    assert_zero_alloc_and_drop(steady_recv, "steady-state receive + submit");
    assert_eq!(out_l, [0.3f32; 64]);
    assert_eq!(out_events.len(), 4);

    wait_worker(&control, 2);

    // 2. Transport discontinuities (Seek, LoopWrap, Pause, Stop, SampleRateChanged)
    // including stale generation response fencing into `retire_to_control`.
    let discontinuities = [
        TransportEvent::Seek {
            target_sample: 2_048,
        },
        TransportEvent::LoopWrap { target_sample: 128 },
        TransportEvent::Pause,
        TransportEvent::Stop,
        TransportEvent::SampleRateChanged { new_rate: 96_000 },
        TransportEvent::Continue,
    ];
    let disc_alloc = allocation_counter::measure(|| {
        for event in discontinuities {
            let outcome = callback.process_block(
                ClapBlockBuffers {
                    in_left: &in_l,
                    in_right: &in_r,
                    in_events: &[],
                    out_left: &mut out_l,
                    out_right: &mut out_r,
                    out_events: &mut out_events,
                },
                event,
            );
            black_box(outcome);
        }
    });
    assert_zero_alloc_and_drop(disc_alloc, "transport discontinuities + stale fencing");
    assert!(control.diagnostics().stale_dropped >= 1);
    assert_eq!(
        gen1_drops.load(Ordering::Acquire),
        0,
        "zero slots dropped on callback across discontinuities"
    );

    // 3. Finite tail drain to ceiling exhaustion (zero alloc, zero drop).
    let tail_alloc = allocation_counter::measure(|| {
        for _ in 0..5 {
            let outcome =
                callback.process_tail_drain_block(&mut out_l, &mut out_r, &mut out_events);
            black_box(outcome);
        }
    });
    assert_zero_alloc_and_drop(tail_alloc, "finite tail drain through ceiling");
    assert_eq!(callback.remaining_tail_frames(), 0);

    // 4. Live generation replacement prepared off-callback, swapped on callback with
    // zero allocations/drops, and old generation reclaimed strictly on control.
    control
        .prepare_replacement_with_drop_counter(
            cfg,
            Some(Arc::clone(&gen2_drops)),
            |_latency| -> Result<_, &'static str> {
                Ok(|req: &ClapBridgeRequest, resp: &mut ClapBridgeResponse| {
                    resp.left[..req.frame_count].fill(0.25);
                    resp.right[..req.frame_count].fill(-0.25);
                    ClapWorkerResult::Ok
                })
            },
        )
        .expect("prepare gen 2");
    let gen2_id = control.commit_replacement().expect("commit gen 2");

    let swap_alloc = allocation_counter::measure(|| {
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        black_box(outcome);
    });
    assert_zero_alloc_and_drop(swap_alloc, "live generation replacement swap on callback");
    assert_eq!(callback.active_generation(), gen2_id);
    assert_eq!(
        gen1_drops.load(Ordering::Acquire),
        0,
        "gen 1 must not drop during callback swap"
    );

    let gen1_retired = control.take_retired().expect("gen 1 returned to control");
    let gen1_reclaim_alloc = allocation_counter::measure(|| {
        let report = gen1_retired.join_and_reclaim();
        assert!(report.worker_joined);
        assert_eq!(report.reclaimed_slots, cfg.slot_capacity);
    });
    assert_eq!(gen1_drops.load(Ordering::Acquire), cfg.slot_capacity);
    assert!(
        gen1_reclaim_alloc.bytes_current < 0,
        "control reclamation must observe net deallocation of retired slots"
    );

    // 5. Underrun + worker Crash fault injection on callback with zero alloc/drop.
    control
        .prepare_replacement_with_drop_counter(
            cfg,
            Some(Arc::clone(&gen3_drops)),
            |_latency| -> Result<_, &'static str> {
                Ok(|_req: &ClapBridgeRequest, _resp: &mut ClapBridgeResponse| {
                    ClapWorkerResult::Crashed
                })
            },
        )
        .expect("prepare crashing gen 3");
    let _ = control.commit_replacement().expect("commit gen 3");

    // Swap to gen 3 and submit first block.
    let swap3 = allocation_counter::measure(|| {
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        black_box(outcome);
    });
    assert_zero_alloc_and_drop(swap3, "swap to gen 3");
    wait_worker(&control, 1);

    let mut crash_status = ClapResponseStatus::Ok;
    let crash_alloc = allocation_counter::measure(|| {
        let outcome = callback.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        crash_status = outcome.status;
    });
    assert_zero_alloc_and_drop(crash_alloc, "worker crash fault handling on callback");
    assert_eq!(crash_status, ClapResponseStatus::Crashed);
    assert!(callback.is_faulted());

    // 6. Underrun probe using deterministic manual worker endpoint (guaranteed underrun).
    let (underrun_ctrl, mut underrun_cb, mut underrun_wk) = ClapBridgePair::new(cfg)
        .expect("create manual pair")
        .split();
    let underrun_alloc = allocation_counter::measure(|| {
        let _ = underrun_cb.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        // No worker step -> guaranteed underrun on second block.
        let second = underrun_cb.process_block(
            ClapBlockBuffers {
                in_left: &in_l,
                in_right: &in_r,
                in_events: &[],
                out_left: &mut out_l,
                out_right: &mut out_r,
                out_events: &mut out_events,
            },
            TransportEvent::Continue,
        );
        assert_eq!(second.status, ClapResponseStatus::Underrun);
    });
    assert_zero_alloc_and_drop(underrun_alloc, "guaranteed underrun path on callback");
    assert_eq!(underrun_ctrl.diagnostics().underruns, 1);
    while let Some(slot) = underrun_wk.try_recv_request() {
        drop(slot);
    }
    let _ = underrun_ctrl
        .into_retirement(underrun_cb.retire_for_control())
        .join_and_reclaim();

    // 7. Callback retirement transfer itself performs zero allocations and zero drops;
    // 100% of remaining gen 2 + gen 3 slots reclaim strictly on control.
    assert_eq!(gen2_drops.load(Ordering::Acquire), 0);
    assert_eq!(gen3_drops.load(Ordering::Acquire), 0);

    let mut retired_cb = None;
    let retire_transfer_alloc = allocation_counter::measure(|| {
        retired_cb = Some(callback.retire_for_control());
    });
    assert_zero_alloc_and_drop(retire_transfer_alloc, "retire_for_control transfer");
    assert_eq!(gen2_drops.load(Ordering::Acquire), 0);
    assert_eq!(gen3_drops.load(Ordering::Acquire), 0);

    let final_report = control
        .into_retirement(retired_cb.expect("retired callback"))
        .join_and_reclaim();
    assert!(final_report.worker_joined);
    assert_eq!(final_report.reclaimed_slots, cfg.slot_capacity * 2);
    assert_eq!(gen2_drops.load(Ordering::Acquire), cfg.slot_capacity);
    assert_eq!(gen3_drops.load(Ordering::Acquire), cfg.slot_capacity);
}

#[test]
fn allocation_probe_negative_control_detects_slot_allocation_and_drop() {
    let cfg = probe_config();
    let drops = Arc::new(AtomicUsize::new(0));
    let (control, mut callback, mut worker) =
        ClapBridgePair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
            .expect("create bridge")
            .split();

    let in_l = [0.25f32; 64];
    let in_r = [0.25f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut out_events = ClapBridgeOutputEvents::new();

    let _ = callback.process_block(
        ClapBlockBuffers {
            in_left: &in_l,
            in_right: &in_r,
            in_events: &[],
            out_left: &mut out_l,
            out_right: &mut out_r,
            out_events: &mut out_events,
        },
        TransportEvent::Continue,
    );
    let slot = worker.try_recv_request().expect("queued slot");

    // Negative control 1: dropping a preallocated Box<ClapBridgeSlot> inside a measured
    // scope is reliably caught via negative `count_current` and `bytes_current`.
    let drop_measured = allocation_counter::measure(|| {
        drop(black_box(slot));
    });
    assert!(
        drop_measured.count_current < 0 && drop_measured.bytes_current < 0,
        "negative control must detect dropping a ClapBridgeSlot: {drop_measured:?}"
    );
    assert_eq!(drops.load(Ordering::Acquire), 1);

    // Negative control 2: allocating a buffer inside a measured scope is reliably caught.
    let alloc_measured = allocation_counter::measure(|| {
        let leaked = black_box(vec![0.0f32; 64]);
        black_box(leaked);
    });
    assert!(
        alloc_measured.count_total > 0 && alloc_measured.bytes_total > 0,
        "negative control must detect heap allocation: {alloc_measured:?}"
    );

    let report = control
        .into_retirement(callback.retire_for_control())
        .join_and_reclaim();
    assert_eq!(report.reclaimed_slots, cfg.slot_capacity - 1);
    assert_eq!(drops.load(Ordering::Acquire), cfg.slot_capacity);
}
