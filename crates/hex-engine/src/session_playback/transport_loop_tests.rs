use super::source_loop_tests::{arrangement_loop_project, prepare_mutable};
use super::transport_loop_admission::{ReleasePolicy, admit_track};
use super::*;

const Q: u64 = 1_u64 << 32;

fn limiter_loop_fixture() -> (
    Project,
    Project,
    BTreeMap<hex_project::AssetId, crate::Audio>,
) {
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut snapshot = audio_project(0, 32, 4).snapshot();
    for asset in &mut snapshot.assets {
        asset.source_frames = 8192;
        asset.playback_frames = 8192;
    }
    snapshot.tracks[0].content = TrackContentSnapshot::Audio(vec![ClipSnapshot {
        active: true,
        name: "clip".into(),
        flavor: hex_project::ClipFlavor::default(),
        edit: None,
        gain: hex_project::ClipGain::UNITY,
        id: 6,
        asset: 4,
        start: 0,
        duration: 8192,
        source_offset: 0,
        source_length: 8192,
        looping: false,
        source_phase: 0,
        fade: ClipFade::neutral(8192).unwrap(),
    }]);
    snapshot.tracks[0].devices.push(DeviceSnapshot {
        modulation: Default::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id: 7,
        bypassed: false,
        state: hex_devices::limiter::DEFINITION.default_state().unwrap(),
    });
    snapshot.next_id = 8;
    let linear = legacy_project_from_snapshot(snapshot.clone()).unwrap();
    snapshot.loop_region = Some(LoopRegion::new(400, 2400, true).unwrap());
    let looped = legacy_project_from_snapshot(snapshot).unwrap();
    let source = crate::Audio::new(
        48_000,
        (0..8192)
            .map(|i| {
                let value = ((i as f32) * 0.017).sin() * 0.2;
                [value, -value * 0.7]
            })
            .collect(),
    )
    .unwrap();
    let media = audio_media(&linear, &source, &source);
    (linear, looped, media)
}

#[test]
fn one_frame_loop_keeps_passes_and_switches_to_session_inside_a_block() {
    let (linear, _, media) = limiter_loop_fixture();
    let mut snapshot = linear.snapshot();
    snapshot.tracks[0].devices.clear();
    snapshot.loop_region = Some(LoopRegion::new(17, 18, true).unwrap());
    let project = legacy_project_from_snapshot(snapshot).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let clip = revision.session().audio_clips()[0].id;
    let source = media.values().next().unwrap().frames();
    let observation = crate::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
    let meter = observation
        .track_output_meter(project.tracks()[0].id())
        .unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.set_device_metering(true);
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut intro = [[0.0; 2]; 17];
    playback.render(&mut intro).unwrap();
    assert_eq!(intro, source[..17]);
    let _ = meter.take_track_output_stereo();
    for width in [1, 256, 2685] {
        let mut block = vec![[0.0; 2]; width];
        playback.render(&mut block).unwrap();
        assert!(block.iter().all(|frame| *frame == source[17]));
        assert_eq!(meter.take_track_output_stereo(), source[17].map(f32::abs));
    }
    // A real downstream tap needs all identical frames, even with meters on.
    let mut stem = [[0.0; 2]; 37];
    let mut observe = |signal, offset: usize, frames: &[Frame]| {
        if let crate::ProjectSignal::Track(1) = signal {
            stem[offset..offset + frames.len()].copy_from_slice(frames);
        }
    };
    let mut tap = crate::ProjectOutputTap::new(&[1], &mut observe).unwrap();
    let mut block = [[0.0; 2]; 37];
    playback
        .render_with_signal_observers(&mut block, None, Some(&mut tap))
        .unwrap();
    assert_eq!(stem, [source[17]; 37]);
    assert_eq!(block, stem);
    assert_eq!(playback.performance_frame(), 2996);
    assert_eq!(playback.arrangement_frame(), 17);
    assert_eq!(playback.arrangement_loop_state().pass, 2979);
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::ThirtySecond,
        })
        .unwrap();
    let mut transition = [[0.0; 2]; 12];
    playback.render(&mut transition).unwrap();
    assert_eq!(transition[..4], [source[17]; 4]);
    assert_eq!(transition[4..], source[..8]);
    assert_eq!(playback.arrangement_loop_state().pass, 2991);
}

#[test]
fn audio_loop_change_with_limiter_preserves_samples_and_clock() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(audio_loop_change_with_limiter_preserves_samples_and_clock_inner)
        .unwrap()
        .join()
        .unwrap();
}

fn audio_loop_change_with_limiter_preserves_samples_and_clock_inner() {
    let (linear, looped, media) = limiter_loop_fixture();
    let prepare = |project: &Project| {
        Arc::new(
            PreparedRevision::prepare(
                project,
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    };
    let loop_revision = prepare(&looped);
    // A loop edit while playing inside the new region continues exactly as if
    // that loop had always been set: same wrap, samples and clocks.
    let mut live = SessionPlayback::new(prepare(&linear)).unwrap();
    let mut live_oracle = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
    for runtime in [&mut live, &mut live_oracle] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime.render(&mut [[0.0; 2]; 600]).unwrap();
    }
    let mut live_candidate = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
    live_candidate.try_inherit_state_from(&mut live).unwrap();
    let mut live_actual = vec![[0.0; 2]; 6000];
    let mut live_expected = live_actual.clone();
    for chunk in live_actual.chunks_mut(127) {
        live_candidate.render(chunk).unwrap();
    }
    for chunk in live_expected.chunks_mut(127) {
        live_oracle.render(chunk).unwrap();
    }
    assert_eq!(
        live_candidate.arrangement_frame(),
        live_oracle.arrangement_frame()
    );
    assert_eq!(
        live_candidate.performance_frame(),
        live_oracle.performance_frame()
    );
    assert_eq!(live_actual, live_expected);
}

#[test]
fn compensated_tempo_anchor_preserves_samples_and_clock() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(compensated_tempo_anchor_preserves_samples_and_clock_inner)
        .unwrap()
        .join()
        .unwrap();
}

