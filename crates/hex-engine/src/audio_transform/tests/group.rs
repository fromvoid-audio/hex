//! Grouping preserves rendered finite source output, media custody and silence.
use super::*;

fn group_fixture() -> (
    Editor,
    Vec<hex_project::ClipId>,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let (mut editor, first, mut media) = fixture(true);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: first,
            millidb: -3_500,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: first,
            cents: 137,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip: first,
                points: vec![
                    SourceGainPoint {
                        frame: 0,
                        gain_q16: 65_536,
                    },
                    SourceGainPoint {
                        frame: 3_000,
                        gain_q16: 32_768,
                    },
                    SourceGainPoint {
                        frame: 8_000,
                        gain_q16: 65_536,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: first,
            operation: hex_project::AudioEventEdit::Delete {
                start: 1_100,
                end: 2_100,
            },
        }))
        .unwrap();
    let Created::Imported {
        clip: second,
        asset,
        ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "second".into(),
            path: "second.wav".into(),
            sample_rate: 16_000,
            frames: 6_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    media.insert(
        asset,
        Audio::new(
            16_000,
            (0..6_000).map(|i| [i as f32 / 30_000.0, -0.15]).collect(),
        )
        .unwrap(),
    );
    let mut snapshot = editor.project().snapshot();
    let mut second_clip = snapshot.tracks[1].audio_clips_mut().unwrap().remove(0);
    second_clip.start = 11_000;
    second_clip.duration = 4_000;
    second_clip.source_offset = 37;
    second_clip.source_length = 997;
    second_clip.source_phase = 173;
    second_clip.looping = true;
    second_clip.fade = hex_project::ClipFade::new(4_000, 0, 731, 1_100).unwrap();
    second_clip.gain = hex_project::ClipGain::new(-1_001).unwrap();
    snapshot.tracks[0]
        .audio_clips_mut()
        .unwrap()
        .push(second_clip);
    snapshot.tracks.remove(1);
    (
        Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap(),
        vec![first, second],
        media,
    )
}

fn child_peaks(
    revision: &crate::PreparedRevision,
    group: hex_project::ClipId,
) -> &Arc<PreparedEventSources> {
    revision
        .arrangement()
        .audio_clip_views()
        .iter()
        .find(|view| view.clip == group)
        .unwrap()
        .event_sources
        .as_ref()
        .expect("the group must expose the children used in composition")
}

fn assert_children_match_rendered_pcm(
    revision: &crate::PreparedRevision,
    clip: &hex_project::Clip,
    original: &[crate::Frame],
) {
    let table = child_peaks(revision, clip.id());
    let events = clip.audio_events();
    assert_eq!(table.sources().len(), events.sources.len());
    for child in &events.sources {
        assert_child_matches_rendered_pcm(table, child, original);
    }
}

fn assert_child_matches_rendered_pcm(
    table: &PreparedEventSources,
    child: &hex_project::RetainedAudioRoot,
    original: &[crate::Frame],
) {
    let peaks = &table.sources()[table.index_of(child.id).unwrap()].1;
    assert_eq!(peaks.source_frames(), child.clip.duration() as usize);
    let source_start = child.clip.start() as usize;
    let frames = &original[source_start..source_start + peaks.source_frames()];
    let bins = peaks.bins();
    let width = frames.len() / bins.len();
    let extra = frames.len() % bins.len();
    let mut offset = 0;
    for (index, bin) in bins.iter().enumerate() {
        let end = offset + width + usize::from(index < extra);
        for channel in 0..2 {
            let values = frames[offset..end].iter().map(|frame| frame[channel]);
            assert_eq!(
                bin.min[channel],
                values.clone().fold(f32::INFINITY, f32::min)
            );
            assert_eq!(bin.max[channel], values.fold(f32::NEG_INFINITY, f32::max));
        }
        offset = end;
    }
}

#[test]
fn retained_event_gain_matches_edit_before_group_and_undo() {
    let (mut editor, ids, media) = group_fixture();
    let mut reference = Editor::new(editor.project().clone(), 32).unwrap();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let gain = hex_project::ClipGain::new(-6000).unwrap();
    reference
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: ids[0],
            operation: hex_project::AudioEventEdit::SetGain { event: 1, gain },
        }))
        .unwrap();
    reference
        .execute(Command::from(hex_project::ClipCommand::GroupClips(
            ids.clone(),
        )))
        .unwrap();
    let expected = render(&prepare(&reference, &media, &context), 0, 16000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let baseline = render(&prepare(&editor, &media, &context), 0, 16000, 127);
    let source = editor.project().clip(group).unwrap().audio_events().events[0].source;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetRetainedGain {
                sources: vec![source],
                event: 1,
                gain,
            },
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16000, 257),
        expected
    );
    assert_ne!(expected, baseline);
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16000, 64),
        baseline
    );
}

#[test]
fn retained_source_event_can_be_reactivated_without_losing_processing() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: ids[0],
            operation: hex_project::AudioEventEdit::SetActive {
                events: vec![1],
                active: false,
            },
        }))
        .unwrap();
    let muted = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    assert_ne!(muted, expected);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 64),
        muted
    );
    let source = editor.project().clip(group).unwrap().audio_events().events[0].source;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetRetainedActive {
                source,
                events: vec![1],
                active: true,
            },
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 257),
        expected
    );
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 127),
        muted
    );
}

#[test]
fn repeated_nested_group_preserves_pcm_and_reactivates_inner_event() {
    let (mut editor, ids, mut media) = group_fixture();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip: ids[1],
            active: false,
        }))
        .unwrap();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 20_000,
                },
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: group,
            millidb: -2_300,
        }))
        .unwrap();
    let inner_event = editor
        .project()
        .clip(group)
        .unwrap()
        .audio_events()
        .events
        .iter()
        .find(|event| !event.active)
        .unwrap()
        .id;
    let Created::Imported {
        clip: third, asset, ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "third".into(),
            path: "third.wav".into(),
            sample_rate: 16_000,
            frames: 2_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    media.insert(asset, Audio::new(16_000, vec![[0.2, -0.1]; 2_000]).unwrap());
    let mut snapshot = editor.project().snapshot();
    let mut third_clip = snapshot.tracks[1].audio_clips_mut().unwrap().remove(0);
    third_clip.start = 24_000;
    snapshot.tracks[0]
        .audio_clips_mut()
        .unwrap()
        .push(third_clip);
    snapshot.tracks.remove(1);
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    let context = isolated(32 * 1024 * 1024, 16 * 1024 * 1024, 32);
    let muted = render(&prepare(&editor, &media, &context), 0, 27_000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetActive {
                events: vec![inner_event],
                active: true,
            },
        }))
        .unwrap();
    let active = render(&prepare(&editor, &media, &context), 0, 27_000, 257);
    assert_ne!(active, muted);
    assert!(editor.undo());
    let Created::Clip(outer) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            group, third,
        ])))
        .unwrap()
    else {
        panic!("regroup")
    };
    for block in [64, 257] {
        assert_eq!(
            render(&prepare(&editor, &media, &context), 0, 27_000, block),
            muted
        );
    }
    let source = editor
        .project()
        .clip(outer)
        .unwrap()
        .audio_events()
        .sources
        .iter()
        .find(|root| root.clip.has_retained_audio_roots())
        .unwrap()
        .id;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: outer,
            operation: hex_project::AudioEventEdit::SetRetainedPathActive {
                sources: vec![source],
                events: vec![inner_event],
                active: true,
            },
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 27_000, 127),
        active
    );
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 27_000, 64),
        muted
    );
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupTimeRange(
            hex_project::TimeRange::new(vec![track], 1_000, 25_000).unwrap(),
        )))
        .unwrap();
    for block in [64, 257] {
        assert_eq!(
            render(&prepare(&editor, &media, &context), 0, 27_000, block),
            muted
        );
    }
}

