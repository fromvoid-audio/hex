use super::*;
fn target() -> Target {
    Target {
        track_id: 1,
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: 0,
        canonical_revision: 2,
        audio_revision: 3,
        recording_epoch: 1,
        transport_epoch: 1,
        gesture_serial: 1,
        sample_rate: 48000,
    }
}
fn clock(frame: u64, delay: u64) -> Clock {
    Clock {
        performance_frame: frame,
        content_frame: frame + 100,
        delivery_delay: delay,
        loop_pass: 0,
    }
}
#[test]
fn only_written_compensated_samples_ack_values_and_release() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.25).unwrap();
    assert_eq!(
        callback.prepare(|_| Ok(clock(0, 7))),
        Some((1, hex_engine::MixerRecordingControl::Gain, 0.25))
    );
    assert!(control.try_receipt().is_none());
    callback.finish_quantum(7, true);
    assert!(control.try_receipt().is_none());
    callback.finish_quantum(8, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Applied {
            gain: 0.25,
            sequence: 1,
            performance_frame: 0,
            content_frame: 100,
            ..
        })
    ));
    control.release().unwrap();
    assert_eq!(callback.prepare(|_| Ok(clock(8, 7))), None);
    callback.finish_quantum(15, true);
    assert_eq!(control.target(), Some(target()));
    callback.finish_quantum(16, true);
    assert!(control.try_receipt().is_none());
    callback.finish_quantum(254, true);
    assert!(control.try_receipt().is_none());
    callback.finish_quantum(255, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Finished {
            performance_frame: 8,
            content_frame: 108,
            ..
        })
    ));
    assert!(control.target().is_none());
}
#[test]
fn latest_boundary_value_wins_and_unwritten_or_cancelled_takes_never_commit() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.1).unwrap();
    control.change(0.8).unwrap();
    assert_eq!(
        callback.prepare(|_| Ok(clock(10, 0))),
        Some((1, hex_engine::MixerRecordingControl::Gain, 0.8))
    );
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(control.try_receipt().is_none());
    callback.finish_quantum(20, false);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { sequence: 2, .. })
    ));
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    control.begin(target(), 0.5).unwrap();
    callback.abort(AbortReason::TransportChanged); // Includes a not-yet-consumed Begin.
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted { .. })
    ));
    assert!(control.target().is_none());
}
#[test]
fn terminal_reservation_survives_full_undrained_normal_prefix() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.5).unwrap();
    for _ in 1..IN_FLIGHT {
        control.change(1.0).unwrap();
    }
    assert!(control.change(1.5).is_err());
    control.release().unwrap();
    assert_eq!(callback.prepare(|_| Ok(clock(0, 0))), None);
    callback.finish_quantum(16, true);
    callback.finish_quantum(240, true);
    let mut superseded = 0;
    let mut finished = 0;
    while let Some(receipt) = control.try_receipt() {
        match receipt {
            Receipt::Superseded { .. } => superseded += 1,
            Receipt::Finished { .. } => finished += 1,
            _ => panic!("no sample carried a value in this empty gesture"),
        }
    }
    assert_eq!((superseded, finished), (IN_FLIGHT, 1));
    assert!(!callback.receipt_fault);
    assert!(control.target().is_none());
}
#[test]
fn reset_discards_in_flight_delivery_markers_without_acknowledging_them() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.4).unwrap();
    callback.prepare(|_| Ok(clock(0, 100)));
    callback.finish_quantum(16, true);
    assert!(control.try_receipt().is_none());
    callback.prepare(|_| Err(AbortReason::SourceChanged));
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::SourceChanged,
            ..
        })
    ));
    callback.finish_quantum(200, true);
    assert!(control.try_receipt().is_none());
    for gain in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
        assert!(control.begin(target(), gain).is_err());
    }
}

#[test]
fn abort_drains_late_old_commands_before_admitting_a_new_take() {
    check_late_change(|callback| {
        callback.prepare(|_| Err(AbortReason::TransportChanged));
    });
    // A declicked Stop invalidates at both fade start and fade end.
    check_late_change(|callback| callback.abort(AbortReason::TransportChanged));
}