fn compensated_tempo_anchor_preserves_samples_and_clock_inner() {
    let (linear, looped, media) = limiter_loop_fixture();
    let prepare = |project: &Project| {
        Arc::new(
            PreparedRevision::prepare(
                project,
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    };
    let loop_revision = prepare(&looped);
    let mut tempo_snapshot = linear.snapshot();
    tempo_snapshot.tempo_points = vec![TempoPoint::new(
        BeatTime::ZERO,
        Tempo::new(90_000_000).unwrap(),
    )];
    let tempo_changed = legacy_project_from_snapshot(tempo_snapshot).unwrap();
    let mut paused = SessionPlayback::new(prepare(&linear)).unwrap();
    paused.apply(SessionPlaybackCommand::Play).unwrap();
    paused.render(&mut [[0.0; 2]; 600]).unwrap();
    paused.apply(SessionPlaybackCommand::Pause).unwrap();
    let mut tempo_candidate = SessionPlayback::new(prepare(&tempo_changed)).unwrap();
    // Strict planner refusal; the live path restarts instead (Pulse #3774).
    assert_eq!(
        tempo_candidate.try_inherit_state_from(&mut paused),
        Err(SessionPlaybackError::Arrangement(
            super::handoff::COMPENSATED_TIMING_CHANGED
        ))
    );
    // Paused or playing, the cursor keeps its beat under the new map
    // (Pulse #4118); playing, audio restarts as Play-from at that beat.
    assert_eq!(paused.arrangement_frame(), 600);
    let mut tempo_live = SessionPlayback::new(prepare(&tempo_changed)).unwrap();
    tempo_live.try_inherit_state_live_from(&mut paused).unwrap();
    assert!(!tempo_live.playing());
    assert_eq!(tempo_live.arrangement_frame(), 800);
    let old_revision = prepare(&linear);
    let new_revision = prepare(&tempo_changed);
    assert!(old_revision.arrangement().main_latency_frames() > 0);
    assert!(new_revision.arrangement().main_latency_frames() > 0);
    let mut no_pdc_old = linear.snapshot();
    no_pdc_old.tracks[0].devices.clear();
    let no_pdc_old = legacy_project_from_snapshot(no_pdc_old).unwrap();
    let mut no_pdc_new = tempo_changed.snapshot();
    no_pdc_new.tracks[0].devices.clear();
    let no_pdc_new = legacy_project_from_snapshot(no_pdc_new).unwrap();
    let mut unplanned_old = SessionPlayback::new(prepare(&no_pdc_old)).unwrap();
    unplanned_old.apply(SessionPlaybackCommand::Play).unwrap();
    unplanned_old.render(&mut [[0.0; 2]; 600]).unwrap();
    let mut unplanned_next = SessionPlayback::new(prepare(&no_pdc_new)).unwrap();
    unplanned_next
        .try_inherit_state_live_from(&mut unplanned_old)
        .unwrap();
    assert_eq!(unplanned_next.arrangement_frame(), 800);
    assert!(
        PreparedTempoAnchor::prepare(
            Arc::clone(&old_revision),
            Arc::clone(&old_revision),
            600,
            600
        )
        .is_err()
    );
    assert!(
        PreparedTempoAnchor::prepare(
            Arc::clone(&loop_revision),
            Arc::clone(&new_revision),
            600,
            600
        )
        .is_err()
    );
    for block in [1, 257] {
        let mut running = SessionPlayback::new(Arc::clone(&old_revision)).unwrap();
        running.apply(SessionPlaybackCommand::Play).unwrap();
        let old_strong = Arc::strong_count(&old_revision);
        let new_strong = Arc::strong_count(&new_revision);
        let anchor = PreparedTempoAnchor::prepare(
            Arc::clone(&old_revision),
            Arc::clone(&new_revision),
            600,
            600,
        )
        .unwrap();
        assert_eq!(Arc::strong_count(&old_revision), old_strong);
        assert_eq!(Arc::strong_count(&new_revision), new_strong);
        for chunk in [[0.0; 2]; 599].chunks_mut(block) {
            running.render(chunk).unwrap();
        }
        let mut relocated = SessionPlayback::new(Arc::clone(&new_revision)).unwrap();
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut running, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        assert_eq!(running.arrangement_frame(), 599);
        running.render(&mut [[0.0; 2]; 1]).unwrap();
        let mut wrong_candidate = SessionPlayback::new(prepare(&tempo_changed)).unwrap();
        assert_eq!(
            wrong_candidate.try_inherit_state_with_tempo_anchor(&mut running, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        let mut wrong_donor = SessionPlayback::new(prepare(&linear)).unwrap();
        wrong_donor.apply(SessionPlaybackCommand::Play).unwrap();
        wrong_donor.render(&mut [[0.0; 2]; 600]).unwrap();
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut wrong_donor, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        let mut late = SessionPlayback::new(Arc::clone(&old_revision)).unwrap();
        let mut uninterrupted = SessionPlayback::new(Arc::clone(&old_revision)).unwrap();
        for playback in [&mut late, &mut uninterrupted] {
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut [[0.0; 2]; 601]).unwrap();
        }
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut late, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        assert_eq!(late.performance_frame(), 601);
        let mut late_pcm = [[0.0; 2]; 257];
        let mut uninterrupted_pcm = late_pcm;
        late.render(&mut late_pcm).unwrap();
        uninterrupted.render(&mut uninterrupted_pcm).unwrap();
        assert_eq!(late_pcm, uninterrupted_pcm);
        let changed_layout = prepare(&no_pdc_new);
        let incompatible = PreparedTempoAnchor::prepare(
            Arc::clone(&old_revision),
            Arc::clone(&changed_layout),
            600,
            600,
        )
        .unwrap();
        let mut fresh_layout = SessionPlayback::new(changed_layout).unwrap();
        assert!(
            fresh_layout
                .try_inherit_state_with_tempo_anchor(&mut running, &incompatible)
                .is_err()
        );
        assert!(running.playing());
        assert_eq!(running.performance_frame(), 600);
        running.handoff_policy.transient_loop = Some(LoopRegion::new(0, 1000, true).unwrap());
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut running, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        running.handoff_policy.transient_loop = None;
        relocated.handoff_policy.transient_loop = Some(LoopRegion::new(0, 1000, true).unwrap());
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut running, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        relocated.handoff_policy.transient_loop = None;
        running.clocks.playing = false;
        assert_eq!(
            relocated.try_inherit_state_with_tempo_anchor(&mut running, &anchor),
            Err(SessionPlaybackError::InvalidCommand)
        );
        running.clocks.playing = true;
        let planned = relocated
            .try_inherit_state_with_tempo_anchor(&mut running, &anchor)
            .unwrap();
        assert!(relocated.playing());
        assert!(!planned.running_audio_restart());
        assert_eq!(relocated.performance_frame(), 600);
        // 120 -> 90 bpm: frame 600 (1/40 beat) lands at frame 800 under 90 bpm.
        assert_eq!(relocated.arrangement_frame(), 800);
        let mut relocated_oracle = SessionPlayback::new(Arc::clone(&new_revision)).unwrap();
        relocated_oracle.play_from(800).unwrap();
        let mut relocated_actual = vec![[0.0; 2]; 2048];
        let mut relocated_expected = relocated_actual.clone();
        for chunk in relocated_actual.chunks_mut(block) {
            relocated.render(chunk).unwrap();
        }
        relocated_oracle.render(&mut relocated_expected).unwrap();
        let latency = old_revision.arrangement().main_latency_frames() as usize;
        let mut uninterrupted = SessionPlayback::new(Arc::clone(&old_revision)).unwrap();
        uninterrupted.apply(SessionPlaybackCommand::Play).unwrap();
        uninterrupted.render(&mut [[0.0; 2]; 600]).unwrap();
        uninterrupted
            .render(&mut relocated_expected[..latency])
            .unwrap();
        assert!(
            relocated_expected[..latency]
                .iter()
                .any(|frame| *frame != [0.0; 2])
        );
        assert_eq!(relocated_actual, relocated_expected, "block={block}");
        assert!(
            relocated_actual
                .iter()
                .flatten()
                .any(|sample| *sample != 0.0)
        );
        assert_eq!(relocated.arrangement_frame(), 2848);
        // The ordinary live publication observes the same cut as the plan.
        let mut ordinary_old = SessionPlayback::new(Arc::clone(&old_revision)).unwrap();
        ordinary_old.apply(SessionPlaybackCommand::Play).unwrap();
        ordinary_old.render(&mut [[0.0; 2]; 600]).unwrap();
        let mut ordinary = SessionPlayback::new(Arc::clone(&new_revision)).unwrap();
        let live = ordinary
            .try_inherit_state_live_from(&mut ordinary_old)
            .unwrap();
        assert!(!live.running_audio_restart());
        assert_eq!(ordinary.performance_frame(), 600);
        assert_eq!(ordinary.arrangement_frame(), 800);
        let mut ordinary_output = vec![[0.0; 2]; latency];
        for chunk in ordinary_output.chunks_mut(block) {
            ordinary.render(chunk).unwrap();
        }
        assert_eq!(
            ordinary_output,
            relocated_expected[..latency],
            "live block={block}"
        );
        assert_eq!(ordinary.arrangement_frame(), 800 + latency as u64);
        let mut playback_old =
            crate::playback::Playback::try_from_prepared_with_session(Arc::clone(&old_revision))
                .unwrap();
        playback_old.apply(crate::PlaybackCommand::Play);
        playback_old.render(&mut [[0.0; 2]; 599]).unwrap();
        let mut playback_next =
            crate::playback::Playback::try_from_prepared_with_session(Arc::clone(&new_revision))
                .unwrap();
        assert!(
            playback_next
                .try_inherit_runtime_with_tempo_anchor(&mut playback_old, Some(1), Some(1), &anchor)
                .is_err()
        );
        assert_eq!(playback_old.position(), 599);
        playback_old.render(&mut [[0.0; 2]; 1]).unwrap();
        assert!(
            playback_next
                .try_inherit_runtime_with_tempo_anchor(&mut playback_old, None, None, &anchor)
                .is_err()
        );
        assert!(
            playback_next
                .try_inherit_runtime_with_tempo_anchor(&mut playback_old, Some(2), Some(1), &anchor)
                .is_err()
        );
        let mut wrong_playback =
            crate::playback::Playback::try_from_prepared_with_session(prepare(&tempo_changed))
                .unwrap();
        assert!(
            wrong_playback
                .try_inherit_runtime_with_tempo_anchor(&mut playback_old, Some(1), Some(1), &anchor)
                .is_err()
        );
        assert_eq!(playback_old.position(), 600);
        let mut legacy =
            crate::playback::Playback::from_shared(Arc::clone(old_revision.arrangement()));
        assert!(
            playback_next
                .try_inherit_runtime_with_tempo_anchor(&mut legacy, Some(1), Some(1), &anchor)
                .is_err()
        );
        assert_eq!(legacy.position(), 0);
        playback_next
            .try_inherit_runtime_with_tempo_anchor(&mut playback_old, Some(1), Some(1), &anchor)
            .unwrap();
        assert_eq!(playback_next.position(), 800);
        let mut playback_output = vec![[0.0; 2]; 2048];
        for chunk in playback_output.chunks_mut(block) {
            playback_next.render(chunk).unwrap();
        }
        assert_eq!(
            playback_output, relocated_expected,
            "Playback block={block}"
        );
    }
    let mut donor = SessionPlayback::new(prepare(&linear)).unwrap();
    let mut oracle = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
    for runtime in [&mut donor, &mut oracle] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime.render(&mut [[0.0; 2]; 600]).unwrap();
        runtime.apply(SessionPlaybackCommand::Pause).unwrap();
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    let mut candidate = SessionPlayback::new(loop_revision).unwrap();
    candidate.try_inherit_state_from(&mut donor).unwrap();
    for runtime in [&mut candidate, &mut oracle] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let mut actual = vec![[0.0; 2]; 6000];
    let mut expected = actual.clone();
    for chunk in actual.chunks_mut(127) {
        candidate.render(chunk).unwrap();
    }
    for chunk in expected.chunks_mut(127) {
        oracle.render(chunk).unwrap();
    }
    assert_eq!(candidate.arrangement_frame(), oracle.arrangement_frame());
    assert_eq!(candidate.performance_frame(), oracle.performance_frame());
    assert_eq!(actual, expected);
    assert!(actual.iter().flatten().any(|value| value.abs() > 0.001));
}

#[test]
fn live_loop_tempo_edit_keeps_pending_pcm_and_wraps_the_retimed_loop() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let (_, looped, media) = limiter_loop_fixture();
            let prepare = |project: &Project| {
                Arc::new(
                    PreparedRevision::prepare(
                        project,
                        &media,
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                    )
                    .unwrap(),
                )
            };
            let original = prepare(&looped);
            for (tempo, bounds, new_cut, after_wrap) in [
                (90_000_000, (533, 3200), 3093, 938),
                (180_000_000, (267, 1600), 1547, 726),
            ] {
                let mut editor = Editor::new(looped.clone(), 1).unwrap();
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                        tempo: Tempo::new(tempo).unwrap(),
                    }))
                    .unwrap();
                let edited = prepare(editor.project());
                let new_region = editor.project().loop_region().unwrap();
                assert_eq!((new_region.start(), new_region.end()), bounds);
                let latency = original.arrangement().main_latency_frames() as usize;
                assert!(latency > 0);
                for block in [1, 257] {
                    let from_running = || {
                        let mut playback = SessionPlayback::new(Arc::clone(&original)).unwrap();
                        playback.apply(SessionPlaybackCommand::Play).unwrap();
                        for chunk in [[0.0; 2]; 6320].chunks_mut(block) {
                            playback.render(chunk).unwrap();
                        }
                        assert_eq!(playback.arrangement_frame(), 2320);
                        assert_eq!(playback.arrangement_loop_state().pass, 2);
                        playback
                    };
                    let mut donor = from_running();
                    let old_beat =
                        crate::MidiTiming::frame_to_beat(&donor.timing_view(), 6320).unwrap();
                    let mut uninterrupted = from_running();
                    let mut candidate = SessionPlayback::new(Arc::clone(&edited)).unwrap();
                    let report = candidate.try_inherit_state_live_from(&mut donor).unwrap();
                    assert!(!report.running_audio_restart(), "partition {block}");
                    assert_eq!(candidate.performance_frame(), 6320);
                    assert_eq!(candidate.arrangement_frame(), new_cut);
                    assert_eq!(
                        crate::MidiTiming::frame_to_beat(&candidate.timing_view(), 6320).unwrap(),
                        old_beat
                    );
                    assert_eq!(candidate.arrangement_loop_state().pass, 2);

                    let mut expected = [[0.0; 2]; 512];
                    let mut fresh = SessionPlayback::new(Arc::clone(&edited)).unwrap();
                    fresh.play_from(new_cut).unwrap();
                    fresh.render(&mut expected).unwrap();
                    uninterrupted.render(&mut expected[..latency]).unwrap();
                    assert!(expected[..latency].iter().any(|frame| *frame != [0.0; 2]));
                    let mut output = [[0.0; 2]; 512];
                    for chunk in output.chunks_mut(block) {
                        candidate.render(chunk).unwrap();
                    }
                    for (offset, (sample, expected)) in output.iter().zip(expected).enumerate() {
                        assert_eq!(*sample, expected, "partition {block}, sample {offset}");
                    }
                    assert_eq!(candidate.arrangement_frame(), after_wrap);
                    assert_eq!(candidate.arrangement_loop_state().pass, 3);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn prepared_tempo_anchor_follows_multiple_loop_passes() {
    run_prepared_loop_anchor(false);
}

#[test]
fn prepared_tempo_anchor_after_loop_is_linear() {
    run_prepared_loop_anchor(true);
}

#[test]
fn tempo_anchor_does_not_retain_or_reidentify_expired_revisions() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let (linear, _, media) = limiter_loop_fixture();
            let prepare = |project: &Project| {
                Arc::new(
                    PreparedRevision::prepare(
                        project,
                        &media,
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                    )
                    .unwrap(),
                )
            };
            let mut snapshot = linear.snapshot();
            snapshot.tempo_points = vec![TempoPoint::new(
                BeatTime::ZERO,
                Tempo::new(90_000_000).unwrap(),
            )];
            let edited = legacy_project_from_snapshot(snapshot).unwrap();
            let old = prepare(&linear);
            let candidate = prepare(&edited);
            let old_weak = Arc::downgrade(&old);
            let candidate_weak = Arc::downgrade(&candidate);
            let anchor = PreparedTempoAnchor::prepare(old, candidate, 600, 600).unwrap();
            assert!(old_weak.upgrade().is_none());
            assert!(candidate_weak.upgrade().is_none());

            let mut replacement = SessionPlayback::new(prepare(&linear)).unwrap();
            replacement.apply(SessionPlaybackCommand::Play).unwrap();
            replacement.render(&mut [[0.0; 2]; 600]).unwrap();
            let mut next = SessionPlayback::new(prepare(&edited)).unwrap();
            assert_eq!(
                next.try_inherit_state_with_tempo_anchor(&mut replacement, &anchor),
                Err(SessionPlaybackError::InvalidCommand)
            );
            assert_eq!(replacement.arrangement_frame(), 600);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn projected_tempo_cut_matches_running_loop_one_frame() {
    run_projected_tempo_cut(false, &[1]);
}

#[test]
fn projected_tempo_cut_matches_running_loop_257_frames() {
    run_projected_tempo_cut(false, &[257]);
}

#[test]
fn projected_tempo_cut_after_loop_is_linear() {
    run_projected_tempo_cut(true, &[1, 257]);
}

fn run_projected_tempo_cut(post_loop: bool, blocks: &'static [usize]) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let (_, looped, media) = limiter_loop_fixture();
            let prepare = |project: &Project| {
                Arc::new(
                    PreparedRevision::prepare(
                        project,
                        &media,
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                    )
                    .unwrap(),
                )
            };
            let source = prepare(&looped);
            let mut editor = Editor::new(looped, 1).unwrap();
            editor
                .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                    tempo: Tempo::new(90_000_000).unwrap(),
                }))
                .unwrap();
            let candidate = prepare(editor.project());
            for &block in blocks {
                let distances: &[u64] = if post_loop {
                    &[0, 2300]
                } else {
                    &[299, 300, 2300, 4301]
                };
                for &distance in distances {
                    let mut old = SessionPlayback::new(Arc::clone(&source)).unwrap();
                    let mut reference = SessionPlayback::new(Arc::clone(&source)).unwrap();
                    for runtime in [&mut old, &mut reference] {
                        if post_loop {
                            runtime.play_from(3000).unwrap();
                        } else {
                            runtime.apply(SessionPlaybackCommand::Play).unwrap();
                            runtime.render(&mut [[0.0; 2]; 100]).unwrap();
                        }
                    }
                    let observed_frame = old.arrangement_frame();
                    let observed_performance = old.performance_frame();
                    let state = old.arrangement_loop_state();
                    let anchor = PreparedTempoAnchor::prepare_from_running_observation(
                        Arc::clone(&source),
                        Arc::clone(&candidate),
                        observed_frame,
                        observed_performance,
                        state,
                        observed_performance + distance,
                    )
                    .unwrap();
                    for runtime in [&mut old, &mut reference] {
                        let mut remaining = distance as usize;
                        let mut buffer = [[0.0; 2]; 257];
                        while remaining > 0 {
                            let count = remaining.min(block);
                            runtime.render(&mut buffer[..count]).unwrap();
                            remaining -= count;
                        }
                    }
                    let mut projected = SessionPlayback::new(Arc::clone(&candidate)).unwrap();
                    let handoff = projected
                        .try_inherit_state_with_tempo_anchor(&mut old, &anchor)
                        .unwrap();
                    assert!(!handoff.running_audio_restart());
                    assert_eq!(
                        projected.performance_frame(),
                        observed_performance + distance
                    );
                    let mut ordinary = SessionPlayback::new(Arc::clone(&candidate)).unwrap();
                    ordinary
                        .try_inherit_state_live_from(&mut reference)
                        .unwrap();
                    assert_eq!(projected.arrangement_frame(), ordinary.arrangement_frame());
                    let mut actual = [[0.0; 2]; 257];
                    let mut expected = actual;
                    projected.render(&mut actual).unwrap();
                    ordinary.render(&mut expected).unwrap();
                    assert_eq!(
                        actual, expected,
                        "post_loop={post_loop} block={block} distance={distance}"
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn projected_tempo_cut_refuses_invalid_observation_and_overflow() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let (_, looped, media) = limiter_loop_fixture();
            let source = Arc::new(
                PreparedRevision::prepare(
                    &looped,
                    &media,
                    Arc::new(hex_devices::SineTable::new()),
                    None,
                )
                .unwrap(),
            );
            let attempt = |frame, performance, state, cut| {
                PreparedTempoAnchor::prepare_from_running_observation(
                    Arc::clone(&source),
                    Arc::clone(&source),
                    frame,
                    performance,
                    state,
                    cut,
                )
            };
            let state = ArrangementLoopState {
                pass: 0,
                active_region: Some((400, 2400)),
            };
            assert!(attempt(100, 100, state, 99).is_err());
            assert!(
                attempt(
                    100,
                    100,
                    ArrangementLoopState {
                        active_region: None,
                        ..state
                    },
                    101
                )
                .is_err()
            );
            assert!(
                attempt(
                    100,
                    100,
                    ArrangementLoopState {
                        pass: u64::MAX,
                        ..state
                    },
                    2400
                )
                .is_err()
            );
            assert!(
                attempt(
                    u64::MAX - 1,
                    1,
                    ArrangementLoopState {
                        pass: 0,
                        active_region: None
                    },
                    3
                )
                .is_err()
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

fn run_prepared_loop_anchor(post_loop: bool) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let (_, looped, media) = limiter_loop_fixture();
            let prepare = |project: &Project| {
                Arc::new(
                    PreparedRevision::prepare(
                        project,
                        &media,
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                    )
                    .unwrap(),
                )
            };
            let loop_revision = prepare(&looped);
            let mut loop_tempo_snapshot = looped.snapshot();
            loop_tempo_snapshot.tempo_points = vec![TempoPoint::new(
                BeatTime::ZERO,
                Tempo::new(90_000_000).unwrap(),
            )];
            let incompatible = prepare(&legacy_project_from_snapshot(loop_tempo_snapshot).unwrap());
            let mut editor = Editor::new(looped, 1).unwrap();
            editor
                .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                    tempo: Tempo::new(90_000_000).unwrap(),
                }))
                .unwrap();
            let loop_tempo_revision = prepare(editor.project());
            for block in [1, 257] {
                let mut old = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
                let mut reference_old = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
                for runtime in [&mut old, &mut reference_old] {
                    if post_loop {
                        runtime.play_from(3000).unwrap();
                    } else {
                        runtime.apply(SessionPlaybackCommand::Play).unwrap();
                        for chunk in [[0.0; 2]; 4600].chunks_mut(block) {
                            runtime.render(chunk).unwrap();
                        }
                    }
                }
                let loop_state = old.arrangement_loop_state();
                let performance_cut = old.performance_frame();
                if post_loop {
                    assert_eq!(
                        (old.arrangement_frame(), loop_state.active_region),
                        (3000, None)
                    );
                } else {
                    assert_eq!(
                        (
                            old.arrangement_frame(),
                            loop_state.pass,
                            loop_state.active_region
                        ),
                        (600, 2, Some((400, 2400)))
                    );
                }
                let anchor = PreparedTempoAnchor::prepare_with_loop_state(
                    Arc::clone(&loop_revision),
                    Arc::clone(&loop_tempo_revision),
                    old.arrangement_frame(),
                    old.performance_frame(),
                    loop_state,
                )
                .unwrap();
                // Changing the map while holding the old frame bounds changes
                // the loop's musical range, so its queued history cannot carry.
                let wrong_loop = PreparedTempoAnchor::prepare_with_loop_state(
                    Arc::clone(&loop_revision),
                    Arc::clone(&incompatible),
                    old.arrangement_frame(),
                    performance_cut,
                    loop_state,
                )
                .unwrap();
                let mut changed_loop = SessionPlayback::new(Arc::clone(&incompatible)).unwrap();
                assert_eq!(
                    changed_loop.try_inherit_state_with_tempo_anchor(&mut old, &wrong_loop),
                    Err(SessionPlaybackError::InvalidCommand)
                );
                assert_eq!(old.performance_frame(), performance_cut);
                assert!(
                    PreparedTempoAnchor::prepare_with_loop_state(
                        Arc::clone(&loop_revision),
                        Arc::clone(&loop_tempo_revision),
                        old.arrangement_frame(),
                        old.performance_frame(),
                        ArrangementLoopState {
                            active_region: Some((1, 2)),
                            ..loop_state
                        },
                    )
                    .is_err()
                );
                let wrong = PreparedTempoAnchor::prepare_with_loop_state(
                    Arc::clone(&loop_revision),
                    Arc::clone(&loop_tempo_revision),
                    old.arrangement_frame(),
                    old.performance_frame(),
                    ArrangementLoopState {
                        pass: loop_state.pass + 1,
                        ..loop_state
                    },
                )
                .unwrap();
                let mut next = SessionPlayback::new(Arc::clone(&loop_tempo_revision)).unwrap();
                assert_eq!(
                    next.try_inherit_state_with_tempo_anchor(&mut old, &wrong),
                    Err(SessionPlaybackError::InvalidCommand)
                );
                old.handoff_policy.transient_loop = Some(LoopRegion::new(400, 2400, true).unwrap());
                assert_eq!(
                    next.try_inherit_state_with_tempo_anchor(&mut old, &anchor),
                    Err(SessionPlaybackError::InvalidCommand)
                );
                old.handoff_policy.transient_loop = None;
                next.handoff_policy.transient_loop =
                    Some(LoopRegion::new(400, 2400, true).unwrap());
                assert_eq!(
                    next.try_inherit_state_with_tempo_anchor(&mut old, &anchor),
                    Err(SessionPlaybackError::InvalidCommand)
                );
                next.handoff_policy.transient_loop = None;
                let handoff = next
                    .try_inherit_state_with_tempo_anchor(&mut old, &anchor)
                    .unwrap();
                assert!(!handoff.running_audio_restart());
                assert_eq!(next.performance_frame(), performance_cut);
                let mut unplanned = SessionPlayback::new(Arc::clone(&loop_tempo_revision)).unwrap();
                unplanned
                    .try_inherit_state_live_from(&mut reference_old)
                    .unwrap();
                assert_eq!(next.arrangement_frame(), unplanned.arrangement_frame());
                let mut fresh = SessionPlayback::new(Arc::clone(&loop_tempo_revision)).unwrap();
                fresh.play_from(next.arrangement_frame()).unwrap();
                let mut actual = [[0.0; 2]; 1024];
                let mut ordinary = actual;
                let mut expected = actual;
                for chunk in actual.chunks_mut(block) {
                    next.render(chunk).unwrap();
                }
                for chunk in ordinary.chunks_mut(block) {
                    unplanned.render(chunk).unwrap();
                }
                fresh.render(&mut expected).unwrap();
                assert_eq!(actual, ordinary, "unplanned loop={post_loop} block={block}");
                let latency = loop_revision.arrangement().main_latency_frames() as usize;
                assert_eq!(
                    actual[latency..],
                    expected[latency..],
                    "fresh loop={post_loop} block={block}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn paused_loop_change_with_limiter_refuses_active_instrument_tail_without_corrupting_donor() {
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut snapshot = project(1.0, 0, Q).snapshot();
    let id = snapshot.next_id;
    snapshot.next_id += 1;
    snapshot.tracks[0].devices.push(DeviceSnapshot {
        modulation: Default::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id,
        bypassed: false,
        state: hex_devices::limiter::DEFINITION.default_state().unwrap(),
    });
    let linear = legacy_project_from_snapshot(snapshot.clone()).unwrap();
    snapshot.loop_region = Some(LoopRegion::new(400, 2400, true).unwrap());
    let looped = legacy_project_from_snapshot(snapshot).unwrap();
    let table = Arc::new(hex_devices::SineTable::new());
    let loop_revision = revision(&looped, Arc::clone(&table));
    let mut donor = SessionPlayback::new(revision(&linear, Arc::clone(&table))).unwrap();
    let mut oracle = SessionPlayback::new(revision(&linear, Arc::clone(&table))).unwrap();
    for runtime in [&mut donor, &mut oracle] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime.render(&mut [[0.0; 2]; 600]).unwrap();
        runtime.apply(SessionPlaybackCommand::Pause).unwrap();
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    let mut candidate = SessionPlayback::new(Arc::clone(&loop_revision)).unwrap();
    // Strict planner refusal; the live path restarts instead (Pulse #3774).
    assert_eq!(
        candidate.try_inherit_state_from(&mut donor),
        Err(SessionPlaybackError::Arrangement(
            super::handoff::COMPENSATED_TAILS_CHANGED
        ))
    );
    // The live path applies the loop edit at the paused cursor on a separate
    // donor, leaving this test's donor untouched for the checks below.
    let mut live_donor = SessionPlayback::new(revision(&linear, Arc::clone(&table))).unwrap();
    live_donor.apply(SessionPlaybackCommand::Play).unwrap();
    live_donor.render(&mut [[0.0; 2]; 600]).unwrap();
    live_donor.apply(SessionPlaybackCommand::Pause).unwrap();
    live_donor.render(&mut [[0.0; 2]; 64]).unwrap();
    let cursor = live_donor.arrangement_frame();
    let mut live = SessionPlayback::new(loop_revision).unwrap();
    live.try_inherit_state_live_from(&mut live_donor).unwrap();
    assert!(!live.playing());
    assert_eq!(live.arrangement_frame(), cursor);
    for runtime in [&mut donor, &mut oracle] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let mut actual = vec![[0.0; 2]; 6000];
    let mut expected = actual.clone();
    for chunk in actual.chunks_mut(127) {
        donor.render(chunk).unwrap();
    }
    for chunk in expected.chunks_mut(127) {
        oracle.render(chunk).unwrap();
    }
    assert_eq!(donor.arrangement_frame(), oracle.arrangement_frame());
    assert_eq!(donor.performance_frame(), oracle.performance_frame());
    assert_eq!(actual, expected);
    assert!(actual.iter().flatten().any(|value| value.abs() > 0.001));
}

#[test]
fn loop_edited_behind_a_wrapped_cursor_continues_linearly() {
    let source = crate::Audio::new(48_000, vec![[0.25, 0.25]; 32]).unwrap();
    let media = audio_media(&audio_project(0, 32, 4), &source, &source);
    let looped = |start, end| {
        let mut snapshot = audio_project(0, 32, 4).snapshot();
        snapshot.loop_region = Some(LoopRegion::new(start, end, true).unwrap());
        Arc::new(
            PreparedRevision::prepare(
                &legacy_project_from_snapshot(snapshot).unwrap(),
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    };
    let mut active = SessionPlayback::new(looped(0, 2048)).unwrap();
    active.apply(SessionPlaybackCommand::Play).unwrap();
    active.render(&mut [[0.0; 2]; 3072]).unwrap();
    assert_eq!(
        (
            active.arrangement_frame(),
            active.clocks.arrangement_loop_pass
        ),
        (1024, 1)
    );

    let mut behind = SessionPlayback::new(looped(0, 512)).unwrap();
    behind.try_inherit_state_from(&mut active).unwrap();
    behind.render(&mut [[0.0; 2]; 1000]).unwrap();
    assert_eq!(
        behind.arrangement_frame(),
        2024,
        "no jump back into the new loop"
    );
    assert_eq!(behind.performance_frame(), 4072);

    let mut ahead = SessionPlayback::new(looped(4096, 4608)).unwrap();
    ahead.try_inherit_state_from(&mut behind).unwrap();
    ahead.render(&mut [[0.0; 2]; 3000]).unwrap();
    assert_eq!(ahead.arrangement_frame(), 4096 + (5024 - 4608));
    assert_eq!(ahead.clocks.arrangement_loop_pass, 2);
}

#[test]
fn post_loop_session_launch_admits_the_faster_canonical_tempo() {
    let mut snapshot = session_only_project(&project(1.0, 0, Q)).snapshot();
    snapshot.loop_region = Some(LoopRegion::new(0, 24_000, true).unwrap());
    snapshot.tempo_points.push(TempoPoint::new(
        BeatTime::from_quarters(2).unwrap(),
        Tempo::new(240_000_000).unwrap(),
    ));
    let looped = legacy_project_from_snapshot(snapshot.clone()).unwrap();
    snapshot.loop_region = None;
    let linear = legacy_project_from_snapshot(snapshot).unwrap();
    let prepare = |p: &Project| {
        Arc::new(
            PreparedRevision::prepare(p, &BTreeMap::new(), Arc::new(crate::SineTable::new()), None)
                .unwrap(),
        )
    };
    let mut output = [[0.0; 2]; 513];
    let mut expected = [[0.0; 2]; 513];
    for (source, buffer) in [(&looped, &mut output), (&linear, &mut expected)] {
        let revision = prepare(source);
        let clip = revision.session().midi_clips()[0].id;
        let mut runtime = SessionPlayback::new(revision).unwrap();
        runtime.apply(SessionPlaybackCommand::Seek(72_000)).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime.render(buffer).unwrap();
    }
    assert_eq!(output, expected);
    assert!(output.iter().any(|frame| frame[0] != 0.0));
}

#[test]
fn interactive_cursor_after_loop_keeps_absolute_history_and_forward_pcm() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let linear = transport_loop_project(true);
            let mut snapshot = linear.snapshot();
            let region = LoopRegion::new(48_000, 96_000, true).unwrap();
            snapshot.loop_region = Some(region);
            let looped = legacy_project_from_snapshot(snapshot).unwrap();
            let revision = prepare_mutable(&looped);
            for target in [96_000, 100_003, 144_123] {
                for start_playing in [false, true] {
                    let mut actual =
                        SessionPlayback::prepare_interactive_arrangement_preroll_from_revision(
                            Arc::clone(&revision),
                            target,
                            target,
                            start_playing,
                            &std::sync::atomic::AtomicBool::new(false),
                        )
                        .unwrap();
                    let mut oracle =
                        SessionPlayback::prepare_interactive_arrangement_preroll_from_revision(
                            prepare_mutable(&linear),
                            target,
                            target,
                            start_playing,
                            &std::sync::atomic::AtomicBool::new(false),
                        )
                        .unwrap();
                    assert_eq!(actual.arrangement_frame(), target);
                    assert_eq!(actual.performance_frame(), target);
                    assert_eq!(
                        actual.prepared_revision().arrangement().loop_region(),
                        Some(region)
                    );
                    if !start_playing {
                        actual.apply(SessionPlaybackCommand::Play).unwrap();
                        oracle.apply(SessionPlaybackCommand::Play).unwrap();
                    }
                    let mut output = [[0.0; 2]; 513];
                    let mut expected = [[0.0; 2]; 513];
                    for chunk in output.chunks_mut(17) {
                        actual.render(chunk).unwrap();
                    }
                    oracle.render(&mut expected).unwrap();
                    assert_eq!(output, expected, "target {target}");
                    assert!(output.iter().any(|frame| frame[0] != 0.0));
                    let mut replacement = SessionPlayback::new(Arc::clone(&revision)).unwrap();
                    replacement.try_inherit_state_from(&mut actual).unwrap();
                    let mut continued = [[0.0; 2]; 257];
                    let mut expected = [[0.0; 2]; 257];
                    replacement.render(&mut continued).unwrap();
                    oracle.render(&mut expected).unwrap();
                    assert_eq!(continued, expected, "post-loop handoff at {target}");
                    actual = replacement;
                    actual.apply(SessionPlaybackCommand::Stop).unwrap();
                    assert_eq!(actual.arrangement_frame(), 0);
                    assert_eq!(actual.loop_region(), Some(region));
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn transport_loop_project(expanded: bool) -> Project {
    let mut snapshot = project(1.0, 0, 5 * Q).snapshot();
    let note_id = snapshot.next_id;
    let track = snapshot.tracks.first_mut().expect("fixture track");
    track.instrument.as_mut().expect("fixture instrument").state =
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            1,
            vec![0],
        )
        .expect("valid instrument state");
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut track.content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let clip = midi_clips.first_mut().expect("fixture clip");
    clip.length_raw = 10 * Q;
    clip.source_length_raw = 10 * Q;
    clip.source_start_raw = 0;
    clip.loop_start_raw = 0;
    clip.loop_end_raw = 10 * Q;
    clip.looping = false;
    if expanded {
        clip.notes = [(Q, 2 * Q), (4 * Q, Q), (6 * Q, Q), (8 * Q, Q)]
            .into_iter()
            .enumerate()
            .map(|(index, (start_raw, duration_raw))| MidiNoteSnapshot {
                active: true,
                id: note_id + index as u64,
                start_raw,
                duration_raw,
                pitch: 60,
                channel: 0,
                velocity: 100,
                expression: Default::default(),
                expression_points: Vec::new(),
            })
            .collect();
        snapshot.next_id += 4;
    } else {
        clip.notes = vec![MidiNoteSnapshot {
            active: true,
            id: note_id,
            start_raw: Q,
            duration_raw: 2 * Q,
            pitch: 60,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        }];
        snapshot.next_id += 1;
        snapshot.loop_region =
            Some(LoopRegion::new(2 * 24_000, 4 * 24_000, true).expect("valid transport loop"));
    }
    legacy_project_from_snapshot(snapshot).expect("valid transport-loop fixture")
}

#[test]
fn shared_source_transport_loop_admits_one_aggregate_voice_and_release_envelope() {
    let mut snapshot = transport_loop_project(false).snapshot();
    let mut contributor = snapshot.tracks[0].clone();
    contributor.id = snapshot.next_id;
    snapshot.next_id += 1;
    let note_count = 11_u64;
    let first_note_id = snapshot.next_id;
    match &mut snapshot.tracks[0].content {
        TrackContentSnapshot::Hybrid { midi_clips, .. }
        | TrackContentSnapshot::Instrument(midi_clips) => {
            let clip = midi_clips.first_mut().expect("receiver clip");
            clip.notes = (0..note_count)
                .map(|index| MidiNoteSnapshot {
                    active: true,
                    id: first_note_id + index,
                    start_raw: 2 * Q,
                    duration_raw: Q,
                    pitch: 36 + (index % 48) as u8,
                    channel: 0,
                    velocity: 100,
                    expression: Default::default(),
                    expression_points: Vec::new(),
                })
                .collect();
        }
        TrackContentSnapshot::Audio(_) => panic!("MIDI source track"),
    };
    let second_clip_id = first_note_id + note_count;
    let second_note_id = second_clip_id + 1;
    match &mut contributor.content {
        TrackContentSnapshot::Hybrid { midi_clips, .. }
        | TrackContentSnapshot::Instrument(midi_clips) => {
            let clip = midi_clips.first_mut().expect("contributor clip");
            clip.id = second_clip_id;
            clip.notes = (0..note_count)
                .map(|index| MidiNoteSnapshot {
                    active: true,
                    id: second_note_id + index,
                    start_raw: 2 * Q,
                    duration_raw: Q,
                    pitch: 36 + (index % 48) as u8,
                    channel: 0,
                    velocity: 100,
                    expression: Default::default(),
                    expression_points: Vec::new(),
                })
                .collect();
        }
        TrackContentSnapshot::Audio(_) => panic!("MIDI source track"),
    }
    snapshot.next_id = second_note_id + note_count;
    snapshot.loop_region = Some(LoopRegion::new(48_000, 48_128, true).expect("short loop"));
    snapshot.tracks.push(contributor);
    let project = Project::from_snapshot(snapshot).expect("shared source loop project");
    let definition = MutableFeedbackDefinition {
        metadata: ContinuityInstrumentDefinition {
            id: hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            levels: [0.2, 0.4],
            release_frames: 256,
        },
    };
    let definitions: [&dyn hex_lattice::NativeInstrumentDefinition; 1] = [&definition];
    let registry =
        hex_lattice::NativeInstrumentRegistry::new(&definitions).expect("instrument registry");
    let revision = Arc::new(
        PreparedRevision::prepare_with_instrument_registry(
            &project,
            &BTreeMap::new(),
            Arc::new(crate::SineTable::new()),
            None,
            &registry,
        )
        .expect("statically admitted shared source"),
    );

    let region = revision.arrangement().loop_region().expect("fixture loop");
    let receiver = revision.arrangement().tracks()[0]
        .canonical_track_id()
        .expect("receiver id");
    let factory = revision
        .session()
        .mutable_instrument_factory(receiver)
        .expect("receiver runtime factory");
    for track in revision.arrangement().tracks() {
        assert_eq!(
            admit_track(
                track,
                region,
                factory.max_release_tail_frames(),
                factory.max_events_per_block(),
                factory.max_active_occurrences(),
                ReleasePolicy::CountAll,
            ),
            Ok(44),
            "each contributor stays below the 64 voice limit"
        );
    }

    // Each authored track peaks at 11 voices, so static source admission is
    // valid at 22. At the first seam, the initial 11 releases overlap three
    // repeated 11-note tails (44 per contributor); the combined 88 must be
    // charged to one runtime even though either track is individually below 64.
    assert_eq!(
        SessionPlayback::new(revision).err(),
        Some(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
}

fn render_transport_project(project: &Project, frames: usize, partitions: &[usize]) -> Vec<Frame> {
    let revision = prepare_mutable(project);
    let mut playback = SessionPlayback::new(revision).expect("mutable loop admitted");
    playback
        .apply(SessionPlaybackCommand::Play)
        .expect("start transport loop");
    let mut output = vec![[0.0; 2]; frames];
    let mut offset = 0;
    let mut partition = 0;
    while offset < output.len() {
        let requested = partitions[partition % partitions.len()].max(1);
        let end = offset.saturating_add(requested).min(output.len());
        playback
            .render(&mut output[offset..end])
            .expect("render transport loop");
        offset = end;
        partition += 1;
    }
    output
}

fn beat_raw_for_frames(frames: u64) -> u64 {
    ((u128::from(frames) * u128::from(Q) + 12_000) / 24_000) as u64
}

fn combined_loop_expanded_oracle_project() -> Project {
    let mut snapshot = arrangement_loop_project().snapshot();
    let first_note_id = snapshot.next_id;
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut snapshot.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let clip = &mut midi_clips[0];
    clip.length_raw = 9 * Q;
    clip.source_length_raw = 9 * Q;
    clip.source_start_raw = 0;
    clip.loop_start_raw = 0;
    clip.loop_end_raw = 9 * Q;
    clip.looping = false;
    // Explicitly authored linear oracle for the combined source and transport
    // sequence. Quarter-beat units include source gates clipped at transport
    // seams and fresh attacks chased at each seam.
    clip.notes = [
        (4_u64, 6_u64),
        (8, 10),
        (12, 13),
        (13, 14),
        (16, 18),
        (20, 21),
        (21, 22),
        (24, 26),
        (28, 29),
        (29, 30),
        (32, 34),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (onset, end))| MidiNoteSnapshot {
        active: true,
        id: first_note_id + index as u64,
        start_raw: onset * Q / 4,
        duration_raw: (end - onset) * Q / 4,
        pitch: 60,
        channel: 0,
        velocity: 100,
        expression: Default::default(),
        expression_points: Vec::new(),
    })
    .collect();
    snapshot.next_id = first_note_id + 11;
    snapshot.loop_region = None;
    legacy_project_from_snapshot(snapshot).expect("valid expanded combined-loop oracle")
}

#[test]
fn transport_wrap_matches_authored_pcm_at_fixed_callback_sizes() {
    let mut source_loop = arrangement_loop_project().snapshot();
    source_loop.loop_region = Some(LoopRegion::new(30_000, 78_000, true).unwrap());
    let source_loop = legacy_project_from_snapshot(source_loop).unwrap();
    let expanded = combined_loop_expanded_oracle_project();
    // Include the first wrap and its freshly chased gate, with the reference
    // generated from independently authored linear occurrences.
    let expected = render_transport_project(&expanded, 80_000, &[256]);
    assert!(expected.iter().flatten().any(|sample| *sample != 0.0));
    for block in [1, 17, 64, 128, 256, 512] {
        let actual = render_transport_project(&source_loop, expected.len(), &[block]);
        assert_eq!(actual, expected, "block size {block}");
    }
}

#[test]
fn mutable_source_and_transport_loops_match_authored_linear_occurrences_across_wraps() {
    let mut source_loop = arrangement_loop_project().snapshot();
    source_loop.loop_region =
        Some(LoopRegion::new(30_000, 78_000, true).expect("valid transport loop"));
    let source_loop = legacy_project_from_snapshot(source_loop).expect("combined loop project");
    let expanded = combined_loop_expanded_oracle_project();
    let whole = render_transport_project(&source_loop, 210_000, &[210_000]);
    let expanded_whole = render_transport_project(&expanded, 210_000, &[210_000]);
    let partitioned = render_transport_project(&source_loop, 210_000, &[1, 17, 127, 256]);
    assert_eq!(whole, expanded_whole);
    assert_eq!(whole, partitioned);

    // Gate boundaries are authored in quarter-beat units (6,000 frames).
    // Transport wraps clip the beat-three gates at beat 3.25 and chase the
    // active beat-one source occurrence at each subsequent seam.
    let expected = [
        (4, 6, 0, 0),
        (8, 10, 1, 0),
        (12, 13, 2, 0),
        (13, 14, 0, 1),
        (16, 18, 1, 1),
        (20, 21, 2, 1),
        (21, 22, 0, 2),
        (24, 26, 1, 2),
        (28, 29, 2, 2),
        (29, 30, 0, 3),
        (32, 34, 1, 3),
    ];
    let mut playback = SessionPlayback::new(prepare_mutable(&source_loop))
        .expect("combined source and transport loop admission");
    playback
        .apply(SessionPlaybackCommand::Play)
        .expect("start combined loop proof run");
    let mut offset = 0_usize;
    let runtime_index = 0;
    let mut seen_ids = Vec::new();
    for (onset_units, gate_units, iteration, loop_pass) in expected {
        let onset_frame = usize::try_from(onset_units * 6_000).expect("bounded fixture frame");
        let mut before = vec![[0.0; 2]; onset_frame - offset];
        playback
            .render(&mut before)
            .expect("render to authored onset");
        offset = onset_frame;
        let next_id = playback.mutable_instruments[runtime_index]
            .as_ref()
            .expect("mutable proof runtime")
            .next_occurrence_id();
        let mut onset = [[0.0; 2]; 1];
        playback.render(&mut onset).expect("render authored onset");
        offset += 1;
        let runtime = playback.mutable_instruments[runtime_index]
            .as_ref()
            .expect("mutable proof runtime");
        assert_eq!(runtime.next_occurrence_id(), next_id + 1);
        let proof = runtime
            .occurrence_proofs()
            .iter()
            .find(|proof| proof.onset_frame == onset_frame as u64)
            .copied()
            .expect("one occurrence at each authored onset");
        assert_eq!(proof.id, seen_ids.len() as u64 + 1);
        assert_eq!(proof.signature.key().iteration, iteration);
        assert_eq!(proof.signature.key().loop_pass, loop_pass);
        assert_eq!(proof.gate_end_frame, gate_units * 6_000);
        seen_ids.push(proof.id);
    }
    assert_eq!(seen_ids, (1..=expected.len() as u64).collect::<Vec<_>>());
    assert_eq!(
        playback.mutable_instruments[runtime_index]
            .as_ref()
            .expect("mutable proof runtime")
            .next_occurrence_id(),
        expected.len() as u64
    );

    // Carry an active source occurrence across a compatible prepared revision
    // handoff during the third transport pass and compare its continuation.
    let mut active = SessionPlayback::new(prepare_mutable(&source_loop)).expect("active loop");
    let mut reference = SessionPlayback::new(prepare_mutable(&source_loop)).expect("loop oracle");
    for candidate in [&mut active, &mut reference] {
        candidate
            .apply(SessionPlaybackCommand::Play)
            .expect("start handoff fixture");
    }
    let mut prefix = vec![[0.0; 2]; 195_000];
    let mut reference_prefix = prefix.clone();
    active
        .render(&mut prefix)
        .expect("render active loop prefix");
    reference
        .render(&mut reference_prefix)
        .expect("render reference prefix");
    assert_eq!(prefix, reference_prefix);
    let active_proof = active.mutable_instruments[0]
        .as_ref()
        .expect("active mutable runtime")
        .occurrence_proofs()
        .iter()
        .find(|proof| !proof.note_off_sent)
        .copied()
        .expect("active source gate at handoff");
    let mut successor = SessionPlayback::new(prepare_mutable(&source_loop)).expect("successor");
    successor
        .try_inherit_state_from(&mut active)
        .expect("compatible combined-loop revision handoff");
    let inherited = successor.mutable_instruments[0]
        .as_ref()
        .expect("successor mutable runtime")
        .occurrence_proofs()
        .iter()
        .find(|proof| proof.id == active_proof.id)
        .copied()
        .expect("active occurrence identity survives handoff");
    assert_eq!(inherited, active_proof);
    let mut actual = vec![[0.0; 2]; 60_000];
    let mut expected_audio = actual.clone();
    successor.render(&mut actual).expect("render successor");
    reference
        .render(&mut expected_audio)
        .expect("render uninterrupted loop");
    assert_eq!(actual, expected_audio);
    assert_eq!(successor.clocks.arrangement_loop_pass, 4);
    assert_eq!(
        successor.mutable_instruments[0]
            .as_ref()
            .expect("successor mutable runtime")
            .next_occurrence_id(),
        reference.mutable_instruments[0]
            .as_ref()
            .expect("reference mutable runtime")
            .next_occurrence_id()
    );
}

#[test]
fn finite_bounce_preserves_mutable_source_phase_and_ignores_transport_wrapping() {
    for offset in [0, Q / 4, 5 * Q / 4] {
        let mut snapshot = arrangement_loop_project().snapshot();
        let (TrackContentSnapshot::Hybrid { midi_clips, .. }
        | TrackContentSnapshot::Instrument(midi_clips)) = &mut snapshot.tracks[0].content
        else {
            panic!("fixture midi");
        };
        midi_clips[0].playback_offset_raw = offset;
        snapshot.loop_region = Some(LoopRegion::new(0, 24_000, true).unwrap());
        let looped = legacy_project_from_snapshot(snapshot.clone()).unwrap();
        snapshot.loop_region = None;
        let reference = legacy_project_from_snapshot(snapshot).unwrap();
        let mut bounce =
            SessionPlayback::new_finite_arrangement_bounce(prepare_mutable(&looped), None, 120_000)
                .unwrap();
        let mut reference = SessionPlayback::new(prepare_mutable(&reference)).unwrap();
        assert!(bounce.is_linear_arrangement_export());
        bounce.apply(SessionPlaybackCommand::Play).unwrap();
        reference.apply(SessionPlaybackCommand::Play).unwrap();
        let mut rendered = 0;
        for count in [1, 137, 511].into_iter().cycle() {
            let count = count.min(120_000 - rendered);
            let mut actual = vec![[0.0; 2]; count];
            let mut expected = vec![[0.0; 2]; count];
            bounce.render(&mut actual).unwrap();
            reference.render(&mut expected).unwrap();
            assert_eq!(
                actual, expected,
                "finite source phase offset={offset} at {rendered}"
            );
            rendered += count;
            if rendered == 120_000 {
                break;
            }
        }
        assert_eq!(bounce.clocks.arrangement_loop_pass, 0);
        let playback = crate::playback::Playback::from_arrangement_preroll(bounce).unwrap();
        assert_eq!(playback.automation_capture_loop(), None);
        for frames in [0, MAX_FINITE_BOUNCE_FRAMES + 1, u64::MAX] {
            assert!(
                SessionPlayback::new_finite_arrangement_bounce(
                    prepare_mutable(&looped),
                    None,
                    frames,
                )
                .is_err()
            );
        }
    }
}

#[test]
fn linear_foreign_export_keeps_mutable_source_repeats_on_the_arrangement_clock() {
    const FRAMES: u64 = 96_000;
    let mut snapshot = arrangement_loop_project().snapshot();
    snapshot.loop_region = Some(LoopRegion::new(0, 48_000, true).expect("valid transport loop"));
    let project = legacy_project_from_snapshot(snapshot).expect("valid looped project");
    let revision = prepare_mutable(&project);
    let mut export =
        SessionPlayback::new_linear_arrangement_export_with_foreign(Arc::clone(&revision), None)
            .expect("admit the authored loops for foreign export");
    let mut bounce = SessionPlayback::new_finite_arrangement_bounce(revision, None, FRAMES)
        .expect("admit the same source for bounce");
    export.apply(SessionPlaybackCommand::Play).unwrap();
    bounce.apply(SessionPlaybackCommand::Play).unwrap();
    let mut actual = [[0.0; 2]; 256];
    let mut expected = [[0.0; 2]; 256];
    for start in (0..FRAMES).step_by(actual.len()) {
        export
            .render_with_foreign_processors(
                &mut actual,
                None,
                None,
                None,
                &mut hex_lattice::foreign::RefuseForeign,
            )
            .expect("render foreign export block");
        bounce.render(&mut expected).expect("render bounce block");
        assert_eq!(actual, expected, "export block at frame {start}");
    }
    assert_eq!(export.arrangement_frame(), FRAMES);
}

#[test]
fn mutable_transport_wrap_chases_as_fresh_attack_without_first_entry_duplicate() {
    let project = transport_loop_project(false);
    let revision = prepare_mutable(&project);
    let mut playback = SessionPlayback::new(revision).expect("admitted bounded transport loop");
    playback
        .apply(SessionPlaybackCommand::Play)
        .expect("start transport loop");
    let render = |playback: &mut SessionPlayback, count: usize| {
        let mut frames = vec![[0.0; 2]; count];
        playback.render(&mut frames).expect("render loop segment");
    };

    render(&mut playback, 48_000);
    assert_eq!(
        playback.mutable_instruments[0]
            .as_ref()
            .unwrap()
            .next_occurrence_id(),
        1
    );
    render(&mut playback, 48_000);
    assert_eq!(
        playback.mutable_instruments[0]
            .as_ref()
            .unwrap()
            .next_occurrence_id(),
        1
    );
    render(&mut playback, 1);
    let wrapped = playback.mutable_instruments[0]
        .as_ref()
        .expect("wrapped runtime")
        .proofs()
        .find(|proof| proof.signature.key().loop_pass == 1)
        .expect("fresh occurrence on the first actual wrap");
    // The wrapped attack starts at performance frame 96k. Its remaining
    // authored gate is 24k frames, so it ends at 120k (not 144k, which would
    // incorrectly shift the note's full original duration).
    assert_eq!(wrapped.gate_end_frame, 5 * 24_000);
    assert_eq!(wrapped.onset_frame, 4 * 24_000);

    let whole = render_transport_project(&project, 200_000, &[200_000]);
    let partitioned = render_transport_project(&project, 200_000, &[1, 17, 127, 256]);
    let expanded = render_transport_project(&transport_loop_project(true), 200_000, &[200_000]);
    assert_eq!(whole, partitioned);
    assert_eq!(partitioned, expanded);
}

#[test]
fn interactive_start_one_frame_before_wrap_matches_authored_attack_and_note_off() {
    let looped = transport_loop_project(false);
    let revision = prepare_mutable(&looped);
    let mut snapshot = transport_loop_project(true).snapshot();
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut snapshot.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let note = &mut midi_clips[0].notes[0];
    note.start_raw = beat_raw_for_frames(1);
    note.duration_raw = Q;
    midi_clips[0].notes.truncate(1);
    let oracle = legacy_project_from_snapshot(snapshot).expect("valid linear oracle");
    let expected = render_transport_project(&oracle, 24_065, &[256]);
    assert_eq!(expected[0], [0.0; 2]);
    assert!(
        expected[1..24_001]
            .iter()
            .flatten()
            .any(|sample| *sample != 0.0)
    );
    assert!(
        expected[24_041..]
            .iter()
            .flatten()
            .all(|sample| *sample == 0.0)
    );

    for block in [1, 17, 64, 128, 256, 512] {
        let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        playback.play_from(95_999).unwrap();
        playback.render(&mut []).unwrap();
        assert_eq!(playback.arrangement_frame(), 95_999);
        let mut actual = vec![[0.0; 2]; expected.len()];
        for chunk in actual.chunks_mut(block) {
            playback.render(chunk).unwrap();
        }
        assert_eq!(actual, expected, "block size {block}");
        assert_eq!(playback.arrangement_frame(), 72_064);
        assert_eq!(playback.performance_frame(), 120_064);
    }
}

#[test]
fn mutable_transport_density_allows_empty_short_loops_and_rejects_dense_short_loops() {
    let mut empty = transport_loop_project(false).snapshot();
    empty.loop_region = Some(LoopRegion::new(0, 1, true).expect("valid one-frame loop"));
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut empty.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    midi_clips[0].notes.clear();
    let empty = legacy_project_from_snapshot(empty).expect("valid empty short loop");
    assert!(SessionPlayback::new(prepare_mutable(&empty)).is_ok());

    let mut dense = transport_loop_project(false).snapshot();
    dense.loop_region = Some(LoopRegion::new(0, 1, true).expect("valid one-frame loop"));
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut dense.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    midi_clips[0].notes[0].start_raw = 0;
    midi_clips[0].notes[0].duration_raw = Q;
    let dense = legacy_project_from_snapshot(dense).expect("valid dense short loop");
    assert_eq!(
        SessionPlayback::new(prepare_mutable(&dense)).err(),
        Some(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
}

#[test]
fn mutable_transport_admission_counts_intro_releases_at_the_first_wrap_seam() {
    let mut snapshot = project(1.0, 0, 5 * Q).snapshot();
    let track = &mut snapshot.tracks[0];
    track.instrument.as_mut().expect("fixture instrument").state =
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            1,
            vec![0],
        )
        .expect("valid test instrument state");
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut track.content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let clip = &mut midi_clips[0];
    clip.notes = (0..63)
        .map(|index| MidiNoteSnapshot {
            active: true,
            id: 100 + index,
            start_raw: 0,
            duration_raw: 2 * Q,
            pitch: 36 + index as u8,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        })
        .chain(std::iter::once(MidiNoteSnapshot {
            active: true,
            id: 200,
            start_raw: 2 * Q,
            duration_raw: Q,
            pitch: 60,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        }))
        .collect();
    clip.length_raw = 5 * Q;
    clip.source_length_raw = 5 * Q;
    clip.source_start_raw = 0;
    clip.loop_start_raw = 0;
    clip.loop_end_raw = 5 * Q;
    clip.looping = false;
    snapshot.next_id = 201;
    snapshot.loop_region = Some(LoopRegion::new(48_004, 48_013, true).expect("short loop"));
    let project = legacy_project_from_snapshot(snapshot).expect("valid seam-density project");

    // The 63 intro gates end before loop_start and release across the first
    // wrap. The single active loop note keeps steady-state density below 64,
    // while its old release plus fresh wrapped attack pushes the first seam
    // above the track's 64-voice limit.
    assert_eq!(
        SessionPlayback::new(prepare_mutable(&project)).err(),
        Some(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
}

#[test]
fn mutable_transport_counts_each_boundary_release_once() {
    let revision = prepare_mutable(&transport_loop_project(false));
    let track = &revision.arrangement().tracks()[0];
    // The fixture note runs from frame 24,000 to 72,000. Exercise both
    // an authored release and a gate clipped by the end of the loop.
    for (end, required) in [(72_000, 2), (49_024, 2), (48_128, 4)] {
        let region = LoopRegion::new(48_000, end, true).unwrap();
        let admit = |events| admit_track(track, region, 0, events, 1, ReleasePolicy::CountAll);
        assert_eq!(admit(required), Ok(1), "loop ending at {end}");
        assert_eq!(
            admit(required - 1),
            Err(SessionPlaybackError::MutableInstrumentLoopDensity)
        );
    }
}

#[test]
fn mutable_transport_admission_respects_lower_device_event_and_voice_limits() {
    let mut snapshot = transport_loop_project(false).snapshot();
    let duplicate_id = snapshot.next_id;
    snapshot.next_id += 1;
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut snapshot.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let mut duplicate = midi_clips[0].notes[0].clone();
    duplicate.id = duplicate_id;
    // Same simultaneous event/voice pressure on a distinct valid pitch.
    duplicate.pitch += 1;
    midi_clips[0].notes.push(duplicate);
    let project = legacy_project_from_snapshot(snapshot).expect("valid duplicated loop notes");
    let revision = prepare_mutable(&project);
    let track = &revision.arrangement().tracks()[0];
    let region = revision
        .arrangement()
        .loop_region()
        .expect("fixture transport loop");

    for policy in [
        ReleasePolicy::CountAll,
        ReleasePolicy::Steal,
        ReleasePolicy::StealWithActiveIds,
    ] {
        assert_eq!(
            admit_track(track, region, 16, 1, 64, policy),
            Err(SessionPlaybackError::MutableInstrumentLoopDensity)
        );
        assert_eq!(
            admit_track(track, region, 16, 256, 1, policy),
            Err(SessionPlaybackError::MutableInstrumentLoopDensity),
            "two held voices exceed one slot even with release stealing"
        );
    }
}

#[test]
fn stealing_transport_loop_admission_bounds_held_voices_not_seam_releases() {
    // The single chased loop note releases for longer than its silent gap,
    // so each wrap's fresh chase overlaps the previous release.
    let revision = prepare_mutable(&transport_loop_project(false));
    let track = &revision.arrangement().tracks()[0];
    let region = revision
        .arrangement()
        .loop_region()
        .expect("fixture transport loop");
    let admit = |voices, releases| admit_track(track, region, 30_000, 256, voices, releases);
    assert_eq!(
        admit(64, ReleasePolicy::CountAll),
        Ok(2),
        "releases cross the seam"
    );
    assert_eq!(
        admit(1, ReleasePolicy::CountAll),
        Err(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
    assert_eq!(
        admit(1, ReleasePolicy::Steal),
        Ok(2),
        "only one voice is ever held; the envelope keeps the release"
    );
    let period = region.end() - region.start();
    assert_eq!(
        admit_track(track, region, 64 * period, 256, 1, ReleasePolicy::Steal),
        Ok(65)
    );
    assert_eq!(
        admit_track(track, region, 128 * period, 256, 1, ReleasePolicy::Steal),
        Err(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
    assert!(
        admit_track(
            track,
            region,
            128 * period,
            256,
            1,
            ReleasePolicy::StealWithActiveIds,
        )
        .is_ok()
    );
}

#[test]
fn finite_arrangement_admission_bounds_aggregate_edges_across_clips() {
    let mut snapshot = project(1.0, 0, 5 * Q).snapshot();
    let track = &mut snapshot.tracks[0];
    track.instrument.as_mut().expect("fixture instrument").state =
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            1,
            vec![0],
        )
        .expect("valid test instrument state");
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut track.content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let template = midi_clips[0].clone();
    let long_length = beat_raw_for_frames(250);
    midi_clips[0].length_raw = long_length;
    midi_clips[0].source_length_raw = long_length;
    midi_clips[0].loop_end_raw = long_length;
    midi_clips[0].notes = (0..48)
        .map(|index| MidiNoteSnapshot {
            active: true,
            id: 100 + index,
            start_raw: 0,
            duration_raw: long_length,
            pitch: 36 + (index % 48) as u8,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        })
        .collect();
    let short_length = beat_raw_for_frames(2);
    let note_length = beat_raw_for_frames(1);
    let short_region_start = long_length + beat_raw_for_frames(1);
    for index in 0..128_u64 {
        let start_raw = short_region_start + index * short_length;
        let mut clip = template.clone();
        clip.id = 1_000 + index;
        clip.start_raw = start_raw;
        clip.length_raw = short_length;
        clip.source_length_raw = short_length;
        clip.source_start_raw = 0;
        clip.loop_start_raw = 0;
        clip.loop_end_raw = short_length;
        clip.looping = false;
        clip.notes = vec![MidiNoteSnapshot {
            active: true,
            id: 2_000 + index,
            start_raw: 0,
            duration_raw: note_length,
            pitch: 60,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        }];
        midi_clips.push(clip);
    }
    snapshot.next_id = 2_128;
    snapshot.loop_region = Some(LoopRegion::new(600, 800, true).expect("valid transport loop"));
    let project = legacy_project_from_snapshot(snapshot).expect("valid adjacent clip fixture");

    // One finite 256-frame query spans 48 long notes and 128 short clips. Its
    // aggregate NoteOn/NoteOff edges exceed the host capacity, although no
    // more than 48 voices overlap. Reject at candidate preparation, before a
    // transport-loop runtime can be constructed.
    assert_eq!(
        super::source_loop_tests::try_prepare_mutable(&project).unwrap_err(),
        crate::Invalid("mutable midi event density exceeds the instrument capacity per query")
    );
}

#[test]
fn transport_loop_edge_proof_catches_wrap_edges_after_finite_admission() {
    let mut snapshot = project(1.0, 0, 5 * Q).snapshot();
    let first_note_id = snapshot.next_id;
    let track = &mut snapshot.tracks[0];
    track.instrument.as_mut().expect("fixture instrument").state =
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            1,
            vec![0],
        )
        .expect("valid test instrument state");
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut track.content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    let clip = &mut midi_clips[0];
    clip.length_raw = beat_raw_for_frames(2_000);
    clip.source_length_raw = clip.length_raw;
    clip.loop_start_raw = 0;
    clip.loop_end_raw = clip.source_length_raw;
    clip.looping = false;
    clip.notes = (0..128_u64)
        .map(|index| MidiNoteSnapshot {
            active: true,
            id: first_note_id + index,
            start_raw: beat_raw_for_frames(17 + index),
            duration_raw: beat_raw_for_frames(1),
            pitch: 36 + (index % 48) as u8,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        })
        .chain((0..64_u64).map(|index| MidiNoteSnapshot {
            active: true,
            id: first_note_id + 128 + index,
            start_raw: beat_raw_for_frames(450),
            duration_raw: beat_raw_for_frames(550),
            pitch: 36 + index as u8,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        }))
        .collect();
    snapshot.next_id = first_note_id + 192;
    snapshot.loop_region = Some(LoopRegion::new(0, 800, true).expect("valid transport loop"));
    let project = legacy_project_from_snapshot(snapshot).expect("valid edge-density project");

    // The finite Arrangement has at most 256 edges in any 256-frame window,
    // at most 128 onsets, and at most 64 release-inclusive voices. On a
    // transport wrap, however, the 64 gate-offs clamped to loop end map to
    // phase zero alongside the 256 short-note edges in phases 17 through 145.
    let finite = prepare_mutable(&project);
    assert_eq!(
        SessionPlayback::new(finite).err(),
        Some(SessionPlaybackError::MutableInstrumentLoopDensity)
    );
}

#[test]
fn mutable_transport_handoff_ignores_pre_loop_release_only_candidate() {
    let mut old_snapshot = project(1.0, 0, 5 * Q).snapshot();
    let track = &mut old_snapshot.tracks[0];
    track.instrument.as_mut().expect("fixture instrument").state =
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("test.instrument.mutable.feedback"),
            1,
            vec![0],
        )
        .expect("valid instrument state");
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut track.content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    midi_clips[0].notes = vec![MidiNoteSnapshot {
        active: true,
        id: 42,
        start_raw: beat_raw_for_frames(47_996),
        duration_raw: beat_raw_for_frames(1),
        pitch: 60,
        channel: 0,
        velocity: 100,
        expression: Default::default(),
        expression_points: Vec::new(),
    }];
    old_snapshot.next_id = 43;
    old_snapshot.loop_region = Some(LoopRegion::new(48_000, 48_001, true).expect("short loop"));
    let old_project = legacy_project_from_snapshot(old_snapshot).expect("valid release fixture");
    let mut new_snapshot = old_project.snapshot();
    let (TrackContentSnapshot::Hybrid { midi_clips, .. }
    | TrackContentSnapshot::Instrument(midi_clips)) = &mut new_snapshot.tracks[0].content
    else {
        panic!("fixture Arrangement MIDI clip")
    };
    midi_clips[0].notes[0].velocity = 101;
    let new_project = legacy_project_from_snapshot(new_snapshot).expect("valid edited fixture");

    let mut previous = SessionPlayback::new(prepare_mutable(&old_project)).expect("old loop");
    previous
        .apply(SessionPlaybackCommand::Play)
        .expect("start old loop");
    let mut through_wrap = vec![[0.0; 2]; 48_001];
    previous
        .render(&mut through_wrap)
        .expect("render release through the first wrap");
    assert_eq!(previous.clocks.arrangement_loop_pass, 1);
    assert!(
        previous.mutable_instruments[0]
            .as_ref()
            .expect("old mutable runtime")
            .proofs()
            .any(|proof| proof.note_off_sent
                && proof.quiet_deadline_frame > previous.clocks.performance_frame)
    );

    let mut candidate = SessionPlayback::new(prepare_mutable(&new_project)).expect("new loop");
    candidate
        .try_inherit_state_from(&mut previous)
        .expect("release-only source span must not be treated as a new chase");
    assert_eq!(candidate.clocks.arrangement_loop_pass, 1);
}

#[test]
fn resident_session_batch_loop_overflow_preserves_pending_launch_for_retry() {
    let mut fixture = crate::signal_graph::tests::fixture(&[&[7], &[], &[], &[]], 32);
    fixture
        .editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 4,
            end: 24,
            enabled: true,
        }))
        .unwrap();
    let Created::Scene(scene) = fixture
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    for &track in &fixture.tracks {
        let asset = fixture.editor.project().track(track).unwrap().clips()[0].asset();
        fixture
            .editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "clip".into(),
                    asset,
                    source_start: 0,
                    source_end: 32,
                },
            ))
            .unwrap();
    }
    let revision = crate::signal_graph::tests::prepare(&fixture).unwrap();
    let mut failed = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for runtime in [&mut failed, &mut reference] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        runtime.clocks.arrangement_frame = 23;
        runtime.clocks.performance_frame = 23;
        runtime.clocks.arrangement_loop_pass = u64::MAX;
    }
    let mut rejected = [[7.0; 2]; 2];
    assert_eq!(
        failed.render(&mut rejected),
        Err(SessionPlaybackError::ArithmeticOverflow)
    );
    assert_eq!(rejected, [[0.0; 2]; 2]);
    assert_eq!(
        (
            failed.clocks.performance_frame,
            failed.clocks.arrangement_frame,
            failed.clocks.arrangement_loop_pass
        ),
        (23, 23, u64::MAX)
    );
    failed.clocks.arrangement_loop_pass = 0;
    reference.clocks.arrangement_loop_pass = 0;
    let mut actual = [[0.0; 2]; 16];
    let mut expected = [[0.0; 2]; 16];
    failed.render(&mut actual).unwrap();
    reference.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    assert!(actual.iter().any(|frame| *frame != [0.0; 2]));
    for &track in &fixture.tracks {
        assert_eq!(failed.owner(track), reference.owner(track));
    }
    assert_eq!(
        (
            failed.clocks.performance_frame,
            failed.clocks.arrangement_frame,
            failed.clocks.arrangement_loop_pass
        ),
        (
            reference.clocks.performance_frame,
            reference.clocks.arrangement_frame,
            reference.clocks.arrangement_loop_pass
        )
    );
}

#[test]
fn resident_batch_loop_overflow_rolls_back_before_retry() {
    let mut fixture = crate::signal_graph::tests::fixture(&[&[7]], 32);
    fixture
        .editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 4,
            end: 24,
            enabled: true,
        }))
        .unwrap();
    let revision = crate::signal_graph::tests::prepare(&fixture).unwrap();
    let mut failed = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for runtime in [&mut failed, &mut reference] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        assert_eq!(runtime.scratch.resident_sources.len(), 1);
        runtime.clocks.arrangement_frame = 23;
        runtime.clocks.performance_frame = 23;
        runtime.clocks.arrangement_loop_pass = u64::MAX;
    }
    let mut rejected = [[7.0; 2]; 2];
    assert_eq!(
        failed.render(&mut rejected),
        Err(SessionPlaybackError::ArithmeticOverflow)
    );
    assert_eq!(rejected, [[0.0; 2]; 2]);
    assert_eq!(
        (
            failed.clocks.performance_frame,
            failed.clocks.arrangement_frame,
            failed.clocks.arrangement_loop_pass
        ),
        (23, 23, u64::MAX)
    );
    failed.clocks.arrangement_loop_pass = 0;
    reference.clocks.arrangement_loop_pass = 0;
    let mut actual = [[0.0; 2]; 16];
    let mut expected = [[0.0; 2]; 16];
    failed.render(&mut actual).unwrap();
    reference.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        (
            failed.clocks.performance_frame,
            failed.clocks.arrangement_frame,
            failed.clocks.arrangement_loop_pass
        ),
        (
            reference.clocks.performance_frame,
            reference.clocks.arrangement_frame,
            reference.clocks.arrangement_loop_pass
        )
    );
}