#[test]
fn directed_nested_group_preserves_pcm_and_undo() {
    let (mut editor, ids, media) = group_fixture();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            group,
        ])))
        .unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().clip(group).unwrap().asset();
    let Created::Clip(third) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 17_000,
            duration: 1_000,
            source_offset: 0,
            source_length: 1_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("third")
    };
    let context = isolated(32 * 1024 * 1024, 16 * 1024 * 1024, 32);
    let expected = render(&prepare(&editor, &media, &context), 0, 19_000, 127);
    let Created::Clip(parent) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            group, third,
        ])))
        .unwrap()
    else {
        panic!("nested group")
    };
    let prepared = prepare(&editor, &media, &context);
    assert_children_match_rendered_pcm(
        &prepared,
        editor.project().clip(parent).unwrap(),
        &expected,
    );
    for block in [64, 257] {
        assert_eq!(render(&prepared, 0, 19_000, block), expected);
    }
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 19_000, 64),
        expected
    );
}

#[test]
fn mixed_group_preserves_silence_and_reactivation_restores_original_audio() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let active = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip: ids[1],
            active: false,
        }))
        .unwrap();
    let muted = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    assert_ne!(active, muted);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 257),
        muted
    );
    let event = editor
        .project()
        .clip(group)
        .unwrap()
        .audio_events()
        .events
        .iter()
        .find(|event| !event.active)
        .unwrap()
        .id;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetActive {
                events: vec![event],
                active: true,
            },
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 64),
        active
    );
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 127),
        muted
    );
}

#[test]
fn grouped_sources_preserve_exact_pcm_gaps_gains_fades_loops_offsets_and_undo() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let before = prepare(&editor, &media, &context);
    let expected = render(&before, 0, 16_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let after = prepare(&editor, &media, &context);
    assert_children_match_rendered_pcm(&after, editor.project().clip(group).unwrap(), &expected);
    for block in [1, 64, 257, 1_024] {
        assert_eq!(render(&after, 0, 16_000, block), expected);
        assert_eq!(
            render(&after, 1_031, 13_200, block),
            expected[1_031..14_231]
        );
    }
    assert!(
        expected[8_000..11_000]
            .iter()
            .all(|frame| *frame == [0.0; 2])
    );
    let hits = context.cache_hits();
    let again = prepare(&editor, &media, &context);
    assert!(Arc::ptr_eq(
        child_peaks(&after, group),
        child_peaks(&again, group)
    ));
    assert!(context.cache_hits() > hits);
    assert_eq!(
        editor
            .project()
            .clip(group)
            .unwrap()
            .audio_events()
            .sources
            .len(),
        2
    );
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 311),
        expected
    );
    assert!(editor.redo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 311),
        expected
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: group,
            fade_in: 1_500,
            fade_out: 2_100,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: group,
            millidb: -2_000,
        }))
        .unwrap();
    let fade = hex_project::ClipFade::new(15_000, 0, 1_500, 2_100).unwrap();
    let gain = hex_project::ClipGain::new(-2_000).unwrap().linear();
    let mut faded = expected.clone();
    for (index, frame) in faded.iter_mut().take(15_000).enumerate() {
        let factor = fade.gain_at(index as u64);
        frame[0] *= factor;
        frame[1] *= factor;
        frame[0] *= gain;
        frame[1] *= gain;
    }
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 127),
        faded
    );
    assert!(editor.undo());
    assert!(editor.undo());
    // A changed non-anchor decoded asset must invalidate the group cache.
    let second_asset = editor.project().clip(group).unwrap().audio_events().sources[1]
        .clip
        .asset();
    let mut changed_media = media.clone();
    changed_media.insert(
        second_asset,
        Audio::new(16_000, vec![[0.0; 2]; 6_000]).unwrap(),
    );
    let changed_view = prepare(&editor, &changed_media, &context);
    assert!(!Arc::ptr_eq(
        child_peaks(&after, group),
        child_peaks(&changed_view, group)
    ));
    let changed = render(&changed_view, 0, 16_000, 257);
    assert_eq!(&changed[..11_000], &expected[..11_000]);
    assert!(changed[11_000..].iter().all(|frame| *frame == [0.0; 2]));
    assert_children_match_rendered_pcm(
        &changed_view,
        editor.project().clip(group).unwrap(),
        &changed,
    );
    let uncached = prepare(&editor, &media, &isolated(16 * 1024 * 1024, 0, 0));
    assert!(
        uncached.arrangement().audio_clip_views()[0]
            .event_sources
            .is_none()
    );
    assert_eq!(render(&uncached, 0, 16_000, 127), expected);
}

#[test]
fn grouped_event_moves_outer_crops_and_repeat_use_retained_source_coordinates() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let original = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::Split { at: 1_000 },
        }))
        .unwrap();
    let moved = editor
        .project()
        .clip(group)
        .unwrap()
        .audio_events()
        .events
        .iter()
        .find(|event| event.start == 1_000)
        .unwrap()
        .id;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::Trim {
                event: moved,
                start: 1_200,
                end: 3_000,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::Move {
                event: moved,
                start: 7_100,
            },
        }))
        .unwrap();
    let edited = render(&prepare(&editor, &media, &context), 0, 16_000, 257);
    assert_eq!(&edited[7_100..8_900], &original[1_200..3_000]);
    let Created::Clip(right) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: group,
            frame: 5_500,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 71),
        edited
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::RemoveClip(right)))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 12_100,
                },
            },
        ))
        .unwrap();
    let repeated = render(&prepare(&editor, &media, &context), 0, 13_000, 257);
    for index in 0..12_100 {
        assert_eq!(repeated[index], edited[index % 5_500]);
    }
}

#[test]
fn grouped_preparation_refusal_keeps_history_and_pending_pcm_atomic() {
    let (mut editor, ids, media) = group_fixture();
    let before = editor.project().clone();
    let context = isolated(1_024, 1_024, 4);
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::ClipCommand::GroupClips(ids.clone())),
                |candidate| {
                    crate::PreparedRevision::prepare_with_audio_transforms(
                        candidate,
                        &media,
                        Arc::new(crate::SineTable::new()),
                        None,
                        &context,
                    )
                }
            )
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    assert_eq!(context.retained_pcm_bytes(), 0);
    assert_eq!(context.cached_pcm_bytes().unwrap(), 0);
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    context.cancel_after_polls.set(Some(8));
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::ClipCommand::GroupClips(ids)),
                |candidate| {
                    crate::PreparedRevision::prepare_with_audio_transforms(
                        candidate,
                        &media,
                        Arc::new(crate::SineTable::new()),
                        None,
                        &context,
                    )
                }
            )
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    assert_eq!(context.retained_pcm_bytes(), 0);
    assert_eq!(context.cached_pcm_bytes().unwrap(), 0);
}

#[test]
fn grouped_warped_sources_keep_captured_tempo_and_resident_source_requirement() {
    let (mut editor, ids, media) = group_fixture();
    let first = ids[0];
    let settings = default_audio_warp(
        editor.project().clip(first).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: first,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(BeatTime::ONE.raw() / 2),
            tempo: Tempo::new(150_000_000).unwrap(),
        }))
        .unwrap();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 257),
        expected
    );
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: Tempo::new(90_000_000).unwrap(),
        }))
        .unwrap();
    let prepared = prepare(&editor, &media, &context);
    assert_eq!(render(&prepared, 0, 16_000, 311), expected);
    assert_children_match_rendered_pcm(&prepared, editor.project().clip(group).unwrap(), &expected);
    let sources: BTreeMap<_, _> = media
        .iter()
        .map(|(id, audio)| {
            (
                *id,
                crate::compile::PreparedAudioSource::Resident(audio.clone()),
            )
        })
        .collect();
    let mut streamed = sources.clone();
    let asset_id = editor.project().clip(group).unwrap().audio_events().sources[1]
        .clip
        .asset();
    let asset = editor.project().asset(asset_id).unwrap();
    streamed.insert(
        asset_id,
        crate::compile::PreparedAudioSource::Streamed(Arc::new(
            crate::StreamedSourceMetadata::new(
                crate::StreamSourceKey::new(1, asset_id),
                asset.source_sample_rate(),
                editor.project().sample_rate(),
                asset.source_frames(),
                asset.playback_frames(),
                asset.conversion_version(),
                [7; 32],
            )
            .unwrap(),
        )),
    );
    assert!(
        crate::compile::project_with_prepared_audio_sources(editor.project(), &sources, 1).is_ok()
    );
    let before = editor.project().clone();
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip: group,
                    operation: hex_project::AudioEventEdit::Split { at: 997 }
                }),
                |candidate| crate::compile::project_with_prepared_audio_sources(
                    candidate, &streamed, 1
                )
            )
            .is_err()
    );
    assert_eq!(*editor.project(), before);
}

