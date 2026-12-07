//! Unit tests for hardware loopback routing, admission, de-clicking, and calibration.

use super::pool::SENTINEL_MIDI_MESSAGE;
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

fn sample_endpoints_48k() -> Vec<HardwareEndpointDescriptor> {
    vec![
        HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 48_000).unwrap(),
        HardwareEndpointDescriptor::new("coreaudio:interface-b", 2, 48_000).unwrap(),
    ]
}

fn effect_config(
    send: HardwareAudioPortRef,
    ret: HardwareAudioPortRef,
    feedback_guard_enabled: bool,
) -> HardwareLoopbackConfig {
    HardwareLoopbackConfig {
        identity: HardwareRouteIdentity::external_audio_effect(send, ret, feedback_guard_enabled),
        sample_rate: 48_000,
        max_block_frames: 64,
        slot_capacity: 4,
        send_gain: 1.0,
        return_gain: 1.0,
        dry_wet: 1.0,
        initial_status: HardwareRouteStatus::Active,
    }
}

fn instrument_config(
    midi_out: HardwareMidiPortRef,
    audio_return: HardwareAudioPortRef,
) -> HardwareLoopbackConfig {
    HardwareLoopbackConfig {
        identity: HardwareRouteIdentity::external_instrument(midi_out, audio_return),
        sample_rate: 48_000,
        max_block_frames: 64,
        slot_capacity: 4,
        send_gain: 1.0,
        return_gain: 1.0,
        dry_wet: 1.0,
        initial_status: HardwareRouteStatus::Active,
    }
}

fn assert_lowercase(text: &str) {
    assert!(
        !text.chars().any(char::is_uppercase),
        "user-facing hardware routing message must be lowercase: {text:?}"
    );
}

#[test]
fn port_admission_matches_exact_port_id_and_refuses_invalid_or_rebound_routes() {
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 2).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-b", 1).unwrap();
    let endpoints = sample_endpoints_48k();

    let admitted = HardwareRouteAdmission::admit_effect(&send, &ret, 48_000, true, &endpoints)
        .expect("exact port_id match must succeed");
    assert_eq!(admitted.send.as_ref(), Some(&send));
    assert_eq!(admitted.return_port, ret);
    assert_eq!(admitted.sample_rate, 48_000);

    // Reordering discovered endpoints must NOT shift binding by array index.
    let mut reordered = endpoints.clone();
    reordered.reverse();
    let admitted_reordered =
        HardwareRouteAdmission::admit_effect(&send, &ret, 48_000, true, &reordered)
            .expect("reordered endpoints must still match exact port_id");
    assert_eq!(admitted_reordered, admitted);

    // Empty / unassigned ports are refused explicitly.
    let unassigned = HardwareAudioPortRef::unassigned();
    let err_send =
        HardwareRouteAdmission::admit_effect(&unassigned, &ret, 48_000, true, &endpoints)
            .unwrap_err();
    assert_eq!(err_send, HardwareRouteError::UnassignedSendPort);
    assert_lowercase(&err_send.to_string());

    let err_ret =
        HardwareRouteAdmission::admit_effect(&send, &unassigned, 48_000, true, &endpoints)
            .unwrap_err();
    assert_eq!(err_ret, HardwareRouteError::UnassignedReturnPort);
    assert_lowercase(&err_ret.to_string());

    // Missing / disconnected endpoint never falls back to index 0.
    let missing = HardwareAudioPortRef::new("coreaudio:missing-box", 0).unwrap();
    let err_missing =
        HardwareRouteAdmission::admit_effect(&missing, &ret, 48_000, true, &endpoints).unwrap_err();
    assert_eq!(
        err_missing,
        HardwareRouteError::EndpointMissing {
            role: "send",
            port_id: "coreaudio:missing-box".into(),
        }
    );
    assert_lowercase(&err_missing.to_string());

    // Out-of-range stereo channel pair is refused.
    let oob_pair = HardwareAudioPortRef::new("coreaudio:interface-b", 2).unwrap();
    let err_oob = HardwareRouteAdmission::admit_effect(&send, &oob_pair, 48_000, true, &endpoints)
        .unwrap_err();
    assert_eq!(
        err_oob,
        HardwareRouteError::ChannelPairOutOfRange {
            role: "return",
            requested: 2,
            available_pairs: 2,
        }
    );
    assert_lowercase(&err_oob.to_string());

    // Sample-rate mismatch is refused.
    let err_rate =
        HardwareRouteAdmission::admit_effect(&send, &ret, 96_000, true, &endpoints).unwrap_err();
    assert_eq!(
        err_rate,
        HardwareRouteError::SampleRateMismatch {
            role: "send",
            expected_hz: 96_000,
            actual_hz: 48_000,
        }
    );
    assert_lowercase(&err_rate.to_string());

    // Aliased send/return pair is refused when feedback_guard_enabled == true,
    // and admitted only when feedback_guard_enabled == false.
    let aliased = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let err_fb = HardwareRouteAdmission::admit_effect(&aliased, &aliased, 48_000, true, &endpoints)
        .unwrap_err();
    assert_eq!(
        err_fb,
        HardwareRouteError::FeedbackGuardBlocked {
            port_id: "coreaudio:interface-a".into(),
            channel_pair: 0,
        }
    );
    assert_lowercase(&err_fb.to_string());
    assert!(
        HardwareRouteAdmission::admit_effect(&aliased, &aliased, 48_000, false, &endpoints).is_ok()
    );
}

