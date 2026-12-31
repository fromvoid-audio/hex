use super::*;

#[test]
fn session_audio_matches_direct_frame_oracle_over_irregular_blocks_and_ends_silently() {
    let source: Vec<Frame> = (0..32)
        .map(|index| [index as f32 * 0.013 - 0.17, 0.31 - index as f32 * 0.007])
        .collect();
    let audio = crate::Audio::new(48_000, source.clone()).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = audio_project(5, 18, 4);
    let media = audio_media(&project, &audio, &other);
    let prepared = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let clip = prepared.session().audio_clips()[0].id;
    let mut playback = SessionPlayback::new(prepared).unwrap();
    let track = playback.route_state.routes[0].id;
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut rendered = Vec::new();
    for width in [1, 5, 2, 7, 4, 9, 3] {
        let mut block = vec![[0.0; 2]; width];
        playback.render(&mut block).unwrap();
        rendered.extend(block);
    }
    for (elapsed, actual) in rendered.iter().enumerate() {
        let expected = if elapsed < 13 {
            source[5 + elapsed]
        } else {
            [0.0; 2]
        };
        assert_eq!(*actual, expected, "source-relative frame {elapsed}");
    }
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Session { clip })
    );
}

#[test]
fn session_audio_seek_pause_stop_scene_stop_and_return_are_explicit_and_keep_midi_routes() {
    let source: Vec<Frame> = (0..32)
        .map(|index| [index as f32 * 0.011 + 0.1, 0.8 - index as f32 * 0.009])
        .collect();
    let audio = crate::Audio::new(48_000, source.clone()).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = mixed_audio_midi_project(5, 18);
    let media = audio_media(&project, &audio, &other);
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let audio_clip = revision.session().audio_clips()[0].id;
    let midi_clip = revision.session().midi_clips()[0].id;
    let audio_track = revision.session().audio_clips()[0].track;
    let midi_track = revision.session().midi_clips()[0].track;
    let scene = revision.session().scenes()[0].id;
    let stop_scene = revision.session().scenes()[1].id;
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchScene {
            scene,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    assert_eq!(
        playback.owner(audio_track),
        Some(SessionPlaybackOwner::Session { clip: audio_clip })
    );
    assert_eq!(
        playback.owner(midi_track),
        Some(SessionPlaybackOwner::Session { clip: midi_clip })
    );
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip: audio_clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut first = [[0.0; 2]; 3];
    playback.render(&mut first).unwrap();
    assert_eq!(first[0], source[5]);
    playback.apply(SessionPlaybackCommand::Pause).unwrap();
    let position = playback.performance_frame();
    let mut paused = [[1.0; 2]; 2];
    playback.render(&mut paused).unwrap();
    assert_eq!(paused, [[0.0; 2]; 2]);
    assert_eq!(playback.performance_frame(), position);
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut resumed = [[0.0; 2]; 1];
    playback.render(&mut resumed).unwrap();
    assert_eq!(resumed[0], source[8]);
    playback.apply(SessionPlaybackCommand::Seek(100)).unwrap();
    let mut seeked = [[0.0; 2]; 1];
    playback.render(&mut seeked).unwrap();
    assert_eq!(seeked[0], source[5]);
    playback.apply(SessionPlaybackCommand::Stop).unwrap();
    assert_eq!(playback.performance_frame(), 0);
    assert_eq!(
        playback.owner(audio_track),
        Some(SessionPlaybackOwner::Session { clip: audio_clip })
    );
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut restarted = [[0.0; 2]; 1];
    playback.render(&mut restarted).unwrap();
    assert_eq!(restarted[0], source[5]);
    playback
        .apply(SessionPlaybackCommand::LaunchScene {
            scene: stop_scene,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    assert_eq!(
        playback.owner(audio_track),
        Some(SessionPlaybackOwner::Silence)
    );
    assert_eq!(
        playback.owner(midi_track),
        Some(SessionPlaybackOwner::Session { clip: midi_clip })
    );
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip: audio_clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playback
        .apply(SessionPlaybackCommand::BackToArrangement {
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    assert_eq!(
        playback.owner(audio_track),
        Some(SessionPlaybackOwner::Arrangement)
    );
    assert_eq!(
        playback.owner(midi_track),
        Some(SessionPlaybackOwner::Arrangement)
    );
}

#[test]
fn session_audio_midi_and_arrangement_routes_mix_additively_against_independent_renders() {
    let source: Vec<Frame> = (0..32)
        .map(|index| [0.01 * (index as f32 + 1.0), -0.006 * (index as f32 + 2.0)])
        .collect();
    let audio = crate::Audio::new(48_000, source).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = session_audio_midi_arrangement_mix_project();
    let media = audio_media(&project, &audio, &other);
    let render = |launch_audio: bool, launch_midi: bool| {
        let revision = Arc::new(
            PreparedRevision::prepare(
                &project,
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let audio_clip = revision.session().audio_clips()[0].id;
        let midi_clip = revision.session().midi_clips()[0].id;
        let mut playback = SessionPlayback::new(revision).unwrap();
        if launch_audio {
            playback
                .apply(SessionPlaybackCommand::LaunchClip {
                    clip: audio_clip,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        if launch_midi {
            playback
                .apply(SessionPlaybackCommand::LaunchClip {
                    clip: midi_clip,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut output = [[0.0; 2]; 32];
        playback.render(&mut output).unwrap();
        output
    };
    let both = render(true, true);
    let audio_only = render(true, false);
    let midi_only = render(false, true);
    let arrangement_only = render(false, false);
    for index in 0..both.len() {
        for channel in 0..2 {
            let expected = audio_only[index][channel] + midi_only[index][channel]
                - arrangement_only[index][channel];
            assert!(
                (both[index][channel] - expected).abs() <= 1.0e-6,
                "frame {index} channel {channel}: actual {}, independent sum {expected}",
                both[index][channel]
            );
        }
    }
    assert!(both.iter().any(|frame| frame[0].abs() > 0.02));
}

#[test]
fn session_audio_quantization_cancel_and_tempo_handoff_keep_frame_domain() {
    let source_a: Vec<Frame> = (0..32)
        .map(|index| [index as f32 + 1.0, -(index as f32 + 2.0)])
        .collect();
    let source_b: Vec<Frame> = (0..32)
        .map(|index| [200.0 + index as f32, -400.0 - index as f32])
        .collect();
    let audio_a = crate::Audio::new(48_000, source_a.clone()).unwrap();
    let audio_b = crate::Audio::new(48_000, source_b.clone()).unwrap();
    let base = audio_project(5, 18, 4);
    let media = audio_media(&base, &audio_a, &audio_b);
    let mut playback = SessionPlayback::new(Arc::new(
        PreparedRevision::prepare(&base, &media, Arc::new(hex_devices::SineTable::new()), None)
            .unwrap(),
    ))
    .unwrap();
    let clip = playback.revision.session().audio_clips()[0].id;
    let track = playback.route_state.routes[0].id;
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut initial_frame = [[0.0; 2]; 1];
    playback.render(&mut initial_frame).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::FourQuarter,
        })
        .unwrap();
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Arrangement)
    );
    assert!(playback.route_status(0).unwrap().pending.is_some());
    playback
        .apply(SessionPlaybackCommand::CancelPending { track: Some(track) })
        .unwrap();
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Arrangement)
    );
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    let mut prefix = [[0.0; 2]; 5];
    playback.render(&mut prefix).unwrap();

    let mut replacement_snapshot = base.snapshot();
    replacement_snapshot.tempo_points = vec![TempoPoint::new(
        BeatTime::ZERO,
        Tempo::new(60_000_000).unwrap(),
    )];
    let SessionCellContentSnapshot::Audio(audio_clip) =
        &mut replacement_snapshot.session.cells[0].content
    else {
        panic!("audio cell expected")
    };
    audio_clip.asset = 5;
    audio_clip.source_start = 2;
    audio_clip.source_end = 20;
    let replacement = legacy_project_from_snapshot(replacement_snapshot).unwrap();
    let replacement_media = audio_media(&replacement, &audio_a, &audio_b);
    let candidate_revision = Arc::new(
        PreparedRevision::prepare(
            &replacement,
            &replacement_media,
            Arc::clone(playback.revision.session().sine_table()),
            Some(playback.revision.session()),
        )
        .unwrap(),
    );
    let mut candidate = SessionPlayback::new(candidate_revision).unwrap();
    candidate.try_inherit_state_from(&mut playback).unwrap();
    let mut next = [[0.0; 2]; 1];
    candidate.render(&mut next).unwrap();
    assert_eq!(next[0], source_b[7]);
    assert_eq!(
        candidate.owner(track),
        Some(SessionPlaybackOwner::Session { clip })
    );
    assert_eq!(candidate.performance_frame(), 7);

    let mut short_snapshot = replacement.snapshot();
    let SessionCellContentSnapshot::Audio(audio_clip) =
        &mut short_snapshot.session.cells[0].content
    else {
        panic!("audio cell expected")
    };
    audio_clip.source_start = 2;
    audio_clip.source_end = 4;
    let short = legacy_project_from_snapshot(short_snapshot).unwrap();
    let short_media = audio_media(&short, &audio_a, &audio_b);
    let short_revision = Arc::new(
        PreparedRevision::prepare(
            &short,
            &short_media,
            Arc::clone(candidate.revision.session().sine_table()),
            Some(candidate.revision.session()),
        )
        .unwrap(),
    );
    let mut shortened = SessionPlayback::new(short_revision).unwrap();
    shortened.try_inherit_state_from(&mut candidate).unwrap();
    let mut silent = [[1.0; 2]; 3];
    shortened.render(&mut silent).unwrap();
    assert_eq!(silent, [[0.0; 2]; 3]);
    assert_eq!(
        shortened.owner(track),
        Some(SessionPlaybackOwner::Session { clip })
    );
}

#[test]
fn session_audio_quantized_launch_begins_on_the_due_performance_frame() {
    let source: Vec<Frame> = (0..32)
        .map(|index| [index as f32 + 0.25, -((index as f32) + 0.5)])
        .collect();
    let audio = crate::Audio::new(48_000, source.clone()).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = audio_project(5, 18, 4);
    let media = audio_media(&project, &audio, &other);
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
    let track = revision.session().audio_clips()[0].track;
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut first_frame = [[0.0; 2]; 1];
    playback.render(&mut first_frame).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::FourQuarter,
        })
        .unwrap();
    assert_eq!(
        playback
            .route_status(0)
            .unwrap()
            .pending
            .unwrap()
            .performance_frame,
        96_000
    );

    let mut before_due = vec![[1.0; 2]; 96_000 - 1];
    playback.render(&mut before_due).unwrap();
    assert!(before_due.iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(playback.performance_frame(), 96_000);
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Arrangement)
    );

    let mut rendered = Vec::new();
    for width in [1, 3, 2, 5, 4, 7] {
        let mut block = vec![[0.0; 2]; width];
        playback.render(&mut block).unwrap();
        rendered.extend(block);
    }
    for (elapsed, actual) in rendered.iter().enumerate() {
        let expected = if elapsed < 13 {
            source[5 + elapsed]
        } else {
            [0.0; 2]
        };
        assert_eq!(*actual, expected, "due-relative frame {elapsed}");
    }
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Session { clip })
    );
}

#[test]
fn quantized_scene_44100_launch_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(44100, false);
}

#[test]
fn quantized_scene_44100_cancel_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(44100, true);
}

