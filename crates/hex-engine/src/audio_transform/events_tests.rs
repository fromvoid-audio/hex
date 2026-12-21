use super::*;
use crate::{Audio, audio_transform::AudioTransformPreparation};
use hex_project::{
    AudioEvent, AudioEvents, BeatTime, ClipGain, Command, Created, Editor, Project, Tempo,
    WarpMode, default_audio_warp,
};
use std::sync::Arc;

#[test]
fn split_warp_renders_only_the_edited_half_under_both_project_tempos() {
    use crate::audio_transform::tests::{fixture, prepare, render};
    use hex_project::{AudioEventEdit, AudioEventFade, ClipFade};

    let (mut editor, clip, media) = fixture(false);
    let project = editor.project();
    let mut warp = default_audio_warp(
        project.clip(clip).unwrap(),
        project.tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    assert!(warp.insert_marker(2_000).unwrap());
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp.clone()),
        }))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let split = root.domain.clock.length() / 2;
    let command =
        |operation| Command::from(hex_project::ClipCommand::EditAudioEvents { clip, operation });
    editor
        .execute(command(AudioEventEdit::Split { at: split }))
        .unwrap();
    editor
        .execute(command(AudioEventEdit::SetFade {
            event: 1,
            fade: Some(
                AudioEventFade::new(0, ClipFade::new(split, 0, split / 3, split / 4).unwrap())
                    .unwrap(),
            ),
        }))
        .unwrap();
    let before = editor.project().clone();
    let mut moved = warp.clone();
    let beat = BeatTime::from_raw(warp.markers[1].beat.raw() + split / 4);
    assert!(moved.move_marker(2_000, beat).unwrap());
    editor
        .execute(command(AudioEventEdit::SetRetainedWarp {
            event: 1,
            settings: moved.clone(),
        }))
        .unwrap();

    let mut original = Editor::new(before.clone(), 8).unwrap();
    let mut independent = Editor::new(before, 8).unwrap();
    independent
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(moved),
        }))
        .unwrap();
    let context = AudioTransformPreparation::default();
    for tempo in [None, Some(Tempo::new(180_000_000).unwrap())] {
        if let Some(tempo) = tempo {
            for target in [&mut original, &mut independent, &mut editor] {
                target
                    .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                        beat: BeatTime::from_raw(split / 2),
                        tempo,
                    }))
                    .unwrap();
            }
        }
        let project = editor.project();
        let clip = project.clip(clip).unwrap();
        let frame = clip
            .audio_event_root()
            .root_frame_at(split, project.tempo_map())
            .unwrap() as usize;
        let length = clip.duration() as usize;
        let actual_revision = prepare(&editor, &media, &context);
        let baseline_revision = prepare(&original, &media, &context);
        let independent_revision = prepare(&independent, &media, &context);
        let actual = render(&actual_revision, 0, length, 257);
        let baseline = render(&baseline_revision, 0, length, 113);
        let independently_warped = render(&independent_revision, 0, length, 89);
        assert_ne!(&actual[..frame], &baseline[..frame]);
        assert_eq!(&actual[..frame], &independently_warped[..frame]);
        assert_eq!(&actual[frame..], &baseline[frame..]);

        let view = &actual_revision.arrangement().audio_clip_views()[0];
        let baseline_view = &baseline_revision.arrangement().audio_clip_views()[0];
        let independent_view = &independent_revision.arrangement().audio_clip_views()[0];
        let events = clip.audio_events();
        let selected = events.events[0];
        let root = view.event_source_peaks.as_ref().unwrap();
        let sources = view.event_sources.as_ref().unwrap();
        let [(id, fork)] = sources.sources() else {
            panic!("one prepared waveform fork");
        };
        assert_eq!(*id, selected.source);
        assert_eq!(
            root.bins(),
            baseline_view.event_source_peaks.as_ref().unwrap().bins()
        );
        assert_eq!(
            fork.bins(),
            independent_view.event_source_peaks.as_ref().unwrap().bins()
        );
        assert_eq!(fork.musical_clock(), root.musical_clock());

        let preview = crate::audio_transform::MusicalEventFadePreview::new(
            clip,
            project.tempo_map(),
            root.musical_clock().unwrap(),
            &events.events,
            clip.gain(),
            view.repeat,
        )
        .unwrap()
        .unwrap();
        let mut waveform_sources = Vec::new();
        let mut budget = 2;
        assert!(
            preview
                .visit_arrangement(0..length as u64, &mut budget, |part| {
                    waveform_sources.push(part.sample.source_id());
                })
                .unwrap()
                .is_some()
        );
        assert_eq!(waveform_sources, [selected.source, 0]);
    }
}

