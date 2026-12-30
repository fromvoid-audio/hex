//! Actual PCM acceptance of the canonical finite placement law.
use super::*;
use hex_project::{AudioClipTiming, AudioViewMode, AudioViewPlacement, ClipFade};

fn placed(
    mode: AudioViewMode,
    phase: u64,
) -> (
    Editor,
    hex_project::ClipId,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 1,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = row.edit.as_mut().unwrap();
    edit.view_start = 1_000;
    edit.view_end = 3_000;
    edit.placement = Some(AudioViewPlacement {
        mode,
        outer_length: AudioDomainClock::Frames(5_200),
        cycle_phase: phase,
    });
    row.duration = 5_200;
    row.fade = ClipFade::neutral(row.duration).unwrap();
    (
        Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap(),
        clip,
        media,
    )
}

// A source envelope forces a real processing root for cache and cancellation tests.
fn processed_placement(
    mode: AudioViewMode,
) -> (
    Editor,
    hex_project::ClipId,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let (mut editor, clip, media) = placed(mode, 500);
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip,
                points: vec![SourceGainPoint {
                    frame: 0,
                    gain_q16: 32_768,
                }],
            },
        ))
        .unwrap();
    (editor, clip, media)
}

fn musical_placement(
    mode: WarpMode,
) -> (
    Editor,
    hex_project::ClipId,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let (mut editor, clip, media) = fixture(false);
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        mode,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip,
                points: vec![
                    SourceGainPoint {
                        frame: 0,
                        gain_q16: 65_536,
                    },
                    SourceGainPoint {
                        frame: 4_000,
                        gain_q16: 16_384,
                    },
                    SourceGainPoint {
                        frame: 8_000,
                        gain_q16: 65_536,
                    },
                ],
            },
        ))
        .unwrap();
    for (raw, bpm) in [
        (BeatTime::ONE.raw() / 2, 90_000_000),
        (BeatTime::ONE.raw(), 180_000_000),
    ] {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::from_raw(raw),
                tempo: Tempo::new(bpm).unwrap(),
            }))
            .unwrap();
    }
    let mut snapshot = editor.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = row.edit.as_mut().unwrap();
    let quarter = BeatTime::ONE.raw();
    edit.view_start = quarter / 8;
    edit.view_end = quarter * 5 / 8;
    edit.timing = AudioClipTiming::Musical(BeatTime::from_raw(quarter / 4));
    edit.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Beats(BeatTime::from_raw(quarter * 5 / 4)),
        cycle_phase: quarter / 8,
    });
    row.start = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_raw(quarter / 4))
        .unwrap();
    row.duration = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_raw(quarter * 3 / 2))
        .unwrap()
        - row.start;
    row.fade = ClipFade::neutral(row.duration).unwrap();
    (
        Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap(),
        clip,
        media,
    )
}

#[test]
fn musical_audio_placement_uses_each_tempo_root_without_restarting_warp_gain_or_fades() {
    for mode in [WarpMode::RePitch, WarpMode::Tones { grain_ms: 40 }] {
        let (editor, clip, media) = musical_placement(mode);
        let canonical = editor.project().clip(clip).unwrap();
        let projection =
            hex_project::AudioViewProjection::new(canonical, editor.project().tempo_map()).unwrap();
        assert_eq!(projection.occurrence_count(), 3);
        let mut expected = vec![[0.0; 2]; canonical.duration() as usize];
        // Independent oracle: prepare and render each full root through the
        // unchanged placement=None path, then crop its literal audible PCM.
        for index in 0..projection.occurrence_count() {
            let occurrence = projection.occurrence(index).unwrap();
            let origin = u64::try_from(occurrence.root_origin).unwrap();
            let mut snapshot = editor.project().snapshot();
            let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
            let edit = row.edit.as_mut().unwrap();
            edit.placement = None;
            edit.processing_projection = None;
            edit.view_start = 0;
            edit.view_end = edit.domain.clock.length();
            edit.timing = AudioClipTiming::Musical(BeatTime::from_raw(origin));
            row.start = editor
                .project()
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(origin))
                .unwrap();
            row.duration = occurrence.root_frame_length;
            row.fade = ClipFade::neutral(row.duration).unwrap();
            let root = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
            let root_pcm = render(
                &prepare(&root, &media, &AudioTransformPreparation::default()),
                row_start(&root, clip),
                occurrence.root_frame_length as usize,
                31,
            );
            let first = (occurrence.destination_start - canonical.start()) as usize;
            let last = (occurrence.destination_end - canonical.start()) as usize;
            expected[first..last].copy_from_slice(
                &root_pcm[occurrence.root_start as usize..occurrence.root_end as usize],
            );
        }
        let context = AudioTransformPreparation::default();
        let actual = prepare(&editor, &media, &context);
        for block in [1, 127, 257] {
            assert_eq!(
                render(&actual, canonical.start(), expected.len(), block),
                expected,
                "{mode:?} block={block}"
            );
            assert_eq!(
                render(&actual, canonical.start() + 2_503, 997, block),
                expected[2_503..3_500]
            );
        }
        let sidecar = &actual.arrangement().audio_clip_views()[0];
        assert_eq!((sidecar.offset, sidecar.length), (0, canonical.duration()));
        assert_eq!(sidecar.audio.frames(), expected);
        let again = prepare(&editor, &media, &context);
        assert!(
            sidecar
                .audio
                .shares_pcm_with(&again.arrangement().audio_clip_views()[0].audio)
        );
    }
}

fn row_start(editor: &Editor, clip: hex_project::ClipId) -> u64 {
    editor.project().clip(clip).unwrap().start()
}

/// Section duplication splits a song-long repeat at the section edge and copies
/// the pieces. Each piece used to flatten its own outer buffer while the old
/// revision still held its own, exhausting the resident frame budget.
#[test]
fn split_and_copied_frame_repeat_pieces_share_one_root_without_outer_pcm() {
    let (mut editor, clip, media) = processed_placement(AudioViewMode::Repeat);
    let context = isolated(1024 * 1024, 512 * 1024, 16);
    let canonical = editor.project().clip(clip).unwrap().clone();
    let (start, length) = (canonical.start(), canonical.duration());
    let unsplit = prepare(&editor, &media, &context);
    let expected = render(&unsplit, start, length as usize, 127);
    let root = unsplit.arrangement().audio_clip_views()[0].audio.clone();
    let retained = context.retained_pcm_bytes();
    assert_eq!(retained, std::mem::size_of_val(root.frames()));
    let split_at = 3_137;
    let Created::Clip(tail) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: start + split_at,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    let track = editor.project().tracks()[0].id();
    let tail_length = length - split_at;
    let copies = 64;
    for copy in 0..copies {
        let clipboard = Arc::new(editor.project().capture_clips(&[tail]).unwrap());
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteClips {
                clipboard,
                track,
                frame: start + length + copy * tail_length,
                insert: false,
            }))
            .unwrap();
    }
    let copied = prepare(&editor, &media, &context);
    let views = copied.arrangement().audio_clip_views();
    assert_eq!(views.len(), 2 + copies as usize);
    assert!(views.iter().all(|view| view.audio.shares_pcm_with(&root)));
    assert_eq!(context.retained_pcm_bytes(), retained);
    for block in [1, 127, 509] {
        assert_eq!(render(&copied, start, length as usize, block), expected);
    }
    for copy in [0, 1, copies - 1] {
        assert_eq!(
            render(
                &copied,
                start + length + copy * tail_length,
                tail_length as usize,
                61
            ),
            expected[split_at as usize..],
            "copy {copy}"
        );
    }
}