#[test]
fn mutable_transport_pass_overflow_rolls_back_block_and_clock_for_retry() {
    let revision = prepare_mutable(&transport_loop_project(false));
    let mut failed = SessionPlayback::new(Arc::clone(&revision)).expect("admitted transport loop");
    let mut oracle = SessionPlayback::new(revision).expect("admitted transport loop oracle");
    for playback in [&mut failed, &mut oracle] {
        playback
            .apply(SessionPlaybackCommand::Play)
            .expect("start transport loop");
        playback.clocks.arrangement_frame = 4 * 24_000 - 1;
        playback.clocks.performance_frame = playback.clocks.arrangement_frame;
        playback.clocks.arrangement_loop_pass = u64::MAX;
    }

    let mut rejected = [[7.0; 2]; 2];
    assert_eq!(
        failed.render(&mut rejected),
        Err(SessionPlaybackError::ArithmeticOverflow)
    );
    assert_eq!(rejected, [[0.0; 2]; 2]);
    assert_eq!(failed.performance_frame(), 4 * 24_000 - 1);
    assert_eq!(failed.arrangement_frame(), 4 * 24_000 - 1);
    assert_eq!(failed.clocks.arrangement_loop_pass, u64::MAX);
    let runtime = failed.mutable_instruments[0]
        .as_mut()
        .expect("mutable instrument runtime");
    assert!(runtime.occurrence_proofs().is_empty());

    failed.clocks.arrangement_loop_pass = 0;
    oracle.clocks.arrangement_loop_pass = 0;
    let mut retried = [[0.0; 2]; 2];
    let mut reference = [[0.0; 2]; 2];
    failed.render(&mut retried).expect("retry wrapped block");
    oracle
        .render(&mut reference)
        .expect("render oracle wrapped block");
    assert_eq!(retried, reference);
    assert_eq!(
        failed.clocks.arrangement_loop_pass,
        oracle.clocks.arrangement_loop_pass
    );
}