#[test]
fn grouped_event_marker_move_changes_only_the_selected_retained_read() {
    use hex_project::AudioEventEdit;

    let (mut editor, ids, media) = group_fixture();
    let first = ids[0];
    let mut settings = default_audio_warp(
        editor.project().clip(first).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    assert!(settings.insert_marker(3_000).unwrap());
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: first,
            settings: Some(settings.clone()),
        }))
        .unwrap();
    let mut independent = Editor::new(editor.project().clone(), 32).unwrap();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let split = 4_000usize;
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: AudioEventEdit::Split { at: split as u64 },
        }))
        .unwrap();
    let events = editor.project().clip(group).unwrap().audio_events();
    assert_eq!(events.events[0].source, events.events[1].source);
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let original = render(&prepare(&editor, &media, &context), 0, 16_000, 257);

    let beat = settings.markers[1].beat.raw();
    assert!(
        settings
            .move_marker(3_000, BeatTime::from_raw(beat + BeatTime::ONE.raw() / 32))
            .unwrap()
    );
    independent
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: first,
            settings: Some(settings.clone()),
        }))
        .unwrap();
    let independent = render(&prepare(&independent, &media, &context), 0, 16_000, 311);
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: AudioEventEdit::SetRetainedWarp {
                event: events.events[0].id,
                settings,
            },
        }))
        .unwrap();
    let revision = prepare(&editor, &media, &context);
    let changed = render(&revision, 0, 16_000, 127);
    assert_ne!(changed[..split], original[..split]);
    assert_eq!(changed[..split], independent[..split]);
    assert_eq!(changed[split..], original[split..]);
    let edited = editor.project().clip(group).unwrap().audio_events();
    let fork = edited.events[0].source;
    assert_ne!(fork, events.events[0].source);
    let table = child_peaks(&revision, group);
    assert_eq!(table.sources().len(), edited.sources.len());
    for child in &edited.sources {
        let reference = if child.id == fork {
            &independent
        } else {
            &original
        };
        assert_child_matches_rendered_pcm(table, child, reference);
    }
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 311),
        original
    );
    assert!(editor.redo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 311),
        changed
    );
}

#[test]
fn repeated_retained_sources_fit_the_work_limit_and_keep_independent_event_reads() {
    let (mut editor, ids, media) = group_fixture();
    let mut original = editor.project().snapshot();
    let long = &mut original.tracks[0].audio_clips_mut().unwrap()[1];
    long.duration = hex_project::MAX_AUDIO_DOMAIN_FRAMES / 32;
    long.fade = hex_project::ClipFade::neutral(long.duration).unwrap();
    let reference = Editor::new(Project::from_snapshot(original).unwrap(), 8).unwrap();
    let long = reference.project().clip(ids[1]).unwrap().clone();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let original_audio = render(&prepare(&reference, &media, &context), 11_000, 4_000, 127);

    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let mut snapshot = editor.project().snapshot();
    let edit = snapshot.tracks[0].audio_clips_mut().unwrap()[0]
        .edit
        .as_mut()
        .unwrap();
    let sequence = Arc::make_mut(Arc::make_mut(&mut edit.domain).events.as_mut().unwrap());
    let mut source = sequence.sources.pop().unwrap();
    source.clip = long;
    let event = sequence.events.pop().unwrap();
    for slice in 0..32 {
        let id = event.source + slice;
        sequence.sources.push(hex_project::RetainedAudioRoot {
            id,
            ..source.clone()
        });
        sequence.events.push(hex_project::AudioEvent {
            id: event.id + slice,
            source: id,
            start: event.start + slice * 125,
            end: event.start + (slice + 1) * 125,
            source_start: event.source_start + slice * 125,
            ..event
        });
    }
    sequence.next_id = sequence.events.last().unwrap().id + 1;
    let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    let accepted = prepare(&editor, &media, &context);
    assert_eq!(render(&accepted, 11_000, 4_000, 311), original_audio);
    let peaks = child_peaks(&accepted, group);
    assert_eq!(peaks.sources().len(), 33);
    assert!(Arc::ptr_eq(&peaks.sources()[1].1, &peaks.sources()[32].1));
}

#[test]
fn regrouping_four_crops_shares_nested_work_without_sharing_instance_gain() {
    use hex_project::ClipCommand;
    let (mut editor, ids, media) = group_fixture();
    // Only 4,000 frames of this long loop are used in the original group.
    let mut snapshot = editor.project().snapshot();
    let long = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[1];
    long.duration = hex_project::MAX_AUDIO_DOMAIN_FRAMES / 4;
    long.fade = hex_project::ClipFade::neutral(long.duration).unwrap();
    let source = Project::from_snapshot(snapshot)
        .unwrap()
        .clip(ids[1])
        .unwrap()
        .clone();
    let Created::Clip(group) = editor
        .execute(Command::from(ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let mut snapshot = editor.project().snapshot();
    let edit = snapshot.tracks[0].audio_clips_mut().unwrap()[0]
        .edit
        .as_mut()
        .unwrap();
    Arc::make_mut(Arc::make_mut(&mut edit.domain).events.as_mut().unwrap()).sources[1].clip =
        source;
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
    let mut pieces = vec![group];
    for frame in [12_000, 6_000, 3_000] {
        let Created::Clip(tail) = editor
            .execute(Command::from(ClipCommand::SplitClip { clip: group, frame }))
            .unwrap()
        else {
            panic!("split");
        };
        pieces.push(tail);
    }
    for (index, &clip) in pieces.iter().enumerate() {
        editor
            .execute(Command::from(ClipCommand::SetAudioClipGain {
                clip,
                millidb: -1000 * (index as i32 + 1),
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(ClipCommand::MoveClip {
            clip: group,
            track: editor.project().tracks()[0].id(),
            start: 15_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::SetClipFades {
            clip: group,
            fade_in: 80,
            fade_out: 80,
        }))
        .unwrap();
    let context = isolated(16 * 1024 * 1024, 0, 0);
    let expected = render(&prepare(&editor, &media, &context), 0, 18_000, 127);
    editor
        .execute(Command::from(ClipCommand::GroupClips(pieces)))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 18_000, 311),
        expected
    );
}

#[test]
fn grouped_aggregate_source_work_is_admitted_before_pcm_allocation() {
    let (mut editor, ids, media) = group_fixture();
    // Retain a finite looping source longer than the group reads. This requires
    // no large source PCM, but must still be charged as finite preparation work.
    let mut source_snapshot = editor.project().snapshot();
    let clips = source_snapshot.tracks[0].audio_clips_mut().unwrap();
    clips.remove(0);
    clips[0].start = 0;
    clips[0].duration = hex_project::MAX_AUDIO_DOMAIN_FRAMES;
    clips[0].fade = hex_project::ClipFade::neutral(clips[0].duration).unwrap();
    let source = Project::from_snapshot(source_snapshot)
        .unwrap()
        .clip(ids[1])
        .unwrap()
        .clone();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let mut snapshot = editor.project().snapshot();
    let clip = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = clip.edit.as_mut().unwrap();
    let sequence = Arc::make_mut(Arc::make_mut(&mut edit.domain).events.as_mut().unwrap());
    sequence.sources[1].clip = source;
    let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    assert_eq!(editor.project().clip(group).unwrap().duration(), 15_000);
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let result = crate::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &media,
        Arc::new(crate::SineTable::new()),
        None,
        &context,
    );
    assert!(matches!(
        result,
        Err(Invalid(
            "grouped audio exceeds bounded aggregate source preparation work"
        ))
    ));
    assert_eq!(context.retained_pcm_bytes(), 0);
    assert_eq!(context.cached_pcm_bytes().unwrap(), 0);
}

#[test]
fn grouped_finite_source_placements_keep_processed_root_crops_and_phase() {
    let (editor, ids, media) = group_fixture();
    let mut snapshot = editor.project().snapshot();
    let clip = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = clip.edit.as_mut().unwrap();
    edit.view_start = 300;
    edit.view_end = 2_300;
    edit.placement = Some(hex_project::AudioViewPlacement {
        mode: hex_project::AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Frames(8_000),
        cycle_phase: 173,
    });
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 257),
        expected
    );
}

#[test]
fn grouped_audio_event_range_preserves_remainders_holes_pcm_and_one_history_edge() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Clip(center) = editor
        .execute(Command::from(
            hex_project::ClipCommand::GroupAudioEventRange {
                clip: group,
                start: 1_000,
                end: 13_000,
            },
        ))
        .unwrap()
    else {
        panic!("group event range")
    };
    let mut placed: Vec<_> = editor.project().tracks()[0]
        .clips()
        .iter()
        .map(|clip| (clip.id(), clip.start(), clip.duration()))
        .collect();
    placed.sort_by_key(|(_, start, _)| *start);
    assert_eq!(
        placed
            .iter()
            .map(|(_, start, duration)| (*start, *duration))
            .collect::<Vec<_>>(),
        vec![(0, 1_000), (1_000, 12_000), (13_000, 2_000)]
    );
    assert_eq!(placed[1].0, center);
    let revision = prepare(&editor, &media, &context);
    for block in [1, 127, 257] {
        assert_eq!(render(&revision, 0, 16_000, block), expected);
        assert_eq!(render(&revision, 997, 13_010, block), expected[997..14_007]);
    }
    assert!(editor.undo());
    assert_eq!(editor.project().tracks()[0].clips().len(), 1);
    assert!(editor.project().clip(group).is_some());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 311),
        expected
    );
    assert!(editor.redo());
    let mut restored: Vec<_> = editor.project().tracks()[0]
        .clips()
        .iter()
        .map(|clip| (clip.id(), clip.start(), clip.duration()))
        .collect();
    restored.sort_by_key(|(_, start, _)| *start);
    assert_eq!(restored, placed);
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16_000, 71),
        expected
    );
}