#[test]
fn latency_accounting_distinguishes_pdc_round_trip_monitoring_and_residual() {
    let compensated = HardwareLatencyAccounting::new(48_000, 128, 480, 96, true, false)
        .expect("valid compensated accounting");
    assert_eq!(compensated.algorithmic_pdc_frames, 128);
    assert_eq!(compensated.measured_round_trip_frames, 480);
    assert_eq!(compensated.live_monitoring_latency_frames, 96);
    assert_eq!(compensated.applied_compensation_frames, 480);
    assert_eq!(compensated.residual_timing_frames, 0);
    assert_eq!(compensated.total_graph_pdc_frames(), 608);

    let uncompensated = HardwareLatencyAccounting::new(48_000, 128, 480, 96, false, false)
        .expect("valid uncompensated accounting");
    assert_eq!(uncompensated.applied_compensation_frames, 0);
    assert_eq!(uncompensated.residual_timing_frames, 480);
    assert_eq!(uncompensated.total_graph_pdc_frames(), 128);

    let overcompensated =
        HardwareLatencyAccounting::with_explicit_compensation(48_000, 64, 480, 96, 512)
            .expect("explicit overcompensation");
    assert_eq!(overcompensated.residual_timing_frames, -32);
}

#[test]
fn synthetic_loopback_calibrator_detects_exact_delays_and_rejects_failures() {
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let endpoints = sample_endpoints_48k();

    for delay_frames in [0usize, 64, 256, 480] {
        let mut cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 1_024).unwrap();
        cfg.emit_frame = 16;
        let mut calibrator =
            HardwareLoopbackCalibrator::new_for_route(cfg, &send, &ret, true, &endpoints)
                .expect("prepare calibrator");

        // Synthetic delay line simulating hardware round-trip loopback.
        let mut delay_l = vec![0.0f32; delay_frames];
        let mut delay_r = vec![0.0f32; delay_frames];
        let mut delay_cursor = 0usize;
        let mut send_l = [0.0f32; 64];
        let mut send_r = [0.0f32; 64];
        let mut ret_l = [0.0f32; 64];
        let mut ret_r = [0.0f32; 64];

        while !calibrator.is_capture_complete() {
            calibrator.render_send_block(&mut send_l, &mut send_r);
            for i in 0..64 {
                if delay_frames == 0 {
                    ret_l[i] = send_l[i];
                    ret_r[i] = send_r[i];
                } else {
                    ret_l[i] = delay_l[delay_cursor];
                    ret_r[i] = delay_r[delay_cursor];
                    delay_l[delay_cursor] = send_l[i];
                    delay_r[delay_cursor] = send_r[i];
                    delay_cursor = (delay_cursor + 1) % delay_frames;
                }
            }
            calibrator.record_return_block(&ret_l, &ret_r);
        }

        let initial = calibrator.analyze(0).expect("detect exact impulse");
        assert_eq!(initial.measured_round_trip_frames, delay_frames as u32);
        assert!((initial.peak_amplitude - DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE).abs() < 1.0e-5);
        assert_eq!(initial.residual_frames, delay_frames as i32);

        if delay_frames == 480 {
            assert!((initial.measured_round_trip_ms - 10.0).abs() < 1.0e-4);
        }

        let compensated = calibrator
            .analyze(initial.measured_round_trip_frames)
            .expect("re-analyze with applied compensation");
        assert_eq!(compensated.residual_frames, 0);
        assert_eq!(
            initial.residual_with_compensation(initial.measured_round_trip_frames),
            0
        );
    }

    // Negative control 1: silent return -> CalibrationNoReturnSignal.
    let cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 512).unwrap();
    let mut silent_cal =
        HardwareLoopbackCalibrator::new_for_route(cfg, &send, &ret, true, &endpoints).unwrap();
    let zeros = [0.0f32; 64];
    while !silent_cal.is_capture_complete() {
        silent_cal.record_return_block(&zeros, &zeros);
    }
    let err_silent = silent_cal.analyze(0).unwrap_err();
    assert!(matches!(
        err_silent,
        HardwareRouteError::CalibrationNoReturnSignal { .. }
    ));
    assert_lowercase(&err_silent.to_string());

    // Negative control 2: sub-threshold noise -> CalibrationNoReturnSignal.
    silent_cal.reset();
    let noise = [0.05f32; 64];
    while !silent_cal.is_capture_complete() {
        silent_cal.record_return_block(&noise, &noise);
    }
    assert!(matches!(
        silent_cal.analyze(0),
        Err(HardwareRouteError::CalibrationNoReturnSignal { .. })
    ));

    // Negative control 3: clipped return -> CalibrationClippedReturn.
    silent_cal.reset();
    let mut clipped = [0.0f32; 64];
    clipped[10] = 1.0;
    clipped[11] = -1.0;
    silent_cal.record_return_block(&clipped, &clipped);
    while !silent_cal.is_capture_complete() {
        silent_cal.record_return_block(&zeros, &zeros);
    }
    let err_clip = silent_cal.analyze(0).unwrap_err();
    assert!(matches!(
        err_clip,
        HardwareRouteError::CalibrationClippedReturn { .. }
    ));
    assert_lowercase(&err_clip.to_string());

    // Negative control 4: ambiguous double peak -> CalibrationAmbiguousPeak.
    silent_cal.reset();
    let mut double_peak = [0.0f32; 64];
    double_peak[8] = 0.5;
    double_peak[9] = -0.5;
    double_peak[32] = 0.5;
    double_peak[33] = -0.5;
    silent_cal.record_return_block(&double_peak, &double_peak);
    while !silent_cal.is_capture_complete() {
        silent_cal.record_return_block(&zeros, &zeros);
    }
    let err_ambig = silent_cal.analyze(0).unwrap_err();
    assert!(matches!(
        err_ambig,
        HardwareRouteError::CalibrationAmbiguousPeak { .. }
    ));
    assert_lowercase(&err_ambig.to_string());

    // Negative control 5: out-of-window delay -> CalibrationOutOfRange.
    let tight_cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 128).unwrap();
    let mut oow_cal =
        HardwareLoopbackCalibrator::new_for_route(tight_cfg, &send, &ret, true, &endpoints)
            .unwrap();
    // Place valid impulse at frame 200 (past 128 window, within overshoot capture).
    let mut block = [0.0f32; 64];
    for blk_idx in 0..5 {
        block.fill(0.0);
        if blk_idx == 3 {
            // frame 192 + 8 = 200
            block[8] = 0.5;
            block[9] = -0.5;
        }
        oow_cal.record_return_block(&block, &block);
    }
    let err_oow = oow_cal.analyze(0).unwrap_err();
    assert_eq!(
        err_oow,
        HardwareRouteError::CalibrationOutOfRange {
            measured_frames: 200,
            max_frames: 128,
        }
    );
    assert_lowercase(&err_oow.to_string());

    // Negative control 6: feedback guard refuses calibration on aliased ports.
    let err_fb = HardwareLoopbackCalibrator::new_for_route(cfg, &send, &send, true, &endpoints)
        .err()
        .expect("aliased feedback guard must refuse calibration");
    assert!(matches!(
        err_fb,
        HardwareRouteError::FeedbackGuardBlocked { .. }
    ));
    assert_lowercase(&err_fb.to_string());

    // Negative control 7: disconnected or rate-mismatched route refuses calibration.
    let wrong_rate_endpoints =
        vec![HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 96_000).unwrap()];
    let err_rate =
        HardwareLoopbackCalibrator::new_for_route(cfg, &send, &ret, true, &wrong_rate_endpoints)
            .err()
            .expect("rate mismatch must refuse calibration");
    assert!(matches!(
        err_rate,
        HardwareRouteError::SampleRateMismatch { .. }
    ));
}