#[test]
fn mutable_transport_wrap_pass_and_live_gate_survive_revision_handoff() {
    let project = transport_loop_project(false);
    let revision = prepare_mutable(&project);
    let mut active = SessionPlayback::new(Arc::clone(&revision)).expect("admitted loop");
    let mut reference = SessionPlayback::new(revision).expect("admitted loop reference");
    for playback in [&mut active, &mut reference] {
        playback
            .apply(SessionPlaybackCommand::Play)
            .expect("start transport");
    }
    let mut prefix = vec![[0.0; 2]; 4 * 24_000 + 1];
    let mut reference_prefix = prefix.clone();
    active
        .render(&mut prefix)
        .expect("render through first wrap");
    reference
        .render(&mut reference_prefix)
        .expect("render reference through first wrap");
    assert_eq!(prefix, reference_prefix);
    assert_eq!(active.clocks.arrangement_loop_pass, 1);
    assert!(
        active.mutable_instruments[0]
            .as_ref()
            .expect("mutable runtime")
            .proofs()
            .any(|proof| proof.signature.key().loop_pass == 1 && !proof.note_off_sent)
    );

    let mut changed_bounds = project.snapshot();
    changed_bounds.loop_region = Some(LoopRegion::new(48_000, 120_000, true).expect("new loop"));
    let changed_bounds = legacy_project_from_snapshot(changed_bounds).expect("valid new bounds");
    let mut refused =
        SessionPlayback::new(prepare_mutable(&changed_bounds)).expect("new loop density admitted");
    assert_eq!(
        refused.try_inherit_state_from(&mut active),
        Err(SessionPlaybackError::MutableInstrumentLoopBoundsActive)
    );
    assert_eq!(active.clocks.arrangement_loop_pass, 1);

    let mut tempo_active =
        SessionPlayback::new(prepare_mutable(&project)).expect("active tempo fixture");
    let mut tempo_reference =
        SessionPlayback::new(prepare_mutable(&project)).expect("tempo oracle");
    for playback in [&mut tempo_active, &mut tempo_reference] {
        playback
            .apply(SessionPlaybackCommand::Play)
            .expect("start tempo fixture");
    }
    let mut tempo_prefix = vec![[0.0; 2]; 4 * 24_000 + 1];
    let mut tempo_oracle_prefix = tempo_prefix.clone();
    tempo_active
        .render(&mut tempo_prefix)
        .expect("render tempo fixture through wrap");
    tempo_reference
        .render(&mut tempo_oracle_prefix)
        .expect("render tempo oracle through wrap");
    assert_eq!(tempo_prefix, tempo_oracle_prefix);

    let mut changed_tempo = project.snapshot();
    changed_tempo.tempo_points[0] = hex_project::TempoPoint::new(
        hex_project::BeatTime::ZERO,
        hex_project::Tempo::new(60_000_000).expect("valid changed tempo"),
    );
    let changed_tempo = legacy_project_from_snapshot(changed_tempo).expect("valid tempo edit");
    let mut tempo_candidate = SessionPlayback::new(prepare_mutable(&changed_tempo))
        .expect("tempo-edited loop density admitted");
    // Pulse #4117: the tempo edit no longer refuses. The chased loop gate is
    // released at the cut, keeping the same occurrence, and the remapped
    // pre-cut onset is suppressed rather than chased again.
    let chased = tempo_active.mutable_instruments[0]
        .as_ref()
        .expect("mutable runtime")
        .proofs()
        .find(|proof| proof.signature.key().loop_pass == 1 && !proof.note_off_sent)
        .expect("chased loop gate")
        .id;
    tempo_candidate
        .try_inherit_state_from(&mut tempo_active)
        .expect("tempo edit keeps the chased loop gate's beat");
    let proofs = |playback: &SessionPlayback| {
        playback.mutable_instruments[0]
            .as_ref()
            .expect("carried mutable runtime")
            .proofs()
            .collect::<Vec<_>>()
    };
    let cut = tempo_candidate.performance_frame();
    assert!(
        proofs(&tempo_candidate)
            .iter()
            .any(|proof| proof.id == chased && proof.gate_end_frame == cut)
    );
    tempo_candidate
        .render(&mut [[0.0; 2]; 128])
        .expect("render after the tempo edit");
    assert!(
        proofs(&tempo_candidate)
            .iter()
            .all(|proof| proof.id == chased && proof.note_off_sent)
    );
    let mut successor = SessionPlayback::new(prepare_mutable(&project)).expect("same loop");
    successor
        .try_inherit_state_from(&mut active)
        .expect("preserve loop pass on handoff");
    assert_eq!(successor.clocks.arrangement_loop_pass, 1);
    let mut actual = [[0.0; 2]; 128];
    let mut expected = [[0.0; 2]; 128];
    successor.render(&mut actual).expect("render successor");
    reference
        .render(&mut expected)
        .expect("render uninterrupted oracle");
    assert_eq!(actual, expected);
}