#[test]
fn repeat_phase_shares_one_root_and_retains_audible_pcm_after_cache_eviction() {
    let (editor, _, media) = processed_placement(AudioViewMode::Repeat);
    let context = isolated(200_000, 64_000, 1);
    let budget = Arc::clone(&context.budget);
    let first = prepare(&editor, &media, &context);
    let original = render(&first, 0, 5_200, 127);
    let root = first.arrangement().audio_clip_views()[0].audio.clone();
    let root_bytes = std::mem::size_of_val(root.frames());
    let mut snapshot = editor.project().snapshot();
    snapshot.tracks[0].audio_clips_mut().unwrap()[0]
        .edit
        .as_mut()
        .unwrap()
        .placement
        .as_mut()
        .unwrap()
        .cycle_phase = 750;
    let changed = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    let second = prepare(&changed, &media, &context);
    let (a, b) = (
        &first.arrangement().audio_clip_views()[0],
        &second.arrangement().audio_clip_views()[0],
    );
    // Phase is loop geometry over the same processing root, not another buffer.
    assert!(a.audio.shares_pcm_with(&b.audio));
    assert_eq!((a.offset, a.repeat.unwrap().period), (1_000, 2_000));
    assert_ne!(a.repeat.unwrap().phase, b.repeat.unwrap().phase);
    assert_ne!(render(&second, 0, 5_200, 257), original);
    assert_eq!(render(&first, 0, 5_200, 31), original);
    assert_eq!(budget.used(), root_bytes);
    drop(root);
    drop(first);
    // The audible revision, not the evictable cache, keeps its root alive.
    assert_eq!(budget.used(), root_bytes);
    drop(second);
    drop(context);
    assert_eq!(budget.used(), 0);
}

#[test]
fn raw_one_shot_keeps_long_silence_virtual() {
    let (mut editor, clip, media) = placed(AudioViewMode::Once, 500);
    let end = hex_project::MAX_AUDIO_DOMAIN_FRAMES + 512;
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::OuterEnd { project_frame: end },
            },
        ))
        .unwrap();
    let context = isolated(0, 0, 0);
    let revision = prepare(&editor, &media, &context);
    let source = media.values().next().unwrap().frames();
    let mut expected = source[1_500..3_000].to_vec();
    expected.resize(1_504, [0.0; 2]);
    assert_eq!(render(&revision, 0, expected.len(), 97), expected);
    assert_eq!(render(&revision, end - 32, 32, 7), [[0.0; 2]; 32]);
    assert_eq!(context.retained_pcm_bytes(), 0);
}

#[test]
fn placement_bounds_and_cancellation_refuse_without_warming_or_leaking_pcm() {
    // A source envelope still requires bounded processing of the placement.
    let (editor, clip, media) = processed_placement(AudioViewMode::Once);
    {
        let length = hex_project::MAX_AUDIO_DOMAIN_FRAMES + 1;
        let mut snapshot = editor.project().snapshot();
        let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        let edit = row.edit.as_mut().unwrap();
        edit.view_end = edit.view_start + 2_000;
        let placement = edit.placement.as_mut().unwrap();
        placement.cycle_phase = 0;
        placement.outer_length = AudioDomainClock::Frames(length);
        row.duration = length;
        row.fade = ClipFade::neutral(length).unwrap();
        let project = Project::from_snapshot(snapshot).unwrap();
        let context = isolated(200_000, 64_000, 1);
        assert!(
            crate::PreparedRevision::prepare_with_audio_transforms(
                &project,
                &media,
                Arc::new(crate::SineTable::new()),
                None,
                &context,
            )
            .is_err()
        );
        assert_eq!(
            (
                context.retained_pcm_bytes(),
                context.cached_pcm_bytes().unwrap()
            ),
            (0, 0)
        );
    }
    let (editor, _, _) = processed_placement(AudioViewMode::Repeat);
    let (musical, _, _) = musical_placement(WarpMode::RePitch);
    let mut snapshot = musical.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = row.edit.as_mut().unwrap();
    edit.view_start = 0;
    // Thousands of distinct processing roots straddle the tempo seam.
    // Repeated constant-tempo cycles outside it no longer count as work.
    edit.view_end = BeatTime::ONE.raw() / 4096;
    edit.timing = AudioClipTiming::Musical(BeatTime::ZERO);
    let placement = edit.placement.as_mut().unwrap();
    placement.cycle_phase = 0;
    placement.outer_length = AudioDomainClock::Beats(BeatTime::from_quarters(16).unwrap());
    row.start = 0;
    row.duration = musical
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_quarters(16).unwrap())
        .unwrap();
    row.fade = ClipFade::neutral(row.duration).unwrap();
    let project = Project::from_snapshot(snapshot).unwrap();
    let context = isolated(200_000, 64_000, 1);
    let error = crate::PreparedRevision::prepare_with_audio_transforms(
        &project,
        &media,
        Arc::new(crate::SineTable::new()),
        None,
        &context,
    )
    .unwrap_err();
    assert_eq!(
        error.0,
        "audio placement exceeds bounded full-root preparation work"
    );
    assert_eq!(
        (
            context.retained_pcm_bytes(),
            context.cached_pcm_bytes().unwrap()
        ),
        (0, 0)
    );
    let context = isolated(200_000, 64_000, 1);
    context.cancel_after_polls.set(Some(6));
    assert!(
        crate::PreparedRevision::prepare_with_audio_transforms(
            editor.project(),
            &media,
            Arc::new(crate::SineTable::new()),
            None,
            &context,
        )
        .is_err()
    );
    assert_eq!(
        (
            context.retained_pcm_bytes(),
            context.cached_pcm_bytes().unwrap()
        ),
        (0, 0)
    );
    assert!(editor.project().clip(clip).is_some());
}

