//! Cancellation and callback ownership probe for conditional fresh publications.

use allocation_counter::measure;
use hex_audio::prepared::{self, FreshRuntimeCancellationResult, PublicationPolicy};
use hex_engine::{Audio, Clip, PlaybackHandoffRejection, Project, Track, playback::Playback};
use std::sync::atomic::Ordering::Acquire;

fn graph(sample: f32) -> Playback {
    let audio = Audio::new(48_000, vec![[sample, -sample]]).expect("audio");
    let clip = Clip::new(audio, 0, 100, true).expect("clip");
    let track = Track::new(vec![clip], 1.0, false).expect("track");
    Playback::new(Project::new(48_000, vec![track]).expect("project"))
}

fn measured_block(callback: &mut prepared::Callback, output: &mut [[f32; 2]]) {
    let mut failed = false;
    let info = measure(|| {
        callback.begin_block();
        failed = callback.render(output).is_err();
    });
    assert!(!failed, "callback returned a render error");
    assert_eq!(info.count_total, 0, "callback allocated");
    assert_eq!(info.bytes_total, 0, "callback allocated bytes");
    assert_eq!(
        info.count_current, 0,
        "callback changed live allocation count"
    );
    assert_eq!(
        info.bytes_current, 0,
        "callback changed live allocation bytes"
    );
}

fn measured_shutdown(
    control: &mut prepared::Control,
    callback: &mut prepared::Callback,
    output: &mut [[f32; 2]],
) {
    control.request_shutdown();
    measured_block(callback, output);
    assert_eq!(
        control.reclaim(),
        1,
        "shutdown returns exactly one owned graph to control"
    );
}