#[test]
fn signed_musical_destinations_read_original_warped_pcm_across_a_tempo_seam() {
    let beat = BeatTime::ONE.raw();
    let half = beat / 2;
    for warped in [false, true] {
        let mut editor = Editor::new(Project::new(16_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 16_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                },
            ))
            .unwrap();
        if warped {
            let project = editor.project();
            let settings = default_audio_warp(
                project.clip(clip).unwrap(),
                project.tempo_map(),
                WarpMode::RePitch,
            )
            .unwrap();
            editor
                .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::from_raw(half),
                tempo: Tempo::new(240_000_000).unwrap(),
            }))
            .unwrap();
        let project = editor.project();
        let tempo = project.tempo_map();
        let source_root = project.clip(clip).unwrap().audio_event_root();
        assert_eq!(source_root.domain.clock.length(), beat);
        let audio = Audio::new(
            16_000,
            (0..8_000)
                .map(|i| {
                    let x = (i + 1) as f32 / 8192.0;
                    [x, -x]
                })
                .collect(),
        )
        .unwrap();
        let context = AudioTransformPreparation::default();
        let source = context
            .prepare_audio_at_tempo(tempo, &source_root, project.asset(asset).unwrap(), &audio)
            .unwrap();
        assert_eq!(source.frames().len(), 6_000);
        let cancelled = AtomicBool::new(false);
        // Both cases retain the source at beat zero. One destination starts
        // a beat earlier, the other extends through the faster tempo.
        for (lead, target, expected_start, stride) in [(beat, 0, 0, 1), (0, beat + half, 8_000, 2)]
        {
            let event = |id, start, source_start| AudioEvent {
                id,
                start,
                end: start + half,
                source_start,
                source: 0,
                active: true,
                gain: ClipGain::UNITY,
                fade: None,
            };
            let moved = event(1, target, 0);
            let untouched = event(2, lead + half, half);
            let mut sequence = vec![moved, untouched];
            sequence.sort_by_key(|event| event.start);
            let mut destination = source_root.clone();
            destination.view_start += lead;
            destination.view_end += lead;
            let domain = Arc::make_mut(&mut destination.domain);
            domain.clock =
                AudioDomainClock::Beats(BeatTime::from_raw((beat + lead).max(moved.end)));
            domain.events = Some(Arc::new(AudioEvents {
                warp_sources: Vec::new(),
                sources: Vec::new(),
                next_id: 3,
                events: sequence,
            }));
            let prepared = || EventSource {
                frames: source.frames(),
                root: &source_root,
                zero_in_destination: lead,
            };
            let output = compose(prepared(), &destination, tempo, &cancelled, |_| {
                panic!("one ordinary source")
            })
            .unwrap();
            let unchanged_start = if lead == 0 { 4_000 } else { 12_000 };
            assert_eq!(
                &output[unchanged_start..unchanged_start + 2_000],
                &source.frames()[4_000..]
            );
            let moved_length = 4_000 / stride;
            for (index, sample) in output[expected_start..expected_start + moved_length]
                .iter()
                .enumerate()
            {
                assert_eq!(*sample, source.frames()[index * stride]);
            }
            for (index, sample) in output.iter().enumerate() {
                if !(expected_start..expected_start + moved_length).contains(&index)
                    && !(unchanged_start..unchanged_start + 2_000).contains(&index)
                {
                    assert_eq!(*sample, [0.0; 2]);
                }
            }

            // Valid destination extent cannot legitimize an overrun of the
            // smaller original source extent.
            let domain = Arc::make_mut(&mut destination.domain);
            let events = Arc::make_mut(domain.events.as_mut().unwrap());
            events
                .events
                .iter_mut()
                .find(|event| event.id == 1)
                .unwrap()
                .source_start = beat;
            assert_eq!(
                compose(prepared(), &destination, tempo, &cancelled, |_| {
                    panic!("one ordinary source")
                })
                .unwrap_err()
                .0,
                "audio event exceeds its retained source clock"
            );
        }
    }
}

