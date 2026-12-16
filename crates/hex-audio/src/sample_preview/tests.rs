use super::*;
use std::sync::{
    Arc,
    atomic::Ordering::{Acquire, Release},
};

fn pcm(value: f32, frames: usize) -> Audio {
    Audio::new(48_000, vec![[value, -value]; frames]).unwrap()
}

#[test]
fn windows_render_contiguously_and_recover_from_underflow() {
    let (mut control, mut callback) = channel(48_000);
    let token = control.request().unwrap();
    control.begin_windows(token, 2, 9).unwrap();
    control.publish_window(token, 2, pcm(0.25, 3)).unwrap();
    callback.begin_block(false);
    control.publish_window(token, 5, pcm(0.5, 3)).unwrap();
    let mut output = [[0.0; 2]; 4];
    let mut render = || callback.mix(&mut output);
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(&mut render);
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    render();
    assert_eq!(
        output,
        [[0.25, -0.25], [0.25, -0.25], [0.25, -0.25], [0.5, -0.5]]
    );
    assert_eq!(control.snapshot().frame, 6);
    let mut underflow = [[0.0; 2]; 4];
    callback.mix(&mut underflow);
    assert_eq!(underflow, [[0.5, -0.5], [0.5, -0.5], [0.0; 2], [0.0; 2]]);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    assert_eq!(control.snapshot().frame, 8);
    control.reclaim();
    control.publish_window(token, 8, pcm(0.75, 1)).unwrap();
    callback.begin_block(false);
    let mut tail = [[0.0; 2]; 2];
    callback.mix(&mut tail);
    assert_eq!(tail, [[0.75, -0.75], [0.0; 2]]);
    assert_eq!(control.snapshot().phase, Phase::Finished);
    assert!(control.snapshot().started);
    assert_eq!(control.snapshot().frame, 9);
}

#[test]
fn window_backpressure_order_stop_and_retirement_preserve_owners() {
    let (mut control, mut callback) = channel(48_000);
    let token = control.request().unwrap();
    control.begin_windows(token, 0, 3).unwrap();
    control.publish_window(token, 0, pcm(0.25, 1)).unwrap();
    let refused = control.publish_window(token, 1, pcm(0.5, 1)).unwrap_err();
    assert_eq!(refused.reason, WindowRefusalReason::Full);
    assert_eq!(
        control
            .publish_window(token, 2, refused.audio)
            .unwrap_err()
            .reason,
        WindowRefusalReason::Invalid
    );
    callback.begin_block(false);
    control.publish_window(token, 1, pcm(0.5, 1)).unwrap();
    // Fill the retirement ring without relinquishing the active owner.
    for _ in 0..2 {
        callback
            .retired
            .push(Preview {
                generation: 0,
                audio: pcm(0.1, 1),
                position: 0,
                repeat: false,
                sync_beats: None,
                window: None,
            })
            .ok()
            .unwrap();
    }
    let mut output = [[0.0; 2]; 2];
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| callback.mix(&mut output));
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    callback.mix(&mut output);
    assert_eq!(output, [[0.25, -0.25], [0.0; 2]]);
    assert!(callback.active.is_some());
    control.reclaim();
    callback.begin_block(false);
    output.fill([0.0; 2]);
    callback.mix(&mut output);
    assert_eq!(output, [[0.5, -0.5], [0.0; 2]]);
    control.publish_window(token, 2, pcm(0.75, 1)).unwrap();
    control.cancel();
    output.fill([0.0; 2]);
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| {
            callback.mix(&mut output);
            callback.begin_block(false);
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    {
        callback.mix(&mut output);
        callback.begin_block(false);
    }
    assert_eq!(output, [[0.0; 2]; 2]);
    assert_eq!(
        control
            .publish_window(token, 2, pcm(0.75, 1))
            .unwrap_err()
            .reason,
        WindowRefusalReason::Invalid
    );
    let replacement = control.request().unwrap();
    control.begin_windows(replacement, 3, 3).unwrap();
    assert_eq!(control.snapshot().phase, Phase::Finished);
    assert_eq!(control.snapshot().frame, 3);
}

