use super::*;

#[test]
fn rolling_history_keeps_exact_latest_window_in_chronological_order_across_wraparound() {
    // 60 seconds at 8 kHz = 480_000 frames; write 65 seconds (520_000 frames) of known ramp!
    let rate = 8_000_u32;
    let window_secs = ROLLING_WINDOW_SECONDS;
    let capacity = (rate * window_secs) as usize;
    let total = capacity + (rate * 5) as usize;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Main).unwrap();
    let mut history = RollingHistory::new(rate, window_secs).unwrap();

    // Short history (< 60s) keeps only actual captured frames.
    let mut first_block = [[0.0_f32; 2]; 256];
    for (i, frame) in first_block.iter_mut().enumerate() {
        let v = i as f32;
        *frame = [v, -v];
    }
    callback.begin(256, Some(1), rate);
    callback.observe_main(&first_block);
    callback.finish(true);
    assert_eq!(history.drain(&mut reader), 256);
    let short = history.snapshot();
    assert_eq!(short.frames.len(), 256);
    assert_eq!(short.frames[0], [0.0, 0.0]);
    assert_eq!(short.frames[255], [255.0, -255.0]);

    // Feed remaining frames past 60s to exercise full circular wraparound.
    let mut produced = 256_usize;
    let mut block = [[0.0_f32; 2]; 256];
    while produced < total {
        let n = (total - produced).min(256);
        for (i, frame) in block[..n].iter_mut().enumerate() {
            let v = (produced + i) as f32;
            *frame = [v, -v];
        }
        callback.begin(n, Some(1), rate);
        callback.observe_main(&block[..n]);
        callback.finish(true);
        produced += n;
        if produced.is_multiple_of(256 * 16) || produced == total {
            history.drain(&mut reader);
        }
    }
    let kept = history.snapshot();
    assert_eq!(kept.frames.len(), capacity);
    assert_eq!(kept.dropped_blocks, 0);
    let expected_first = (total - capacity) as f32;
    assert_eq!(kept.frames[0], [expected_first, -expected_first]);
    let expected_last = (total - 1) as f32;
    assert_eq!(kept.frames[capacity - 1], [expected_last, -expected_last]);
    // Spot-check monotonicity across the entire 60-second wraparound snapshot.
    assert!(
        kept.frames
            .windows(2)
            .all(|w| w[1][0] == w[0][0] + 1.0 && w[1][1] == -w[1][0])
    );

    // Continued rolling capture does not overwrite the already-kept snapshot.
    let after_block = [[999_999.0_f32, -999_999.0]; 128];
    callback.begin(128, Some(1), rate);
    callback.observe_main(&after_block);
    callback.finish(true);
    history.drain(&mut reader);
    assert_eq!(kept.frames[capacity - 1], [expected_last, -expected_last]);
}

#[test]
fn isolated_history_keeps_silence_and_sums_overlaps_only_on_completed_spans() {
    let rate = 48_000;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Track(7)).unwrap();
    let mut history = RollingHistory::new(rate, 1).unwrap();
    for second in [None, Some(0), Some(2)] {
        callback.begin(4, Some(1), rate);
        callback.observe_track(ProjectSignal::Track(7), 0, &[[0.25; 2]; 2]);
        callback.observe_track(ProjectSignal::Track(7), 0, &[[0.5; 2]; 2]);
        callback.observe_track(ProjectSignal::Master, 0, &[[9.0; 2]; 2]);
        if let Some(offset) = second {
            callback.observe_track(ProjectSignal::Master, offset, &[[9.0; 2]; 2]);
        }
        callback.finish(true);
    }
    callback.begin(2, Some(1), rate);
    callback.observe_track(ProjectSignal::Master, 0, &[[9.0; 2]; 2]);
    callback.finish(true);
    assert_eq!(history.drain(&mut reader), 6);
    let kept = history.snapshot();
    assert_eq!(kept.frames[..2], [[0.75; 2]; 2]);
    assert_eq!(kept.frames[2..], [[0.0; 2]; 4]);
    assert_eq!(kept.dropped_blocks, 2);
}