#[test]
fn quantized_scene_48000_launch_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(48000, false);
}

#[test]
fn quantized_scene_48000_cancel_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(48000, true);
}

#[test]
fn quantized_scene_96000_launch_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(96000, false);
}

#[test]
fn quantized_scene_96000_cancel_matches_partitioned_pcm() {
    assert_quantized_scene_pcm(96000, true);
}

#[test]
fn prepared_session_audio_refuses_missing_rate_or_length_mismatched_pcm_and_reuses_shared_pcm() {
    let project = audio_project(1, 7, 4);
    let audio = crate::Audio::new(48_000, vec![[0.2, -0.3]; 32]).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.4, -0.5]; 32]).unwrap();
    let media = audio_media(&project, &audio, &other);
    let first = PreparedSessionInventory::prepare_with_media(
        &project,
        &media,
        Arc::new(hex_devices::SineTable::new()),
        None,
    )
    .unwrap();
    let second = PreparedSessionInventory::prepare_with_media(
        &project,
        &media,
        Arc::clone(first.sine_table()),
        Some(&first),
    )
    .unwrap();
    assert!(
        second
            .audio_clip(first.audio_clips()[0].id)
            .unwrap()
            .source_matches(&first.audio_clips()[0])
    );
    let changed_pcm = crate::Audio::new(48_000, vec![[9.0, -9.0]; 32]).unwrap();
    let changed_media = audio_media(&project, &changed_pcm, &other);
    let changed = PreparedSessionInventory::prepare_with_media(
        &project,
        &changed_media,
        Arc::clone(first.sine_table()),
        Some(&first),
    )
    .unwrap();
    assert!(
        !changed
            .audio_clip(first.audio_clips()[0].id)
            .unwrap()
            .source_matches(&first.audio_clips()[0])
    );
    assert_eq!(
        changed
            .audio_clip(first.audio_clips()[0].id)
            .unwrap()
            .resident_audio()
            .unwrap()
            .frames()[0],
        [9.0, -9.0]
    );
    assert!(
        PreparedSessionInventory::prepare_with_media(
            &project,
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None
        )
        .is_err()
    );
    let wrong_rate = crate::Audio::new(44_100, vec![[0.0; 2]; 32]).unwrap();
    let bad_media = audio_media(&project, &wrong_rate, &other);
    assert!(
        PreparedSessionInventory::prepare_with_media(
            &project,
            &bad_media,
            Arc::new(hex_devices::SineTable::new()),
            None
        )
        .is_err()
    );
    let short_pcm = crate::Audio::new(48_000, vec![[0.0; 2]; 31]).unwrap();
    let bad_length = audio_media(&project, &short_pcm, &other);
    assert!(
        PreparedSessionInventory::prepare_with_media(
            &project,
            &bad_length,
            Arc::new(hex_devices::SineTable::new()),
            None
        )
        .is_err()
    );
}