/// The reconstructed snapshot replaces the MIDI source identity as well as
/// the scope. Without a continuity proof, restart at the cursor (Pulse #3731).
/// With the cursor inside, before or after the new loop and at different
/// block sizes, the result equals a fresh Play-from at that cursor: the held
/// note is chased once, with no stuck or duplicated voice.
#[test]
fn live_loop_edit_during_a_held_arrangement_note_restarts_at_the_cursor() {
    let project = transport_loop_project(false);
    // The held note spans 24_000..72_000; the edit lands at frame 30_000.
    // Cursor inside, before and after the new loop, each at its own block size.
    for (start, end, block) in [
        (24_000, 120_000, 7),
        (36_000, 144_000, 64),
        (0, 27_000, 509),
    ] {
        let mut changed = project.snapshot();
        changed.loop_region = Some(LoopRegion::new(start, end, true).expect("new loop"));
        let changed = legacy_project_from_snapshot(changed).expect("valid new bounds");
        let mut active = SessionPlayback::new(prepare_mutable(&project)).expect("old loop");
        active
            .apply(SessionPlaybackCommand::Play)
            .expect("start transport");
        active
            .render(&mut vec![[0.0; 2]; 30_000])
            .expect("render into the held note");
        assert!(
            active.mutable_instruments[0]
                .as_ref()
                .expect("mutable runtime")
                .proofs()
                .any(|proof| !proof.note_off_sent),
            "the note is held at the edit"
        );
        let revision = prepare_mutable(&changed);
        let mut candidate = SessionPlayback::new(Arc::clone(&revision)).expect("new loop");
        let report = candidate
            .try_inherit_state_live_from(&mut active)
            .expect("live loop edit applies");
        assert!(report.running_audio_restart());
        let context = format!("loop {start}..{end}, block {block}");
        assert!(candidate.playing(), "{context}");
        assert_eq!(candidate.arrangement_frame(), 30_000, "{context}");
        assert_eq!(
            candidate.loop_region(),
            Some(LoopRegion::new(start, end, true).expect("new loop")),
            "{context}"
        );
        let mut oracle = SessionPlayback::new(revision).expect("oracle");
        oracle.play_from(30_000).expect("oracle play-from");
        // Through the held note's end (72_000) and past each new loop edge.
        let mut actual = vec![[0.0; 2]; 43_000];
        let mut expected = actual.clone();
        for (actual, expected) in actual.chunks_mut(block).zip(expected.chunks_mut(block)) {
            candidate.render(actual).expect("render after edit");
            oracle.render(expected).expect("render oracle");
        }
        assert!(
            actual == expected,
            "restart equals play-from at the cursor; {context}"
        );
        assert!(
            actual[..block]
                .iter()
                .flatten()
                .any(|sample| *sample != 0.0),
            "the held note is chased; {context}"
        );
    }
}