fn check_late_change(drain: impl FnOnce(&mut Callback)) {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.5).unwrap();
    callback.prepare(|_| Ok(clock(0, 0)));
    callback.finish_quantum(16, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Applied { .. })
    ));
    callback.abort(AbortReason::TransportChanged);
    // Producer has not observed the terminal yet and may still submit one value.
    control.change(0.75).unwrap();
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted { .. })
    ));
    assert!(control.begin(target(), 1.0).is_err());
    #[cfg(feature = "allocation-probe")]
    {
        let counts = allocation_counter::measure(|| drain(&mut callback));
        assert_eq!((counts.count_total, counts.bytes_total), (0, 0));
        assert_eq!((counts.count_current, counts.bytes_current), (0, 0));
    }
    #[cfg(not(feature = "allocation-probe"))]
    drain(&mut callback);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(control.try_receipt().is_none());
    control.begin(target(), 1.0).unwrap();
    callback.prepare(|_| Ok(clock(16, 0)));
    callback.finish_quantum(32, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Applied { gain: 1.0, .. })
    ));
    assert!(!callback.receipt_fault);
}

#[test]
fn delivery_clock_overflow_releases_the_in_hand_value_credit_before_abort() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.5).unwrap();
    callback.prepare(|_| {
        Ok(Clock {
            performance_frame: u64::MAX - 5,
            content_frame: 100,
            delivery_delay: 7,
            loop_pass: 0,
        })
    });
    callback.finish_quantum(u64::MAX, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::ClockExhausted,
            ..
        })
    ));
    assert!(control.target().is_none());
    control
        .begin(
            Target {
                gesture_serial: 2,
                ..target()
            },
            1.0,
        )
        .unwrap();
    callback.prepare(|_| Ok(clock(0, 0)));
    callback.finish_quantum(16, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Applied { gain: 1.0, .. })
    ));
    assert!(!callback.receipt_fault);
}

#[test]
fn split_admission_rolls_back_enqueue_failure_and_stale_terminal_cannot_release_new_take() {
    let status = std::sync::Arc::new(crate::prepared::Status::default());
    // The factory's split marker is set by the split boundary; this fixture
    // exercises the same measured Status without cloning an endpoint.
    status.set_split_for_test();
    let (mut control, mut callback) = channel();
    control.bind_status(status.clone());
    for _ in 0..CAPACITY {
        control
            .commands
            .push(Command {
                target: target(),
                sequence: 0,
                kind: Kind::Cancel,
            })
            .ok()
            .unwrap();
    }
    assert!(control.begin(target(), 0.5).is_err());
    assert!(control.target().is_none());
    assert!(status.publication_reserve_for_test());
    status.publication_clear_for_test();
    while callback.commands.pop().is_ok() {}
    control.begin(target(), 0.5).unwrap();
    let old = target();
    callback
        .receipts
        .push(Receipt::Aborted {
            target: old,
            reason: AbortReason::Cancelled,
        })
        .unwrap();
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Aborted { .. })
    ));
    let mut next = old;
    next.recording_epoch += 1;
    // A real previous receipt must drain the outstanding Begin reservation.
    callback
        .receipts
        .push(Receipt::Superseded {
            target: old,
            sequence: 1,
        })
        .unwrap();
    control.try_receipt().unwrap();
    control.begin(next, 0.5).unwrap();
    callback
        .receipts
        .push(Receipt::Aborted {
            target: old,
            reason: AbortReason::Cancelled,
        })
        .unwrap();
    control.try_receipt().unwrap();
    assert_eq!(control.target(), Some(next));
    assert!(!status.publication_reserve_for_test());
    callback
        .receipts
        .push(Receipt::Aborted {
            target: next,
            reason: AbortReason::Cancelled,
        })
        .unwrap();
    control.try_receipt().unwrap();
    assert!(status.publication_reserve_for_test());
}