#[test]
fn unbounded_frame_and_constant_tempo_musical_loops_prepare_without_outer_pcm() {
    // 1. Frame-clock loops past MAX_AUDIO_DOMAIN_FRAMES and past 8,192 repeats.
    for (processed, (editor, _, media)) in [
        (false, placed(AudioViewMode::Repeat, 500)),
        (true, processed_placement(AudioViewMode::Repeat)),
    ] {
        let source = media.values().next().unwrap().frames();
        for (length, cycle, phase) in [
            (hex_project::MAX_AUDIO_DOMAIN_FRAMES * 4 + 321, 2_000, 500),
            (20_000, 1, 0),
        ] {
            let mut snapshot = editor.project().snapshot();
            let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
            let edit = row.edit.as_mut().unwrap();
            edit.view_end = edit.view_start + cycle;
            let placement = edit.placement.as_mut().unwrap();
            placement.cycle_phase = phase;
            placement.outer_length = AudioDomainClock::Frames(length);
            row.duration = length;
            row.fade = ClipFade::neutral(length).unwrap();
            let project = Project::from_snapshot(snapshot).unwrap();
            let context = isolated(512 * 1024, 256 * 1024, 4);
            let prepared = crate::PreparedRevision::prepare_with_audio_transforms(
                &project,
                &media,
                Arc::new(crate::SineTable::new()),
                None,
                &context,
            )
            .expect("frame-clock loop must not hit bounded outer PCM limits");
            assert_eq!(
                context.retained_pcm_bytes(),
                if processed {
                    std::mem::size_of_val(source)
                } else {
                    0
                },
                "only processed loops need a root buffer"
            );
            // Verify exact looped samples near the far end (past MAX_AUDIO_DOMAIN_FRAMES).
            let probe_start = length - 64;
            let actual = render(&prepared, probe_start, 64, 31);
            for (i, sample) in actual.iter().enumerate() {
                let elapsed = probe_start + i as u64;
                let expected = source[(1_000 + (phase + elapsed) % cycle) as usize];
                let expected = if processed {
                    expected.map(|v| v * 0.5)
                } else {
                    expected
                };
                assert_eq!(*sample, expected, "length={length} cycle={cycle} i={i}");
            }
        }
    }
    // 2. Constant-tempo exact-period warped musical loop past MAX_AUDIO_DOMAIN_FRAMES.
    let (mut exact_editor, exact_clip, exact_media) = fixture_at(48_000, 96_000, 499, 801, false);
    exact_editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: exact_clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let settings = default_audio_warp(
        exact_editor.project().clip(exact_clip).unwrap(),
        exact_editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    exact_editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: exact_clip,
            settings: Some(settings),
        }))
        .unwrap();
    {
        let mut snapshot = exact_editor.project().snapshot();
        let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        let edit = row.edit.as_mut().unwrap();
        let outer_beats = BeatTime::from_quarters(800).unwrap(); // 800 beats @ 120 BPM = 19,200,000 frames > MAX_AUDIO_DOMAIN_FRAMES
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Beats(outer_beats),
            cycle_phase: 0,
        });
        row.duration = exact_editor
            .project()
            .tempo_map()
            .beat_to_frame(outer_beats)
            .unwrap();
        assert!(row.duration > hex_project::MAX_AUDIO_DOMAIN_FRAMES);
        row.fade = ClipFade::neutral(row.duration).unwrap();
        let project = Project::from_snapshot(snapshot).unwrap();
        let context = isolated(2 * 1024 * 1024, 1024 * 1024, 4);
        let prepared = crate::PreparedRevision::prepare_with_audio_transforms(
            &project,
            &exact_media,
            Arc::new(crate::SineTable::new()),
            None,
            &context,
        )
        .expect(
            "exact-period constant-tempo musical loop must succeed past MAX_AUDIO_DOMAIN_FRAMES",
        );
        let first_bar = render(&prepared, 0, 128, 64);
        let bar_199 = render(&prepared, 199 * 96_000, 128, 64);
        assert_eq!(first_bar, bar_199);
    }

    // 3. Constant-tempo fractional-period warped musical loop (140 BPM @ 48 kHz:
    //    1 bar = 82,285.714... frames) past MAX_AUDIO_DOMAIN_FRAMES.
    let (mut frac_editor, frac_clip, frac_media) = fixture_at(48_000, 96_000, 499, 801, false);
    frac_editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(140_000_000).unwrap(),
        }))
        .unwrap();
    frac_editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: frac_clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let settings = default_audio_warp(
        frac_editor.project().clip(frac_clip).unwrap(),
        frac_editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    frac_editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: frac_clip,
            settings: Some(settings),
        }))
        .unwrap();
    {
        let mut snapshot = frac_editor.project().snapshot();
        let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        let edit = row.edit.as_mut().unwrap();
        let one_bar = BeatTime::from_quarters(4).unwrap();
        edit.view_start = 0;
        edit.view_end = one_bar.raw();
        let outer_beats = BeatTime::from_quarters(1_000).unwrap(); // 250 bars @ 140 BPM = 20,571,429 frames > MAX_AUDIO_DOMAIN_FRAMES
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Beats(outer_beats),
            cycle_phase: 0,
        });
        row.duration = frac_editor
            .project()
            .tempo_map()
            .beat_to_frame(outer_beats)
            .unwrap();
        assert!(row.duration > hex_project::MAX_AUDIO_DOMAIN_FRAMES);
        row.fade = ClipFade::neutral(row.duration).unwrap();
        let project = Project::from_snapshot(snapshot).unwrap();
        let context = isolated(2 * 1024 * 1024, 1024 * 1024, 4);
        let prepared = crate::PreparedRevision::prepare_with_audio_transforms(
            &project,
            &frac_media,
            Arc::new(crate::SineTable::new()),
            None,
            &context,
        )
        .expect("fractional-period constant-tempo musical loop must succeed past MAX_AUDIO_DOMAIN_FRAMES");
        let bar_0 = render(&prepared, 0, 128, 64);
        let bar_245_start = project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(245 * 4).unwrap())
            .unwrap();
        assert!(bar_245_start > hex_project::MAX_AUDIO_DOMAIN_FRAMES);
        let bar_245 = render(&prepared, bar_245_start, 128, 64);
        assert_eq!(
            bar_0, bar_245,
            "140 BPM fractional loop must stay locked to exact TempoMap beat seams with zero drift"
        );
    }
}

#[test]
fn frozen_audio_placement_preserves_pcm_through_tempo_move_and_trim() {
    let (mut editor, clip, media) = musical_placement(WarpMode::RePitch);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: None,
        }))
        .unwrap();
    let start = row_start(&editor, clip);
    let length = editor.project().clip(clip).unwrap().duration() as usize;
    let context = AudioTransformPreparation::default();
    let expected = render(&prepare(&editor, &media, &context), start, length, 127);
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    assert!(matches!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .timing,
        AudioClipTiming::Frozen { .. }
    ));
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 32_000,
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 32_000, length, 257),
        expected
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 32_731,
        }))
        .unwrap();
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            32_731,
            length - 731,
            31
        ),
        expected[731..]
    );
}

#[test]
fn finite_audio_placement_renders_repeat_phase_partial_cycle_and_once_silence() {
    for (mode, phase) in [
        (AudioViewMode::Repeat, 500),
        (AudioViewMode::Once, 500),
        (AudioViewMode::Once, 3_000),
    ] {
        let (editor, clip, media) = placed(mode, phase);
        let before = editor.project().snapshot();
        let source = media.values().next().unwrap().frames();
        let expected = (0..5_200)
            .map(|elapsed| {
                let clock = phase + elapsed;
                if mode == AudioViewMode::Repeat || clock < 2_000 {
                    source[(1_000 + clock % 2_000) as usize]
                } else {
                    [0.0; 2]
                }
            })
            .collect::<Vec<_>>();
        let context = isolated(0, 0, 0);
        let prepared = prepare(&editor, &media, &context);
        for block in [1, 127, 257] {
            let actual = render(&prepared, 0, expected.len(), block);
            let first_mismatch = actual.iter().zip(&expected).position(|(a, b)| a != b);
            assert_eq!(
                first_mismatch, None,
                "mode={mode:?} phase={phase} block={block}"
            );
            assert_eq!(render(&prepared, 1_497, 701, block), expected[1_497..2_198]);
        }
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.project().clip(clip).is_some());
    }
}