#[test]
fn live_loop_edit_away_from_wrap_keeps_held_note_output_continuous() {
    let project = transport_loop_project(false);
    let mut editor = hex_project::Editor::new(project.clone(), 8).expect("editor");
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 24_000,
                end: 120_000,
                enabled: true,
            },
        ))
        .expect("canonical loop edit");
    let changed = editor.project();
    let mut active = SessionPlayback::new(prepare_mutable(&project)).expect("old loop");
    let mut reference = SessionPlayback::new(prepare_mutable(&project)).expect("reference loop");
    for playback in [&mut active, &mut reference] {
        playback.apply(SessionPlaybackCommand::Play).expect("play");
    }
    let mut prefix = vec![[0.0; 2]; 30_000];
    let mut reference_prefix = prefix.clone();
    active.render(&mut prefix).expect("render to edit");
    reference
        .render(&mut reference_prefix)
        .expect("render reference");
    assert_eq!(prefix, reference_prefix);
    assert!(
        active.mutable_instruments[0]
            .as_ref()
            .expect("mutable runtime")
            .proofs()
            .any(|proof| !proof.note_off_sent)
    );

    let proofs = active.mutable_instruments[0]
        .as_ref()
        .unwrap()
        .proofs()
        .collect::<Vec<_>>();
    let mut successor = SessionPlayback::new(prepare_mutable(changed)).expect("new loop");
    successor
        .try_inherit_state_from(&mut active)
        .expect("strict handoff proves continuity");
    assert_eq!(
        successor.mutable_instruments[0]
            .as_ref()
            .unwrap()
            .proofs()
            .collect::<Vec<_>>(),
        proofs
    );
    let mut actual = [[0.0; 2]; 256];
    let mut expected = actual;
    successor.render(&mut actual).expect("render successor");
    reference
        .render(&mut expected)
        .expect("render uninterrupted");
    let max_difference = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(actual, expected)| (actual - expected).abs())
        .fold(0.0_f32, f32::max);
    assert_eq!(max_difference, 0.0, "loop edit changed held-note output");

    // Compare through NoteOff and tail expiry, before either transport wraps.
    let mut actual = vec![[0.0; 2]; 72_017 - 30_256];
    let mut expected = actual.clone();
    for (actual, expected) in actual.chunks_mut(17).zip(expected.chunks_mut(17)) {
        successor.render(actual).unwrap();
        reference.render(expected).unwrap();
    }
    assert_eq!(actual, expected);
    assert!(
        successor.mutable_instruments[0]
            .as_ref()
            .unwrap()
            .proofs()
            .next()
            .is_none()
    );

    // After expiry, the next wrap must follow the new loop, including a new
    // occurrence, rather than retaining the predecessor's transport program.
    let mut new_reference = SessionPlayback::new(prepare_mutable(changed)).unwrap();
    new_reference.apply(SessionPlaybackCommand::Play).unwrap();
    new_reference.render(&mut vec![[0.0; 2]; 72_017]).unwrap();
    let mut actual = vec![[0.0; 2]; 145_000 - 72_017];
    let mut expected = actual.clone();
    for (actual, expected) in actual.chunks_mut(127).zip(expected.chunks_mut(127)) {
        successor.render(actual).unwrap();
        new_reference.render(expected).unwrap();
    }
    assert_eq!(actual, expected);
    assert_eq!(successor.clocks.arrangement_loop_pass, 1);
}