#[test]
fn external_audio_effect_mix_sanitization_declick_disconnect_rate_change_and_reclaim() {
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut cfg = effect_config(send.clone(), ret.clone(), true);
    cfg.send_gain = 0.5;
    cfg.return_gain = 2.0;
    cfg.dry_wet = 0.5;

    let (mut control, mut callback, mut device_io) =
        HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
            .unwrap()
            .split();

    let in_l = [0.4f32; 64];
    let in_r = [-0.4f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];

    // Prime first send block; loopback echoes send scaled by 1.0 (send_gain=0.5 -> 0.2,
    // return_gain=2.0 -> wet=0.4, dry=0.4, dry_wet=0.5 -> out=0.4).
    let first = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(first.sent_to_hardware);
    assert!(!first.received_from_hardware);
    assert!(device_io.process_synthetic_loopback(|s, r| {
        let n = s.frame_count;
        r.left[..n].copy_from_slice(&s.left[..n]);
        r.right[..n].copy_from_slice(&s.right[..n]);
    }));

    let second = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(second.received_from_hardware);
    assert!(second.declick_active, "initial engagement must fade in");
    // Verify smooth fade-in over first 32 frames and exact mix after settling.
    assert!((out_l[0] - (0.4 * 0.5 + (0.4 / 32.0) * 0.5)).abs() < 1.0e-5);
    assert!((out_l[31] - 0.4).abs() < 1.0e-5);
    assert!((out_l[63] - 0.4).abs() < 1.0e-5);
    assert!((out_r[63] - (-0.4)).abs() < 1.0e-5);

    // Non-finite hardware return samples are sanitized cleanly to 0.0.
    assert!(device_io.process_synthetic_loopback(|s, r| {
        r.left[..s.frame_count].fill(f32::NAN);
        r.right[..s.frame_count].fill(f32::INFINITY);
    }));
    let non_finite = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(non_finite.received_from_hardware);
    assert!(out_l.iter().all(|s| s.is_finite()));
    assert!(out_r.iter().all(|s| s.is_finite()));
    assert!((out_l[0] - 0.2).abs() < 1.0e-5);
    assert_eq!(control.diagnostics().non_finite_return_samples, 128);

    // Re-establish steady wet signal (0.8 wet, dry_wet = 1.0) to measure disconnect de-click.
    callback.set_gains(1.0, 1.0, 1.0).unwrap();
    assert!(device_io.process_synthetic_loopback(|s, r| {
        r.left[..s.frame_count].fill(0.8);
        r.right[..s.frame_count].fill(-0.8);
    }));
    let steady = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(steady.received_from_hardware);
    assert!((out_l[63] - 0.8).abs() < 1.0e-5);

    // Disconnect preserves saved identity and linearly de-clicks wet output to 0.0 over 32 frames.
    control.notify_disconnected();
    assert_eq!(control.identity().send, send);
    assert_eq!(control.identity().return_port, ret);
    assert_eq!(control.desired_status(), HardwareRouteStatus::Disconnected);

    let disconnected = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert_eq!(disconnected.status, HardwareRouteStatus::Disconnected);
    assert!(disconnected.declick_active);
    assert!(!disconnected.sent_to_hardware);
    let mut prev = 0.8f32;
    for &sample in &out_l[..DECLICK_FRAMES] {
        assert!(
            (prev - sample).abs() <= (0.8 / DECLICK_FRAMES as f32) + 1.0e-5,
            "de-click step must stay bounded: prev={prev} next={sample}"
        );
        prev = sample;
    }
    assert_eq!(out_l[DECLICK_FRAMES - 1], 0.0);
    assert_eq!(out_l[63], 0.0);

    // Rate mismatch transitions to RateMismatch while keeping saved identity intact.
    let endpoints_48k = sample_endpoints_48k();
    let err_rate = control
        .notify_rate_changed(96_000, &endpoints_48k, None)
        .unwrap_err();
    assert!(matches!(
        err_rate,
        HardwareRouteError::SampleRateMismatch { .. }
    ));
    assert_eq!(control.desired_status(), HardwareRouteStatus::RateMismatch);
    assert_eq!(control.identity().send, send);
    assert_eq!(control.identity().return_port, ret);
    let rate_blk = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert_eq!(rate_blk.status, HardwareRouteStatus::RateMismatch);

    // Reconnect at matching 96 kHz restores Active atomically.
    let endpoints_96k =
        vec![HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 96_000).unwrap()];
    let re_admitted = control
        .reconnect(96_000, &endpoints_96k, None)
        .expect("reconnect at matching rate");
    assert_eq!(re_admitted.sample_rate, 96_000);
    assert_eq!(control.desired_status(), HardwareRouteStatus::Active);

    let recovered = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert_eq!(recovered.status, HardwareRouteStatus::Active);
    assert!(recovered.sent_to_hardware);

    // Zero drops occurred during callback processing; 100% reclaim strictly on control.
    assert_eq!(drops.load(Ordering::Acquire), 0);
    let retired_cb = callback.retire_for_control();
    let retired_io = device_io.retire_for_control();
    assert_eq!(drops.load(Ordering::Acquire), 0);
    let report = control.reclaim(retired_cb, retired_io);
    assert_eq!(report.reclaimed_send_blocks, 4);
    assert_eq!(report.reclaimed_return_blocks, 4);
    assert_eq!(report.total_reclaimed_blocks, 8);
    assert_eq!(drops.load(Ordering::Acquire), 8);
}

