//! Zero-allocation and zero-callback-drop probes for `hex_audio::hardware_routing`
//! (`M30 #3487` / `#2689`), including real `hex_devices::external_audio_effect` and
//! `hex_devices::external_instrument` runtimes.

use hex_audio::hardware_routing::{
    DECLICK_FRAMES, HardwareEndpointDescriptor, HardwareLoopbackCalibrator, HardwareLoopbackConfig,
    HardwareLoopbackPair, HardwareMidiMessage, HardwareRouteIdentity, HardwareRouteStatus,
    LoopbackCalibrationConfig,
};
use hex_devices::external_audio_effect::{ExternalAudioEffectDefinition, ExternalAudioEffectState};
use hex_devices::external_instrument::{
    ExternalInstrumentState, PreparedExternalInstrumentFactory,
};
use hex_lattice::{NativeInstrumentEvent, StereoFrame};
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef};
use std::hint::black_box;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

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

#[test]
fn hardware_loopback_effect_calibrator_and_device_runtime_are_allocation_and_drop_free() {
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let endpoints =
        vec![HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 48_000).unwrap()];

    // Prepare real ExternalAudioEffectRuntime strictly on control.
    let fx_state = ExternalAudioEffectState {
        send: send.clone(),
        return_port: ret.clone(),
        send_gain_db: 0.0,
        return_gain_db: 0.0,
        dry_wet: 0.5,
        hardware_latency_ms: 10.0,
        latency_compensation_enabled: true,
        feedback_guard_enabled: true,
    };
    let encoded_fx = fx_state.encode_state().expect("encode effect state");
    let prepared_fx = ExternalAudioEffectDefinition::prepare_owned(&encoded_fx, 48_000, &[])
        .expect("prepare external audio effect");
    let mut fx_runtime = prepared_fx.create_external_runtime();

    let drops = Arc::new(AtomicUsize::new(0));
    let cfg = HardwareLoopbackConfig {
        identity: HardwareRouteIdentity::external_audio_effect(send.clone(), ret.clone(), true),
        sample_rate: 48_000,
        max_block_frames: 64,
        slot_capacity: 4,
        send_gain: 1.0,
        return_gain: 1.0,
        dry_wet: 0.5,
        initial_status: HardwareRouteStatus::Active,
    };
    let (mut control, mut callback, mut device_io) =
        HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
            .expect("create loopback bridge")
            .split();

    // Preallocate calibrator and scratch buffers strictly outside measured scopes.
    let mut cal_cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 512).unwrap();
    cal_cfg.emit_frame = 8;
    let mut calibrator =
        HardwareLoopbackCalibrator::from_control(cal_cfg, &control).expect("prepare calibrator");

    let in_l = [0.6f32; 64];
    let in_r = [-0.4f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut stereo_frames: [StereoFrame; 64] = [[0.5, -0.5]; 64];
    let mut send_frames: [StereoFrame; 64] = [[0.0, 0.0]; 64];
    let mut ret_frames: [StereoFrame; 64] = [[0.0, 0.0]; 64];
    let mut cal_send_l = [0.0f32; 64];
    let mut cal_send_r = [0.0f32; 64];
    let mut cal_ret_l = [0.0f32; 64];
    let mut cal_ret_r = [0.0f32; 64];
    let mut delay_l = [0.0f32; 64];
    let mut delay_r = [0.0f32; 64];
    let mut delay_cursor = 0usize;

    // 1. Steady-state loopback + ExternalAudioEffectRuntime composition (0, 0, 0, 0).
    let steady_alloc = allocation_counter::measure(|| {
        for _ in 0..4 {
            let outcome = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
            black_box(outcome);
            let processed = device_io.process_synthetic_loopback(|s, r| {
                let n = s.frame_count;
                r.left[..n].copy_from_slice(&s.left[..n]);
                r.right[..n].copy_from_slice(&s.right[..n]);
            });
            black_box(processed);
        }

        // Compose directly with hex_devices::external_audio_effect::ExternalAudioEffectRuntime.
        for _ in 0..2 {
            stereo_frames.fill([0.5, -0.5]);
            let ex = callback.exchange_stereo_frames(&send_frames, &mut ret_frames);
            black_box(ex);
            fx_runtime.process_with_hardware_return(
                &mut stereo_frames,
                Some(&ret_frames),
                Some(&mut send_frames),
            );
            let processed = device_io.process_synthetic_loopback(|s, r| {
                let n = s.frame_count;
                r.left[..n].copy_from_slice(&s.left[..n]);
                r.right[..n].copy_from_slice(&s.right[..n]);
            });
            black_box(processed);
        }
    });
    assert_zero_alloc_and_drop(
        steady_alloc,
        "steady-state hardware loopback + ExternalAudioEffectRuntime",
    );

    // 2. Round-trip impulse calibration emit + record + analyze on callback (0, 0, 0, 0).
    let mut cal_result = None;
    let cal_alloc = allocation_counter::measure(|| {
        while !calibrator.is_capture_complete() {
            calibrator.render_send_block(&mut cal_send_l, &mut cal_send_r);
            for i in 0..64 {
                cal_ret_l[i] = delay_l[delay_cursor];
                cal_ret_r[i] = delay_r[delay_cursor];
                delay_l[delay_cursor] = cal_send_l[i];
                delay_r[delay_cursor] = cal_send_r[i];
                delay_cursor = (delay_cursor + 1) % 64;
            }
            calibrator.record_return_block(&cal_ret_l, &cal_ret_r);
        }
        cal_result = calibrator.analyze(64).ok();
    });
    assert_zero_alloc_and_drop(cal_alloc, "calibration impulse emit + capture + analyze");
    let measured = cal_result.expect("calibration must detect exact 64-frame loopback");
    assert_eq!(measured.measured_round_trip_frames, 64);
    assert_eq!(measured.residual_frames, 0);

    // 3. Disconnect + stale-generation fencing + reconnect de-click (0, 0, 0, 0).
    let stale_gen = callback.active_generation();
    assert!(device_io.push_synthetic_return(stale_gen, 99, 48_000, &[0.75; 64], &[-0.75; 64]));
    control.notify_disconnected();

    let mut disc_outcome = None;
    let disconnect_alloc = allocation_counter::measure(|| {
        disc_outcome = Some(callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r));
    });
    assert_zero_alloc_and_drop(disconnect_alloc, "disconnect + stale-generation fencing");
    let disc = disc_outcome.expect("disconnect outcome");
    assert_eq!(disc.status, HardwareRouteStatus::Disconnected);
    assert!(disc.stale_discarded_in_block >= 1);
    assert_eq!(drops.load(Ordering::Acquire), 0);

    control.pump_retired_to_callback();
    control
        .reconnect(48_000, &endpoints, None)
        .expect("reconnect active endpoint");

    let reconnect_alloc = allocation_counter::measure(|| {
        let outcome = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        black_box(outcome);
    });
    assert_zero_alloc_and_drop(reconnect_alloc, "reconnect block + recycle drain");
    assert_eq!(callback.status(), HardwareRouteStatus::Active);

    // 4. retire_for_control transfers ownership with zero drops; control reclaims 100%.
    let mut retired_cb = None;
    let mut retired_io = None;
    let retire_alloc = allocation_counter::measure(|| {
        retired_cb = Some(callback.retire_for_control());
        retired_io = Some(device_io.retire_for_control());
    });
    assert_zero_alloc_and_drop(retire_alloc, "retire_for_control ownership transfer");
    assert_eq!(drops.load(Ordering::Acquire), 0);

    let reclaim_alloc = allocation_counter::measure(|| {
        let report = control.reclaim(
            retired_cb.expect("retired callback"),
            retired_io.expect("retired device io"),
        );
        assert_eq!(report.reclaimed_send_blocks, 4);
        assert_eq!(report.reclaimed_return_blocks, 4);
        assert_eq!(report.total_reclaimed_blocks, 8);
    });
    assert_eq!(drops.load(Ordering::Acquire), 8);
    assert!(
        reclaim_alloc.bytes_current < 0,
        "control reclamation must observe net deallocation of preallocated blocks"
    );
}