#[test]
fn losses_before_first_drain_belong_to_their_source_epoch() {
    let rate = 48_000;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Main).unwrap();
    let mut history = RollingHistory::new(rate, 1).unwrap();
    for generation in 1..=2 {
        if generation > 1 {
            control.set_source(generation, RollingSource::Main).unwrap();
        }
        callback.begin(1, Some(generation), rate);
        callback.observe_main(&[[0.25; 2]]);
        callback.finish(true);
        for _ in 0..generation {
            callback.begin(1, Some(generation), rate);
            callback.discard_stage();
        }
        assert_eq!(history.drain(&mut reader), 1);
        assert_eq!(history.snapshot().dropped_blocks, generation);
    }
    assert_eq!(reader.dropped_blocks(), 3);
}

#[test]
fn unfinished_and_rejected_packets_never_reach_history_or_exhaust_storage() {
    let rate = 48_000;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Main).unwrap();
    let mut history = RollingHistory::new(rate, 1).unwrap();
    callback.begin(1, Some(1), rate);
    callback.observe_main(&[[1.0; 2]]);
    callback.finish(true);
    assert_eq!(history.drain(&mut reader), 1);
    for i in 0..PACKETS * 2 {
        callback.begin(1, Some(1), rate);
        assert!(callback.wants_main());
        callback.observe_main(&[[if i % 4 == 0 { f32::NAN } else { 9.0 }; 2]]);
        match i % 4 {
            0 => callback.finish(true),
            1 => callback.finish(false),
            2 => callback.discard_stage(),
            _ => {} // Simulate an interrupted block with no finish.
        }
    }
    callback.begin(1, Some(1), rate);
    callback.observe_main(&[[2.0; 2]]);
    callback.finish(true);
    assert_eq!(history.drain(&mut reader), 1);
    let snapshot = history.snapshot();
    assert_eq!(snapshot.frames, [[1.0; 2], [2.0; 2]]);
    assert_eq!(snapshot.dropped_blocks, (PACKETS * 2) as u64);
}

#[test]
fn full_switch_queue_cannot_lose_stop_or_admit_an_early_restart() {
    let rate = 48_000;
    let (mut control, mut callback) = channel(rate);
    let reader = control.start(1, RollingSource::Main).unwrap();
    for id in 0..SOURCE_COMMANDS {
        control
            .set_source(1, RollingSource::Track(id as u64))
            .unwrap();
    }
    assert!(control.set_source(1, RollingSource::Main).is_err());
    control.stop();
    control.stop();
    assert!(control.start(1, RollingSource::Main).is_err());
    callback.begin(1, Some(1), rate);
    control.reclaim();
    assert!(!control.is_active());
    assert!(reader.is_disconnected());
    let reader = control.start(1, RollingSource::Main).unwrap();
    drop(reader);
    callback.begin(1, Some(1), rate);
    control.reclaim();
    assert!(!control.is_active());
}