#[test]
fn external_instrument_full_queue_stop_emits_all_note_offs_and_fences_stale_return() {
    let midi_out = HardwareMidiPortRef::new("coremidi:prophet-6", 3).unwrap();
    let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let (mut control, mut callback, mut device_io) = HardwareLoopbackPair::new_with_drop_counter(
        instrument_config(midi_out, audio_ret),
        Some(Arc::clone(&drops)),
    )
    .unwrap()
    .split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut cleanup = [SENTINEL_MIDI_MESSAGE; 16];

    // Queue notes across multiple channels while NOT draining `to_hardware` so the
    // send ring saturates completely (`slot_capacity == 4`).
    let held_notes = [(1u8, 60u8), (1, 64), (3, 48), (10, 36), (16, 127)];
    let mut note_on_batch = Vec::new();
    for &(channel, pitch) in &held_notes {
        note_on_batch.push(HardwareMidiMessage::NoteOn {
            channel,
            pitch,
            velocity: 100,
            sample_offset: 0,
        });
    }

    // First block sends notes and fills slot 1; next 3 blocks fill slots 2..=4.
    let gen_before_stop = callback.active_generation();
    let first =
        callback.process_instrument_block(&note_on_batch, &mut out_l, &mut out_r, &mut cleanup);
    assert!(first.sent_to_hardware);
    assert_eq!(callback.active_note_count(), held_notes.len());
    for &(ch, pitch) in &held_notes {
        assert!(callback.has_active_note(ch, pitch));
    }
    for _ in 0..3 {
        let blk = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
        assert!(blk.sent_to_hardware);
    }
    // Fifth block proves `to_hardware` is completely full (send overrun).
    let saturated = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
    assert!(!saturated.sent_to_hardware);
    assert_eq!(control.diagnostics().send_overruns, 1);

    // Push a return block stamped with the pre-stop generation to simulate in-flight audio.
    assert!(device_io.push_synthetic_return(
        gen_before_stop,
        1,
        48_000,
        &[0.9f32; 64],
        &[-0.9f32; 64],
    ));

    // Now trigger priority Stop while `to_hardware` is completely full!
    control.request_stop();
    let stopped = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
    assert!(stopped.priority_stop_handled);
    assert_eq!(stopped.status, HardwareRouteStatus::Stopped);
    assert!(callback.active_generation() > gen_before_stop);
    assert_eq!(callback.active_note_count(), 0);
    assert_eq!(stopped.note_offs_emitted, held_notes.len());
    assert_eq!(stopped.remaining_pending_note_offs, 0);
    // Stale pre-stop return block must be fenced into `retire_to_control`, never mixed!
    assert_eq!(stopped.stale_discarded_in_block, 1);
    assert_eq!(out_l, [0.0f32; 64]);
    assert_eq!(out_r, [0.0f32; 64]);

    // Verify every single held note received a deterministic Note-Off in ascending order.
    let emitted: Vec<(u8, u8)> = cleanup[..stopped.note_offs_emitted]
        .iter()
        .map(|msg| match *msg {
            HardwareMidiMessage::NoteOff {
                channel,
                pitch,
                velocity,
                ..
            } => {
                assert_eq!(velocity, 0);
                (channel, pitch)
            }
            other => panic!("expected NoteOff cleanup message, got {other:?}"),
        })
        .collect();
    assert_eq!(emitted, held_notes);

    // Pumping retired blocks recycles the fenced stale block back to callback.
    assert_eq!(control.pump_retired_to_callback(), 1);
    while let Some(block) = device_io.try_recv_send_block() {
        device_io.recycle_send_block(block);
    }

    // Reconnect and verify Disconnect also deterministically latches note-offs.
    let endpoints = sample_endpoints_48k();
    let midi_ports = ["coremidi:prophet-6"];
    control
        .reconnect(48_000, &endpoints, Some(&midi_ports))
        .expect("reconnect external instrument");
    let re_note = [HardwareMidiMessage::NoteOn {
        channel: 7,
        pitch: 55,
        velocity: 90,
        sample_offset: 0,
    }];
    let active_blk =
        callback.process_instrument_block(&re_note, &mut out_l, &mut out_r, &mut cleanup);
    assert_eq!(active_blk.status, HardwareRouteStatus::Active);
    assert!(active_blk.sent_to_hardware);
    assert!(callback.has_active_note(7, 55));

    control.notify_disconnected();
    let disc_blk = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
    assert_eq!(disc_blk.status, HardwareRouteStatus::Disconnected);
    assert_eq!(disc_blk.note_offs_emitted, 1);
    assert_eq!(callback.active_note_count(), 0);
    assert_eq!(
        cleanup[0],
        HardwareMidiMessage::NoteOff {
            channel: 7,
            pitch: 55,
            velocity: 0,
            sample_offset: 0,
        }
    );

    // Reclaim 100% strictly on control.
    assert_eq!(drops.load(Ordering::Acquire), 0);
    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.total_reclaimed_blocks, 8);
    assert_eq!(drops.load(Ordering::Acquire), 8);
}