#[test]
fn live_scope_moves_across_cursor_restore_gate_at_the_actual_wrap() {
    use hex_project::{Command, Editor, TrackCommand};
    // The note spans 24_000..72_000. Start with a gate limited by the
    // wrap and move its deadline both into and out of the linear range.
    let mut editor = Editor::new(transport_loop_project(false), 8).unwrap();
    let bounds = |start, end| {
        Command::from(TrackCommand::SetLoopRegion {
            start,
            end,
            enabled: true,
        })
    };
    editor.execute(bounds(24_000, 48_000)).unwrap();
    let revision = prepare_mutable(editor.project());
    let mut active = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for playback in [&mut active, &mut reference] {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut vec![[0.0; 2]; 54_000]).unwrap();
        assert_eq!(playback.arrangement_frame(), 30_000);
    }
    for (start, end) in [(0, 27_000), (36_000, 144_000), (24_000, 48_000)] {
        editor.execute(bounds(start, end)).unwrap();
        let mut next = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
        let report = next.try_inherit_state_live_from(&mut active).unwrap();
        let mut expected = [[0.0; 2]; 128];
        let mut actual = expected;
        reference.render(&mut expected).unwrap();
        next.render(&mut actual).unwrap();
        assert!(expected.iter().flatten().any(|sample| *sample != 0.0));
        assert!(
            actual == expected,
            "moving to {start}..{end} changed the held note"
        );
        assert!(!report.running_audio_restart());
        active = next;
    }
    let mut expected = vec![[0.0; 2]; 43_000];
    let mut actual = expected.clone();
    reference.render(&mut expected).unwrap();
    active.render(&mut actual).unwrap();
    assert!(actual == expected, "gate did not follow the restored loop");
    assert_eq!(active.arrangement_frame(), reference.arrangement_frame());
}