#[test]
fn used_or_accepted_session_runtime_cannot_be_admitted_as_a_fresh_candidate() {
    let table = Arc::new(hex_devices::SineTable::new());
    let project = project(0.5, 0, 8 << 32);
    let prepared = revision(&project, Arc::clone(&table));
    let mut predecessor = SessionPlayback::new(Arc::clone(&prepared)).unwrap();

    let mut applied = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    applied.apply(SessionPlaybackCommand::Pause).unwrap();
    assert_eq!(
        applied.try_inherit_state_from(&mut predecessor),
        Err(SessionPlaybackError::CandidateAlreadyUsed)
    );

    let mut rendered = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    rendered.render(&mut []).unwrap();
    assert_eq!(
        rendered.try_inherit_state_from(&mut predecessor),
        Err(SessionPlaybackError::CandidateAlreadyUsed)
    );

    let mut page_rendered = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    page_rendered
        .render_with_pages(&mut [], &mut ContinuityMissingPages)
        .unwrap();
    assert_eq!(
        page_rendered.try_inherit_state_from(&mut predecessor),
        Err(SessionPlaybackError::CandidateAlreadyUsed)
    );

    let mut seeded = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    seeded.seed_legacy_transport(0, 0, false).unwrap();
    assert_eq!(
        seeded.try_inherit_state_from(&mut predecessor),
        Err(SessionPlaybackError::CandidateAlreadyUsed)
    );
}