#[test]
fn partial_note_off_drain_never_drops_remaining_notes() {
    let midi_out = HardwareMidiPortRef::new("coremidi:synth", 1).unwrap();
    let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let (control, mut callback, device_io) =
        HardwareLoopbackPair::new(instrument_config(midi_out, audio_ret))
            .unwrap()
            .split();

    let notes = [
        HardwareMidiMessage::NoteOn {
            channel: 1,
            pitch: 60,
            velocity: 100,
            sample_offset: 0,
        },
        HardwareMidiMessage::NoteOn {
            channel: 2,
            pitch: 64,
            velocity: 100,
            sample_offset: 0,
        },
        HardwareMidiMessage::NoteOn {
            channel: 3,
            pitch: 67,
            velocity: 100,
            sample_offset: 0,
        },
    ];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut tiny_cleanup = [SENTINEL_MIDI_MESSAGE; 2];

    let _ = callback.process_instrument_block(&notes, &mut out_l, &mut out_r, &mut []);
    assert_eq!(callback.active_note_count(), 3);

    // Drain into a 2-slot buffer -> emits first 2, preserves 3rd for next drain!
    let first_emitted = callback.trigger_stop(&mut tiny_cleanup);
    assert_eq!(first_emitted, 2);
    assert_eq!(callback.pending_note_off_count(), 1);

    let second_emitted = callback.drain_pending_note_offs(&mut tiny_cleanup);
    assert_eq!(second_emitted, 1);
    assert_eq!(callback.pending_note_off_count(), 0);
    assert_eq!(
        tiny_cleanup[0],
        HardwareMidiMessage::NoteOff {
            channel: 3,
            pitch: 67,
            velocity: 0,
            sample_offset: 0,
        }
    );

    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.total_reclaimed_blocks, 8);
}