#[test]
fn replacement_window_discards_stale_queue_and_keeps_gain_slew() {
    let (mut control, mut callback) = channel(48_000);
    let old = control.request().unwrap();
    control.begin_windows(old, 0, 4).unwrap();
    control.publish_window(old, 0, pcm(0.5, 2)).unwrap();
    callback.begin_block(false);
    control.publish_window(old, 2, pcm(0.5, 2)).unwrap();
    let current = control.request().unwrap();
    control.begin_windows(current, 4, 8).unwrap();
    assert_eq!(
        control
            .publish_window(current, 4, pcm(1.0, 2))
            .unwrap_err()
            .reason,
        WindowRefusalReason::Full
    );
    callback.begin_block(false); // return both stale owners
    control.reclaim();
    control.publish_window(current, 4, pcm(1.0, 2)).unwrap();
    callback.begin_block(false);
    control.publish_window(current, 6, pcm(1.0, 2)).unwrap();
    control.set_gain(0.0).unwrap();
    let mut output = [[0.0; 2]; 4];
    callback.mix(&mut output);
    for pair in output.windows(2) {
        assert!(
            pair[1][0] < pair[0][0],
            "gain must slew across the window boundary"
        );
    }
    assert_eq!(control.snapshot().phase, Phase::Finished);
}

#[test]
fn window_validation_and_fault_invalidate_queued_audio() {
    let (mut control, mut callback) = channel(48_000);
    let token = control.request().unwrap();
    assert!(control.begin_windows(token, 4, 3).is_err());
    control.begin_windows(token, 0, 5000).unwrap();
    assert_eq!(
        control
            .publish_window(token, 0, pcm(0.5, MAX_WINDOW_FRAMES + 1))
            .unwrap_err()
            .reason,
        WindowRefusalReason::Invalid
    );
    let mut oversized = Vec::with_capacity(MAX_WINDOW_FRAMES + 1);
    oversized.push([0.5, -0.5]);
    let oversized = Audio::new(48_000, oversized).unwrap();
    assert_eq!(
        control
            .publish_window(token, 0, oversized)
            .unwrap_err()
            .reason,
        WindowRefusalReason::Invalid
    );
    control.publish_window(token, 0, pcm(0.5, 2)).unwrap();
    callback.begin_block(false);
    control.publish_window(token, 2, pcm(0.5, 2)).unwrap();
    #[cfg(feature = "allocation-probe")]
    let measured = allocation_counter::measure(|| {
        callback.invalidate_on_fault();
        callback.begin_block(false);
    });
    #[cfg(not(feature = "allocation-probe"))]
    {
        callback.invalidate_on_fault();
        callback.begin_block(false);
    }
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let mut output = [[0.0; 2]; 4];
    callback.mix(&mut output);
    assert_eq!(output, [[0.0; 2]; 4]);
    assert_eq!(
        control
            .publish_window(token, 4, pcm(0.5, 1))
            .unwrap_err()
            .reason,
        WindowRefusalReason::Invalid
    );
    control.reclaim();
    let fresh = control.request().unwrap();
    control.begin_windows(fresh, 4, 5).unwrap();
    control.publish_window(fresh, 4, pcm(0.25, 1)).unwrap();
    callback.begin_block(false);
    callback.mix(&mut output);
    assert_eq!(output[0], [0.25, -0.25]);
}

#[test]
fn loop_audition_wraps_at_the_selected_pcm_boundary_without_allocating() {
    let (mut control, mut callback) = channel(48_000);
    let generation = control.request().unwrap();
    let a = [0.125, -0.25];
    let b = [0.25, 0.375];
    let c = [-0.5, 0.625];
    control
        .publish_loop(generation, Audio::new(48_000, vec![a, b, c]).unwrap())
        .unwrap();
    let mut first = [[0.0; 2]; 2];
    let mut second = [[0.0; 2]; 7];
    let mut render = || {
        callback.begin_block(false);
        callback.mix(&mut first);
        callback.begin_block(false);
        callback.mix(&mut second);
    };
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(&mut render);
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    render();
    assert_eq!(first, [a, b]);
    assert_eq!(second, [c, a, b, c, a, b, c]);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    assert_eq!(control.snapshot().frame, 0);
    control.cancel();
    callback.begin_block(false);
    let mut silent = [[0.0; 2]; 2];
    callback.mix(&mut silent);
    assert_eq!(silent, [[0.0; 2]; 2]);
}