#[test]
fn uncommitted_repeat_gap_prepares_source_and_silence_without_cache_aliasing() {
    for phase in [0, 500] {
        let (editor, clip_id, media) = placed(AudioViewMode::Repeat, phase);
        let clip = editor.project().clip(clip_id).unwrap();
        let asset = editor.project().asset(clip.asset()).unwrap();
        let source = &media[&clip.asset()];
        let edit = clip.audio_edit().unwrap();
        let tempo = editor.project().tempo_map();
        let context = AudioTransformPreparation::default();
        let before = editor.project().snapshot();
        let canonical = hex_project::AudioViewProjection::new(clip, tempo).unwrap();
        assert!(canonical.preview_frame_repeat_period(1_999).is_err());
        assert!(
            context
                .preview_repeat_period(editor.project(), clip_id, source, 1_999)
                .is_err()
        );
        for period in [3_000, 4_000] {
            let preview = canonical.preview_frame_repeat_period(period).unwrap();
            assert!(preview.has_silent_repeat_gap());
            let other = clip.clone();
            assert!(
                context
                    .compile_view_projection(
                        super::super::view::ViewCompileTarget {
                            tempo_map: tempo,
                            clip: &other,
                            edit: other.audio_edit().unwrap(),
                            asset,
                        },
                        crate::compile::PreparedAudioSourceRef::Resident(source),
                        preview,
                    )
                    .is_err(),
                "a projection must remain bound to its original clip"
            );
            let prepared = context
                .preview_repeat_period(editor.project(), clip_id, source, period)
                .unwrap();
            assert!(!prepared.looping, "silent gaps need the scheduled read");
            let actual: Vec<_> = (0..5_200).map(|frame| prepared.at(frame, 0)).collect();
            let expected: Vec<_> = (0..5_200)
                .map(|elapsed| {
                    let position = (phase + elapsed) % period;
                    if position < 2_000 {
                        source.frames()[(1_000 + position) as usize]
                    } else {
                        [0.0; 2]
                    }
                })
                .collect();
            assert_eq!(actual, expected, "phase={phase} period={period}");
            let track = crate::Track::new(vec![prepared], 1.0, false).unwrap();
            let arrangement = crate::Project::new(16_000, vec![track]).unwrap();
            for block in [1, 127, 257] {
                let mut renderer = crate::Renderer::new(&arrangement);
                renderer.play();
                let mut pcm = vec![[0.0; 2]; expected.len()];
                for chunk in pcm.chunks_mut(block) {
                    renderer.render(chunk).unwrap();
                }
                assert_eq!(pcm, expected, "phase={phase} period={period} block={block}");
            }
        }
        let normal = context
            .compile_view(
                super::super::view::ViewCompileTarget {
                    tempo_map: tempo,
                    clip,
                    edit,
                    asset,
                },
                crate::compile::PreparedAudioSourceRef::Resident(source),
            )
            .unwrap();
        assert!(
            normal.looping,
            "preview must not pollute the canonical cache"
        );
        let wrong_source = Audio::new(44_100, vec![[0.0; 2]; 8_000]).unwrap();
        assert!(
            context
                .preview_repeat_period(editor.project(), clip_id, &wrong_source, 3_000)
                .is_err()
        );
        let short_source = Audio::new(16_000, vec![[0.0; 2]; 7_999]).unwrap();
        assert!(
            context
                .preview_repeat_period(editor.project(), clip_id, &short_source, 3_000)
                .is_err()
        );
        let canceled = isolated(128_000, 64_000, 1);
        canceled
            .shutdown
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(
            canceled
                .preview_repeat_period(editor.project(), clip_id, source, 3_000)
                .is_err()
        );
        assert_eq!(canceled.retained_pcm_bytes(), 0);
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn accepted_preview_root_keeps_hidden_pcm_and_exhausted_once_source_under_the_transform_owner() {
    for (mode, phase) in [(AudioViewMode::Repeat, 500), (AudioViewMode::Once, 2500)] {
        let (editor, clip, media) = placed(mode, phase);
        let source = &media[&editor.project().clip(clip).unwrap().asset()];
        let transforms = AudioTransformPreparation::default();
        let first = transforms
            .preview_root(editor.project(), clip, source)
            .unwrap()
            .unwrap();
        let again = transforms
            .preview_root(editor.project(), clip, source)
            .unwrap()
            .unwrap();
        assert!(
            first.audio.shares_pcm_with(&again.audio),
            "root query uses the existing cache"
        );
        assert_eq!(first.audio.frames().len(), 8000);
        assert_eq!(
            first.audio.frames(),
            source.frames(),
            "root keeps samples outside the visible cycle and Once cursor"
        );
        let wrong = Audio::new(44100, vec![[0.0; 2]; 8000]).unwrap();
        assert!(
            transforms
                .preview_root(editor.project(), clip, &wrong)
                .is_err()
        );
    }
}

struct SectionOuterSeed {
    project: Project,
    media: BTreeMap<hex_project::AssetId, Audio>,
    section: hex_project::SectionId,
    target: hex_project::SectionId,
    s: usize,
    e: usize,
    t: usize,
    source: Vec<crate::Frame>,
}

fn section_outer_seed(variant: usize, mode: AudioViewMode) -> &'static SectionOuterSeed {
    static SEEDS: [std::sync::OnceLock<SectionOuterSeed>; 12] =
        [const { std::sync::OnceLock::new() }; 12];
    let mode_index = match mode {
        AudioViewMode::Once => 0,
        AudioViewMode::Repeat => 1,
        AudioViewMode::OnceWithLead(_) => unreachable!("section_outer_seed only uses Once/Repeat"),
    };
    SEEDS[variant * 2 + mode_index].get_or_init(|| {
        let musical = variant != 0;
        let (mut seed, clip, media) = if musical {
            musical_placement(WarpMode::RePitch)
        } else {
            placed(mode, 500)
        };
        if musical {
            let mut snapshot = seed.project().snapshot();
            snapshot.tracks[0].audio_clips_mut().unwrap()[0]
                .edit
                .as_mut()
                .unwrap()
                .placement
                .as_mut()
                .unwrap()
                .mode = mode;
            seed = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
        }
        if variant >= 2 {
            for (beat, bpm) in [
                (0, 123_456_789),
                (8, 97_333_331),
                (16, 177_777_779),
                (20, 83_123_457),
            ] {
                seed.execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                    beat: BeatTime::from_ratio(beat, 16).unwrap(),
                    tempo: Tempo::new(bpm).unwrap(),
                }))
                .unwrap();
            }
        }
        if variant == 3 || variant == 5 {
            seed.execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        }
        if variant == 4 {
            seed.execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: None,
            }))
            .unwrap();
            let mut snapshot = seed.project().snapshot();
            let edit = snapshot.tracks[0].audio_clips_mut().unwrap()[0]
                .edit
                .as_mut()
                .unwrap();
            edit.timing = AudioClipTiming::Frozen {
                reference_start_raw: edit.reference_start_raw().unwrap(),
                tempo: Arc::new(seed.project().tempo_map().clone()),
            };
            seed = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
        }
        if variant == 5 {
            let frame = seed
                .project()
                .tempo_map()
                .beat_to_frame(BeatTime::from_ratio(21, 16).unwrap())
                .unwrap();
            seed.execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: hex_project::TrimEdge::Right,
                frame,
            }))
            .unwrap();
        }
        let mut add = |start, end| {
            let Created::ArrangementSection(id) = seed
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: "part".into(),
                        color: hex_project::ElementColor::Cyan,
                        start: BeatTime::from_ratio(start, 16).unwrap(),
                        end: BeatTime::from_ratio(end, 16).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("section")
            };
            id
        };
        // Cuts cross both a partial cycle and a later repeat (or Once silence).
        let section = add(5, 15);
        let target = add(17, 23);
        let old = seed.project().tempo_map();
        let s = old
            .beat_to_frame(BeatTime::from_ratio(5, 16).unwrap())
            .unwrap() as usize;
        let e = old
            .beat_to_frame(BeatTime::from_ratio(15, 16).unwrap())
            .unwrap() as usize;
        let t = old
            .beat_to_frame(BeatTime::from_ratio(23, 16).unwrap())
            .unwrap() as usize;
        let n = t + 2_000;
        let context = AudioTransformPreparation::default();
        let source = render(&prepare(&seed, &media, &context), 0, n, 113);
        SectionOuterSeed {
            project: seed.project().clone(),
            media,
            section,
            target,
            s,
            e,
            t,
            source,
        }
    })
}