#[test]
fn grouped_finite_preview_keeps_complete_composite_root_and_separate_placement_cache() {
    let (mut editor, ids, mut media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 15_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Clip(tail) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: group,
            frame: 5_500,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::RemoveClip(tail)))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 12_100,
                },
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: group,
            millidb: -6_000,
        }))
        .unwrap();
    let mut resolved = std::collections::BTreeSet::new();
    let root = context
        .preview_root_with_sources(editor.project(), group, |asset| {
            assert!(
                resolved.insert(asset),
                "preview requested an already validated source again"
            );
            media.get(&asset)
        })
        .unwrap()
        .unwrap();
    assert_eq!(resolved.len(), 2);
    assert_eq!(root.audio.frames(), expected);
    assert!(
        root.audio.frames()[8_000..11_000]
            .iter()
            .all(|frame| *frame == [0.0; 2])
    );
    let again = context
        .preview_root_with_sources(editor.project(), group, |asset| media.get(&asset))
        .unwrap()
        .unwrap();
    assert!(root.audio.shares_pcm_with(&again.audio));
    let gain = editor.project().clip(group).unwrap().gain().linear();
    let repeated = render(&prepare(&editor, &media, &context), 0, 12_100, 257);
    for (index, actual) in repeated.iter().enumerate() {
        assert_eq!(*actual, expected[index % 5_500].map(|sample| sample * gain));
    }
    let anchor = editor.project().clip(group).unwrap().asset();
    assert!(
        context
            .preview_root(editor.project(), group, &media[&anchor])
            .is_err()
    );
    let second = *media.keys().find(|asset| **asset != anchor).unwrap();
    assert!(
        context
            .preview_root_with_sources(editor.project(), group, |asset| {
                (asset != second).then(|| &media[&asset])
            })
            .is_err()
    );
    media.insert(second, Audio::new(16_000, vec![[0.2; 2]; 6_000]).unwrap());
    let changed = context
        .preview_root_with_sources(editor.project(), group, |asset| media.get(&asset))
        .unwrap()
        .unwrap();
    assert!(!changed.audio.shares_pcm_with(&root.audio));
    assert_ne!(
        &changed.audio.frames()[11_000..15_000],
        &expected[11_000..15_000]
    );
}

#[test]
fn grouping_directed_children_retains_their_captured_processing_clock() {
    let (mut editor, ids, media) = group_fixture();
    let first = ids[0];
    let settings = default_audio_warp(
        editor.project().clip(first).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: first,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(
            ids.clone(),
        )))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let expected = render(&prepare(&editor, &media, &context), 0, 16000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: Tempo::new(180_000_000).unwrap(),
        }))
        .unwrap();

    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16000, 257),
        expected
    );
}
#[test]
fn reversing_a_group_reflects_composite_pcm_but_keeps_destination_fades_forward() {
    let (mut editor, ids, media) = group_fixture();
    let context = AudioTransformPreparation::default();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let duration = editor.project().clip(group).unwrap().duration() as usize;
    let forward = render(&prepare(&editor, &media, &context), 0, duration, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: group,
            fade_in: 101,
            fade_out: 179,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            group,
        ])))
        .unwrap();
    let expected: Vec<_> = forward
        .iter()
        .rev()
        .enumerate()
        .map(|(i, frame)| {
            let gain =
                ((i as f64 / 100.0).min(1.0) * ((duration - 1 - i) as f64 / 178.0).min(1.0)) as f32;
            [frame[0] * gain, frame[1] * gain]
        })
        .collect();
    let actual = render(&prepare(&editor, &media, &context), 0, duration, 257);
    let mismatch = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert!(
        mismatch.is_none(),
        "composite reflection/fade differs at {mismatch:?}"
    );
}

#[test]
fn grouped_child_and_event_fades_keep_source_phase_through_move_and_history() {
    let (mut editor, ids, media) = group_fixture();
    let child = ids[0];
    let event = editor.project().clip(child).unwrap().audio_events().events[0];
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: child,
            operation: hex_project::AudioEventEdit::SetFade {
                event: event.id,
                fade: Some(
                    hex_project::AudioEventFade::new(
                        event.source_start,
                        hex_project::ClipFade::new(event.length(), 0, 37, 53).unwrap(),
                    )
                    .unwrap(),
                ),
            },
        }))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let before = render(&prepare(&editor, &media, &context), 0, 15_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 15_000, 17),
        before
    );
    let first = editor.project().clip(group).unwrap().audio_events().events[0];
    let length = first.length() as usize;
    let fade = hex_project::AudioEventFade::new(
        first.source_start,
        hex_project::ClipFade::new(first.length(), 0, 101, 179).unwrap(),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetFade {
                event: first.id,
                fade: Some(fade),
            },
        }))
        .unwrap();
    let mut expected = before.clone();
    for (i, frame) in expected.iter_mut().take(length).enumerate() {
        let gain =
            ((i as f64 / 100.0).min(1.0) * ((length - 1 - i) as f64 / 178.0).min(1.0)) as f32;
        frame[0] *= gain;
        frame[1] *= gain;
    }
    let faded = prepare(&editor, &media, &context);
    assert_children_match_rendered_pcm(&faded, editor.project().clip(group).unwrap(), &before);
    for block in [1, 17, 257] {
        assert_eq!(render(&faded, 0, 15_000, block), expected);
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::Move {
                event: first.id,
                start: 1_000,
            },
        }))
        .unwrap();
    let mut moved = expected.clone();
    moved[..length + 1_000].fill([0.0; 2]);
    moved[1_000..length + 1_000].copy_from_slice(&expected[..length]);
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 15_000, 31),
        moved
    );
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 15_000, 257),
        expected
    );
    assert!(editor.redo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 15_000, 17),
        moved
    );
}