#[test]
fn accepted_session_candidate_refuses_second_handoff_before_either_runtime_changes() {
    let table = Arc::new(hex_devices::SineTable::new());
    let project = project(0.5, 0, 8 << 32);
    let prepared = revision(&project, Arc::clone(&table));
    let clip = prepared.session().midi_clips()[0].id;

    let mut first_predecessor = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    first_predecessor
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    first_predecessor
        .apply(SessionPlaybackCommand::Play)
        .unwrap();
    let mut prefix = [[0.0; 2]; 64];
    first_predecessor.render(&mut prefix).unwrap();
    let mut accepted = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    accepted
        .try_inherit_state_from(&mut first_predecessor)
        .unwrap();

    let mut previous = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    let mut previous_twin = SessionPlayback::new(prepared).unwrap();
    for playback in [&mut previous, &mut previous_twin] {
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut prefix).unwrap();
    }

    let accepted_frame = accepted.clocks.performance_frame;
    let accepted_routes = accepted.route_state.routes.clone();
    let accepted_release_signature: Vec<_> = accepted
        .route_state
        .releases
        .iter()
        .map(|entry| (entry.track_id, entry.order, entry.voice.end_frame()))
        .collect();
    let accepted_generation = accepted.route_state.generation;
    let previous_frame = previous.clocks.performance_frame;
    let previous_arrangement_frame = previous.clocks.arrangement_frame;
    let previous_routes = previous.route_state.routes.clone();
    let previous_release_signature: Vec<_> = previous
        .route_state
        .releases
        .iter()
        .map(|entry| (entry.track_id, entry.order, entry.voice.end_frame()))
        .collect();
    let previous_generation = previous.route_state.generation;
    assert_eq!(
        accepted.try_inherit_state_from(&mut previous),
        Err(SessionPlaybackError::CandidateAlreadyUsed)
    );
    assert_eq!(accepted.clocks.performance_frame, accepted_frame);
    assert_eq!(accepted.route_state.routes, accepted_routes);
    assert_eq!(
        accepted
            .route_state
            .releases
            .iter()
            .map(|entry| (entry.track_id, entry.order, entry.voice.end_frame()))
            .collect::<Vec<_>>(),
        accepted_release_signature
    );
    assert_eq!(accepted.route_state.generation, accepted_generation);
    assert_eq!(previous.clocks.performance_frame, previous_frame);
    assert_eq!(
        previous.clocks.arrangement_frame,
        previous_arrangement_frame
    );
    assert_eq!(previous.route_state.routes, previous_routes);
    assert_eq!(
        previous
            .route_state
            .releases
            .iter()
            .map(|entry| (entry.track_id, entry.order, entry.voice.end_frame()))
            .collect::<Vec<_>>(),
        previous_release_signature
    );
    assert_eq!(previous.route_state.generation, previous_generation);

    let mut previous_output = [[0.0; 2]; 128];
    let mut twin_output = [[0.0; 2]; 128];
    previous.render(&mut previous_output).unwrap();
    previous_twin.render(&mut twin_output).unwrap();
    assert_eq!(previous_output, twin_output);
    // The previously accepted candidate is also an audible owner. Refusal of
    // another handoff must not damage its inherited DSP continuation.
    let mut accepted_output = [[0.0; 2]; 128];
    accepted.render(&mut accepted_output).unwrap();
    assert_eq!(accepted_output, twin_output);
    assert!(
        accepted_output
            .iter()
            .flatten()
            .any(|sample| *sample != 0.0)
    );
}

#[test]
fn release_bank_refusal_keeps_fresh_candidate_retryable_after_predecessor_drains() {
    let table = Arc::new(hex_devices::SineTable::new());
    let original = project(0.5, 0, 8 << 32);
    let original_revision = revision(&original, Arc::clone(&table));
    let mut previous = SessionPlayback::new(Arc::clone(&original_revision)).unwrap();
    let mut uninterrupted = SessionPlayback::new(original_revision).unwrap();
    let track = previous.route_state.routes[0].id;
    let clip = previous.revision.session().midi_clips()[0].id;
    let mut prefix = [[0.0; 2]; 64];
    for playback in [&mut previous, &mut uninterrupted] {
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut prefix).unwrap();
    }

    let removed_clip_revision = revision(&without_session_cells(&original), table);
    let mut candidate = SessionPlayback::new(removed_clip_revision).unwrap();
    candidate.route_state.release_capacity = 0;
    assert_eq!(
        candidate.try_inherit_state_from(&mut previous),
        Err(SessionPlaybackError::ReleaseBankFull)
    );
    assert!(candidate.handoff_policy.candidate_admission_open);

    let mut after_refusal = [[0.0; 2]; 256];
    let mut expected = [[0.0; 2]; 256];
    previous.render(&mut after_refusal).unwrap();
    uninterrupted.render(&mut expected).unwrap();
    assert_eq!(
        after_refusal, expected,
        "the donor remains audible after refusal"
    );
    assert!(after_refusal.iter().flatten().any(|sample| *sample != 0.0));
    let mut drain = vec![[0.0; 2]; 200_000 - 256];
    previous.render(&mut drain).unwrap();
    assert_eq!(previous.release_voice_count(), 0);
    candidate.try_inherit_state_from(&mut previous).unwrap();
    assert!(!candidate.handoff_policy.candidate_admission_open);
    assert_eq!(candidate.performance_frame(), previous.performance_frame());
    assert_eq!(candidate.owner(track), Some(SessionPlaybackOwner::Silence));
}