fn section_outer_placement_case(
    variant: usize,
    mode: AudioViewMode,
    operations: std::ops::Range<usize>,
) {
    let musical = variant != 0;
    let seed = section_outer_seed(variant, mode);
    let media = &seed.media;
    let section = seed.section;
    let target = seed.target;
    let old = seed.project.tempo_map();
    let (s, e, t) = (seed.s, seed.e, seed.t);
    let source = &seed.source;
    let context = AudioTransformPreparation::default();
    for operation in operations {
        let mut editor = Editor::new(seed.project.clone(), 32).unwrap();
        let before = editor.project().snapshot();
        let mut expected = source.clone();
        let command = match operation {
            0 => {
                expected.splice(e..e, source[s..e].iter().copied());
                Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                    section,
                ))
            }
            1 => {
                expected.drain(s..e);
                Command::from(hex_project::SectionCommand::DeleteArrangementSection(
                    section,
                ))
            }
            2 => {
                expected.splice(e..e, vec![[0.0; 2]; e - s]);
                Command::from(hex_project::SectionCommand::ResizeArrangementSection {
                    section,
                    edge: hex_project::TrimEdge::Right,
                    length: BeatTime::from_ratio(20, 16).unwrap(),
                })
            }
            3 => {
                let removed = old
                    .beat_to_frame(BeatTime::from_ratio(10, 16).unwrap())
                    .unwrap() as usize;
                expected.drain(removed..e);
                Command::from(hex_project::SectionCommand::ResizeArrangementSection {
                    section,
                    edge: hex_project::TrimEdge::Right,
                    length: BeatTime::from_ratio(5, 16).unwrap(),
                })
            }
            4 => {
                expected.drain(s..e);
                expected.splice(t - (e - s)..t - (e - s), source[s..e].iter().copied());
                Command::from(hex_project::SectionCommand::ReorderSectionAfter {
                    section,
                    after: target,
                })
            }
            5 => {
                let begin = old
                    .beat_to_frame(BeatTime::from_ratio(17, 16).unwrap())
                    .unwrap() as usize;
                expected.drain(begin..t);
                expected.splice(s..s, source[begin..t].iter().copied());
                Command::from(hex_project::SectionCommand::ReorderSectionBefore {
                    section: target,
                    before: section,
                })
            }
            6 => {
                let boundary = BeatTime::from_ratio(10, 16).unwrap();
                let frame = old.beat_to_frame(boundary).unwrap() as usize;
                expected[frame..e].fill([0.0; 2]);
                Command::from(hex_project::SectionCommand::ResizeArrangementSectionEdge {
                    section,
                    edge: hex_project::TrimEdge::Right,
                    boundary,
                })
            }
            _ => {
                let boundary = BeatTime::from_ratio(8, 16).unwrap();
                let frame = old.beat_to_frame(boundary).unwrap() as usize;
                expected[s..frame].fill([0.0; 2]);
                Command::from(hex_project::SectionCommand::ResizeArrangementSectionEdge {
                    section,
                    edge: hex_project::TrimEdge::Left,
                    boundary,
                })
            }
        };
        let created = editor.execute(command).unwrap_or_else(|error| {
            panic!("variant={variant} mode={mode:?} operation={operation}: {error}")
        });
        if operation == 0 {
            let Created::ArrangementSection(copy) = created else {
                panic!("duplicated section");
            };
            let marker = editor.project().arrangement_section(copy).unwrap();
            let copy_end = editor
                .project()
                .tempo_map()
                .beat_to_frame(marker.end())
                .unwrap() as usize;
            let copy_len = copy_end - e;
            let copied = copy_len.min(e - s);
            expected = source.clone();
            expected.splice(e..e, source[s..s + copied].iter().copied());
            if copy_len > copied {
                expected.splice(e + copied..e + copied, vec![[0.0; 2]; copy_len - copied]);
            }
        }
        if operation == 2 {
            let marker = editor.project().arrangement_section(section).unwrap();
            let end = editor
                .project()
                .tempo_map()
                .beat_to_frame(marker.end())
                .unwrap() as usize;
            expected = source.clone();
            expected.splice(e..e, vec![[0.0; 2]; end - e]);
        }
        let prepared = prepare(&editor, media, &context);
        for block in [31, 257] {
            let actual = render(&prepared, 0, expected.len(), block);
            assert!(
                actual == expected,
                "variant={variant} mode={mode:?} operation={operation} first mismatch={:?}, max difference={}",
                actual.iter().zip(&expected).position(|(a, b)| a != b),
                actual
                    .iter()
                    .zip(&expected)
                    .flat_map(|(a, b)| [(a[0] - b[0]).abs(), (a[1] - b[1]).abs()])
                    .fold(0.0_f32, f32::max)
            );
        }
        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        let mut undone = editor.project().snapshot();
        undone.next_id = before.next_id;
        assert_eq!(undone, before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
        // A second cut must retain the first edit's saved processing origin
        // across every structural edit family (duplicate, delete, reorder, resize-edge).
        if matches!(operation, 0 | 1 | 4 | 6) {
            let marker = editor.project().arrangement_section(target).unwrap();
            let clock = editor.project().tempo_map();
            let a = clock.beat_to_frame(marker.start()).unwrap() as usize;
            let b = clock.beat_to_frame(marker.end()).unwrap() as usize;
            let mut twice = expected.clone();
            twice.splice(b..b, expected[a..b].iter().copied());
            editor
                .execute(Command::from(
                    hex_project::SectionCommand::DuplicateArrangementSection(target),
                ))
                .unwrap();
            let actual = render(&prepare(&editor, media, &context), 0, twice.len(), 127);
            assert!(
                actual == twice,
                "second edit variant={variant} mode={mode:?} operation={operation} mismatch={:?}",
                actual.iter().zip(&twice).position(|(a, b)| a != b)
            );
            Project::from_snapshot(editor.project().snapshot()).unwrap();
        }
        if musical && matches!(operation, 0 | 4) {
            editor
                .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                    tempo: Tempo::new(101_111_113).unwrap(),
                }))
                .unwrap();
            prepare(&editor, media, &context);
        }
    }
}

macro_rules! section_outer_placement_tests {
    ($($name:ident: $variant:expr, $mode:ident, $operations:expr;)*) => {
        $(
            #[test]
            fn $name() {
                section_outer_placement_case($variant, AudioViewMode::$mode, $operations);
            }
        )*
    };
}

section_outer_placement_tests! {
    section_outer_placement_variant_0_once_first: 0, Once, 0..4;
    section_outer_placement_variant_0_once_second: 0, Once, 4..8;
    section_outer_placement_variant_0_repeat_first: 0, Repeat, 0..4;
    section_outer_placement_variant_0_repeat_second: 0, Repeat, 4..8;
    section_outer_placement_variant_1_once_first: 1, Once, 0..4;
    section_outer_placement_variant_1_once_second: 1, Once, 4..8;
    section_outer_placement_variant_1_repeat_first: 1, Repeat, 0..4;
    section_outer_placement_variant_1_repeat_second: 1, Repeat, 4..8;
    section_outer_placement_variant_2_once_first: 2, Once, 0..4;
    section_outer_placement_variant_2_once_second: 2, Once, 4..8;
    section_outer_placement_variant_2_repeat_first: 2, Repeat, 0..4;
    section_outer_placement_variant_2_repeat_second: 2, Repeat, 4..8;
    section_outer_placement_variant_3_once_first: 3, Once, 0..4;
    section_outer_placement_variant_3_once_second: 3, Once, 4..8;
    section_outer_placement_variant_3_repeat_ops_0_2: 3, Repeat, 0..2;
    section_outer_placement_variant_3_repeat_ops_2_4: 3, Repeat, 2..4;
    section_outer_placement_variant_3_repeat_ops_4_6: 3, Repeat, 4..6;
    section_outer_placement_variant_3_repeat_ops_6_8: 3, Repeat, 6..8;
    section_outer_placement_variant_4_once_first: 4, Once, 0..4;
    section_outer_placement_variant_4_once_second: 4, Once, 4..8;
    section_outer_placement_variant_4_repeat_first: 4, Repeat, 0..4;
    section_outer_placement_variant_4_repeat_second: 4, Repeat, 4..8;
    section_outer_placement_variant_5_once_first: 5, Once, 0..4;
    section_outer_placement_variant_5_once_second: 5, Once, 4..8;
    section_outer_placement_variant_5_repeat_ops_0_2: 5, Repeat, 0..2;
    section_outer_placement_variant_5_repeat_ops_2_4: 5, Repeat, 2..4;
    section_outer_placement_variant_5_repeat_ops_4_6: 5, Repeat, 4..6;
    section_outer_placement_variant_5_repeat_ops_6_8: 5, Repeat, 6..8;
}

#[test]
fn resized_section_repeat_preserves_the_render_across_tempo_seams() {
    let (mut editor, _, media) = musical_placement(WarpMode::RePitch);
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "source".into(),
                color: hex_project::ElementColor::Cyan,
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(2).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    editor
        .execute(Command::from(
            hex_project::SectionCommand::DuplicateArrangementSection(section),
        ))
        .unwrap();
    let copy = editor.project().tracks()[0]
        .clips()
        .iter()
        .max_by_key(|clip| clip.start())
        .unwrap();
    assert!(copy.audio_edit().unwrap().processing_projection.is_some());
    let id = copy.id();
    let old_end = copy.start() + copy.duration();
    let new_end = old_end + 512;
    let context = AudioTransformPreparation::default();
    let before = render(
        &prepare(&editor, &media, &context),
        0,
        new_end as usize,
        113,
    );
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: id,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: new_end,
                },
            },
        ))
        .unwrap();
    let after = render(&prepare(&editor, &media, &context), 0, new_end as usize, 31);
    assert_eq!(&after[..old_end as usize], &before[..old_end as usize]);
    assert!(
        after[old_end as usize..]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 1e-5)
    );
    assert!(editor.undo());
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            0,
            new_end as usize,
            211
        ),
        before
    );
    assert!(editor.redo());
    let reopened = Editor::new(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        4,
    )
    .unwrap();
    assert_eq!(
        render(
            &prepare(&reopened, &media, &context),
            0,
            new_end as usize,
            171
        ),
        after
    );
}