#[test]
fn moving_enabled_scope_after_wrap_keeps_sounding_arrangement_note() {
    let project = transport_loop_project(false);
    let revision = prepare_mutable(&project);
    let mut playing = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut uninterrupted = SessionPlayback::new(revision).unwrap();
    // The first wrap chases the note at 48_000. Drag the scope while that
    // occurrence is sounding, before either the old or new end is reached.
    let mut prefix = vec![[0.0; 2]; 98_000];
    for playback in [&mut playing, &mut uninterrupted] {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut prefix).unwrap();
        assert_eq!(
            (
                playback.arrangement_frame(),
                playback.clocks.arrangement_loop_pass
            ),
            (50_000, 1)
        );
    }
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 60_000,
                end: 108_000,
                enabled: true,
            },
        ))
        .unwrap();
    let mut moved = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
    let report = moved.try_inherit_state_live_from(&mut playing).unwrap();
    assert!(
        !report.running_audio_restart(),
        "scope move restarted sounding audio"
    );
    let mut actual = vec![[0.0; 2]; 22_017];
    let mut expected = actual.clone();
    moved.render(&mut actual).unwrap();
    uninterrupted.render(&mut expected).unwrap();
    assert!(expected.iter().flatten().any(|sample| *sample != 0.0));
    assert!(
        actual == expected,
        "scope move changed the held note or its release"
    );
    moved.render(&mut vec![[0.0; 2]; 108_001 - 72_017]).unwrap();
    assert_eq!(
        (
            moved.arrangement_frame(),
            moved.clocks.arrangement_loop_pass
        ),
        (60_001, 2)
    );
}

#[test]
fn canonical_loop_edit_rejects_gate_tail_boundary_and_anchor_without_consuming_donor() {
    for (end, anchored) in [
        (71_999, false),
        (72_000, false),
        (72_016, false),
        (120_000, true),
    ] {
        let project = transport_loop_project(false);
        let mut editor = hex_project::Editor::new(project.clone(), 8).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 24_000,
                    end,
                    enabled: true,
                },
            ))
            .unwrap();
        let mut active = SessionPlayback::new(prepare_mutable(&project)).unwrap();
        let mut reference = SessionPlayback::new(prepare_mutable(&project)).unwrap();
        for playback in [&mut active, &mut reference] {
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut vec![[0.0; 2]; 30_000]).unwrap();
        }
        if anchored {
            let beat = active.timing_view().frame_to_beat(30_000).unwrap();
            active.clocks.anchor = Some(crate::prepared_tempo::SessionClockAnchor {
                cut_frame: 30_000,
                old_beat: beat,
                new_beat: beat,
            });
        }
        let mut candidate = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
        assert_eq!(
            candidate.try_inherit_state_from(&mut active),
            Err(SessionPlaybackError::MutableInstrumentLoopBoundsActive)
        );
        let mut actual = [[0.0; 2]; 256];
        let mut expected = actual;
        active.render(&mut actual).unwrap();
        reference.render(&mut expected).unwrap();
        assert_eq!(
            actual, expected,
            "refusal preserves donor for end={end}, anchor={anchored}"
        );
    }
}

#[test]
fn canonical_loop_enable_disable_preserves_held_gate() {
    for enabled in [false, true] {
        let mut editor = hex_project::Editor::new(transport_loop_project(false), 8).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 48_000,
                    end: 96_000,
                    enabled: !enabled,
                },
            ))
            .unwrap();
        let old = editor.project().clone();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 24_000,
                    end: 120_000,
                    enabled,
                },
            ))
            .unwrap();
        let mut active = SessionPlayback::new(prepare_mutable(&old)).unwrap();
        let mut reference = SessionPlayback::new(prepare_mutable(&old)).unwrap();
        for playback in [&mut active, &mut reference] {
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut vec![[0.0; 2]; 30_000]).unwrap();
        }
        let mut candidate = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
        candidate.try_inherit_state_live_from(&mut active).unwrap();
        let mut actual = [[0.0; 2]; 256];
        let mut expected = actual;
        candidate.render(&mut actual).unwrap();
        reference.render(&mut expected).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn live_loop_toggle_preserves_sounding_notes_inside_near_and_beyond_the_loop() {
    // At 30,000 a note is held until 72,000. Compare against an uninterrupted
    // render until the next real wrap, including the first callback after each edit.
    for (start, end, frame, enabled) in [
        (24_000, 48_000, 30_000, false),
        (24_000, 30_256, 30_000, false),
        (0, 27_000, 30_000, false),
        (24_000, 48_000, 30_000, true),
        (24_000, 30_256, 30_000, true),
        (24_000, 48_000, 54_000, true),
    ] {
        let mut editor = hex_project::Editor::new(transport_loop_project(false), 8).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start,
                    end,
                    enabled,
                },
            ))
            .unwrap();
        let mut active = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
        let mut reference = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
        for playback in [&mut active, &mut reference] {
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut vec![[0.0; 2]; frame]).unwrap();
        }
        for _ in 0..2 {
            editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::ToggleLoopRegion,
                ))
                .unwrap();
            let mut candidate = SessionPlayback::new(prepare_mutable(editor.project())).unwrap();
            let report = candidate.try_inherit_state_live_from(&mut active).unwrap();
            let mut expected = [[0.0; 2]; 128];
            let mut actual = expected;
            reference.render(&mut expected).unwrap();
            candidate.render(&mut actual).unwrap();
            assert!(expected.iter().flatten().any(|sample| *sample != 0.0));
            assert!(
                actual == expected,
                "toggle altered PCM, {start}..{end} at {frame}, enabled={enabled}, restart={}",
                report.running_audio_restart()
            );
            assert!(!report.running_audio_restart());
            active = candidate;
        }
        // Restoring the original setting must also restore its gate deadline.
        // Follow the attack at the actual wrap or the note-off on a linear pass.
        let mut actual = vec![[0.0; 2]; 43_000];
        let mut expected = actual.clone();
        reference.render(&mut expected).unwrap();
        active.render(&mut actual).unwrap();
        assert!(
            actual == expected,
            "wrong release or wrap after toggling {start}..{end} at {frame}"
        );
        assert_eq!(active.arrangement_frame(), reference.arrangement_frame());
    }
}

fn held_mix_fixture(delay: u32) -> crate::signal_graph::tests::Fixture {
    use crate::signal_graph::tests::fixture_at_rate;
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{BeatTime, Command, Created, MidiCommand, TrackCommand};
    let mut f = fixture_at_rate(&[&[delay]], 32_768, 44_100);
    for audio in f.media.values_mut() {
        *audio = crate::Audio::new(44_100, vec![[0.125, -0.125]; 32_768]).unwrap();
    }
    let Created::Track(track) = f
        .editor
        .execute(Command::from(TrackCommand::InsertTrackWithDevice {
            name: "held instrument".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_devices::operator_state::OPERATOR_METADATA
                .default_state()
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = f
        .editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    f.editor
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    f
}

#[test]
fn live_scope_moves_after_wrap_keep_queued_mix_and_note_deadlines() {
    use crate::signal_graph::tests::prepare;
    use hex_project::{Command, TrackCommand};
    // A held gate is bounded by the loop, not its authored note-off. Use
    // the reported output latency and callback size, including a partial block.
    let mut f = held_mix_fixture(5_509);
    let set_bounds = |start| {
        Command::from(TrackCommand::SetLoopRegion {
            start,
            end: start + 16_384,
            enabled: true,
        })
    };
    f.editor.execute(set_bounds(0)).unwrap();
    let revision = prepare(&f).unwrap();
    let mut active = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for playback in [&mut active, &mut reference] {
        assert_eq!(playback.main_output_latency_frames(), 5_509);
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        for _ in 0..160 {
            playback.render(&mut [[0.0; 2]; 128]).unwrap();
        }
        assert_eq!(playback.clocks.arrangement_loop_pass, 1);
        assert!(
            playback
                .mutable_instruments
                .iter()
                .flatten()
                .any(|runtime| runtime
                    .proofs()
                    .any(|p| !p.note_off_sent && p.signature.key().loop_pass == 1))
        );
    }
    // Return to the original bounds before either end is reached. The
    // uninterrupted render is then exact even across the following wrap.
    for start in [2_048, 4_096, 1_024, 0] {
        f.editor.execute(set_bounds(start)).unwrap();
        let mut next = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
        let report = next.try_inherit_state_live_from(&mut active).unwrap();
        for _ in 0..4 {
            let mut actual = [[0.0; 2]; 128];
            let mut expected = actual;
            reference.render(&mut expected).unwrap();
            next.render(&mut actual).unwrap();
            assert!(
                expected
                    .iter()
                    .any(|[l, r]| (l - r).abs() > 0.1 && (l + r).abs() > 0.0001)
            );
            assert!(
                actual == expected,
                "audible interruption moving to {start}, restart={}",
                report.running_audio_restart()
            );
        }
        assert!(!report.running_audio_restart());
        assert_eq!(next.performance_frame(), reference.performance_frame());
        active = next;
    }
    for _ in 0..192 {
        let mut actual = [[0.0; 2]; 128];
        let mut expected = actual;
        reference.render(&mut expected).unwrap();
        active.render(&mut actual).unwrap();
        assert!(
            actual == expected,
            "queued output, note release or wrap diverged"
        );
    }
    assert!(active.clocks.arrangement_loop_pass >= 2);
    assert_eq!(active.arrangement_frame(), reference.arrangement_frame());
}

#[test]
fn live_loop_toggle_preserves_compensated_audio_and_instrument_mix() {
    use crate::signal_graph::tests::prepare;
    use hex_project::{Command, TrackCommand};
    let mut f = held_mix_fixture(256);
    f.editor
        .execute(Command::from(TrackCommand::SetLoopRegion {
            start: 0,
            end: 16_384,
            enabled: false,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut active = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for playback in [&mut active, &mut reference] {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut [[0.0; 2]; 2048]).unwrap();
    }
    for _ in 0..4 {
        f.editor
            .execute(Command::from(TrackCommand::ToggleLoopRegion))
            .unwrap();
        let mut candidate = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
        let report = candidate.try_inherit_state_live_from(&mut active).unwrap();
        for _ in 0..4 {
            let mut expected = [[0.0; 2]; 128];
            let mut actual = expected;
            reference.render(&mut expected).unwrap();
            candidate.render(&mut actual).unwrap();
            assert!(
                expected
                    .iter()
                    .any(|[l, r]| (l - r).abs() > 0.1 && (l + r).abs() > 0.0001)
            );
            assert!(
                actual == expected,
                "toggle interrupted the mix, restart={}",
                report.running_audio_restart()
            );
        }
        active = candidate;
    }
}

#[test]
fn live_edits_keep_delayed_group_audio_with_retained_main_latency() {
    use crate::signal_graph::tests::{fixture_at_rate, prepare};
    use hex_project::{ClipCommand, Command, TrackCommand};
    let mut f = fixture_at_rate(&[&[], &[256], &[128]], 4096, 44_100);
    let clip = &f.editor.project().track(f.tracks[0]).unwrap().clips()[0];
    let id = clip.id();
    let signal = [0.125, -0.125];
    f.media.insert(
        clip.asset(),
        crate::Audio::new(44_100, vec![signal; 4096]).unwrap(),
    );
    f.editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks[..2]).unwrap(),
            name: "group".into(),
        }))
        .unwrap();
    let mut active = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    active.apply(SessionPlaybackCommand::Play).unwrap();
    // Model the extra output delay retained after removing a device mid-pass.
    assert!(hex_lattice::MainPassDelay::zeroed_into(
        &mut active.device_transitions.main_pass_delay,
        64
    ));
    let mut output = [[0.; 2]; 128];
    for _ in 0..5 {
        active.render(&mut output).unwrap();
    }
    assert_eq!(output, [signal; 128]);
    for edit in [
        Command::from(ClipCommand::SplitClip {
            clip: id,
            frame: 2800,
        }),
        Command::from(TrackCommand::Gain {
            track: f.tracks[2],
            gain: 0.9,
        }),
        Command::from(TrackCommand::SetLoopRegion {
            start: 0,
            end: 3200,
            enabled: true,
        }),
        Command::from(TrackCommand::ToggleLoopRegion),
    ] {
        f.editor.execute(edit).unwrap();
        let mut next = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
        next.try_inherit_state_live_from(&mut active).unwrap();
        assert_eq!(next.main_output_latency_frames(), 320);
        for _ in 0..3 {
            next.render(&mut output).unwrap();
            assert_eq!(output, [signal; 128]);
        }
        active = next;
    }
}