#[test]
fn feedback_guard_engagement_blocks_aliased_route_with_declick() {
    let aliased = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let endpoints = sample_endpoints_48k();
    let cfg = effect_config(aliased.clone(), aliased.clone(), false);
    let (mut control, mut callback, mut device_io) =
        HardwareLoopbackPair::new(cfg).unwrap().split();

    let in_l = [0.6f32; 64];
    let in_r = [-0.6f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];

    let _ = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(device_io.process_synthetic_loopback(|s, r| {
        r.left[..s.frame_count].fill(0.6);
        r.right[..s.frame_count].fill(-0.6);
    }));
    let active = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(active.received_from_hardware);
    assert!((out_l[63] - 0.6).abs() < 1.0e-5);

    // Enabling feedback guard on aliased send/return immediately blocks & de-clicks.
    let err = control
        .set_feedback_guard(true, 48_000, &endpoints)
        .unwrap_err();
    assert_eq!(
        err,
        HardwareRouteError::FeedbackGuardBlocked {
            port_id: "coreaudio:interface-a".into(),
            channel_pair: 0,
        }
    );
    assert_eq!(
        control.desired_status(),
        HardwareRouteStatus::FeedbackBlocked
    );
    assert_eq!(control.identity().send, aliased);
    assert_eq!(control.identity().return_port, aliased);

    let blocked = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
    assert_eq!(blocked.status, HardwareRouteStatus::FeedbackBlocked);
    assert!(blocked.declick_active);
    assert!(!blocked.sent_to_hardware);
    assert_eq!(out_l[DECLICK_FRAMES - 1], 0.0);
    assert_eq!(out_l[63], 0.0);

    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.total_reclaimed_blocks, 8);
}