#[test]
fn multi_slot_touch_latch_mute_and_owner_flush_seal_cleanly_at_exact_clock() {
    let status = std::sync::Arc::new(crate::prepared::Status::default());
    status.set_split_for_test();
    let (mut control, mut callback) = channel();
    control.bind_status(status.clone());

    let t1_gain = Target {
        track_id: 1,
        control: hex_engine::MixerRecordingControl::Gain,
        gesture_serial: 1,
        ..target()
    };
    let t1_balance = Target {
        track_id: 1,
        control: hex_engine::MixerRecordingControl::Balance,
        gesture_serial: 2,
        ..target()
    };
    let t1_mute = Target {
        track_id: 1,
        control: hex_engine::MixerRecordingControl::Mute,
        gesture_serial: 3,
        ..target()
    };
    let t2_gain = Target {
        track_id: 2,
        control: hex_engine::MixerRecordingControl::Gain,
        gesture_serial: 4,
        ..target()
    };

    control
        .begin_with_release(t1_gain, 0.5, ReleaseMode::Rejoin)
        .unwrap();
    control
        .begin_with_release(t1_balance, -0.5, ReleaseMode::HoldLatch)
        .unwrap();
    control
        .begin_with_release(t1_mute, 1.0, ReleaseMode::HoldLatch)
        .unwrap();
    control
        .begin_with_release(t2_gain, 1.25, ReleaseMode::HoldLatch)
        .unwrap();
    assert_eq!(control.active_count(), 4);
    assert!(!status.publication_reserve_for_test());

    let prepared = callback.prepare_slots(|_| Ok(clock(0, 0)));
    assert_eq!(prepared.iter().count(), 4);
    callback.finish_quantum(16, true);
    let mut applied = 0usize;
    while let Some(receipt) = control.try_receipt() {
        assert!(matches!(receipt, Receipt::Applied { .. }));
        applied += 1;
    }
    assert_eq!(applied, 4);

    // Release all 4: Touch Gain finishes after rejoin window; Latch slots hold.
    control.release_for(t1_gain).unwrap();
    control.release_for(t1_balance).unwrap();
    control.release_for(t1_mute).unwrap();
    control.release_for(t2_gain).unwrap();
    assert!(control.is_latched(t1_balance));
    assert!(control.is_latched(t1_mute));
    assert!(control.is_latched(t2_gain));

    let prepared = callback.prepare_slots(|_| Ok(clock(16, 0)));
    assert!(prepared.iter().any(|a| matches!(
        a,
        PreparedAction::Release {
            track_id: 1,
            control: hex_engine::MixerRecordingControl::Gain
        }
    )));
    assert!(prepared.iter().any(|a| matches!(
        a,
        PreparedAction::Set {
            track_id: 1,
            control: hex_engine::MixerRecordingControl::Mute,
            value,
            release: ReleaseMode::HoldLatch,
        } if (value - 1.0).abs() < 1e-6
    )));
    callback.finish_quantum(300, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Finished {
            target,
            performance_frame: 16,
            content_frame: 116,
            ..
        }) if target == t1_gain
    ));
    assert!(control.try_receipt().is_none());
    assert_eq!(control.active_count(), 3);

    // Re-grab latched Track 1 Balance while Track 1 Mute & Track 2 Gain stay latched.
    control.change_for(t1_balance, 0.75).unwrap();
    assert!(!control.is_latched(t1_balance));
    let _ = callback.prepare_slots(|_| Ok(clock(300, 0)));
    callback.finish_quantum(320, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Applied {
            target,
            gain,
            performance_frame: 300,
            ..
        }) if target == t1_balance && (gain - 0.75).abs() < 1e-6
    ));

    // FlushOwner(1) seals Track 1 Balance and Mute at frame 320 without disturbing Track 2 Gain.
    control.flush_owner(1).unwrap();
    let _ = callback.prepare_slots(|_| Ok(clock(320, 0)));
    callback.finish_quantum(340, true);
    let mut finished_t1 = Vec::new();
    while let Some(receipt) = control.try_receipt() {
        match receipt {
            Receipt::Finished {
                target,
                performance_frame: 320,
                content_frame: 420,
                ..
            } => finished_t1.push(target),
            other => panic!("unexpected receipt: {other:?}"),
        }
    }
    assert_eq!(finished_t1.len(), 2);
    assert!(finished_t1.contains(&t1_balance));
    assert!(finished_t1.contains(&t1_mute));
    assert_eq!(control.active_count(), 1);
    assert!(!status.publication_reserve_for_test());

    // FlushAll seals Track 2 Gain and releases publication admission.
    control.flush_all().unwrap();
    let _ = callback.prepare_slots(|_| Ok(clock(340, 0)));
    callback.finish_quantum(360, true);
    assert!(matches!(
        control.try_receipt(),
        Some(Receipt::Finished {
            target,
            performance_frame: 340,
            content_frame: 440,
            ..
        }) if target == t2_gain
    ));
    assert_eq!(control.active_count(), 0);
    assert!(status.publication_reserve_for_test());
    assert!(!callback.receipt_fault);
}