#[test]
fn cancelled_conditional_candidate_retires_without_callback_allocation_or_drop() {
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    control.publish(graph(0.25)).expect("initial graph");
    control
        .command_with_ticket(hex_engine::playback::PlaybackCommand::Play)
        .expect("start old graph");
    // Keep the fixture block inside the clip's audible range so the asserted
    // PCM proves the old graph stayed installed through cancellation.
    let mut output = [[0.0; 2]; 32];
    measured_block(&mut callback, &mut output);

    let fence = control
        .capture_fresh_runtime_fence()
        .expect("current empty-session route snapshot");
    let candidate = control
        .publish_with_policy(
            graph(0.91),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("conditional candidate");
    assert_eq!(
        control.cancel_fresh_runtime_publication(candidate),
        FreshRuntimeCancellationResult::Cancelled
    );
    measured_block(&mut callback, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    assert_eq!(
        control.status.rejected_revision(),
        Some((candidate, PlaybackHandoffRejection::FreshRuntimeCancelled))
    );
    assert_eq!(output, [[0.25, -0.25]; 32], "old PCM remains active");

    let mut reclaimed = 0;
    let reclaim = measure(|| reclaimed = control.reclaim());
    assert_eq!(reclaimed, 1, "candidate returned to control for final drop");
    assert_eq!(reclaim.count_total, 0, "control retirement allocated");
    assert!(
        reclaim.count_current < 0,
        "control retirement performs final drop"
    );
    assert!(reclaim.bytes_current < 0);

    measured_shutdown(&mut control, &mut callback, &mut output);
}

#[test]
fn accepted_stale_backpressured_and_shutdown_candidates_remain_callback_bounded() {
    let mut output = [[0.0; 2]; 64];

    // Accepted candidate: the callback installs the prepared graph.
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    let fence = control
        .capture_fresh_runtime_fence()
        .expect("empty route snapshot");
    let accepted = control
        .publish_with_policy(
            graph(0.25),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("fresh candidate");
    measured_block(&mut callback, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), accepted);
    assert_eq!(
        control.cancel_fresh_runtime_publication(accepted),
        FreshRuntimeCancellationResult::Complete
    );
    measured_shutdown(&mut control, &mut callback, &mut output);

    // Stale fence: the old runtime remains active and the candidate is retired.
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    control.publish(graph(0.25)).expect("initial graph");
    measured_block(&mut callback, &mut output);
    let fence = control
        .capture_fresh_runtime_fence()
        .expect("active route snapshot");
    control
        .command_with_ticket(hex_engine::playback::PlaybackCommand::Seek(17))
        .expect("admit command after fence");
    let rejected = control
        .publish_with_policy(
            graph(0.91),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("stale candidate");
    measured_block(&mut callback, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    assert_eq!(
        control.status.rejected_revision(),
        Some((rejected, PlaybackHandoffRejection::RuntimeFenceChanged))
    );
    assert_eq!(control.reclaim(), 1);
    measured_shutdown(&mut control, &mut callback, &mut output);

    // Full retirement ring: cancellation is remembered while the candidate is
    // queued, then its ownership returns after control frees bounded capacity.
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    for sample in [0.25, 0.5, 0.75] {
        control
            .publish(graph(sample))
            .expect("fill runtime history");
        measured_block(&mut callback, &mut output);
    }
    let fence = control
        .capture_fresh_runtime_fence()
        .expect("backpressured route snapshot");
    let cancelled = control
        .publish_with_policy(
            graph(0.91),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("queued candidate");
    assert_eq!(
        control.cancel_fresh_runtime_publication(cancelled),
        FreshRuntimeCancellationResult::Cancelled
    );
    measured_block(&mut callback, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), 3);
    assert_eq!(control.status.rejected_revision(), None);
    assert_eq!(control.reclaim(), 2);
    measured_block(&mut callback, &mut output);
    assert_eq!(
        control.status.rejected_revision(),
        Some((cancelled, PlaybackHandoffRejection::FreshRuntimeCancelled))
    );
    assert_eq!(control.reclaim(), 1);
    measured_shutdown(&mut control, &mut callback, &mut output);

    // Shutdown itself drains a queued conditional graph through the same
    // retirement owner and publishes its terminal result without dropping it.
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    let fence = control
        .capture_fresh_runtime_fence()
        .expect("empty route snapshot");
    let shutting_down = control
        .publish_with_policy(
            graph(0.25),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("queued shutdown candidate");
    assert_eq!(
        control.cancel_fresh_runtime_publication(shutting_down),
        FreshRuntimeCancellationResult::Cancelled
    );
    measured_shutdown(&mut control, &mut callback, &mut output);
    assert_eq!(
        control.status.rejected_revision(),
        Some((
            shutting_down,
            PlaybackHandoffRejection::FreshRuntimeCancelled
        ))
    );

    // A shutdown drain without a UI cancellation is not mislabeled as an
    // explicit user cancellation.
    let (mut control, mut callback) = prepared::channel(48_000).expect("audio channel");
    let fence = control
        .capture_fresh_runtime_fence()
        .expect("empty route snapshot");
    control
        .publish_with_policy(
            graph(0.25),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .expect("queued shutdown candidate");
    measured_shutdown(&mut control, &mut callback, &mut output);
    assert_eq!(control.status.rejected_revision(), None);
}

#[test]
fn sustained_fault_shutdown_reclaim_republish_cycling_is_zero_alloc_and_exact() {
    // Sustained 32-cycle output-fault/reopen simulation across varying sample
    // rates and block sizes: every callback render and shutdown drain stays
    // strictly zero-allocation and zero-free, and every retired/active graph is
    // reclaimed 1-to-1 on the control thread.
    let rates = [44_100u32, 48_000, 96_000];
    let block_sizes = [16usize, 64, 128, 256];
    let mut scratch = [[0.0f32; 2]; 256];

    for cycle in 0..32usize {
        let rate = rates[cycle % rates.len()];
        let block_len = block_sizes[cycle % block_sizes.len()];
        let output = &mut scratch[..block_len];
        let base_sample = 0.125 + ((cycle % 7) as f32) * 0.0625;

        let audio = Audio::new(rate, vec![[base_sample, -base_sample]]).expect("audio");
        let clip = Clip::new(audio, 0, 2_048, true).expect("clip");
        let track = Track::new(vec![clip], 1.0, false).expect("track");
        let initial = Playback::new(Project::new(rate, vec![track]).expect("project"));

        let (mut control, mut callback) = prepared::channel(rate).expect("audio channel");
        control.publish(initial).expect("initial graph");
        control
            .command_with_ticket(hex_engine::playback::PlaybackCommand::Play)
            .expect("play");
        measured_block(&mut callback, output);
        assert_eq!(output[0], [base_sample, -base_sample]);

        let fence = control
            .capture_fresh_runtime_fence()
            .expect("active route snapshot");
        let alt_audio = Audio::new(rate, vec![[0.9, -0.9]]).expect("alt audio");
        let alt_clip = Clip::new(alt_audio, 0, 2_048, true).expect("alt clip");
        let alt_track = Track::new(vec![alt_clip], 1.0, false).expect("alt track");
        let candidate_graph = Playback::new(Project::new(rate, vec![alt_track]).expect("project"));

        if cycle % 2 == 0 {
            let candidate = control
                .publish_with_policy(
                    candidate_graph,
                    PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                )
                .expect("conditional candidate");
            assert_eq!(
                control.cancel_fresh_runtime_publication(candidate),
                FreshRuntimeCancellationResult::Cancelled
            );
            measured_block(&mut callback, output);
            assert_eq!(
                control.status.rejected_revision(),
                Some((candidate, PlaybackHandoffRejection::FreshRuntimeCancelled))
            );
            assert_eq!(output[0], [base_sample, -base_sample]);
        } else {
            control
                .command_with_ticket(hex_engine::playback::PlaybackCommand::Seek(8))
                .expect("seek invalidates fence");
            let rejected = control
                .publish_with_policy(
                    candidate_graph,
                    PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                )
                .expect("stale candidate");
            measured_block(&mut callback, output);
            assert_eq!(
                control.status.rejected_revision(),
                Some((rejected, PlaybackHandoffRejection::RuntimeFenceChanged))
            );
            // Seek applies a short de-click fade on the old active graph while
            // never exposing the rejected 0.9 candidate PCM.
            assert!((output[0][0] - base_sample).abs() < 0.02);
            assert!((output[0][0] - 0.9).abs() > 0.2);
        }

        let mut reclaimed_candidate = 0;
        let reclaim_info = measure(|| reclaimed_candidate = control.reclaim());
        assert_eq!(reclaimed_candidate, 1);
        assert_eq!(reclaim_info.count_total, 0);
        assert!(reclaim_info.count_current < 0);
        assert!(reclaim_info.bytes_current < 0);

        control.request_shutdown();
        measured_block(&mut callback, output);
        let mut reclaimed_active = 0;
        let shutdown_reclaim = measure(|| reclaimed_active = control.reclaim());
        assert_eq!(reclaimed_active, 1);
        assert_eq!(shutdown_reclaim.count_total, 0);
        assert!(shutdown_reclaim.count_current < 0);
        assert!(shutdown_reclaim.bytes_current < 0);
    }
}