#[test]
fn thousand_group_instances_share_one_rendered_sample_and_keep_history_pcm() {
    let (mut editor, ids, media) = group_fixture();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let original = prepare(&editor, &media, &context);
    let pcm_bytes = context.retained_pcm_bytes();
    let audio = original.arrangement().audio_clip_views()[0].audio.clone();
    let expected = render(&original, 0, 15_000, 127);
    let track = editor.project().tracks()[0].id();
    let clipboard = Arc::new(editor.project().capture_clips(&[group]).unwrap());
    // Check a real paste before constructing the large population.
    let paste = |index: u64| {
        Command::from(hex_project::ClipCommand::PasteClips {
            clipboard: Arc::clone(&clipboard),
            track,
            frame: index * 15_000,
            insert: false,
        })
    };
    editor.execute(paste(1)).unwrap();
    let first = prepare(&editor, &media, &context);
    assert_eq!(context.retained_pcm_bytes(), pcm_bytes);
    assert!(
        first
            .arrangement()
            .audio_clip_views()
            .iter()
            .all(|view| view.audio.shares_pcm_with(&audio))
    );
    assert_eq!(render(&first, 15_000, 15_000, 63), expected);
    // Populate from the actual pasted instance; the last paste stays a real
    // editor command so history still removes and restores precisely that copy.
    let mut snapshot = editor.project().snapshot();
    let copied = snapshot.tracks[0]
        .audio_clips_mut()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    for index in 2..1_000_u64 {
        let mut instance = copied.clone();
        instance.id = snapshot.next_id;
        snapshot.next_id += 1;
        instance.start = index * 15_000;
        snapshot.tracks[0].audio_clips_mut().unwrap().push(instance);
    }
    editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    editor.execute(paste(1_000)).unwrap();
    let prepared = prepare(&editor, &media, &context);
    assert_eq!(prepared.arrangement().audio_clip_views().len(), 1_001);
    assert_eq!(
        context.retained_pcm_bytes(),
        pcm_bytes,
        "copying a frame group must retain references, not new destination-sized PCM"
    );
    assert!(
        prepared
            .arrangement()
            .audio_clip_views()
            .iter()
            .all(|view| view.audio.shares_pcm_with(&audio))
    );
    assert_eq!(render(&prepared, 15_000_000, 15_000, 63), expected);
    assert!(editor.undo());
    let undone = prepare(&editor, &media, &context);
    assert!(
        render(&undone, 15_000_000, 15_000, 257)
            .iter()
            .all(|frame| *frame == [0.0; 2])
    );
    assert!(editor.redo());
    let redone = prepare(&editor, &media, &context);
    assert_eq!(render(&redone, 15_000_000, 15_000, 257), expected);
    assert_eq!(context.retained_pcm_bytes(), pcm_bytes);
}

#[test]
fn split_and_copied_repeating_group_pieces_share_one_composite_root() {
    let (mut editor, ids, media) = group_fixture();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group");
    };
    let mut snapshot = editor.project().snapshot();
    let row = snapshot.tracks[0]
        .audio_clips_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row.id == group.value())
        .unwrap();
    let edit = row.edit.as_mut().unwrap();
    edit.view_start = 2_000;
    edit.view_end = 9_000;
    edit.placement = Some(hex_project::AudioViewPlacement {
        mode: hex_project::AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Frames(40_000),
        cycle_phase: 1_500,
    });
    row.duration = 40_000;
    row.fade = hex_project::ClipFade::neutral(row.duration).unwrap();
    let start = row.start;
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let unsplit = prepare(&editor, &media, &context);
    let expected = render(&unsplit, start, 40_000, 127);
    assert!(expected.iter().any(|frame| *frame != [0.0; 2]));
    let root = unsplit.arrangement().audio_clip_views()[0].audio.clone();
    // The composite root plus its pitched child render; no outer placement PCM.
    let retained = context.retained_pcm_bytes();
    assert!(retained < 40_000 * std::mem::size_of::<crate::Frame>());
    let Created::Clip(tail) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: group,
            frame: start + 23_456,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    let track = editor.project().tracks()[0].id();
    let clipboard = Arc::new(editor.project().capture_clips(&[tail]).unwrap());
    for copy in 0..8 {
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteClips {
                clipboard: Arc::clone(&clipboard),
                track,
                frame: start + 40_000 + copy * 16_544,
                insert: false,
            }))
            .unwrap();
    }
    let copied = prepare(&editor, &media, &context);
    assert!(
        copied
            .arrangement()
            .audio_clip_views()
            .iter()
            .all(|view| view.audio.shares_pcm_with(&root))
    );
    assert_eq!(context.retained_pcm_bytes(), retained);
    assert_eq!(render(&copied, start, 40_000, 257), expected);
    assert_eq!(
        render(&copied, start + 40_000 + 7 * 16_544, 16_544, 31),
        expected[23_456..]
    );
}

#[test]
fn distant_events_do_not_increase_finite_once_playback_pcm_budget() {
    use hex_project::AudioEventEdit;
    for destination in [-1_000_000_i64, 1_000_000] {
        let (mut editor, clip, media) = fixture(false);
        let reference_context = isolated(128 * 1024, 0, 0);
        let original = render(&prepare(&editor, &media, &reference_context), 0, 8_032, 57);
        for operation in [
            AudioEventEdit::Split { at: 1_000 },
            AudioEventEdit::Place {
                event: 1,
                start: destination,
            },
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        let first = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_root()
            .view_start;
        editor
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::CycleRange {
                        start: first,
                        end: first + 4_000,
                        looping: false,
                    },
                },
            ))
            .unwrap();
        let context = isolated(128 * 1024, 0, 0);
        let prepared = prepare(&editor, &media, &context);
        assert_eq!(
            context.retained_pcm_bytes(),
            8_000 * std::mem::size_of::<crate::Frame>()
        );
        for block in [1, 57, 512] {
            let actual = render(&prepared, 0, 8_032, block);
            assert!(actual[..1_000].iter().all(|sample| *sample == [0.0; 2]));
            assert_eq!(actual[1_000..4_000], original[1_000..4_000]);
            assert!(actual[4_000..].iter().all(|sample| *sample == [0.0; 2]));
        }
        // A moved event straddles the beginning of the gate. The retained
        // source advances by the omitted samples, and the container fade
        // remains at its Arrangement position.
        let placed = editor.project().clip(clip).unwrap();
        let start = placed.audio_event_root().view_start as i64 - 100;
        let fade = placed.audio_event_root().domain.fade;
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Place { event: 1, start },
            }))
            .unwrap();
        drop(prepared);
        let prepared = prepare(&editor, &media, &context);
        let actual = render(&prepared, 0, 8_032, 57);
        let source = media.values().next().unwrap();
        for (frame, sample) in actual[..900].iter().enumerate() {
            assert_eq!(
                *sample,
                source.frames()[frame + 100].map(|x| x * fade.gain_at(frame as u64))
            );
        }
        assert!(actual[900..1_000].iter().all(|sample| *sample == [0.0; 2]));
        assert_eq!(actual[1_000..4_000], original[1_000..4_000]);
        assert!(actual[4_000..].iter().all(|sample| *sample == [0.0; 2]));
    }
}

#[test]
fn sparse_one_shot_keeps_occupied_pcm_and_reads_both_sides_of_its_gate() {
    use hex_project::{AudioEventEdit, TrimEdge};
    for destination in [32_000_i64, 4_000_000] {
        let (mut editor, clip, media) = fixture(false);
        let reference = isolated(128 * 1024, 0, 0);
        let original = render(&prepare(&editor, &media, &reference), 0, 8_000, 79);
        for operation in [
            AudioEventEdit::Split { at: 1_000 },
            AudioEventEdit::Place {
                event: 1,
                start: destination,
            },
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        let context = isolated(128 * 1024, 0, 0);
        let accepted = prepare(&editor, &media, &context);
        let view = &accepted.arrangement().audio_clip_views()[0];
        let map = view.sparse.as_ref().unwrap();
        assert_eq!(map.extent(), destination as usize + 1_000);
        assert_eq!(
            context.retained_pcm_bytes(),
            8_000 * size_of::<crate::Frame>()
        );
        let actual = render(&accepted, 0, 8_017, 57);
        assert!(actual[..1_000].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(actual[1_000..8_000], original[1_000..]);
        assert!(actual[8_000..].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(
            render(&accepted, destination as u64 - 7, 32, 7),
            [[0.0; 2]; 32]
        );
        drop(accepted);

        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Right,
                frame: destination as u64 + 1_000,
            }))
            .unwrap();
        let accepted = prepare(&editor, &media, &context);
        let source = media.values().next().unwrap();
        let fade = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_root()
            .domain
            .fade;
        for block in [1, 57, 512] {
            let actual = render(&accepted, destination as u64 - 7, 1_019, block);
            assert_eq!(actual[..7], [[0.0; 2]; 7]);
            for (i, sample) in actual[7..1_007].iter().enumerate() {
                assert_eq!(
                    *sample,
                    source.frames()[i].map(|s| s * fade.gain_at(destination as u64 + i as u64))
                );
            }
            assert_eq!(actual[1_007..], [[0.0; 2]; 12]);
        }
        assert_eq!(
            context.retained_pcm_bytes(),
            8_000 * size_of::<crate::Frame>()
        );
    }
}