#[test]
fn section_repeat_seam_keeps_global_tempo_editable_and_undo_restores_exact_pcm() {
    let (mut editor, _, media) = musical_placement(WarpMode::RePitch);
    let mut add = |start, end| {
        let Created::ArrangementSection(id) = editor
            .execute(Command::from(
                hex_project::SectionCommand::AddArrangementSection {
                    name: "part".into(),
                    color: hex_project::ElementColor::Cyan,
                    start: BeatTime::from_ratio(start, 16).unwrap(),
                    end: BeatTime::from_ratio(end, 16).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("section")
        };
        id
    };
    // The first repeat seam is 5/8 beats; its nearest frame inverses just before
    // that authored seam. Preserve the sub-frame cursor across relocation/BPM.
    let section = add(10, 15);
    let target = add(17, 23);
    let clock = editor.project().tempo_map();
    let s = clock
        .beat_to_frame(BeatTime::from_ratio(10, 16).unwrap())
        .unwrap() as usize;
    let e = clock
        .beat_to_frame(BeatTime::from_ratio(15, 16).unwrap())
        .unwrap() as usize;
    let t = clock
        .beat_to_frame(BeatTime::from_ratio(23, 16).unwrap())
        .unwrap() as usize;
    let context = AudioTransformPreparation::default();
    let original = render(&prepare(&editor, &media, &context), 0, t + 12_000, 113);
    let mut expected = original.clone();
    expected.drain(s..e);
    expected.splice(t - (e - s)..t - (e - s), original[s..e].iter().copied());
    editor
        .execute(Command::from(
            hex_project::SectionCommand::ReorderSectionAfter {
                section,
                after: target,
            },
        ))
        .unwrap();
    assert!(
        editor.project().tracks()[0].clips().iter().any(|clip| {
            hex_project::AudioViewProjection::new(clip, editor.project().tempo_map())
                .unwrap()
                .has_subframe_intro()
        }),
        "fixture must retain a zero-frame partial first occurrence"
    );
    assert!(render(&prepare(&editor, &media, &context), 0, expected.len(), 127) == expected);
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::DEFAULT,
        }))
        .unwrap();
    let changed = render(&prepare(&editor, &media, &context), 0, expected.len(), 257);
    assert!(changed.iter().any(|frame| *frame != [0.0; 2]));
    assert!(editor.undo());
    assert!(render(&prepare(&editor, &media, &context), 0, expected.len(), 31) == expected);
    assert!(editor.redo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, changed.len(), 31),
        changed
    );
}

#[test]
fn pasted_frame_placements_and_reverse_views_reuse_pcm_across_onsets_and_tempo() {
    for reversed in [false, true] {
        let (mut editor, clip, media) = processed_placement(AudioViewMode::Repeat);
        if reversed {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let context = isolated(1024 * 1024, 512 * 1024, 16);
        let original = prepare(&editor, &media, &context);
        let retained = context.retained_pcm_bytes();
        let audio = original.arrangement().audio_clip_views()[0].audio.clone();
        let length = editor.project().clip(clip).unwrap().duration();
        let expected = render(&original, 0, length as usize, 127);
        let track = editor.project().tracks()[0].id();
        let clipboard = Arc::new(editor.project().capture_clips(&[clip]).unwrap());
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteClips {
                clipboard,
                track,
                frame: length * 2,
                insert: false,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::ZERO,
                tempo: Tempo::new(90_000_000).unwrap(),
            }))
            .unwrap();
        let copied = prepare(&editor, &media, &context);
        assert_eq!(
            context.retained_pcm_bytes(),
            retained,
            "frame output is independent of destination tempo/onset"
        );
        assert!(
            copied
                .arrangement()
                .audio_clip_views()
                .iter()
                .all(|view| view.audio.shares_pcm_with(&audio))
        );
        assert_eq!(render(&copied, length * 2, length as usize, 63), expected);
    }
}

#[test]
fn musical_outer_fade_compiles_one_destination_envelope_across_tempo_seams() {
    let (editor, clip, media) = musical_placement(WarpMode::RePitch);
    assert_musical_outer_pcm(editor, clip, &media);
}

#[test]
fn musical_outer_fade_follows_frozen_reflected_source_processing() {
    let (mut editor, clip, media) = musical_placement(WarpMode::RePitch);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: None,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let edit = editor.project().clip(clip).unwrap().audio_edit().unwrap();
    assert!(edit.content_view.is_some());
    assert!(matches!(edit.timing, AudioClipTiming::Frozen { .. }));
    assert_musical_outer_pcm(editor, clip, &media);
}

#[test]
fn musical_outer_fade_follows_forward_source_processing() {
    let (mut editor, clip, media) = fixture(false);
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let edit = editor.project().clip(clip).unwrap().audio_edit().unwrap();
    assert!(edit.content_view.is_none() && edit.placement.is_none());
    assert_musical_outer_pcm(editor, clip, &media);
}

fn assert_musical_outer_pcm(
    mut editor: Editor,
    id: hex_project::ClipId,
    media: &BTreeMap<hex_project::AssetId, Audio>,
) {
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: id,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let clip = editor.project().clip(id).unwrap();
    let tempo = editor.project().tempo_map();
    let duration = clip.duration();
    let context = AudioTransformPreparation::default();
    let expected_source = render(
        &prepare(&editor, media, &AudioTransformPreparation::default()),
        clip.start(),
        duration as usize,
        73,
    );
    let peak_count = crate::audio_transform::MAX_PREPARED_PEAK_BINS.min(expected_source.len());
    let width = expected_source.len() / peak_count;
    let extra = expected_source.len() % peak_count;
    let expected_peaks: Vec<_> = (0..peak_count)
        .map(|bin| {
            let start = bin * width + bin.min(extra);
            let end = start + width + usize::from(bin < extra);
            let mut peak = crate::PreparedAudioPeak {
                min: expected_source[start],
                max: expected_source[start],
            };
            for sample in &expected_source[start + 1..end] {
                for (channel, value) in sample.iter().copied().enumerate() {
                    peak.min[channel] = peak.min[channel].min(value);
                    peak.max[channel] = peak.max[channel].max(value);
                }
            }
            peak
        })
        .collect();
    for (fade_in, block) in [(duration / 2, 31), (duration / 6, 256)] {
        let fade = ClipFade::new(duration, 0, fade_in, duration / 3).unwrap();
        let held = clip.projected_outer_fade_preview(tempo, fade).unwrap();
        let authored = clip.with_authored_outer_fade(tempo, fade).unwrap();
        let outer = authored.projected_outer_fade(tempo).unwrap().unwrap();
        assert_eq!(outer.breakpoints().unwrap(), held.breakpoints().unwrap());
        let hits = context.cache_hits();
        let mut snapshot = editor.project().snapshot();
        snapshot.tracks[0].audio_clips_mut().unwrap()[0] = authored.retained_snapshot();
        let admitted = Editor::new(Project::from_snapshot(snapshot).unwrap(), 1).unwrap();
        let prepared = prepare(&admitted, media, &context);
        let view = &prepared.arrangement().audio_clip_views()[0];
        assert!(
            view.neutral_musical_peaks == expected_peaks,
            "prepared display peaks must match the independent neutral render"
        );
        let compiled = &prepared.arrangement().tracks()[0].clips[0];
        if block == 256 {
            assert!(
                context.cache_hits() > hits,
                "fade-only change must reuse source processing"
            );
        }
        assert!(!compiled.looping);
        assert_eq!(compiled.source_offset, 0);
        assert_eq!(
            compiled.audio.as_ref().unwrap().frames().len(),
            duration as usize
        );
        let output = render(&prepared, clip.start(), duration as usize, block);
        for (index, (actual, raw)) in output.iter().zip(&expected_source).enumerate() {
            let gain = held.gain_at(clip.start() + index as u64).unwrap();
            assert_eq!(*actual, raw.map(|sample| sample * gain), "frame {index}");
        }
    }
}