#[test]
fn offset_renders_exact_remaining_pcm_and_finishes_without_replay() {
    let (mut control, mut callback) = channel(48_000);
    let pcm = || Audio::new(48_000, (0..6).map(|i| [i as f32, -(i as f32)]).collect()).unwrap();
    for start in [0, 3, 6] {
        let token = control.request().unwrap();
        control.publish_from(token, pcm(), start).unwrap();
        assert_eq!(control.snapshot().frame, start as u64);
        callback.begin_block(false);
        let mut rendered = [[0.0; 2]; 8];
        callback.mix(&mut rendered);
        for (i, frame) in rendered.iter().take(6 - start).enumerate() {
            assert_eq!(*frame, [(i + start) as f32, -((i + start) as f32)]);
        }
        assert!(rendered[6 - start..].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(control.snapshot().phase, Phase::Finished);
        assert_eq!(control.snapshot().started, start < 6);
        assert_eq!(control.snapshot().frame, 6);
        rendered.fill([0.0; 2]);
        callback.mix(&mut rendered);
        assert_eq!(rendered, [[0.0; 2]; 8]);
        control.reclaim();
    }
    let token = control.request().unwrap();
    assert!(control.publish_from(token, pcm(), 7).is_err());
    control.publish_from(token, pcm(), 3).unwrap();
    callback.begin_block(false);
    callback.mix(&mut [[0.0; 2]; 1]);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    assert_eq!(control.snapshot().frame, 4);
    let newer = control.request().unwrap();
    control.publish_from(token, pcm(), 0).unwrap();
    control.publish_from(newer, pcm(), 5).unwrap();
    control.cancel();
    callback.begin_block(false);
    let mut silence = [[0.0; 2]; 8];
    callback.mix(&mut silence);
    assert_eq!(silence, [[0.0; 2]; 8]);
    assert_eq!(control.snapshot().phase, Phase::Idle);
}

#[test]
fn status_follows_actual_pcm_end_stop_and_stale_decode_without_replay() {
    let (mut control, mut callback) = channel(48_000);
    assert_eq!(control.snapshot().phase, Phase::Idle);
    let first = control.request().unwrap();
    control.publish(first, pcm(0.25, 3)).unwrap();
    assert_eq!(
        control.snapshot(),
        Snapshot {
            started: false,
            generation: first,
            phase: Phase::Preparing,
            frame: 0,
            frames: 3,
        }
    );
    callback.begin_block(false);
    let mut output = [[0.0; 2]; 2];
    callback.mix(&mut output);
    assert_eq!(output, [[0.25, -0.25]; 2]);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    output.fill([0.0; 2]);
    callback.mix(&mut output);
    assert_eq!(output, [[0.25, -0.25], [0.0; 2]]);
    assert_eq!(control.snapshot().phase, Phase::Finished);
    // Completion is observable even before callback ownership can retire.
    for _ in 0..3 {
        output.fill([0.0; 2]);
        callback.mix(&mut output);
        assert_eq!(output, [[0.0; 2]; 2]);
        assert_eq!(control.snapshot().phase, Phase::Finished);
    }
    let next = control.request().unwrap();
    assert_eq!(
        control.snapshot(),
        Snapshot {
            started: false,
            generation: next,
            phase: Phase::Preparing,
            frame: 0,
            frames: 0
        }
    );
    control.publish(first, pcm(0.9, 4)).unwrap();
    control.publish(next, pcm(0.5, 8)).unwrap();
    callback.begin_block(false);
    callback.mix(&mut output);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    control.cancel();
    output.fill([0.0; 2]);
    callback.mix(&mut output);
    assert_eq!(output, [[0.0; 2]; 2]);
    assert_eq!(control.snapshot().phase, Phase::Idle);
    // A decode that finishes after Stop cannot restart the cancelled token.
    control.publish(next, pcm(0.8, 4)).unwrap();
    callback.begin_block(false);
    callback.mix(&mut output);
    assert_eq!(output, [[0.0; 2]; 2]);
    control.shutdown();
    assert_eq!(control.snapshot().phase, Phase::Unavailable);
}

#[test]
fn render_fault_silences_active_preview() {
    use hex_engine::{Project, playback::Playback};
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    let token = control.sample_preview.request().unwrap();
    control.sample_preview.publish(token, pcm(0.5, 20)).unwrap();
    callback.begin_block();
    let mut output = [[0.0; 2]; 2];
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.5, -0.5]; 2]);
    #[cfg(feature = "allocation-probe")]
    let allocations = allocation_counter::measure(|| {
        callback.report_render_fault(Some(&Invalid("injected render failure")), 2);
    });
    #[cfg(not(feature = "allocation-probe"))]
    callback.report_render_fault(Some(&Invalid("injected render failure")), 2);
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Unavailable);
    assert!(control.sample_preview.request().is_err());
    assert!(control.sample_preview.publish(token, pcm(0.8, 4)).is_err());
    output.fill([0.0; 2]);
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 2]);
    let replacement = Playback::new(Project::new(48_000, vec![]).unwrap());
    control.publish(replacement).unwrap();
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 2], "old preview must not resume");
    let fresh = control.sample_preview.request().unwrap();
    control.sample_preview.publish(fresh, pcm(0.25, 4)).unwrap();
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.25, -0.25]; 2]);
}