#[test]
fn grouped_transforms_charge_each_distinct_source_once() {
    let (mut editor, ids, media) = group_fixture();
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap();
    let context = AudioTransformPreparation {
        source_limit: 112_000,
        ..isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16)
    };
    let first = prepare(&editor, &media, &context);
    let again = prepare(&editor, &media, &context);
    assert_eq!(
        render(&first, 0, 15_000, 127),
        render(&again, 0, 15_000, 127)
    );
    assert_eq!(
        source_charge(context.cache.borrow().entries.iter()).unwrap(),
        112_000
    );
    assert!(context.cache_hits() > 0);
}

#[test]
fn grouped_streamed_sources_compile_bit_exact_from_bounded_windows_and_reject_invalid_windows() {
    let (mut editor, ids, media) = group_fixture();
    let first = ids[0];
    let second = ids[1];
    // Split `first` into two cut clips, fade the left cut, warp the right cut,
    // and reverse `second` so plain/offset, faded, reversed, and transformed
    // leaf roots all exercise bounded window offset mapping.
    let split_at = editor.project().clip(first).unwrap().start() + 1_200;
    let Created::Clip(right_cut) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: first,
            frame: split_at,
        }))
        .unwrap()
    else {
        panic!("split");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: first,
            fade_in: 120,
            fade_out: 180,
        }))
        .unwrap();
    let settings = default_audio_warp(
        editor.project().clip(right_cut).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: right_cut,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            second,
        ])))
        .unwrap();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            first, right_cut, second,
        ])))
        .unwrap()
    else {
        panic!("group");
    };
    // Also exercise directed/placement preview root with bounded windows.
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 18_000,
                },
            },
        ))
        .unwrap();

    let resident_ctx = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected_rev = prepare(&editor, &media, &resident_ctx);
    let expected_pcm = render(&expected_rev, 0, 18_500, 127);
    let expected_preview = resident_ctx
        .preview_root_with_sources(editor.project(), group, |id| media.get(&id))
        .unwrap()
        .expect("resident preview root");

    let mut streamed_sources = BTreeMap::new();
    let mut windows = BTreeMap::new();
    let grouped_clip = editor.project().clip(group).unwrap();
    for root in grouped_clip.retained_audio_roots() {
        let asset_id = root.clip.asset();
        let asset = editor.project().asset(asset_id).unwrap();
        streamed_sources.entry(asset_id).or_insert_with(|| {
            crate::compile::PreparedAudioSource::Streamed(Arc::new(
                crate::StreamedSourceMetadata::new(
                    crate::StreamSourceKey::new(1, asset_id),
                    asset.source_sample_rate(),
                    editor.project().sample_rate(),
                    asset.source_frames(),
                    asset.playback_frames(),
                    asset.conversion_version(),
                    [9; 32],
                )
                .unwrap(),
            ))
        });
        assert!(group_clip_uses_bounded_source_windows(
            editor.project(),
            grouped_clip,
            asset_id,
        ));
        if let Some((start, end)) =
            group_leaf_source_window(&root.clip, &root.tempo, asset.playback_frames()).unwrap()
        {
            let full = &media[&asset_id];
            let slice = full.frames()[start as usize..end as usize].to_vec();
            let window = PreparedAudioWindow::new(
                start,
                Audio::new(editor.project().sample_rate(), slice).unwrap(),
            )
            .unwrap();
            windows
                .entry(asset_id)
                .or_insert_with(Vec::new)
                .push(window);
        }
    }

    let window_ctx = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    // Without scoped windows, streamed grouped roots are still refused.
    assert!(
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_audio_transforms(
            editor.project(),
            &streamed_sources,
            &BTreeMap::new(),
            1,
            Arc::new(crate::SineTable::new()),
            None,
            &window_ctx,
        )
        .is_err()
    );

    // With scoped bounded windows, compilation and preview root match full-resident PCM bit-for-bit.
    let scoped = Arc::new(windows);
    let actual_rev = window_ctx.with_group_source_windows(Arc::clone(&scoped), || {
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_audio_transforms(
            editor.project(),
            &streamed_sources,
            &BTreeMap::new(),
            1,
            Arc::new(crate::SineTable::new()),
            None,
            &window_ctx,
        )
    });
    let actual_rev = actual_rev.expect("windowed grouped compile");
    assert_eq!(render(&actual_rev, 0, 18_500, 193), expected_pcm);
    let actual_preview = window_ctx
        .with_group_source_windows(Arc::clone(&scoped), || {
            window_ctx.preview_root_with_sources(editor.project(), group, |_| None)
        })
        .unwrap()
        .expect("windowed preview root");
    assert_eq!(
        actual_preview.audio.frames(),
        expected_preview.audio.frames()
    );
    assert_eq!(actual_preview.origin, expected_preview.origin);

    // Truncated / non-covering window must be refused explicitly.
    let first_asset = grouped_clip
        .retained_audio_roots()
        .next()
        .unwrap()
        .clip
        .asset();
    let short_window = PreparedAudioWindow::new(
        0,
        Audio::new(editor.project().sample_rate(), vec![[0.0; 2]; 1]).unwrap(),
    )
    .unwrap();
    let bad = Arc::new(BTreeMap::from([(first_asset, vec![short_window])]));
    assert!(
        window_ctx
            .with_group_source_windows(bad, || {
                crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_audio_transforms(
                    editor.project(),
                    &streamed_sources,
                    &BTreeMap::new(),
                    1,
                    Arc::new(crate::SineTable::new()),
                    None,
                    &window_ctx,
                )
            })
            .is_err()
    );
    // Overflowing offset window constructor must refuse explicitly.
    assert!(
        PreparedAudioWindow::new(u64::MAX, Audio::new(48_000, vec![[0.0; 2]; 4]).unwrap(),)
            .is_err()
    );
}