#[test]
fn musical_outer_fade_failure_keeps_source_and_releases_reservation() {
    let (editor, id, media) = musical_placement(WarpMode::RePitch);
    let clip = editor.project().clip(id).unwrap();
    let tempo = editor.project().tempo_map();
    let duration = clip.duration();
    let faded = clip
        .projected_outer_fade_preview(
            tempo,
            ClipFade::new(duration, 0, duration / 2, duration / 3).unwrap(),
        )
        .unwrap();
    let fade = OuterPlaybackFade::musical_uncached(&faded);
    assert_eq!(
        fade.admit(duration, false),
        Err(Invalid("musical outer fade requires resident audio")),
    );
    assert!(
        fade.admit(hex_project::MAX_AUDIO_DOMAIN_FRAMES + 1, true)
            .is_err()
    );

    let source = &media[&clip.asset()];
    let resident = Clip::region(
        source.clone(),
        clip.start(),
        duration,
        0,
        source.frames().len() as u64,
        true,
    )
    .unwrap();
    let denied = isolated(
        duration as usize * std::mem::size_of::<crate::Frame>() - 1,
        0,
        0,
    );
    assert!(
        denied
            .capture_musical_peaks(17, || {
                denied.finish_outer_fade(resident.clone(), Some(fade))
            })
            .is_err()
    );
    assert_eq!(denied.retained_pcm_bytes(), 0);

    let bytes = duration as usize * std::mem::size_of::<crate::Frame>();
    let tight = isolated(bytes, 0, 0);
    let mut budget = duration - 1;
    assert!(
        tight
            .capture_unbaked_musical_peaks(&resident, 17, &mut budget)
            .peaks
            .is_empty()
    );
    assert_eq!(budget, duration - 1);
    let mut budget = duration;
    let unbaked = tight.capture_unbaked_musical_peaks(&resident, 17, &mut budget);
    assert_eq!(unbaked.peaks.len(), 17);
    assert_eq!(unbaked.mean_squares.len(), 17);
    assert_eq!(budget, 0);
    assert_eq!(tight.retained_pcm_bytes(), 0);
    tight.cancel_after_polls.set(Some(2));
    assert!(matches!(
        tight.capture_musical_peaks(17, || {
            tight.finish_outer_fade(resident.clone(), Some(fade))
        }),
        Err(Invalid("audio preparation cancelled")),
    ));
    assert_eq!(tight.retained_pcm_bytes(), 0);
    tight.cancel_after_polls.set(None);
    for limit in [17, 0] {
        let (baked, peaks) = tight
            .capture_musical_peaks(limit, || {
                tight.finish_outer_fade(resident.clone(), Some(fade))
            })
            .unwrap();
        assert_eq!(peaks.destination.len(), limit);
        assert_eq!(peaks.destination_mean_squares.len(), limit);
        if limit != 0 {
            assert_eq!(peaks.destination, unbaked.peaks);
            assert_eq!(peaks.destination_mean_squares, unbaked.mean_squares);
            assert_eq!(
                peaks.destination_identical_channels,
                unbaked.identical_channels
            );
        }
        assert!(peaks.event_source.is_none());
        assert_eq!(tight.retained_pcm_bytes(), bytes);
        drop(baked);
        assert_eq!(tight.retained_pcm_bytes(), 0);
    }

    let neutral = clip
        .projected_outer_fade_preview(tempo, ClipFade::neutral(duration).unwrap())
        .unwrap();
    let unchanged = denied
        .finish_outer_fade(
            resident,
            Some(OuterPlaybackFade::musical_uncached(&neutral)),
        )
        .unwrap();
    assert!(unchanged.audio.as_ref().unwrap().shares_pcm_with(source));
    assert!(unchanged.looping);
    assert_eq!(denied.retained_pcm_bytes(), 0);

    let streamed = Arc::new(
        crate::StreamedSourceMetadata::new(
            crate::StreamSourceKey::new(1, clip.asset()),
            tempo.sample_rate(),
            tempo.sample_rate(),
            source.frames().len() as u64,
            source.frames().len() as u64,
            hex_project::IDENTITY_CONVERSION,
            [7; 32],
        )
        .unwrap(),
    );
    let region = Clip::streamed_region(
        Arc::clone(&streamed),
        clip.start(),
        duration,
        0,
        source.frames().len() as u64,
        true,
    )
    .unwrap();
    let unchanged = denied
        .finish_outer_fade(region, Some(OuterPlaybackFade::musical_uncached(&neutral)))
        .unwrap();
    assert!(Arc::ptr_eq(
        unchanged
            .metadata
            .as_ref()
            .unwrap()
            .streamed
            .as_ref()
            .unwrap(),
        &streamed,
    ));
    assert_eq!(denied.retained_pcm_bytes(), 0);
}

#[test]
fn musical_outer_fade_reuses_cached_pcm_and_peaks_across_recompiles() {
    let (mut editor, clip, media) = fixture_at(8_000, 4_000, 0, 0, false);
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let author_fade = |fade_in: u64, fade_out: u64| {
        let base = editor.project().clip(clip).unwrap();
        let tempo = editor.project().tempo_map();
        let fade = ClipFade::new(base.duration(), 0, fade_in, fade_out).unwrap();
        let authored = base.with_authored_outer_fade(tempo, fade).unwrap();
        let mut snapshot = editor.project().snapshot();
        snapshot.tracks[0].audio_clips_mut().unwrap()[0] = authored.retained_snapshot();
        Editor::new(Project::from_snapshot(snapshot).unwrap(), 1).unwrap()
    };

    let faded_editor = author_fade(500, 750);
    assert!(
        materializes_musical_outer_fade(
            faded_editor.project().clip(clip).unwrap(),
            faded_editor.project().tempo_map()
        )
        .unwrap()
    );

    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 64);
    let pass0 = prepare(&faded_editor, &media, &context);
    let retained_after_pass0 = context.retained_pcm_bytes();
    let hits_after_pass0 = context.cache_hits();
    let view0 = &pass0.arrangement().audio_clip_views()[0];

    let pass1 = prepare(&faded_editor, &media, &context);
    let view1 = &pass1.arrangement().audio_clip_views()[0];
    assert!(
        view0.audio.shares_pcm_with(&view1.audio),
        "recompiling an unchanged musical outer fade must share the cached PCM buffer"
    );
    assert_eq!(
        context.retained_pcm_bytes(),
        retained_after_pass0,
        "recompiling an unchanged musical outer fade must not allocate extra derived PCM"
    );
    assert!(context.cache_hits() > hits_after_pass0);
    assert_eq!(view0.neutral_musical_peaks, view1.neutral_musical_peaks);
    assert_eq!(
        view0.neutral_musical_mean_squares,
        view1.neutral_musical_mean_squares
    );
    assert_eq!(
        view0.neutral_musical_identical_channels,
        view1.neutral_musical_identical_channels
    );

    // Changing the authored outer fade must miss the cache and render the new fade.
    let changed_editor = author_fade(1_500, 250);
    let pass2 = prepare(&changed_editor, &media, &context);
    let view2 = &pass2.arrangement().audio_clip_views()[0];
    assert!(
        !view0.audio.shares_pcm_with(&view2.audio),
        "edited outer fade must not reuse the previous fade's cached PCM"
    );
    assert_ne!(view0.audio.frames(), view2.audio.frames());
}

#[test]
fn repeat_lead_in_renders_contiguous_intro_then_wraps_to_loop_region() {
    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let context = isolated(0, 0, 0);
    let base = prepare(&editor, &media, &context);
    let source = render(&base, 0, 8_000, 128);

    // Loop [2000, 4000) with play_start = 500 (lead_in = 1500) over 8000 frames:
    // pass 0 plays source[500..4000] (3500 frames), pass 1 plays source[2000..4000] (2000),
    // pass 2 plays source[2000..4000] (2000), pass 3 plays source[2000..2500] (500).
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::ScopeRange {
                    start: 2_000,
                    end: 4_000,
                    looping: true,
                },
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::PlayStart { position: 500 },
            },
        ))
        .unwrap();
    let prepared = prepare(&editor, &media, &context);
    let actual = render(&prepared, 0, 8_000, 97);
    let mut expected = Vec::with_capacity(8_000);
    expected.extend_from_slice(&source[500..4_000]);
    expected.extend_from_slice(&source[2_000..4_000]);
    expected.extend_from_slice(&source[2_000..4_000]);
    expected.extend_from_slice(&source[2_000..2_500]);
    assert_eq!(actual, expected);
    assert_eq!(render(&prepared, 3_498, 8, 3), expected[3_498..3_506]);
    assert_eq!(context.retained_pcm_bytes(), 0);
}