#[test]
fn render_fault_discards_queued_preview_without_callback_destruction() {
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    let token = control.sample_preview.request().unwrap();
    control.sample_preview.publish(token, pcm(0.5, 8)).unwrap();
    #[cfg(feature = "allocation-probe")]
    let allocations = allocation_counter::measure(|| {
        callback.report_render_fault(Some(&Invalid("injected failure")), 0);
        callback.begin_block();
    });
    #[cfg(not(feature = "allocation-probe"))]
    {
        callback.report_render_fault(Some(&Invalid("injected failure")), 0);
        callback.begin_block();
    }
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let mut output = [[0.0; 2]; 2];
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 2]);
    assert_eq!(control.sample_preview.retired.slots(), 1);
    control.sample_preview.reclaim();
    assert_eq!(control.sample_preview.retired.slots(), 0);
}

#[test]
fn request_racing_a_fault_and_recovery_does_not_revive_old_audio() {
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    let gate = Arc::new(std::sync::Barrier::new(2));
    control.sample_preview.request_gate = Some(gate.clone());
    let status = control.status.clone();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            gate.wait();
            callback.report_render_fault(Some(&Invalid("injected failure")), 0);
            // Model recovery completing before the interrupted request resumes.
            status.render_fault.store(false, Release);
            gate.wait();
        });
        assert!(control.sample_preview.request().is_err());
    });
    control.sample_preview.request_gate = None;
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Idle);
    let token = control.sample_preview.request().unwrap();
    control.sample_preview.publish(token, pcm(0.25, 4)).unwrap();
    callback.begin_block();
    let mut output = [[0.0; 2]; 2];
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.25, -0.25]; 2]);
}

#[test]
fn output_faults_override_playback_status_and_shutdown_stays_unavailable() {
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    let generation = control.sample_preview.request().unwrap();
    control
        .sample_preview
        .publish(generation, pcm(0.5, 8))
        .unwrap();
    callback.begin_block();
    callback.render(&mut [[0.0; 2]; 2]).unwrap();
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Playing);
    control.status.device_fault.store(true, Release);
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Unavailable);
    control.status.device_fault.store(false, Release);
    control.status.render_fault.store(true, Release);
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Unavailable);
    control.status.render_fault.store(false, Release);
    control.request_shutdown();
    assert_eq!(control.sample_preview.snapshot().phase, Phase::Unavailable);
    callback.begin_block();
    control.reclaim();
}

#[test]
fn one_shot_restarts_newest_request_and_retires_finished_pcm() {
    let (mut control, mut callback) = channel(48_000);
    let first = control.request().unwrap();
    control.publish(first, pcm(0.25, 3)).unwrap();
    callback.begin_block(false);
    let mut output = [[0.1; 2]; 2];
    callback.mix(&mut output);
    assert_eq!(output, [[0.35, -0.15]; 2]);
    let newest = control.request().unwrap();
    output.fill([0.0; 2]);
    callback.mix(&mut output);
    assert_eq!(output, [[0.0; 2]; 2], "decode immediately silences old PCM");
    control.publish(first, pcm(0.9, 2)).unwrap();
    control.publish(newest, pcm(0.5, 3)).unwrap();
    callback.begin_block(false);
    callback.mix(&mut output);
    assert_eq!(output, [[0.5, -0.5]; 2]);
    output.fill([0.0; 2]);
    callback.mix(&mut output);
    assert_eq!(output, [[0.5, -0.5], [0.0; 2]]);
    callback.begin_block(false);
    assert!(callback.is_empty());
    control.reclaim();
    assert!(control.retired.is_empty());
}