#[test]
fn streamed_clip_audio_events_pitch_and_placement_compile_from_scoped_window_and_refuse_without() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "stem".into(),
            path: "stem.wav".into(),
            sample_rate: 48_000,
            frames: 20_000,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    let Created::Clip(slice) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 4_000,
        }))
        .unwrap()
    else {
        panic!("first split");
    };
    let Created::Clip(tail) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: slice,
            frame: 8_000,
        }))
        .unwrap()
    else {
        panic!("second split");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditClips {
            clips: vec![clip, tail],
            edit: hex_project::ClipEdit::Delete,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: slice,
            operation: hex_project::AudioEventEdit::Split { at: 2_000 },
        }))
        .unwrap();
    let event_ids: Vec<_> = editor
        .project()
        .clip(slice)
        .unwrap()
        .audio_events()
        .events
        .iter()
        .map(|event| event.id)
        .collect();
    assert_eq!(event_ids.len(), 2);
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: slice,
            operation: hex_project::AudioEventEdit::SetGain {
                event: event_ids[1],
                gain: hex_project::ClipGain::new(-6_000).unwrap(),
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: slice,
            cents: 300,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: slice,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 12_000,
                },
            },
        ))
        .unwrap();

    assert!(
        crate::audio_transform::asset_clips_use_bounded_source_windows(editor.project(), asset)
    );

    let full_frames: Vec<[f32; 2]> = (0..20_000)
        .map(|i| {
            let phase = i as f32 * 0.037;
            [phase.sin() * 0.6, (phase * 1.3).cos() * 0.5]
        })
        .collect();
    let full_audio = Audio::new(48_000, full_frames.clone()).unwrap();
    let resident_media = BTreeMap::from([(asset, full_audio.clone())]);

    let resident_ctx = AudioTransformPreparation::default();
    let expected_rev = crate::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &resident_media,
        Arc::new(crate::SineTable::new()),
        None,
        &resident_ctx,
    )
    .unwrap();
    let expected_pcm = render(&expected_rev, 4_000, 8_000, 193);
    assert!(expected_pcm.iter().any(|frame| *frame != [0.0; 2]));
    let expected_preview = resident_ctx
        .preview_root_with_sources(editor.project(), slice, |id| resident_media.get(&id))
        .unwrap()
        .expect("resident preview root");

    let metadata = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(1, asset),
        48_000,
        48_000,
        20_000,
        20_000,
        editor.project().asset(asset).unwrap().conversion_version(),
        [0x5a; 32],
    )
    .unwrap();
    let streamed_sources = BTreeMap::from([(
        asset,
        crate::compile::PreparedAudioSource::Streamed(Arc::new(metadata)),
    )]);

    // Without scoped windows (e.g. VerifiedStreaming), streamed preparation refuses explicitly.
    let unwindowed_ctx = AudioTransformPreparation::default();
    let Err(err) =
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_audio_transforms(
            editor.project(),
            &streamed_sources,
            &BTreeMap::new(),
            1,
            Arc::new(crate::SineTable::new()),
            None,
            &unwindowed_ctx,
        )
    else {
        panic!("streamed clip without window must refuse");
    };
    assert!(
        err.to_string().contains("resident audio"),
        "expected resident-audio refusal, got {err}"
    );

    // With only the bounded [4_000..8_000) window scoped, compilation and preview match exactly.
    let window = PreparedAudioWindow::new(
        4_000,
        Audio::new(48_000, full_frames[4_000..8_000].to_vec()).unwrap(),
    )
    .unwrap();
    let scoped = Arc::new(BTreeMap::from([(asset, vec![window])]));
    let window_ctx = AudioTransformPreparation::default();
    let actual_rev = window_ctx
        .with_group_source_windows(Arc::clone(&scoped), || {
            crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_audio_transforms(
                editor.project(),
                &streamed_sources,
                &BTreeMap::new(),
                1,
                Arc::new(crate::SineTable::new()),
                None,
                &window_ctx,
            )
        })
        .expect("windowed streamed clip compile");
    assert_eq!(render(&actual_rev, 4_000, 8_000, 193), expected_pcm);
    let actual_preview = window_ctx
        .with_group_source_windows(Arc::clone(&scoped), || {
            window_ctx.preview_root_with_sources(editor.project(), slice, |_| None)
        })
        .unwrap()
        .expect("windowed preview root");
    assert_eq!(
        actual_preview.audio.frames(),
        expected_preview.audio.frames()
    );
    assert_eq!(actual_preview.origin, expected_preview.origin);
}

#[test]
fn bounded_source_window_checks_union_overlapping_clips_and_skip_direct_streamed_paths() {
    use hex_project::{ClipCommand, Command, Created, MAX_AUDIO_DOMAIN_FRAMES};

    // 1. Overlapping edited clips (like sliced/duplicated reversed clips on a >64 MiB WAV):
    // each clip's domain window is 13_000_000 frames (sum 26_000_000 > MAX_AUDIO_DOMAIN_FRAMES),
    // but their union is 13_000_000 <= MAX_AUDIO_DOMAIN_FRAMES.
    let asset_frames = 13_714_359_u64;
    let window_frames = 13_000_000_u64;
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 16).unwrap();
    let Created::Imported {
        track, clip, asset, ..
    } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "track 1".into(),
            path: "long-bounce.wav".into(),
            sample_rate: 44_100,
            frames: asset_frames,
        }))
        .unwrap()
    else {
        panic!("expected imported clip");
    };
    // Trim to 13_000_000 frames, reverse, then split into two sub-clips sharing the same
    // reversed domain [0..13_000_000) so plain_reversed_source is None on both halves.
    let Created::Clip(tail) = editor
        .execute(Command::from(ClipCommand::SplitClip {
            clip,
            frame: window_frames,
        }))
        .unwrap()
    else {
        panic!("expected split tail");
    };
    editor
        .execute(Command::from(ClipCommand::EditClips {
            clips: vec![tail],
            edit: hex_project::ClipEdit::Delete,
        }))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::ReverseClips(vec![clip])))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::SplitClip {
            clip,
            frame: 37_007,
        }))
        .unwrap();
    assert_eq!(editor.project().track(track).unwrap().clips().len(), 2);
    assert!(
        crate::audio_transform::asset_clips_use_bounded_source_windows(editor.project(), asset),
        "overlapping windows whose union fits MAX_AUDIO_DOMAIN_FRAMES must remain bounded"
    );
    assert!(
        !crate::audio_transform::assets_with_unbounded_source_windows(editor.project())
            .contains(&asset),
        "batch unbounded check must agree with single-asset check on overlapping windows"
    );

    // 2. Direct streamed clip (plain pitch > MAX_AUDIO_DOMAIN_FRAMES) alongside a short edited
    // clip on the same asset must not poison the asset's bounded window budget.
    let huge_frames = MAX_AUDIO_DOMAIN_FRAMES + 4_000_000;
    let mut long_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported {
        track: long_track,
        clip: pitched_clip,
        asset: long_asset,
        ..
    } = long_editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "track 1".into(),
            path: "very-long.wav".into(),
            sample_rate: 48_000,
            frames: huge_frames,
        }))
        .unwrap()
    else {
        panic!("expected imported clip");
    };
    long_editor
        .execute(Command::from(ClipCommand::SetAudioClipPitch {
            clip: pitched_clip,
            cents: 200,
        }))
        .unwrap();
    let Created::Clip(short_clip) = long_editor
        .execute(Command::from(ClipCommand::PlaceClip {
            track: long_track,
            asset: long_asset,
            start: huge_frames + 48_000,
            duration: 32_768,
            source_offset: 1_000,
            source_length: 32_768,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("expected short clip");
    };
    long_editor
        .execute(Command::from(ClipCommand::SetAudioClipPitch {
            clip: short_clip,
            cents: -100,
        }))
        .unwrap();
    assert!(
        crate::audio_transform::asset_clips_use_bounded_source_windows(
            long_editor.project(),
            long_asset,
        ),
        "plain-pitch direct streamed clip must not be charged against bounded windows"
    );
    assert!(
        !crate::audio_transform::assets_with_unbounded_source_windows(long_editor.project())
            .contains(&long_asset)
    );

    // 3. Separate processed crops can share one file even when their union
    // exceeds one transform. Check the first refusal as well as every fit.
    let disjoint_len = MAX_AUDIO_DOMAIN_FRAMES / 2 + 1_000;
    let mut disjoint_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported {
        track: disjoint_track,
        clip: left_clip,
        asset: disjoint_asset,
        ..
    } = disjoint_editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "track 1".into(),
            path: "disjoint-long.wav".into(),
            sample_rate: 48_000,
            frames: 8 * (disjoint_len + 10_000),
        }))
        .unwrap()
    else {
        panic!("expected imported clip");
    };
    let Created::Clip(unused_tail) = disjoint_editor
        .execute(Command::from(ClipCommand::SplitClip {
            clip: left_clip,
            frame: disjoint_len,
        }))
        .unwrap()
    else {
        panic!("expected tail");
    };
    disjoint_editor
        .execute(Command::from(ClipCommand::EditClips {
            clips: vec![unused_tail],
            edit: hex_project::ClipEdit::Delete,
        }))
        .unwrap();
    disjoint_editor
        .execute(Command::from(ClipCommand::SetAudioClipPitch {
            clip: left_clip,
            cents: 100,
        }))
        .unwrap();
    let limit = crate::audio_transform::source_window_staging_frames() / 2;
    for index in 1..8 {
        let start = index * (disjoint_len + 10_000);
        let Created::Clip(right_clip) = disjoint_editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track: disjoint_track,
                asset: disjoint_asset,
                start,
                duration: disjoint_len,
                source_offset: start,
                source_length: disjoint_len,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("expected right clip")
        };
        disjoint_editor
            .execute(Command::from(ClipCommand::SetAudioClipPitch {
                clip: right_clip,
                cents: -100,
            }))
            .unwrap();
        let fits = (index + 1) * disjoint_len <= limit;
        let project = disjoint_editor.project();
        assert_eq!(
            crate::audio_transform::asset_clips_use_bounded_source_windows(project, disjoint_asset),
            fits
        );
        assert_eq!(
            !crate::audio_transform::assets_with_unbounded_source_windows(project)
                .contains(&disjoint_asset),
            fits
        );
        if !fits {
            return;
        }
    }
    panic!("expected to exceed the per-file allowance");
}