#[test]
fn extending_a_faded_pitch_edit_repeats_only_the_unfaded_audio() {
    use hex_project::{AudioViewResizeOperation, ClipCommand};

    let (mut editor, clip, media) = fixture(false);
    for cents in [1, 0] {
        editor
            .execute(Command::from(ClipCommand::SetAudioClipPitch {
                clip,
                cents,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 19_500,
            },
        }))
        .unwrap();
    let prepared = prepare(&editor, &media, &AudioTransformPreparation::default());
    let source = media.values().next().unwrap().frames();
    let fade = ClipFade::new(19_500, 0, 997, 1_601).unwrap();
    let output = render(&prepared, 0, 19_500, 127);
    for (frame, actual) in output.iter().enumerate() {
        let expected =
            source[frame % source.len()].map(|sample| sample * fade.gain_at(frame as u64));
        assert_eq!(*actual, expected, "frame {frame}");
    }
    assert_eq!(render(&prepared, 7_997, 12, 1), output[7_997..8_009]);
}

#[test]
fn long_warped_repeat_keeps_one_root_and_unwrapped_edge_fades() {
    use hex_project::{AudioViewResizeOperation, ClipCommand, TrackCommand};
    for (bpm, root_frames) in [(120, 88_200), (145, 72_993)] {
        let (mut editor, clip, media) = fixture_at(44_100, root_frames, 220, 220, false);
        editor
            .execute(Command::from(TrackCommand::SetProjectTempo {
                tempo: Tempo::new(bpm * 1_000_000).unwrap(),
            }))
            .unwrap();
        let settings = default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            WarpMode::RePitch,
        )
        .unwrap();
        editor
            .execute(Command::from(ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings),
            }))
            .unwrap();
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: hex_project::MAX_AUDIO_DOMAIN_FRAMES * 8 + 123,
                },
            }))
            .unwrap();
        let placed = editor.project().clip(clip).unwrap();
        let end = placed.duration();
        assert!(end > hex_project::MAX_AUDIO_DOMAIN_FRAMES);
        let fade = placed
            .projected_outer_fade(editor.project().tempo_map())
            .unwrap()
            .unwrap();
        assert!(!fade.is_neutral());
        let context = isolated(2 * 1024 * 1024, 1024 * 1024, 4);
        let faded = prepare(&editor, &media, &context);
        let frames =
            crate::audio_preparation::transformed::prepared_pcm_frames(editor.project()).unwrap();
        assert_eq!(
            frames,
            faded.arrangement().audio_clip_views()[0]
                .audio
                .frames()
                .len() as u64
        );
        assert!(frames.abs_diff(root_frames) <= 1);
        let mut plain = Editor::new(editor.project().clone(), 1).unwrap();
        plain
            .execute(Command::from(ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let reference = prepare(&plain, &media, &context);
        for start in [0, end / 2, end - 256] {
            let actual = render(&faded, start, 256, 31);
            let dry = render(&reference, start, 256, 64);
            assert!(dry.iter().any(|frame| frame[0] != 0.0));
            for (i, (sample, source)) in actual.iter().zip(dry).enumerate() {
                let gain = fade.gain_at(start + i as u64).unwrap();
                assert_eq!(*sample, source.map(|value| value * gain));
            }
        }
    }
}

#[test]
fn instanced_repeat_tracks_tempo_seams_and_retained_fade_after_seek() {
    use hex_project::{AudioViewResizeOperation, ClipCommand, TrackCommand};
    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 220, 220, false);
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 80_000_000,
            },
        }))
        .unwrap();
    for (quarter, bpm) in [(7, 145), (65, 120)] {
        editor
            .execute(Command::from(TrackCommand::SetTempoPoint {
                beat: BeatTime::from_raw(BeatTime::ONE.raw() * quarter / 2),
                tempo: Tempo::new(bpm * 1_000_000).unwrap(),
            }))
            .unwrap();
    }
    let project = editor.project();
    let placed = project.clip(clip).unwrap();
    let tempo = project.tempo_map();
    let projection = hex_project::AudioViewProjection::new(placed, tempo).unwrap();
    let fade = placed.projected_outer_fade(tempo).unwrap().unwrap();
    let context = isolated(2 * 1024 * 1024, 1024 * 1024, 8);
    let revision = prepare(&editor, &media, &context);
    let frames = crate::audio_preparation::transformed::prepared_pcm_frames(project).unwrap();
    assert!(frames < 50_000);
    assert_eq!(
        frames,
        revision.arrangement().audio_clip_views()[0]
            .audio
            .frames()
            .len() as u64
    );
    for index in [0, 3, 4, 32, 33, 9999] {
        let occurrence = projection.occurrence(index).unwrap();
        let start = occurrence.destination_start;
        let end = occurrence.destination_end;
        let actual = render(&revision, start, (end - start) as usize, 127);
        assert!(actual.iter().any(|frame| frame[0] != 0.0));
        assert_eq!(
            render(&revision, end - 256, 256, 31),
            actual[actual.len() - 256..]
        );
        if index == 0 || index == 9999 {
            for (i, sample) in actual.iter().enumerate() {
                let dry = media.values().next().unwrap().frames()[i];
                assert_eq!(
                    *sample,
                    dry.map(|x| x * fade.gain_at(start + i as u64).unwrap())
                );
            }
        }
    }
}

#[test]
fn instanced_repeat_with_intro_does_not_expand_the_gate() {
    use hex_project::{AudioViewResizeOperation as Resize, ClipCommand};
    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let end = 80_000_000;
    for operation in [
        Resize::ScopeRange {
            start: 2000,
            end: 4000,
            looping: true,
        },
        Resize::PlayStart { position: 500 },
        Resize::RepeatOuterEnd { project_frame: end },
    ] {
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation,
            }))
            .unwrap();
    }
    let revision = prepare(&editor, &media, &isolated(200_000, 100_000, 2));
    let source = media.values().next().unwrap().frames();
    assert_eq!(render(&revision, 0, 64, 31), source[500..564]);
    assert_eq!(render(&revision, end - 500, 64, 31), source[2000..2064]);
}

#[test]
fn raw_slide_keeps_original_pcm_and_silences_the_tail() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::Slide { ticks: 266 },
            },
        ))
        .unwrap();
    let context = isolated(0, 0, 0);
    let source = media.values().next().unwrap().frames();
    let prepared = prepare(&editor, &media, &context);
    let mut expected = source[266..].to_vec();
    expected.resize(source.len(), [0.0; 2]);
    assert_eq!(render(&prepared, 0, expected.len(), 127), expected);
    assert_eq!(context.retained_pcm_bytes(), 0);

    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: hex_project::AudioEventEdit::Split { at: 4_000 },
        }))
        .unwrap();
    let split = prepare(&editor, &media, &context);
    assert_eq!(render(&split, 0, expected.len(), 127), expected);
    assert_eq!(context.retained_pcm_bytes(), 0);

    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: hex_project::AudioEventEdit::SetActive {
                events: vec![2],
                active: false,
            },
        }))
        .unwrap();
    let muted = prepare(&editor, &media, &AudioTransformPreparation::default());
    expected[4_000 - 266..].fill([0.0; 2]);
    assert_eq!(render(&muted, 0, expected.len(), 127), expected);
}

#[test]
fn raw_slides_leave_pcm_budget_for_repeated_event_edits() {
    use hex_project::{AudioEventEdit, AudioViewResizeOperation, ClipCommand};
    let (mut editor, clip, mut media) = fixture_at(16_000, 8_000, 0, 0, false);
    for ticks in [266, 383] {
        let Created::Imported {
            clip: stem, asset, ..
        } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: format!("stem {ticks}"),
                path: format!("stem-{ticks}.wav").into(),
                sample_rate: 16_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("import stem")
        };
        media.insert(asset, Audio::new(16_000, vec![[0.0; 2]; 8_000]).unwrap());
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip: stem,
                operation: AudioViewResizeOperation::Slide { ticks },
            }))
            .unwrap();
    }
    // Keep the audible revision alive while preparing each split. Neither
    // the slides nor the unchanged source reads should consume derived PCM.
    let context = isolated(0, 0, 0);
    let mut audible = prepare(&editor, &media, &context);
    for at in [2_000, 4_000, 6_000] {
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at },
            }))
            .unwrap();
        let next = prepare(&editor, &media, &context);
        assert_eq!(render(&next, 0, 8000, 128), render(&audible, 0, 8000, 128));
        audible = next;
    }
}