#[test]
fn launched_placement_matches_its_arrangement_reads_at_a_later_launch() {
    let source = crate::Audio::new(
        48000,
        (0..32)
            .map(|i| [i as f32 / 64., -(i as f32) / 96.])
            .collect(),
    )
    .unwrap();
    let mut image = audio_project(5, 12, 4).snapshot();
    let mut body = hex_project::ClipSnapshot {
        active: true,
        name: "pulse".into(),
        flavor: Default::default(),
        id: image.next_id,
        asset: 4,
        start: 7,
        duration: 21,
        source_offset: 5,
        source_length: 7,
        looping: true,
        source_phase: 3,
        edit: None,
        fade: hex_project::ClipFade::new(21, 0, 4, 6).unwrap(),
        gain: hex_project::ClipGain::new(-3000).unwrap(),
    };
    image.next_id += 1;
    image.tracks[0].content = TrackContentSnapshot::Audio(vec![body.clone()]);
    body.id = 3;
    image.session.cells[0].content = SessionCellContentSnapshot::AudioPlacement(Box::new(body));
    let project = Project::from_snapshot(image).unwrap();
    assert_launched_placement_matches(&project, &source, &source);
    let table = Arc::new(hex_devices::SineTable::new());
    let prepare = |p: &Project, previous: Option<&PreparedSessionInventory>| {
        PreparedSessionInventory::prepare_with_media(
            p,
            &audio_media(p, &source, &source),
            table.clone(),
            previous,
        )
        .unwrap()
    };
    let first = prepare(&project, None);
    let next = prepare(&project, Some(&first));
    assert!(next.audio_clips()[0].source_matches(&first.audio_clips()[0]));
    let mut image = project.snapshot();
    let SessionCellContentSnapshot::AudioPlacement(body) = &mut image.session.cells[0].content
    else {
        unreachable!()
    };
    body.source_phase = 0;
    let changed = prepare(&Project::from_snapshot(image).unwrap(), Some(&first));
    assert!(!changed.audio_clips()[0].source_matches(&first.audio_clips()[0]));
}