#[path = "group_outer_fade.rs"]
mod outer_fade;

#[test]
fn grouping_across_silent_repeat_gaps_preserves_every_frame() {
    use hex_project::{AudioViewResizeOperation as Resize, ClipCommand, TimeRange};
    let (mut editor, clip, media) = fixture_at(16_000, 800, 0, 0, false);
    for operation in [
        Resize::RepeatOuterEnd {
            project_frame: 3600,
        },
        Resize::CycleEnd {
            project_frame: 1000,
        },
    ] {
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation,
            }))
            .unwrap();
    }
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let expected = render(&prepare(&editor, &media, &context), 0, 3600, 127);
    assert!(expected[800..1000].iter().all(|sample| *sample == [0.; 2]));
    assert!(expected[1000..1800].iter().any(|sample| *sample != [0.; 2]));
    let track = editor.project().tracks()[0].id();
    let before = editor.project().tracks().to_vec();
    // Leave more than the 1/128 minimum after the first range.
    for end in [2850, 3800] {
        let range = TimeRange::new(vec![track], 900, end).unwrap();
        editor.project().capture_time_range(&range).unwrap();
        editor
            .execute(Command::from(ClipCommand::GroupTimeRange(range)))
            .unwrap();
        assert_eq!(
            render(&prepare(&editor, &media, &context), 0, 3600, 64),
            expected
        );
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before);
    }
}

#[test]
fn regroup_audio_loop_repeats_the_edited_pass_through_a_partial_final_cycle() {
    use hex_project::{AudioViewResizeOperation, ClipCommand, TimeRange};
    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let track = editor.project().tracks()[0].id();
    let range = |start, end| TimeRange::new(vec![track], start, end).unwrap();
    editor
        .execute(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 19_500,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::DeleteTimeRange {
            range: range(900, 2_100),
        }))
        .unwrap();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let before = render(&prepare(&editor, &media, &context), 0, 20_000, 127);
    assert!(before[900..2100].iter().all(|frame| *frame == [0.0; 2]));
    assert_ne!(&before[..8000], &before[8000..16000]);
    editor
        .execute(Command::from(ClipCommand::RegroupAudioLoop(range(0, 8000))))
        .unwrap();
    let after = render(&prepare(&editor, &media, &context), 0, 20_000, 257);
    for (index, frame) in after[..19500].iter().enumerate() {
        assert_eq!(*frame, before[index % 8000], "frame {index}");
    }
    assert!(after[19500..].iter().all(|frame| *frame == [0.0; 2]));
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 20_000, 127),
        before
    );
    assert!(editor.redo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 20_000, 127),
        after
    );
}

#[test]
fn grouped_gain_spans_sources_and_undo_restores_the_original_mix() {
    let (mut editor, ids, media) = group_fixture();
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let before = render(&prepare(&editor, &media, &context), 0, 16000, 127);
    let group = editor.project().clip(clip).unwrap();
    let start = group.start() as usize;
    let length = group.duration();
    let gain = |end| {
        Command::from(hex_project::ClipCommand::SetAudioClipSourceGain {
            clip,
            points: vec![
                SourceGainPoint {
                    frame: 0,
                    gain_q16: 0,
                },
                SourceGainPoint {
                    frame: end,
                    gain_q16: 65536,
                },
            ],
        })
    };
    assert!(editor.execute(gain(length + 1)).is_err());
    editor.execute(gain(length)).unwrap();
    let after = render(&prepare(&editor, &media, &context), 0, 16000, 257);
    for (i, (a, b)) in before.iter().zip(&after).enumerate() {
        let scale = i.saturating_sub(start) as f32 / length as f32;
        for channel in 0..2 {
            assert!((a[channel] * scale - b[channel]).abs() < 1e-6, "frame {i}");
        }
    }
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 16000, 64),
        before
    );
}

#[test]
fn long_group_repeat_reuses_the_composite_across_silent_gaps() {
    let (mut editor, ids, media) = group_fixture();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
        .unwrap()
    else {
        panic!("group")
    };
    let context = AudioTransformPreparation::default();
    let original = render(&prepare(&editor, &media, &context), 0, 16_000, 127);
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 200_000_000,
                },
            },
        ))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    row.edit.as_mut().unwrap().repeat_period = Some(20_000);
    let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 1).unwrap();
    let prepared = prepare(&editor, &media, &context);
    let actual = render(&prepared, 199_980_000, 20_000, 97);
    assert_eq!(actual[..16_000], original);
    assert!(actual[16_000..].iter().all(|frame| *frame == [0.0; 2]));
}

#[test]
fn raw_cycle_uses_coordinates_relative_to_the_group_source_window() {
    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let Created::Clip(slice) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 4_000,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: slice,
                operation: hex_project::AudioViewResizeOperation::CycleRange {
                    start: 500,
                    end: 1_500,
                    looping: true,
                },
            },
        ))
        .unwrap();
    let clip = editor.project().clip(slice).unwrap();
    let asset = editor.project().asset(clip.asset()).unwrap();
    let frames = media[&clip.asset()].frames();
    let window = Audio::new(16_000, frames[3_900..].to_vec()).unwrap();
    let prepared = isolated(0, 0, 0)
        .compile_group_leaf_clip(editor.project().tempo_map(), clip, asset, &window, 3_900)
        .unwrap()
        .unwrap();
    for elapsed in [0, 999, 1_000, 3_999] {
        assert_eq!(
            prepared.at(4_000 + elapsed, 0),
            frames[4_500 + elapsed as usize % 1_000]
        );
    }
}

#[test]
fn grouping_plain_regions_keeps_exact_peaks_energy_and_audio_across_copy_boundaries() {
    let (mut editor, first, media) = fixture_at(48_000, 13_037, 0, 0, false);
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().clip(first).unwrap().asset();
    let Created::Clip(second) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 17_201,
            duration: 9_723,
            source_offset: 2_087,
            source_length: 10_801,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("second clip")
    };
    let context = isolated(16 * 1024 * 1024, 8 * 1024 * 1024, 16);
    let original = render(&prepare(&editor, &media, &context), 0, 27_000, 127);
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            first, second,
        ])))
        .unwrap()
    else {
        panic!("group")
    };
    let prepared = prepare(&editor, &media, &context);
    let clip = editor.project().clip(group).unwrap();
    assert_children_match_rendered_pcm(&prepared, clip, &original);
    let table = child_peaks(&prepared, group);
    for child in &clip.audio_events().sources {
        let peaks = &table.sources()[table.index_of(child.id).unwrap()].1;
        assert!(!peaks.identical_channels());
        let count = peaks.bins().len();
        let frames = child.clip.duration() as usize;
        assert_eq!(peaks.mean_squares().len(), count);
        let mut start = child.clip.start() as usize;
        for (index, energy) in peaks.mean_squares().iter().enumerate() {
            let width = frames / count + usize::from(index < frames % count);
            for channel in 0..2 {
                let sum: f64 = original[start..start + width]
                    .iter()
                    .map(|frame| f64::from(frame[channel]).powi(2))
                    .sum();
                assert_eq!(energy[channel], (sum / width as f64) as f32);
            }
            start += width;
        }
    }
    assert_eq!(render(&prepared, 0, 27_000, 251), original);
    assert!(editor.undo());
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 27_000, 64),
        original
    );
}