#[test]
fn multi_slot_capacity_32_coordinated_flush_and_zero_callback_allocations() {
    let (mut control, mut callback) = channel();
    for i in 0..MAX_CONCURRENT_TARGETS {
        let t = Target {
            track_id: (i + 1) as u64,
            control: if i % 2 == 0 {
                hex_engine::MixerRecordingControl::Gain
            } else {
                hex_engine::MixerRecordingControl::Mute
            },
            gesture_serial: (i + 1) as u64,
            ..target()
        };
        control
            .begin_with_release(t, 0.5, ReleaseMode::HoldLatch)
            .unwrap();
    }
    assert_eq!(control.active_count(), MAX_CONCURRENT_TARGETS);
    let overflow = Target {
        track_id: (MAX_CONCURRENT_TARGETS + 1) as u64,
        control: hex_engine::MixerRecordingControl::Gain,
        gesture_serial: (MAX_CONCURRENT_TARGETS + 1) as u64,
        ..target()
    };
    assert!(
        control
            .begin_with_release(overflow, 0.5, ReleaseMode::HoldLatch)
            .is_err()
    );

    let run_callback_scope = |cb: &mut Callback| {
        let prepared = cb.prepare_slots(|_| Ok(clock(0, 0)));
        assert_eq!(prepared.iter().count(), MAX_CONCURRENT_TARGETS);
        cb.finish_quantum(16, true);
    };
    #[cfg(feature = "allocation-probe")]
    {
        let counts = allocation_counter::measure(|| run_callback_scope(&mut callback));
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    run_callback_scope(&mut callback);

    let mut applied = 0usize;
    while let Some(r) = control.try_receipt() {
        assert!(matches!(r, Receipt::Applied { .. }));
        applied += 1;
    }
    assert_eq!(applied, MAX_CONCURRENT_TARGETS);

    // Without FlushAll, try_coordinated_flush returns false and preserves slots.
    assert!(!callback.try_coordinated_flush(|_| Ok(clock(16, 0))));

    // Queue coordinated FlushAll and measure zero allocations on callback flush.
    control.flush_all().unwrap();
    #[cfg(feature = "allocation-probe")]
    {
        let counts = allocation_counter::measure(|| {
            assert!(callback.try_coordinated_flush(|_| Ok(clock(16, 0))));
        });
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    assert!(callback.try_coordinated_flush(|_| Ok(clock(16, 0))));

    let mut finished = 0usize;
    while let Some(r) = control.try_receipt() {
        assert!(matches!(
            r,
            Receipt::Finished {
                performance_frame: 16,
                content_frame: 116,
                ..
            }
        ));
        finished += 1;
    }
    assert_eq!(finished, MAX_CONCURRENT_TARGETS);
    assert_eq!(control.active_count(), 0);
    assert!(!callback.receipt_fault);
}

#[test]
fn full_take_preserves_the_last_applied_value_and_can_finish() {
    let (mut control, mut callback) = channel();
    let target = target();
    control.begin(target, 0.5).unwrap();
    // Drain every application so only the take length can limit admission.
    for sequence in 1..=MAX_TAKE_EVENTS {
        let gain = if sequence % 2 == 0 { 1.5 } else { 0.5 };
        if sequence > 1 {
            control.change_for(target, gain).unwrap();
        }
        let frame = sequence - 1;
        assert_eq!(
            callback.prepare(|_| Ok(clock(frame, 0))),
            Some((target.track_id, target.control, gain))
        );
        callback.finish_quantum(sequence, true);
        assert_eq!(
            control.try_receipt(),
            Some(Receipt::Applied {
                target,
                sequence,
                gain,
                performance_frame: frame,
                content_frame: frame + 100,
                loop_pass: 0,
            })
        );
    }
    assert_eq!(
        control.change_for(target, 0.75),
        Err("gain take is full; release to save it")
    );
    assert!(control.credits.is_empty());
    control.release_for(target).unwrap();
    assert_eq!(
        control.change_for(target, 0.25),
        Err("gain recording is finishing")
    );
    let end = MAX_TAKE_EVENTS;
    assert_eq!(callback.prepare(|_| Ok(clock(end, 0))), None);
    callback.finish_quantum(end + 240, true);
    assert_eq!(
        control.try_receipt(),
        Some(Receipt::Finished {
            target,
            performance_frame: end,
            content_frame: end + 100,
            loop_pass: 0,
        })
    );
    assert!(control.try_receipt().is_none());
    assert!(control.credits.is_empty());
    assert_eq!(control.active_count(), 0);
}

#[test]
fn invalid_mixer_values_never_consume_a_change_or_credit() {
    use hex_engine::MixerRecordingControl::{Balance, Gain, Mute, Send};
    for (kind, min, max) in [
        (Gain, 0.0, 2.0),
        (Balance, -1.0, 1.0),
        (Mute, 0.0, 1.0),
        (Send(2), 0.0, 2.0),
    ] {
        let (mut control, mut callback) = channel();
        let target = Target {
            control: kind,
            ..target()
        };
        control.begin(target, min).unwrap();
        for bad in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            min - 0.01,
            max + 0.01,
        ] {
            assert!(
                control.change_for(target, bad).is_err(),
                "{kind:?} accepted {bad}"
            );
        }
        control.change_for(target, max).unwrap();
        assert_eq!(callback.prepare(|_| Ok(clock(0, 0))), Some((1, kind, max)));
        callback.finish_quantum(1, true);
        assert_eq!(
            control.try_receipt(),
            Some(Receipt::Superseded {
                target,
                sequence: 1
            })
        );
        assert!(
            matches!(control.try_receipt(), Some(Receipt::Applied {sequence: 2, gain, ..}) if gain == max)
        );
        assert!(control.credits.is_empty());
    }
}

#[test]
fn rejected_begin_during_coordinated_stop_retires_the_control_slot() {
    let (mut control, mut callback) = channel();
    control.begin(target(), 0.25).unwrap();
    control.change(0.5).unwrap();
    control.flush_all().unwrap();
    let flush = |callback: &mut Callback| {
        assert!(callback.try_coordinated_flush(|_| Err(AbortReason::SourceChanged)));
    };
    #[cfg(feature = "allocation-probe")]
    {
        let stats = allocation_counter::measure(|| flush(&mut callback));
        assert_eq!((stats.count_total, stats.bytes_total), (0, 0));
        assert_eq!((stats.count_current, stats.bytes_current), (0, 0));
    }
    #[cfg(not(feature = "allocation-probe"))]
    flush(&mut callback);

    let mut aborted = 0;
    while let Some(receipt) = control.try_receipt() {
        match receipt {
            Receipt::Aborted {
                reason: AbortReason::SourceChanged,
                ..
            } => aborted += 1,
            Receipt::Superseded { .. } => {}
            other => panic!("unexpected receipt: {other:?}"),
        }
    }
    assert_eq!(aborted, 1);
    assert_eq!(control.active_count(), 0);
    control.begin(target(), 0.75).unwrap();
}

#[test]
fn mute_monitor_does_not_take_over_gain_gestures_or_their_receipts() {
    let (mut control, mut callback) = channel();
    let mute = Target {
        control: hex_engine::MixerRecordingControl::Mute,
        ..target()
    };
    control.monitor_mute(mute, true).unwrap();
    let unrelated = Target {
        audio_revision: mute.audio_revision + 1,
        ..mute
    };
    assert_eq!(
        control.monitor_mute(unrelated, false),
        Err("mute monitoring source changed")
    );
    assert!(control.target().is_none());
    control.begin(target(), 0.5).unwrap();
    control.monitor_mute(mute, false).unwrap();
    control.change(0.75).unwrap();
    let updates = callback.prepare_slots(|_| Ok(clock(0, 0)));
    assert_eq!(updates.iter().count(), 2);
    callback.finish_quantum(16, true);
    control.retire_monitors();
    assert_eq!(control.target(), Some(target()));
    assert!(
        matches!(control.try_receipt(), Some(Receipt::Superseded { target: t, .. }) if t == target())
    );
    assert!(
        matches!(control.try_receipt(), Some(Receipt::Applied { target: t, gain: 0.75, .. }) if t == target())
    );
    control.flush_all().unwrap();
    assert!(callback.try_coordinated_flush(|_| Ok(clock(16, 0))));
    assert!(
        matches!(control.try_receipt(), Some(Receipt::Finished { target: t, .. }) if t == target())
    );
    control.retire_monitors();
    assert_eq!(control.active_count(), 0);
    control.monitor_mute(mute, true).unwrap();
    callback.prepare_slots(|_| Err(AbortReason::SourceChanged));
    control.retire_monitors();
    assert_eq!(control.active_count(), 0);
}