#[test]
fn canonical_musical_moves_preserve_the_gate_and_original_source_across_tempo_edits() {
    use crate::audio_transform::tests::{fixture, prepare, render};
    use hex_project::{AudioEventEdit, TrimEdge};

    let half = BeatTime::ONE.raw() / 2;
    for warped in [false, true] {
        let (mut editor, clip, media) = fixture(false);
        let track = editor.project().tracks()[0].id();
        for command in [
            Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }),
            Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 16_000,
            }),
            Command::from(hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            }),
        ] {
            editor.execute(command).unwrap();
        }
        if warped {
            let project = editor.project();
            let settings = default_audio_warp(
                project.clip(clip).unwrap(),
                project.tempo_map(),
                WarpMode::RePitch,
            )
            .unwrap();
            editor
                .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }))
                .unwrap();
        }
        let seam = BeatTime::from_raw(2 * BeatTime::ONE.raw() + half);
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: seam,
                tempo: Tempo::new(240_000_000).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: half },
            }))
            .unwrap();
        let original = editor.project().clone();
        let baseline = render(
            &prepare(&editor, &media, &AudioTransformPreparation::default()),
            0,
            28_000,
            57,
        );
        for (destination, from, to, stride, edge) in [
            (
                -(BeatTime::ONE.raw() as i64),
                8_000,
                12_000,
                1,
                TrimEdge::Left,
            ),
            ((3 * half) as i64, 24_000, 26_000, 2, TrimEdge::Right),
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::Place {
                        event: 1,
                        start: destination,
                    },
                }))
                .unwrap();
            let placed = editor.project().clone();
            let c = placed.clip(clip).unwrap();
            assert_eq!((c.start(), c.duration()), (16_000, 6_000));
            let event = c
                .audio_events()
                .events
                .into_iter()
                .find(|event| event.id == 1)
                .unwrap();
            assert_eq!(event.source_start, 0);
            let rendered = render(
                &prepare(&editor, &media, &AudioTransformPreparation::default()),
                0,
                28_000,
                7,
            );
            assert!(rendered[from..to].iter().all(|sample| *sample == [0.0; 2]));
            assert!(
                rendered[16_000..20_000]
                    .iter()
                    .all(|sample| *sample == [0.0; 2])
            );
            assert_eq!(&rendered[20_000..22_000], &baseline[20_000..22_000]);
            let change = Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: seam,
                tempo: Tempo::new(160_000_000).unwrap(),
            });
            let mut reference = Editor::new(original.clone(), 8).unwrap();
            reference.execute(change.clone()).unwrap();
            editor.execute(change).unwrap();
            let current = render(
                &prepare(&editor, &media, &AudioTransformPreparation::default()),
                0,
                28_000,
                101,
            );
            let expected = render(
                &prepare(&reference, &media, &AudioTransformPreparation::default()),
                0,
                28_000,
                57,
            );
            assert_eq!(&current[20_000..23_000], &expected[20_000..23_000]);
            assert!(
                current[16_000..20_000]
                    .iter()
                    .all(|sample| *sample == [0.0; 2])
            );
            assert!(editor.undo());
            assert_eq!(editor.project(), &placed);
            assert!(editor.undo());
            assert_eq!(editor.project(), &original);
            assert!(editor.redo());
            assert_eq!(editor.project(), &placed);
            let frame = if edge == TrimEdge::Left { from } else { to };
            editor
                .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                    clip,
                    edge,
                    frame: frame as u64,
                }))
                .unwrap();
            let revealed = render(
                &prepare(&editor, &media, &AudioTransformPreparation::default()),
                0,
                28_000,
                127,
            );
            for (index, sample) in revealed[from..to].iter().enumerate() {
                assert_eq!(*sample, baseline[16_000 + stride * index]);
            }
            assert_eq!(&revealed[20_000..22_000], &baseline[20_000..22_000]);
            assert!(editor.undo());
            assert!(editor.undo());
            assert_eq!(editor.project(), &original);
        }
    }
}