#[test]
fn all_status_and_error_display_strings_are_lowercase() {
    for status in [
        HardwareRouteStatus::Unavailable,
        HardwareRouteStatus::Active,
        HardwareRouteStatus::Disconnected,
        HardwareRouteStatus::FeedbackBlocked,
        HardwareRouteStatus::RateMismatch,
        HardwareRouteStatus::Stopped,
    ] {
        assert_lowercase(&status.to_string());
    }
    let errors = [
        HardwareRouteError::UnassignedSendPort,
        HardwareRouteError::UnassignedReturnPort,
        HardwareRouteError::UnassignedMidiPort,
        HardwareRouteError::InvalidPortRef { role: "send" },
        HardwareRouteError::EndpointMissing {
            role: "return",
            port_id: "coreaudio:box-1".into(),
        },
        HardwareRouteError::ChannelPairOutOfRange {
            role: "send",
            requested: 4,
            available_pairs: 2,
        },
        HardwareRouteError::SampleRateMismatch {
            role: "return",
            expected_hz: 48_000,
            actual_hz: 96_000,
        },
        HardwareRouteError::FeedbackGuardBlocked {
            port_id: "coreaudio:box-1".into(),
            channel_pair: 0,
        },
        HardwareRouteError::InvalidSampleRate(123),
        HardwareRouteError::InvalidBlockFrames(0),
        HardwareRouteError::InvalidSlotCapacity(1),
        HardwareRouteError::InvalidLatencyFrames {
            requested: 99_999,
            max: 48_000,
        },
        HardwareRouteError::InvalidGain(-1.0),
        HardwareRouteError::InvalidDryWet(2.0),
        HardwareRouteError::InvalidCalibrationConfig("bad window"),
        HardwareRouteError::CalibrationRouteUnavailable(HardwareRouteStatus::Disconnected),
        HardwareRouteError::CalibrationNoReturnSignal {
            peak: 0.01,
            threshold: 0.25,
        },
        HardwareRouteError::CalibrationClippedReturn { peak: 1.0 },
        HardwareRouteError::CalibrationAmbiguousPeak {
            primary_frame: 10,
            secondary_frame: 40,
        },
        HardwareRouteError::CalibrationOutOfRange {
            measured_frames: 600,
            max_frames: 512,
        },
        HardwareRouteError::CalibrationIncomplete {
            captured_frames: 32,
            required_frames: 128,
        },
        HardwareRouteError::GenerationExhausted,
    ];
    for err in &errors {
        assert_lowercase(&err.to_string());
    }
}

#[test]
fn dropped_note_offs_latch_pending_cleanup_and_dropped_note_ons_do_not_mark_active() {
    let midi_out = HardwareMidiPortRef::new("coremidi:prophet-6", 3).unwrap();
    let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let (control, mut callback, device_io) =
        HardwareLoopbackPair::new(instrument_config(midi_out, audio_ret))
            .unwrap()
            .split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut cleanup = [SENTINEL_MIDI_MESSAGE; 16];

    // Send NoteOn(1, 60) in slot 1, then saturate slots 2..=4 so send ring is full.
    let note_on_60 = [HardwareMidiMessage::NoteOn {
        channel: 1,
        pitch: 60,
        velocity: 100,
        sample_offset: 0,
    }];
    let first =
        callback.process_instrument_block(&note_on_60, &mut out_l, &mut out_r, &mut cleanup);
    assert!(first.sent_to_hardware);
    assert!(callback.has_active_note(1, 60));
    for _ in 0..3 {
        let blk = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
        assert!(blk.sent_to_hardware);
    }

    // Now the send ring is full (maybe_send_block == None). Sending NoteOff(1, 60)
    // and NoteOn(1, 64) must emit NoteOff(1, 60) via pending_note_offs cleanup
    // and MUST NOT mark dropped NoteOn(1, 64) as active.
    let overrun_msgs = [
        HardwareMidiMessage::NoteOff {
            channel: 1,
            pitch: 60,
            velocity: 0,
            sample_offset: 0,
        },
        HardwareMidiMessage::NoteOn {
            channel: 1,
            pitch: 64,
            velocity: 100,
            sample_offset: 0,
        },
    ];
    let overrun =
        callback.process_instrument_block(&overrun_msgs, &mut out_l, &mut out_r, &mut cleanup);
    assert!(!overrun.sent_to_hardware);
    assert!(!callback.has_active_note(1, 60));
    assert!(
        !callback.has_active_note(1, 64),
        "dropped NoteOn under send overrun must not mark active_notes"
    );
    assert_eq!(overrun.note_offs_emitted, 1);
    assert_eq!(
        cleanup[0],
        HardwareMidiMessage::NoteOff {
            channel: 1,
            pitch: 60,
            velocity: 0,
            sample_offset: 0,
        }
    );

    let _ = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
}