#[test]
fn external_instrument_full_queue_stop_and_runtime_probe_is_allocation_and_drop_free() {
    let midi_out = HardwareMidiPortRef::new("coremidi:synth-a", 2).unwrap();
    let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();

    // Prepare real ExternalInstrumentRuntime strictly on control.
    let inst_state = ExternalInstrumentState {
        midi_out: midi_out.clone(),
        program_change: Some(7),
        bank_msb: None,
        bank_lsb: None,
        audio_return: audio_ret.clone(),
        gain_db: 0.0,
        hardware_latency_ms: 5.0,
        latency_compensation_enabled: true,
    };
    let encoded = inst_state.encode_state().expect("encode instrument state");
    let factory = PreparedExternalInstrumentFactory::prepare(&encoded, 48_000)
        .expect("prepare external instrument");
    let mut inst_runtime = factory.create_external_runtime();

    let drops = Arc::new(AtomicUsize::new(0));
    let cfg = HardwareLoopbackConfig {
        identity: HardwareRouteIdentity::external_instrument(midi_out, audio_ret),
        sample_rate: 48_000,
        max_block_frames: 64,
        slot_capacity: 4,
        send_gain: 1.0,
        return_gain: 1.0,
        dry_wet: 1.0,
        initial_status: HardwareRouteStatus::Active,
    };
    let (control, mut callback, mut device_io) =
        HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
            .expect("create instrument bridge")
            .split();

    let midi_in = [
        HardwareMidiMessage::NoteOn {
            channel: 2,
            pitch: 60,
            velocity: 110,
            sample_offset: 0,
        },
        HardwareMidiMessage::NoteOn {
            channel: 2,
            pitch: 64,
            velocity: 100,
            sample_offset: 4,
        },
        HardwareMidiMessage::NoteOn {
            channel: 5,
            pitch: 72,
            velocity: 95,
            sample_offset: 8,
        },
    ];
    let native_events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 110,
    }];
    let sentinel = HardwareMidiMessage::NoteOff {
        channel: 1,
        pitch: 0,
        velocity: 0,
        sample_offset: 0,
    };
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut cleanup = [sentinel; 16];
    let mut stereo_out: [StereoFrame; 64] = [[0.0, 0.0]; 64];
    let mut ret_frames: [StereoFrame; 64] = [[0.0, 0.0]; 64];
    let empty_send: [StereoFrame; 64] = [[0.0, 0.0]; 64];

    // Push one active return block + saturate `to_hardware` queue completely.
    let active_gen = callback.active_generation();
    assert!(device_io.push_synthetic_return(active_gen, 1, 48_000, &[0.5; 64], &[-0.5; 64]));

    let mut stop_outcome = None;
    let inst_alloc = allocation_counter::measure(|| {
        // Fill all 4 `to_hardware` slots without draining, then exercise ExternalInstrumentRuntime.
        let b0 = callback.process_instrument_block(&midi_in, &mut out_l, &mut out_r, &mut cleanup);
        black_box(b0);
        for _ in 0..3 {
            let b = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
            black_box(b);
        }
        // Run ExternalInstrumentRuntime against bridge return frames.
        let _ = callback.exchange_stereo_frames(&empty_send, &mut ret_frames);
        inst_runtime.process_with_hardware_return(
            &native_events,
            &mut stereo_out,
            Some(&ret_frames),
        );

        // Push a stale-to-be return block, then trigger priority Stop while `to_hardware` is full!
        let _ = device_io.push_synthetic_return(active_gen, 2, 48_000, &[0.9; 64], &[0.9; 64]);
        control.request_stop();
        stop_outcome =
            Some(callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup));
    });
    assert_zero_alloc_and_drop(
        inst_alloc,
        "ExternalInstrumentRuntime + full-queue priority Stop note cleanup + stale fencing",
    );

    let stopped = stop_outcome.expect("stop outcome");
    assert!(stopped.priority_stop_handled);
    assert_eq!(stopped.status, HardwareRouteStatus::Stopped);
    assert_eq!(stopped.note_offs_emitted, 3);
    assert_eq!(stopped.remaining_pending_note_offs, 0);
    assert_eq!(stopped.stale_discarded_in_block, 1);
    assert_eq!(callback.active_note_count(), 0);
    assert_eq!(out_l[DECLICK_FRAMES - 1], 0.0);
    assert_eq!(drops.load(Ordering::Acquire), 0);

    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.total_reclaimed_blocks, 8);
    assert_eq!(drops.load(Ordering::Acquire), 8);
}