#[test]
fn unwarped_event_gain_borrows_source_without_scratch_allocation() {
    use crate::audio_transform::budget::Budget;
    use crate::audio_transform::tests::{fixture_at, prepare, render};
    use hex_project::AudioEventEdit;

    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let baseline = render(
        &prepare(&editor, &media, &AudioTransformPreparation::default()),
        0,
        24_000,
        256,
    );
    // Split into two events so compilation materializes via events::compose.
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 4_000 },
        }))
        .unwrap();
    let gain = ClipGain::new(-6_000).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain { event: 1, gain },
        }))
        .unwrap();
    let clip_ref = editor.project().clip(clip).unwrap();
    let output_bytes = clip_ref.duration() as usize * std::mem::size_of::<Frame>();
    // Budget fits only the final composed output buffer; allocating a redundant
    // scratch copy of the unwarped source would fail the retained-buffer limit.
    let transforms = AudioTransformPreparation {
        budget: Arc::new(Budget::new(output_bytes)),
        ..Default::default()
    };
    let compiled = prepare(&editor, &media, &transforms);
    let scaled = render(&compiled, 0, 24_000, 256);
    let factor = gain.linear();
    for (index, (&actual, &orig)) in scaled.iter().zip(&baseline).enumerate() {
        let expected_gain = if index < 4_000 { factor } else { 1.0 };
        for ch in 0..2 {
            assert!(
                (actual[ch] - orig[ch] * expected_gain).abs() <= 1e-6,
                "sample mismatch at frame {index} ch {ch}: actual={} expected={}",
                actual[ch],
                orig[ch] * expected_gain
            );
        }
    }
    // Verify the composed buffer itself is bit-identical to scaling source PCM.
    let asset = editor.project().asset(clip_ref.asset()).unwrap();
    let source = media.get(&clip_ref.asset()).unwrap();
    let prepared = transforms
        .prepare_audio_at_tempo(
            editor.project().tempo_map(),
            clip_ref.audio_edit().unwrap(),
            asset,
            source,
        )
        .unwrap();
    let start = clip_ref.source_offset() as usize;
    for (index, (&actual, &orig)) in prepared
        .frames()
        .iter()
        .zip(&source.frames()[start..start + prepared.frames().len()])
        .enumerate()
    {
        let expected_gain = if index < 4_000 { factor } else { 1.0 };
        assert_eq!(
            actual.map(f32::to_bits),
            [orig[0] * expected_gain, orig[1] * expected_gain].map(f32::to_bits),
            "prepared sample mismatch at frame {index}"
        );
    }
}