#[test]
fn saturated_retirement_preserves_pcm_until_control_reclaims_and_latest_wins() {
    let (mut control, mut callback) = channel(48_000);
    // Fill the real return queue, without allowing control reclamation.
    for value in [0.1, 0.2] {
        callback
            .retired
            .push(Preview {
                generation: 0,
                audio: pcm(value, 2),
                position: 0,
                repeat: false,
                sync_beats: None,
                window: None,
            })
            .ok()
            .unwrap();
    }
    let old = control.request().unwrap();
    control.publish(old, pcm(0.3, 4)).unwrap();
    callback.begin_block(false);
    let next = control.request().unwrap();
    control.publish(next, pcm(0.4, 4)).unwrap();
    // Saturate again with callback-owned old PCM and no room to hand back.
    for value in [0.1, 0.2] {
        callback
            .retired
            .push(Preview {
                generation: 0,
                audio: pcm(value, 2),
                position: 0,
                repeat: false,
                sync_beats: None,
                window: None,
            })
            .ok()
            .unwrap();
    }
    callback.begin_block(false);
    let mut output = [[0.0; 2]; 2];
    callback.mix(&mut output);
    assert_eq!(output, [[0.0; 2]; 2]);
    assert!(callback.active.is_some());
    control.reclaim();
    callback.begin_block(false);
    callback.mix(&mut output);
    assert_eq!(output, [[0.4, -0.4]; 2]);
    control.cancel();
    callback.begin_block(true);
    assert!(callback.is_empty());
    control.reclaim();
}

#[test]
fn mismatched_rate_and_cancelled_completions_do_not_play() {
    let (mut control, mut callback) = channel(48_000);
    let token = control.request().unwrap();
    assert!(
        control
            .publish(token, Audio::new(44_100, vec![[0.2; 2]; 2]).unwrap())
            .is_err()
    );
    control.cancel();
    control.publish(token, pcm(0.5, 4)).unwrap();
    callback.begin_block(false);
    assert!(callback.is_empty());
    let later = control.request().unwrap();
    assert!(later > token);
}

#[test]
fn preview_mixes_while_stopped_playing_paused_and_after_project_stop() {
    use hex_engine::{Clip, PlaybackCommand, Project, Track, playback::Playback};
    let audio = Audio::new(48_000, vec![[0.25; 2]]).unwrap();
    let clip = Clip::new(audio, 0, 100, true).unwrap();
    let track = Track::new(vec![clip], 1.0, false).unwrap();
    let project = Arc::new(Project::new(48_000, vec![track]).unwrap());
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    control.publish(Playback::from_shared(project)).unwrap();
    let token = control.sample_preview.request().unwrap();
    // Long enough to outlast the 128-frame Pause fade below.
    control
        .sample_preview
        .publish(token, pcm(0.5, 200))
        .unwrap();
    let mut output = [[0.0; 2]; 2];
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.5, -0.5]; 2]);
    assert_eq!(control.status.position.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.75, -0.25]; 2]);
    assert_eq!(control.status.position.load(Acquire), 2);
    control.command(PlaybackCommand::Pause).unwrap();
    // The queued Pause fades the project out over 128 frames (#4151).
    let mut fade = [[0.0; 2]; 128];
    callback.begin_block();
    callback.render(&mut fade).unwrap();
    assert!(!control.status.playing.load(Acquire));
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.5, -0.5]; 2]);
    assert_eq!(control.status.position.load(Acquire), 130);
    control.stop();
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.5, -0.5]; 2]);
    assert_eq!(control.status.position.load(Acquire), 0);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn live_preview_gain_slews_without_affecting_project_or_restarting_pcm() {
    use hex_engine::{Clip, PlaybackCommand, Project, Track, playback::Playback};
    let audio = Audio::new(48_000, vec![[0.25; 2]]).unwrap();
    let clip = Clip::new(audio, 0, 1_000, true).unwrap();
    let track = Track::new(vec![clip], 1.0, false).unwrap();
    let project = Arc::new(Project::new(48_000, vec![track]).unwrap());
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    control.publish(Playback::from_shared(project)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();

    control.sample_preview.set_gain(0.5).unwrap();
    for invalid in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
        assert!(control.sample_preview.set_gain(invalid).is_err());
    }
    let token = control.sample_preview.request().unwrap();
    control
        .sample_preview
        .publish(token, pcm(0.5, 1_000))
        .unwrap();
    callback.begin_block();
    let mut initial = [[0.0; 2]; 8];
    callback.render(&mut initial).unwrap();
    assert_eq!(initial, [[0.5, 0.0]; 8]);

    control.sample_preview.set_gain(0.0).unwrap();
    let mut fade = [[0.0; 2]; 240];
    for block in fade.chunks_mut(37) {
        callback.begin_block();
        callback.render(block).unwrap();
    }
    assert!(fade[0][0] < 0.5 && fade[0][0] > 0.49);
    assert!(fade.windows(2).all(|frames| frames[0][0] >= frames[1][0]));
    assert_eq!(fade[239], [0.25; 2]);
    assert_eq!(control.status.position.load(Acquire), 248);
    assert_eq!(control.sample_preview.snapshot().frame, 248);
    assert_eq!(control.sample_preview.snapshot().generation, token);

    control.sample_preview.cancel();
    let next = control.sample_preview.request().unwrap();
    control.sample_preview.publish(next, pcm(0.5, 32)).unwrap();
    callback.begin_block();
    callback.render(&mut initial).unwrap();
    assert_eq!(initial, [[0.25; 2]; 8]);
    assert_eq!(control.sample_preview.snapshot().frame, 8);
}