#[test]
fn isolation_source_switch_and_project_change_reset_history_without_cross_bleed() {
    let rate = 48_000_u32;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Main).unwrap();
    let mut history = RollingHistory::new(rate, 2).unwrap();

    // Capture Main audio (value 1.0).
    callback.begin(64, Some(1), rate);
    callback.observe_main(&[[1.0, 1.0]; 64]);
    callback.finish(true);
    history.drain(&mut reader);
    assert_eq!(history.buffered_frames(), 64);
    assert_eq!(history.source(), RollingSource::Main);

    // Toggle isolation onto track 7 -> earlier mixed Main audio is excluded!
    assert_eq!(history.epoch(), reader.initial_epoch());
    let next_epoch = control.set_source(1, RollingSource::Track(7)).unwrap();
    assert_ne!(history.epoch(), next_epoch);
    callback.begin(64, Some(1), rate);
    assert_eq!(callback.track_target(), Some(7));
    // Unrelated track 9 is ignored; track 7 is captured.
    callback.observe_track(ProjectSignal::Track(9), 0, &[[9.0, 9.0]; 64]);
    callback.observe_track(ProjectSignal::Track(7), 0, &[[0.25, -0.25]; 64]);
    callback.observe_track(ProjectSignal::Master, 0, &[[9.25, 8.75]; 64]);
    callback.finish(true);
    history.drain(&mut reader);
    assert_eq!(history.epoch(), next_epoch);
    let isolated = history.snapshot();
    assert_eq!(isolated.source, RollingSource::Track(7));
    assert_eq!(isolated.frames.len(), 64);
    assert!(isolated.frames.iter().all(|f| *f == [0.25, -0.25]));

    // Project generation change (1 -> 2) clears previous project's isolated audio cleanly!
    control.set_source(2, RollingSource::Main).unwrap();
    callback.begin(32, Some(2), rate);
    callback.observe_main(&[[0.5, 0.5]; 32]);
    callback.finish(true);
    history.drain(&mut reader);
    let next_proj = history.snapshot();
    assert_eq!(next_proj.project_generation, 2);
    assert_eq!(next_proj.frames.len(), 32);
    assert!(next_proj.frames.iter().all(|f| *f == [0.5, 0.5]));

    // Stop & reclaim returns the session cleanly to control.
    control.stop();
    callback.begin(32, Some(2), rate);
    control.reclaim();
    assert!(!control.is_active());
}

#[test]
fn kept_snapshot_writes_valid_f32_stereo_wav_file() {
    let mut snap = RollingSnapshot {
        source: RollingSource::Track(42),
        project_generation: 3,
        sample_rate: 48_000,
        frames: vec![[0.25, -0.5]; 8193],
        dropped_blocks: 0,
    };
    let dir = crate::test_temp::TestTempDir::uncreated("hex-rolling-wav");
    snap.sample_rate = 0;
    assert!(snap.write_wav(dir.path()).is_err());
    snap.sample_rate = 48_000;
    snap.frames[8192] = [f32::NAN, 0.0];
    assert!(snap.write_wav(dir.path()).is_err());
    assert!(!dir.path().exists());
    snap.frames[8192] = [-0.0, 1.25];
    let take = snap.write_wav(dir.path()).unwrap();
    assert_eq!(take.frames, 8193);
    assert_eq!(take.sample_rate, 48_000);
    assert_eq!(take.source, Source::Track(42));
    let bytes = std::fs::read(&take.path).unwrap();
    assert_eq!(bytes.len(), 44 + 8193 * 8);
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(&bytes[40..44], &(8193u32 * 8).to_le_bytes());
    for (bytes, sample) in bytes[44..].chunks_exact(4).zip(snap.frames.as_flattened()) {
        assert_eq!(bytes, sample.to_le_bytes());
    }
    assert!(snap.write_wav(dir.path()).is_err());
    assert_eq!(std::fs::read(&take.path).unwrap(), bytes);
}

#[test]
fn high_rate_small_packets_fit_between_collector_polls() {
    let rate = 192_000;
    let (mut control, mut callback) = channel(rate);
    let mut reader = control.start(1, RollingSource::Main).unwrap();
    let mut history = RollingHistory::new(rate, 1).unwrap();
    for frames in [32, 32, 32, 256, 256] {
        let packets = (reader.poll_interval().as_nanos() * u128::from(rate))
            .div_ceil(1_000_000_000 * frames as u128) as usize;
        assert!((1..=PACKETS / 2).contains(&packets));
        for _ in 0..packets {
            callback.begin(frames, Some(1), rate);
            callback.observe_main(&[[0.0; 2]; FRAMES][..frames]);
            callback.finish(true);
        }
        assert_eq!(history.drain(&mut reader), frames * packets);
        assert_eq!(reader.dropped_blocks(), 0);
    }
    assert_eq!(reader.poll_interval(), std::time::Duration::from_millis(15));
}