#[test]
fn uniform_event_gain_and_mute_compile_without_derived_pcm_or_resident_requirement() {
    use crate::audio_transform::budget::Budget;
    use crate::audio_transform::tests::{fixture_at, prepare, render};
    use crate::compile::PreparedAudioSourceRef;
    use crate::{StreamSourceKey, StreamedSourceMetadata};
    use hex_project::AudioEventEdit;

    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip,
            millidb: 4_126,
        }))
        .unwrap();
    let baseline = render(
        &prepare(&editor, &media, &AudioTransformPreparation::default()),
        0,
        8_000,
        256,
    );
    let event_gain = ClipGain::new(-6_000).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain {
                event: 1,
                gain: event_gain,
            },
        }))
        .unwrap();
    let clip_ref = editor.project().clip(clip).unwrap();
    assert!(
        !AudioTransformPreparation::clip_requires_resident_source(clip_ref),
        "uniform single-event gain must not force resident materialization"
    );

    // Zero derived PCM budget proves neither resident nor streamed compilation
    // allocates any derived audio buffer.
    let transforms = AudioTransformPreparation {
        budget: Arc::new(Budget::new(0)),
        ..Default::default()
    };
    let compiled = prepare(&editor, &media, &transforms);
    assert_eq!(transforms.retained_pcm_bytes(), 0);
    let scaled = render(&compiled, 0, 8_000, 256);
    let factor = event_gain.linear();
    for (index, (&actual, &orig)) in scaled.iter().zip(&baseline).enumerate() {
        for ch in 0..2 {
            assert!(
                (actual[ch] - orig[ch] * factor).abs() <= 1e-6,
                "resident uniform event gain mismatch at frame {index} ch {ch}"
            );
        }
    }

    // Streamed compilation stays streamed with combined clip * event linear gain.
    let asset = editor.project().asset(clip_ref.asset()).unwrap();
    let stream = Arc::new(
        StreamedSourceMetadata::new(
            StreamSourceKey::new(1, asset.id()),
            16_000,
            16_000,
            asset.source_frames(),
            asset.playback_frames(),
            asset.conversion_version(),
            [7u8; 32],
        )
        .unwrap(),
    );
    let streamed_clip = transforms
        .compile_clip(
            editor.project(),
            clip_ref,
            asset,
            PreparedAudioSourceRef::Streamed(&stream),
        )
        .unwrap()
        .expect("active uniform event must compile a streamed clip");
    assert!(streamed_clip.is_streamed());
    assert_eq!(transforms.retained_pcm_bytes(), 0);
    let expected_linear = clip_ref.gain().linear() * event_gain.linear();
    assert_eq!(
        streamed_clip.metadata.as_deref().map(|m| m.gain.to_bits()),
        Some(expected_linear.to_bits())
    );

    // Muting the only event compiles directly to None (silence) with zero PCM.
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetActive {
                events: vec![1],
                active: false,
            },
        }))
        .unwrap();
    let muted_ref = editor.project().clip(clip).unwrap();
    let muted_asset = editor.project().asset(muted_ref.asset()).unwrap();
    assert!(!AudioTransformPreparation::clip_requires_resident_source(
        muted_ref
    ));
    assert!(
        transforms
            .compile_clip(
                editor.project(),
                muted_ref,
                muted_asset,
                PreparedAudioSourceRef::Streamed(&stream),
            )
            .unwrap()
            .is_none()
    );
    assert!(
        render(&prepare(&editor, &media, &transforms), 0, 8_000, 128)
            .iter()
            .all(|sample| *sample == [0.0; 2])
    );

    // Splitting the gained event preserves both its amplitude and streaming.
    assert!(editor.undo());
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 4_000 },
        }))
        .unwrap();
    let split = editor.project().clip(clip).unwrap();
    assert!(!AudioTransformPreparation::clip_requires_resident_source(
        split
    ));
    assert_eq!(
        render(&prepare(&editor, &media, &transforms), 0, 8_000, 127),
        scaled
    );
    let streamed = transforms
        .compile_clip(
            editor.project(),
            split,
            editor.project().asset(split.asset()).unwrap(),
            PreparedAudioSourceRef::Streamed(&stream),
        )
        .unwrap()
        .unwrap();
    assert!(streamed.is_streamed());
    assert_eq!(streamed.metadata.unwrap().gain, expected_linear);
    assert_eq!(transforms.retained_pcm_bytes(), 0);

    // Differing gains still need per-event processing.
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain {
                event: 2,
                gain: ClipGain::UNITY,
            },
        }))
        .unwrap();
    assert!(AudioTransformPreparation::clip_requires_resident_source(
        editor.project().clip(clip).unwrap()
    ));
}