fn assert_launched_placement_matches(
    project: &Project,
    source: &crate::Audio,
    other: &crate::Audio,
) {
    let media = audio_media(project, source, other);
    let revision = Arc::new(
        PreparedRevision::prepare(
            project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let original = &project.tracks()[0].clips()[0];
    let id = revision.session().audio_clips()[0].id;
    let mut arranged = SessionPlayback::new(revision.clone()).unwrap();
    arranged.apply(SessionPlaybackCommand::Play).unwrap();
    let mut lead = vec![[0.; 2]; original.start() as usize];
    arranged.render(&mut lead).unwrap();
    let mut expected = vec![[0.; 2]; original.duration() as usize + 4];
    arranged.render(&mut expected).unwrap();
    assert!(expected.iter().any(|f| f[0] != 0.0));
    let mut console = SessionPlayback::new(revision).unwrap();
    console.apply(SessionPlaybackCommand::Play).unwrap();
    console.render(&mut [[0.; 2]; 39]).unwrap();
    console
        .apply(SessionPlaybackCommand::LaunchClip {
            clip: id,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    let mut actual = vec![[0.; 2]; expected.len()];
    for block in actual.chunks_mut(5) {
        console.render(block).unwrap();
    }
    assert_eq!(actual, expected);
}

#[test]
fn launched_placement_matches_its_arrangement_warped_events_and_grouped_media() {
    use hex_project::{AudioEventEdit, ClipCommand, WarpMode, default_audio_warp};
    let mut editor = Editor::new(audio_project(0, 32, 4), 16).unwrap();
    let track = editor.project().tracks()[0].id();
    let assets: Vec<_> = editor.project().assets().map(|a| a.id()).collect();
    let Created::Clip(first) = editor
        .execute(
            ClipCommand::PlaceClip {
                track,
                asset: assets[0],
                start: 7,
                duration: 32,
                source_offset: 0,
                source_length: 32,
                looping: false,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("first")
    };
    editor
        .execute(
            ClipCommand::EditAudioEvents {
                clip: first,
                operation: AudioEventEdit::Split { at: 12 },
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            ClipCommand::EditAudioEvents {
                clip: first,
                operation: AudioEventEdit::Move { event: 2, start: 3 },
            }
            .into(),
        )
        .unwrap();
    let p = editor.project();
    let warp =
        default_audio_warp(p.clip(first).unwrap(), p.tempo_map(), WarpMode::RePitch).unwrap();
    editor
        .execute(
            ClipCommand::SetAudioClipWarp {
                clip: first,
                settings: Some(warp),
            }
            .into(),
        )
        .unwrap();
    let source = crate::Audio::new(48000, (0..32).map(|i| [i as f32 / 64., 0.]).collect()).unwrap();
    let other = crate::Audio::new(48000, vec![[0., 0.375]; 32]).unwrap();
    let check = |p: &Project, id| {
        let mut image = p.snapshot();
        let mut body = p.clip(id).unwrap().retained_snapshot();
        body.id = 3;
        image.session.cells[0].content = SessionCellContentSnapshot::AudioPlacement(Box::new(body));
        let project = Project::from_snapshot(image).unwrap();
        assert_launched_placement_matches(&project, &source, &other);
    };
    check(editor.project(), first);
    let Created::Clip(second) = editor
        .execute(
            ClipCommand::PlaceClip {
                track,
                asset: assets[1],
                start: 51,
                duration: 20,
                source_offset: 2,
                source_length: 20,
                looping: false,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("second")
    };
    let Created::Clip(group) = editor
        .execute(ClipCommand::GroupClips(vec![first, second]).into())
        .unwrap()
    else {
        panic!("group")
    };
    check(editor.project(), group);
}

#[test]
fn edited_console_cycles_keep_intro_and_offset_over_block_and_loop_boundaries() {
    use hex_project::{AudioEventEdit, ClipCommand, Editor, SessionAudioLoop};
    let frames: Vec<Frame> = (0..32).map(|i| [i as f32 / 64.; 2]).collect();
    let audio = crate::Audio::new(48000, frames.clone()).unwrap();
    for start in [2, 5, 8] {
        let project = audio_project(start, 22, 4);
        let id = project.session_cells()[0].clip_id().unwrap();
        let mut editor = Editor::new(project, 8).unwrap();
        let cycle = SessionAudioLoop::new(5, 12).unwrap();
        editor
            .execute(
                ClipCommand::SetSessionAudioClipLoop {
                    clip: id,
                    loop_range: Some(cycle),
                }
                .into(),
            )
            .unwrap();
        let before = editor.project().clone();
        editor
            .execute(
                ClipCommand::EditAudioEvents {
                    clip: id,
                    operation: AudioEventEdit::Split { at: 4 },
                }
                .into(),
            )
            .unwrap();
        let project = Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert_eq!(&project, editor.project());
        assert_eq!(
            project
                .session_audio_clip(id)
                .unwrap()
                .first_pass_frames(project.tempo_map())
                .unwrap(),
            12 - start
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        let media = audio_media(&project, &audio, &audio);
        let revision = Arc::new(
            PreparedRevision::prepare(
                &project,
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = SessionPlayback::new(revision).unwrap();
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip: id,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut elapsed = 0;
        for width in [3, 11, 1, 25] {
            let mut out = vec![[0.; 2]; width];
            playback.render(&mut out).unwrap();
            for frame in out {
                assert_eq!(
                    frame,
                    frames[cycle.frame_at(start, elapsed).unwrap() as usize],
                    "start {start} elapsed {elapsed}"
                );
                elapsed += 1;
            }
        }
    }
}

#[test]
fn queued_clip_replaces_the_recording_source_inside_a_render_span() {
    struct Take(u64);
    impl crate::session_playback::RecordedTrackSource for Take {
        fn track(&self) -> u64 {
            self.0
        }
        fn is_instrument(&self) -> bool {
            false
        }
        fn render(&self, frame: u64, dry: &mut [Frame], _: &dyn crate::MidiTiming) {
            assert_eq!(frame, 23_997);
            dry.fill([0.75, -0.75]);
        }
    }

    let audio = crate::Audio::new(48_000, vec![[0.125, 0.25]; 32]).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = audio_project(5, 18, 4);
    let media = audio_media(&project, &audio, &other);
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
    let track = revision.session().audio_clips()[0].track;
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback
        .apply(SessionPlaybackCommand::StopTrack {
            track,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.render(&mut vec![[0.0; 2]; 23_997]).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Quarter,
        })
        .unwrap();
    let take = Take(track.value());
    let mut observe = |_: crate::ProjectSignal, _: usize, _: &[Frame]| {};
    let mut tap = crate::ProjectOutputTap::new(&[], &mut observe)
        .unwrap()
        .with_recorded_source(&take);
    let mut block = [[0.0; 2]; 8];
    playback
        .render_with_signal_observers(&mut block, None, Some(&mut tap.shifted(17)))
        .unwrap();
    assert_eq!(block[..3], [[0.75, -0.75]; 3]);
    assert_eq!(block[3..], [[0.125, 0.25]; 5]);
    assert_eq!(
        playback.owner(track),
        Some(SessionPlaybackOwner::Session { clip })
    );
    let mut transitions = Vec::new();
    playback.drain_applied_route_transitions(|cut| transitions.push(cut));
    let cut = transitions.last().unwrap();
    assert_eq!(cut.track, track);
    assert_eq!(cut.performance_frame, 24_000);
    assert_eq!(
        cut.target,
        crate::session_playback::route_transitions::AppliedSessionRouteTarget::SessionAudio {
            clip,
            launch_frame: 24_000
        }
    );
}

#[test]
fn recorded_clips_join_the_running_take_without_restarting_after_publication() {
    let source: Vec<Frame> = (0..32).map(|i| [i as f32 * 0.01; 2]).collect();
    let audio = crate::Audio::new(48_000, source.clone()).unwrap();
    let other = crate::Audio::new(48_000, vec![[0.0; 2]; 32]).unwrap();
    let project = mixed_audio_midi_project(5, 18);
    let media = audio_media(&project, &audio, &other);
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let audio_clip = revision.session().audio_clips()[0].id;
    let midi_clip = revision.session().midi_clips()[0].id;
    let audio_cell = crate::session_playback::RecordedCell {
        serial: 1,
        track: revision.session().audio_clips()[0].track.value(),
        scene: revision.session().audio_clips()[0].scene.value(),
    };
    let midi_cell = crate::session_playback::RecordedCell {
        serial: 2,
        track: revision.session().midi_clips()[0].track.value(),
        scene: revision.session().midi_clips()[0].scene.value(),
    };
    let mut playback = SessionPlayback::new(revision.clone()).unwrap();
    let mut reference = SessionPlayback::new(revision).unwrap();
    for runtime in [&mut playback, &mut reference] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        assert_eq!(
            runtime.apply(SessionPlaybackCommand::JoinRecordedClip {
                cell: audio_cell,
                revision: 12,
                clip: audio_clip,
                launch_frame: 0,
                launch_beat: BeatTime::ZERO,
            }),
            Err(SessionPlaybackError::InvalidCommand)
        );
        for index in 0..2 {
            let track = runtime.route_status(index).unwrap().track;
            runtime
                .apply(SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
    }
    playback.render(&mut [[0.0; 2]; 6]).unwrap();
    let beat = playback.timing_view().frame_to_beat(2).unwrap();
    for cell in [
        crate::session_playback::RecordedCell {
            track: midi_cell.track,
            ..audio_cell
        },
        crate::session_playback::RecordedCell {
            scene: audio_cell.scene + 1,
            ..audio_cell
        },
    ] {
        assert_eq!(
            playback.apply(SessionPlaybackCommand::JoinRecordedClip {
                cell,
                revision: 12,
                clip: audio_clip,
                launch_frame: 2,
                launch_beat: beat,
            }),
            Err(SessionPlaybackError::InvalidCommand)
        );
    }
    for (clip, cell) in [(audio_clip, audio_cell), (midi_clip, midi_cell)] {
        playback
            .apply(SessionPlaybackCommand::JoinRecordedClip {
                cell,
                revision: 12,
                clip,
                launch_frame: 2,
                launch_beat: beat,
            })
            .unwrap();
    }
    let routes: Vec<_> = (0..2).map(|i| playback.route_status(i).unwrap()).collect();
    assert!(routes.iter().any(|r| r.audio_launch_frame == Some(2)));
    assert!(
        routes
            .iter()
            .any(|r| r.active_origin == Some(SessionMidiOrigin::launch(beat)))
    );
    assert_eq!(playback.performance_frame(), 6);
    // Compare both sources with an ordinary launch that actually ran for
    // the intervening four frames, with the same silent predecessor.
    reference.render(&mut [[0.0; 2]; 2]).unwrap();
    for clip in [audio_clip, midi_clip] {
        reference
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
    }
    reference.render(&mut [[0.0; 2]; 4]).unwrap();
    let mut next = [[0.0; 2]; 8];
    let mut expected = next;
    playback.render(&mut next).unwrap();
    reference.render(&mut expected).unwrap();
    assert_eq!(next, expected);
}

struct PendingTake(u64, Frame, bool);
impl crate::session_playback::RecordedTrackSource for PendingTake {
    fn track(&self) -> u64 {
        self.0
    }
    fn is_instrument(&self) -> bool {
        self.2
    }
    fn render(&self, _: u64, dry: &mut [Frame], _: &dyn crate::MidiTiming) {
        dry.fill(self.1);
    }
}

#[test]
fn pending_audio_loops_stay_on_their_own_tracks_during_another_launch() {
    use crate::session_playback::RecordedTrackSource;
    let audio = crate::Audio::new(48_000, vec![[0.125, 0.25]; 32]).unwrap();
    let mut snapshot = audio_project(5, 18, 4).snapshot();
    let mut second = snapshot.tracks[0].clone();
    second.id = snapshot.next_id;
    snapshot.next_id += 1;
    second.gain = 0.25;
    snapshot.tracks[0].gain = 0.5;
    snapshot.tracks.push(second);
    snapshot.tracks[0].content = TrackContentSnapshot::Audio(vec![hex_project::ClipSnapshot {
        active: true,
        name: "stopped".into(),
        flavor: Default::default(),
        id: snapshot.next_id,
        asset: 4,
        start: 0,
        duration: 16,
        source_offset: 0,
        source_length: 16,
        looping: false,
        source_phase: 0,
        edit: None,
        fade: hex_project::ClipFade::new(16, 0, 0, 0).unwrap(),
        gain: hex_project::ClipGain::UNITY,
    }]);
    snapshot.next_id += 1;
    let project = Project::from_snapshot(snapshot).unwrap();
    let tracks = [project.tracks()[0].id(), project.tracks()[1].id()];
    let media = audio_media(&project, &audio, &audio);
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
    let a = PendingTake(tracks[0].value(), [0.5, 0.0], false);
    let b = PendingTake(tracks[1].value(), [0.0, 1.0], false);
    let sources: [&dyn RecordedTrackSource; 2] = [&b, &a];
    for quantum in [1, 5, 8] {
        let mut playback = SessionPlayback::new(revision.clone()).unwrap();
        playback.set_device_metering(quantum != 1);
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        for track in tracks {
            playback
                .apply(SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        // A selected but stopped track must not fall through to Arrangement.
        let mut silent = [[0.; 2]; 5];
        let mut check = |_: crate::ProjectSignal, _: usize, frames: &[Frame]| {
            assert!(frames.iter().all(|&frame| frame == [0.; 2]));
        };
        let selected = [a.0];
        let mut stopped = crate::ProjectOutputTap::new(&selected, &mut check).unwrap();
        playback
            .render_with_signal_observers(&mut silent, None, Some(&mut stopped))
            .unwrap();
        assert_eq!(silent, [[0.; 2]; 5]);
        playback.render(&mut vec![[0.; 2]; 23_992]).unwrap();
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Quarter,
            })
            .unwrap();
        let mut observed = [[[0.0; 2]; 8]; 2];
        let mut observe = |signal, offset: usize, frames: &[Frame]| {
            if let crate::ProjectSignal::Track(id) = signal {
                let index = usize::from(id == b.0);
                // A detached tail can share this span with its replacement.
                for (dst, src) in observed[index][offset..].iter_mut().zip(frames) {
                    dst[0] += src[0];
                    dst[1] += src[1];
                }
            }
        };
        let ids = [a.0, b.0];
        let mut tap = crate::ProjectOutputTap::new(&ids, &mut observe)
            .unwrap()
            .with_recorded_tracks(&sources)
            .unwrap();
        let mut block = [[0.0; 2]; 8];
        for (i, chunk) in block.chunks_mut(quantum).enumerate() {
            playback
                .render_with_signal_observers(chunk, None, Some(&mut tap.shifted(i * quantum)))
                .unwrap();
        }
        assert_eq!(block[..3], [[0.25, 0.25]; 3]);
        assert_eq!(block[3..], [[0.0625, 0.375]; 5]);
        assert_eq!(observed[0][..3], [[0.25, 0.0]; 3]);
        assert_eq!(observed[0][3..], [[0.0625, 0.125]; 5]);
        assert_eq!(observed[1], [[0.0, 0.25]; 8]);
    }
}

#[test]
fn pending_audio_loops_keep_both_sides_of_a_compensated_render() {
    use crate::signal_graph::tests::{fixture, prepare};
    let f = fixture(&[&[7], &[]], 1024);
    let revision = prepare(&f).unwrap();
    let left = PendingTake(f.tracks[0].value(), [0.25, 0.], false);
    let right = PendingTake(f.tracks[1].value(), [0., -0.5], false);
    let mut observe = |_: crate::ProjectSignal, _: usize, _: &[Frame]| {};
    let takes: [&dyn crate::session_playback::RecordedTrackSource; 2] = [&left, &right];
    let mut tap = crate::ProjectOutputTap::new(&[], &mut observe)
        .unwrap()
        .with_recorded_tracks(&takes)
        .unwrap();
    for quantum in [1, 37, 256] {
        let mut playback = SessionPlayback::new(revision.clone()).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        for &track in &f.tracks {
            playback
                .apply(SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        let mut block = [[0.; 2]; 512];
        for chunk in block.chunks_mut(quantum) {
            playback
                .render_with_signal_observers(chunk, None, Some(&mut tap))
                .unwrap();
        }
        assert_eq!(&block[..7], &[[0.; 2]; 7]);
        assert!(
            block[7..].iter().all(|&frame| frame == [0.25, -0.5]),
            "quantum {quantum}: {:?}",
            &block[..10]
        );
    }
}

#[test]
fn recorded_tracks_admit_only_unambiguous_bounded_sets() {
    use crate::session_playback::{MAX_RECORDED_TRACKS, RecordedTrackSource};
    let admitted = |sources: &[&dyn RecordedTrackSource]| {
        let mut observe = |_: crate::ProjectSignal, _: usize, _: &[Frame]| {};
        crate::ProjectOutputTap::new(&[], &mut observe)
            .unwrap()
            .with_recorded_tracks(sources)
            .is_some()
    };
    let takes: [_; MAX_RECORDED_TRACKS + 1] =
        std::array::from_fn(|i| PendingTake(i as u64 + 1, [0.; 2], i == 0));
    let sources = takes.each_ref().map(|t| t as &dyn RecordedTrackSource);
    assert!(admitted(&sources[..MAX_RECORDED_TRACKS]));
    assert!(!admitted(&sources));
    assert!(!admitted(&[]));
    assert!(!admitted(&[sources[1], sources[1]]));
    assert!(!admitted(&[sources[0], &PendingTake(77, [0.; 2], true)]));
}