#[test]
fn full_incoming_coalesces_pending_to_latest_and_shutdown_returns_both_owners() {
    let (mut control, mut callback) = channel(48_000);
    for value in [0.1, 0.2, 0.3] {
        let token = control.request().unwrap();
        control.publish_from(token, pcm(value, 3), 2).unwrap();
    }
    assert!(control.pending.is_some());
    callback.begin_block(false); // reject queued 0.1
    control.reclaim(); // admit only latest 0.3
    callback.begin_block(false);
    let mut output = [[0.0; 2]; 1];
    callback.mix(&mut output);
    assert_eq!(output, [[0.3, -0.3]]);
    let token = control.request().unwrap();
    control.publish(token, pcm(0.4, 2)).unwrap();
    control.cancel();
    callback.begin_block(true);
    assert!(callback.is_empty());
    assert_eq!(control.retired.slots(), 2);
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn sample_replacement_completion_and_shutdown_allocate_and_free_nothing() {
    let (mut control, mut callback) = crate::prepared::channel(48_000).unwrap();
    control.sample_preview.set_gain(0.5).unwrap();
    let token = control.sample_preview.request().unwrap();
    control
        .sample_preview
        .publish_from(token, pcm(0.25, 5), 2)
        .unwrap();
    let mut output = [[0.0; 2]; 2];
    let measure = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            measure.count_total,
            measure.bytes_total,
            measure.count_current,
            measure.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(output, [[0.125, -0.125]; 2]);
    control.sample_preview.set_gain(0.0).unwrap();
    let measure = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            measure.count_total,
            measure.bytes_total,
            measure.count_current,
            measure.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(output[0][0] > 0.12 && output[0][0] < 0.125);
    assert_eq!(output[1], [0.0; 2]);
    let token = control.sample_preview.request().unwrap();
    control.sample_preview.publish(token, pcm(0.5, 1)).unwrap();
    let measure = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            measure.count_total,
            measure.bytes_total,
            measure.count_current,
            measure.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(output, [[0.0; 2]; 2]);
    control.reclaim();
    let token = control.sample_preview.request().unwrap();
    control.sample_preview.publish(token, pcm(0.5, 1)).unwrap();
    callback.begin_block();
    control.request_shutdown();
    assert!(control.sample_preview.request().is_err());
    let measure = allocation_counter::measure(|| callback.begin_block());
    assert_eq!(
        (
            measure.count_total,
            measure.bytes_total,
            measure.count_current,
            measure.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(control.status.shutdown_complete.load(Acquire));
    control.reclaim();
}

#[test]
fn synced_preview_follows_variable_beat_steps_and_retires_on_pause() {
    let (mut control, mut callback) = channel(48_000);
    let token = control.request().unwrap();
    let audio = Audio::new(48_000, vec![[0.0; 2], [1.0; 2]]).unwrap();
    control
        .publish_synced(token, audio, 2.try_into().unwrap())
        .unwrap();
    callback.begin_block(false);
    let mut output = [[0.0; 2]; 5];
    let clock = [0, 1, 2, 4, 8].into_iter().map(|n| {
        hex_project::BeatTime::from_ratio(n, 4)
            .ok()
            .map(|b| b.raw())
    });
    callback.mix_synced(&mut output, true, clock);
    assert_eq!(output, [[0.0; 2], [0.25; 2], [0.5; 2], [1.0; 2], [0.0; 2]]);
    assert_eq!(control.snapshot().phase, Phase::Playing);
    callback.mix_synced(&mut output, false, std::iter::empty());
    assert_eq!(control.snapshot().phase, Phase::Finished);
    callback.begin_block(false);
    assert!(callback.is_empty());
    control.reclaim();
}