#[test]
fn uniform_event_gain_with_outer_and_legacy_frame_fades_stay_streamed_without_pcm() {
    use crate::audio_transform::budget::Budget;
    use crate::audio_transform::tests::{fixture_at, prepare, render};
    use crate::{StreamSourceKey, StreamedSourceMetadata};
    use hex_project::{AudioEventEdit, ClipFade};
    use std::collections::BTreeMap;

    struct Pages<'a> {
        key: StreamSourceKey,
        frames: &'a [crate::Frame],
    }
    impl crate::MediaPages for Pages<'_> {
        fn page(
            &mut self,
            key: StreamSourceKey,
            index: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            if key != self.key {
                return None;
            }
            let start = index as usize * crate::STREAM_PAGE_FRAMES;
            let end = (start + crate::STREAM_PAGE_FRAMES).min(self.frames.len());
            Some(crate::BorrowedMediaPage {
                page_index: index,
                frames: self.frames.get(start..end)?,
            })
        }
        fn request_page(&mut self, _: StreamSourceKey, _: u64) {
            panic!("fixture supplies every page")
        }
    }

    let (mut editor, clip, media) = fixture_at(16_000, 8_000, 0, 0, false);
    let baseline = render(
        &prepare(&editor, &media, &AudioTransformPreparation::default()),
        0,
        8_000,
        256,
    );
    let event_gain = ClipGain::new(-6_000).unwrap();
    let fade = ClipFade::new(8_000, 0, 1_200, 1_600)
        .unwrap()
        .with_shape(100, 200, 400, -350)
        .unwrap();

    // 1. EditAudioEvents(SetGain) -> SetClipFadeEnvelope (Outer frame fade)
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain {
                event: 1,
                gain: event_gain,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
        ))
        .unwrap();
    let clip_ref = editor.project().clip(clip).unwrap();
    assert_eq!(
        clip_ref.audio_edit().unwrap().domain.fade_clock,
        hex_project::AudioClipFadeClock::Outer
    );
    assert!(
        !AudioTransformPreparation::clip_requires_resident_source(clip_ref),
        "Outer frame fade over uniform event gain must stay streamed"
    );

    let transforms = AudioTransformPreparation {
        budget: Arc::new(Budget::new(0)),
        ..Default::default()
    };
    let asset = editor.project().asset(clip_ref.asset()).unwrap();
    let key = StreamSourceKey::new(1, asset.id());
    let stream = Arc::new(
        StreamedSourceMetadata::new(
            key,
            16_000,
            16_000,
            asset.source_frames(),
            asset.playback_frames(),
            asset.conversion_version(),
            [7u8; 32],
        )
        .unwrap(),
    );
    let sources = BTreeMap::from([(
        asset.id(),
        crate::compile::PreparedAudioSource::Streamed(Arc::clone(&stream)),
    )]);

    let verify_rendered = |editor: &Editor, expected_fade: ClipFade| {
        let project = editor.project();
        let compiled_resident = prepare(editor, &media, &transforms);
        let compiled_streamed =
            crate::compile::project_with_prepared_audio_sources(project, &sources, 1).unwrap();
        assert_eq!(transforms.retained_pcm_bytes(), 0);
        let resident_pcm = render(&compiled_resident, 0, 8_000, 127);
        let mut streamed_pcm = vec![[0.0; 2]; 8_000];
        let mut pages = Pages {
            key,
            frames: media[&asset.id()].frames(),
        };
        let mut renderer = crate::Renderer::new(&compiled_streamed);
        renderer.play();
        for chunk in streamed_pcm.chunks_mut(127) {
            renderer.render_with_pages(chunk, &mut pages).unwrap();
        }
        assert_eq!(streamed_pcm, resident_pcm);
        let factor = event_gain.linear();
        for (index, (&actual, &orig)) in streamed_pcm.iter().zip(&baseline).enumerate() {
            let expected_gain = expected_fade.gain_at(index as u64) * factor;
            for ch in 0..2 {
                assert!(
                    (actual[ch] - orig[ch] * expected_gain).abs() <= 1e-6,
                    "fade+event gain mismatch at frame {index} ch {ch}"
                );
            }
        }
    };
    verify_rendered(&editor, fade);

    // 2. Fade first (plain clip) -> EditAudioEvents(SetGain) (LegacyRoot frame fade)
    let (mut fade_first, clip2, _) = fixture_at(16_000, 8_000, 0, 0, false);
    fade_first
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip: clip2, fade },
        ))
        .unwrap();
    fade_first
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: clip2,
            operation: AudioEventEdit::SetGain {
                event: 1,
                gain: event_gain,
            },
        }))
        .unwrap();
    let clip2_ref = fade_first.project().clip(clip2).unwrap();
    assert_eq!(
        clip2_ref.audio_edit().unwrap().domain.fade_clock,
        hex_project::AudioClipFadeClock::LegacyRoot
    );
    assert!(
        !AudioTransformPreparation::clip_requires_resident_source(clip2_ref),
        "LegacyRoot frame fade over uniform event gain must stay streamed"
    );
    verify_rendered(&fade_first, fade);

    // 3. Cropped LegacyRoot frame fade (view_start > fade_start) stays streamed and matches exact segment.
    fade_first
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip: clip2,
            edge: hex_project::TrimEdge::Left,
            frame: 500,
        }))
        .unwrap();
    let trimmed = fade_first.project().clip(clip2).unwrap();
    assert!(!AudioTransformPreparation::clip_requires_resident_source(
        trimmed
    ));
    let compiled_trimmed =
        crate::compile::project_with_prepared_audio_sources(fade_first.project(), &sources, 1)
            .unwrap();
    let mut trimmed_pcm = vec![[0.0; 2]; 7_500];
    let mut pages = Pages {
        key,
        frames: media[&asset.id()].frames(),
    };
    let mut renderer = crate::Renderer::new(&compiled_trimmed);
    renderer.seek(500);
    renderer.play();
    for chunk in trimmed_pcm.chunks_mut(127) {
        renderer.render_with_pages(chunk, &mut pages).unwrap();
    }
    let factor = event_gain.linear();
    for (local, &actual) in trimmed_pcm.iter().enumerate() {
        let root_frame = 500 + local;
        let expected_gain = fade.gain_at(root_frame as u64) * factor;
        for ch in 0..2 {
            assert!(
                (actual[ch] - baseline[root_frame][ch] * expected_gain).abs() <= 1e-6,
                "cropped LegacyRoot fade mismatch at root frame {root_frame} ch {ch}"
            );
        }
    }

    // 4. Multi-stem project whose combined clip lengths exceed MAX_AUDIO_DOMAIN_FRAMES:
    //    uniform event gain + Outer frame fade must stay streamed on every stem
    //    so bounded source window preparation is never invoked.
    let stem_frames = hex_project::MAX_AUDIO_DOMAIN_FRAMES / 2 + 10_000;
    let mut multi_editor = Editor::new(hex_project::Project::new(44_100).unwrap(), 8).unwrap();
    for name in ["stem-a.wav", "stem-b.wav"] {
        let hex_project::Created::Imported {
            clip: stem_clip, ..
        } = multi_editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: name.into(),
                sample_rate: 44_100,
                frames: stem_frames,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        multi_editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip: stem_clip,
                operation: AudioEventEdit::SetGain {
                    event: 1,
                    gain: event_gain,
                },
            }))
            .unwrap();
        let stem_fade = ClipFade::new(stem_frames, 0, 44_100, 88_200).unwrap();
        multi_editor
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip: stem_clip,
                    fade: stem_fade,
                },
            ))
            .unwrap();
        assert!(
            !AudioTransformPreparation::clip_requires_resident_source(
                multi_editor.project().clip(stem_clip).unwrap()
            ),
            "file-backed stem {name} with uniform event gain and Outer frame fade must stay streamed"
        );
    }

    // 5. Musical-clock fade still requires resident preparation.
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
        ))
        .unwrap();
    assert!(
        AudioTransformPreparation::clip_requires_resident_source(
            editor.project().clip(clip).unwrap()
        ),
        "musical-clock fade must still require resident source"
    );
}