#[test]
fn reconnect_before_callback_does_not_erase_unconsumed_priority_stop() {
    let midi_out = HardwareMidiPortRef::new("coremidi:prophet-6", 3).unwrap();
    let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let (mut control, mut callback, device_io) =
        HardwareLoopbackPair::new(instrument_config(midi_out, audio_ret))
            .unwrap()
            .split();

    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];
    let mut cleanup = [SENTINEL_MIDI_MESSAGE; 16];

    let note_on = [HardwareMidiMessage::NoteOn {
        channel: 2,
        pitch: 67,
        velocity: 90,
        sample_offset: 0,
    }];
    let first = callback.process_instrument_block(&note_on, &mut out_l, &mut out_r, &mut cleanup);
    assert!(first.sent_to_hardware);
    assert!(callback.has_active_note(2, 67));

    // Issue request_stop() and immediately reconnect() BEFORE the next audio callback runs.
    control.request_stop();
    let discovered_audio = [HardwareEndpointDescriptor {
        port_id: "coreaudio:interface-a".into(),
        stereo_pair_count: 4,
        sample_rate: 48_000,
    }];
    let discovered_midi = ["coremidi:prophet-6"];
    control
        .reconnect(48_000, &discovered_audio, Some(&discovered_midi))
        .unwrap();

    // First callback must still execute the latched priority Stop and emit NoteOff(2, 67).
    let stopped = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
    assert!(
        stopped.priority_stop_handled,
        "reconnect() must not erase an unconsumed priority Stop"
    );
    assert_eq!(stopped.status, HardwareRouteStatus::Stopped);
    assert_eq!(stopped.note_offs_emitted, 1);
    assert_eq!(
        cleanup[0],
        HardwareMidiMessage::NoteOff {
            channel: 2,
            pitch: 67,
            velocity: 0,
            sample_offset: 0,
        }
    );

    // Next callback resumes cleanly into Active status from reconnect().
    let resumed = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
    assert!(!resumed.priority_stop_handled);
    assert_eq!(resumed.status, HardwareRouteStatus::Active);

    let _ = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
}

#[test]
fn send_overrun_and_full_rings_never_drop_blocks_on_rt_or_leak_send_pool() {
    let drop_counter = Arc::new(AtomicUsize::new(0));
    let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
    let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
    let mut cfg = effect_config(send, ret, true);
    cfg.slot_capacity = 2;
    let (mut control, mut callback, mut device_io) =
        HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drop_counter)))
            .expect("create pair")
            .split();

    let send_frames = [[0.5f32, -0.5f32]; 32];
    let mut return_out = [[0.0f32; 2]; 32];

    // Fill `to_hardware` (capacity 2) and force additional overruns + control pumps.
    for _ in 0..6 {
        let _ = callback.exchange_stereo_frames(&send_frames, &mut return_out);
        let _ = control.pump_retired_to_callback();
    }
    assert_eq!(
        drop_counter.load(Ordering::Acquire),
        0,
        "no HardwareAudioBlock may drop on the RT callback thread during overruns"
    );
    assert!(control.diagnostics().send_overruns >= 4);

    // Drain hardware side and verify every send slot is still alive and reusable.
    let mut drained = 0usize;
    while device_io.process_synthetic_loopback(|send, ret| {
        ret.left[..send.frame_count].copy_from_slice(&send.left[..send.frame_count]);
        ret.right[..send.frame_count].copy_from_slice(&send.right[..send.frame_count]);
    }) {
        drained += 1;
    }
    assert_eq!(drained, 2);
    let resumed = callback.exchange_stereo_frames(&send_frames, &mut return_out);
    assert!(resumed.sent_to_hardware);
    assert!(resumed.received_from_hardware);
    assert_eq!(drop_counter.load(Ordering::Acquire), 0);

    // Control reclamation must drop 100% of send and return blocks strictly off-callback.
    let report = control.reclaim(
        callback.retire_for_control(),
        device_io.retire_for_control(),
    );
    assert_eq!(report.reclaimed_send_blocks, 2);
    assert_eq!(report.reclaimed_return_blocks, 2);
    assert_eq!(drop_counter.load(Ordering::Acquire), 4);
}