#[test]
fn hardware_routing_allocation_probe_negative_control_detects_block_drop_and_heap_alloc() {
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let cfg = HardwareLoopbackConfig {
        identity: HardwareRouteIdentity::external_audio_effect(send, ret, true),
        sample_rate: 48_000,
        max_block_frames: 64,
        slot_capacity: 2,
        send_gain: 1.0,
        return_gain: 1.0,
        dry_wet: 1.0,
        initial_status: HardwareRouteStatus::Active,
    };
    let (control, mut callback, mut device_io) =
        HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
            .expect("create bridge")
            .split();

    let in_l = [0.25f32; 64];
    let in_r = [0.25f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let _ = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    let block = device_io
        .try_recv_send_block()
        .expect("send block queued to hardware");

    // Negative control 1: dropping a Box<HardwareAudioBlock> inside measured scope is caught.
    let drop_info = allocation_counter::measure(|| {
        drop(black_box(block));
    });
    assert!(
        drop_info.count_current < 0 && drop_info.bytes_current < 0,
        "negative control must detect dropping a HardwareAudioBlock: {drop_info:?}"
    );
    assert_eq!(drops.load(Ordering::Acquire), 1);

    // Negative control 2: heap allocation inside measured scope is caught.
    let alloc_info = allocation_counter::measure(|| {
        let buf = black_box(vec![0.0f32; 64]);
        black_box(buf);
    });
    assert!(
        alloc_info.count_total > 0 && alloc_info.bytes_total > 0,
        "negative control must detect heap allocation: {alloc_info:?}"
    );

    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.total_reclaimed_blocks, 3);
    assert_eq!(drops.load(Ordering::Acquire), 4);
}
