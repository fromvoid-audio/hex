use super::*;
use hex_project::{AudioViewMode, AudioViewPlacement, ClipFade};
#[test]
fn reverse_frame_audio_uses_exact_finite_pcm_order_and_keeps_destination_fades() {
    for outer in [false, true] {
        let (mut editor, clip, media) = fixture(false);
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        // A real existing crop and Repeat phase exercise outer sequence reversal.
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
        let mut snapshot = editor.project().snapshot();
        let c = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        c.edit.as_mut().unwrap().view_start = 1_000;
        c.edit.as_mut().unwrap().view_end = 3_000;
        c.duration = 2_000;
        if outer {
            c.edit.as_mut().unwrap().placement = Some(AudioViewPlacement {
                mode: AudioViewMode::Repeat,
                outer_length: AudioDomainClock::Frames(5_200),
                cycle_phase: 500,
            });
            c.duration = 5_200;
        }
        c.fade = ClipFade::neutral(c.duration).unwrap();
        editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
        let context = AudioTransformPreparation::default();
        let before = prepare(&editor, &media, &context);
        let length = editor.project().clip(clip).unwrap().duration() as usize;
        let original = render(&before, 0, length, 127);
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        let after = prepare(&editor, &media, &context);
        let expected = original.into_iter().rev().collect::<Vec<_>>();
        for block in [1, 127, 257] {
            assert_eq!(render(&after, 0, length, block), expected);
        }
        assert_eq!(render(&after, 73, 201, 31), expected[73..274]);
        assert!(
            after.arrangement().tracks()[0].clips[0]
                .audio
                .as_ref()
                .unwrap()
                .frames()
                .iter()
                .any(|f| f[0] != 0.0)
        );
        // New fade settings remain ordinary destination-side controls.
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 300,
                fade_out: 500,
            }))
            .unwrap();
        let faded = prepare(&editor, &media, &context);
        let actual = render(&faded, 0, length, 127);
        let domain = &editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain;
        if !outer {
            for i in 0..length {
                let gain = domain.fade.gain_at(i as u64);
                assert_eq!(actual[i], [expected[i][0] * gain, expected[i][1] * gain]);
            }
        }
    }
}

#[test]
fn reverse_musical_audio_reflects_beats_across_tempo_seams_and_keeps_live_warp() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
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
    let mut snapshot = editor.project().snapshot();
    snapshot.tempo_points = vec![
        hex_project::TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
        hex_project::TempoPoint::new(
            BeatTime::from_ratio(1, 2).unwrap(),
            Tempo::new(60_000_000).unwrap(),
        ),
    ];
    // Reproject through the canonical tempo command rather than stale frame caches.
    let points = snapshot.tempo_points;
    for point in points {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: point.beat(),
                tempo: point.tempo(),
            }))
            .unwrap();
    }
    let duration = editor.project().clip(clip).unwrap().duration();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: ClipFade::neutral(duration).unwrap(),
            },
        ))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let before = prepare(&editor, &media, &context);
    let c = editor.project().clip(clip).unwrap();
    let length = c.duration() as usize;
    let original = render(&before, c.start(), length, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let after = prepare(&editor, &media, &context);
    let table = after.arrangement().audio_clip_views()[0]
        .event_source_occurrences
        .as_ref()
        .expect("directed waveform needs the neutral base sources used by playback");
    let read = table.directed().unwrap();
    assert_eq!(read.base(), 0..12_000);
    assert_eq!(read.read_resampler(), hex_project::WarpResampler::V2);
    assert_eq!(table.reads()[0].source.source_frames(), 12_000);
    assert_eq!(read.spans()[0].destination(), 0..12_000);
    let reflected = original.iter().rev().copied().collect::<Vec<_>>();
    let q = 1_i128 << 32;
    let map = hex_warp::TimeMap::new(
        vec![
            hex_warp::MapSegment {
                output_start: 0,
                output_end: 4_000,
                source_start_q32: 0,
                source_end_q32: 8_000 * q,
            },
            hex_warp::MapSegment {
                output_start: 4_000,
                output_end: 12_000,
                source_start_q32: 8_000 * q,
                source_end_q32: 12_000 * q,
            },
        ],
        length,
    )
    .unwrap();
    for frame in [0, 1, 3_999, 4_000, 4_001, 11_999] {
        assert_eq!(
            read.position_q32(frame).unwrap(),
            Some(11_999 * q - map.position_q32(i128::from(frame)).unwrap())
        );
    }
    assert!(read.position_q32(12_000).unwrap().is_none());
    // A new directed view reads with the current v2 law.
    let oracle = hex_warp::render_with_resampler(
        &hex_warp::Request {
            attacks: &[],
            input: hex_warp::Input {
                frames: &reflected,
                sample_rate: 16_000,
                region_start: 0,
                region_length: reflected.len() as u64,
                phase: 0,
                looping: false,
                envelope: &[],
            },
            map: &map,
            output_frames: length,
            pitch_cents: 0,
            mode: hex_warp::Mode::RePitch,
        },
        hex_warp::Resampler::V2,
        &mut || false,
    )
    .unwrap()
    .frames;
    assert_eq!(render(&after, 0, length, 257), oracle);
    assert_ne!(oracle, original.iter().rev().copied().collect::<Vec<_>>());
    let mut cropped = Editor::new(editor.project().clone(), 8).unwrap();
    cropped
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    let cropped_view = prepare(&cropped, &media, &context);
    let cropped_map = cropped_view.arrangement().audio_clip_views()[0]
        .event_source_occurrences
        .as_ref()
        .unwrap()
        .directed()
        .unwrap();
    let row = cropped.project().clip(clip).unwrap();
    let end = row.start() + row.duration();
    assert_eq!(
        render(&cropped_view, row.start(), row.duration() as usize, 79),
        oracle[row.start() as usize..end as usize]
    );
    assert!(cropped_map.position_q32(row.start() - 1).unwrap().is_none());
    for frame in [row.start(), 4_000, end - 1] {
        assert_eq!(
            cropped_map.position_q32(frame).unwrap(),
            read.position_q32(frame).unwrap()
        );
    }
    assert_eq!(
        cropped_map
            .source_ranges(999..1_003)
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        vec![(1_000..1_003, 9_995..10_000)],
    );
    assert_eq!(
        cropped_map
            .source_ranges(4_001..4_002)
            .next()
            .unwrap()
            .unwrap(),
        (4_001..4_002, 3_998..4_000),
        "a fractional read after the tempo seam bounds both neighboring source frames",
    );
    let mut faded = Editor::new(editor.project().clone(), 8).unwrap();
    faded
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: ClipFade::new(duration, 0, 741, 1_283).unwrap(),
            },
        ))
        .unwrap();
    let faded_view = prepare(&faded, &media, &context);
    assert!(Arc::ptr_eq(
        table,
        faded_view.arrangement().audio_clip_views()[0]
            .event_source_occurrences
            .as_ref()
            .unwrap()
    ));
    let uncached = prepare(&faded, &media, &isolated(64 * 1024 * 1024, 0, 0));
    assert!(
        uncached.arrangement().audio_clip_views()[0]
            .event_source_occurrences
            .is_none()
    );
    assert_eq!(
        render(&uncached, 0, length, 127),
        render(&faded_view, 0, length, 127)
    );
    let settings = editor
        .project()
        .clip(clip)
        .unwrap()
        .audio_edit()
        .unwrap()
        .domain
        .warp
        .clone();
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
    let quieter = render(&prepare(&editor, &media, &context), 0, length, 127);
    for (actual, previous) in quieter.iter().zip(&oracle) {
        assert_eq!(*actual, [previous[0] * 0.5, previous[1] * 0.5]);
    }
    assert_eq!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp,
        settings
    );
}

#[test]
fn reverse_trim_split_move_and_retained_source_extension_preserve_content() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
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
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: 3_000,
        }))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let original = render(&prepare(&editor, &media, &context), 1_000, 2_000, 127);
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: 3_500,
        }))
        .unwrap();
    let extension = render(&prepare(&editor, &media, &context), 1_000, 2_500, 127);
    assert_eq!(
        &extension[..2_000],
        original.iter().rev().copied().collect::<Vec<_>>()
    );
    let source = media.values().next().unwrap();
    assert_eq!(
        &extension[2_000..],
        source.frames()[500..1_000]
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_300,
        }))
        .unwrap();
    let cropped = render(&prepare(&editor, &media, &context), 1_300, 2_200, 127);
    assert_eq!(cropped, extension[300..]);
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 0,
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 2_200, 127),
        cropped
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 731,
        }))
        .unwrap();
    assert_eq!(
        render(&prepare(&editor, &media, &context), 0, 2_200, 127),
        cropped
    );
}

#[test]
fn reverse_finite_midi_keeps_occurrence_identity_and_static_resident_gate_agreement() {
    let b = |n| BeatTime::from_quarters(n).unwrap();
    let mut editor = Editor::new(Project::new(16_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: b(1),
            length: b(12),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: b(8),
            source_start: b(1),
            loop_start: b(2),
            loop_end: b(5),
            looping: true,
            length: b(12),
        }))
        .unwrap();
    for (start, duration, pitch, channel, velocity) in [(1, 2, 60, 3, 91), (4, 1, 65, 7, 73)] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: b(start),
                duration: b(duration),
                pitch,
                channel,
                velocity,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: b(4),
            tempo: Tempo::new(90_000_000).unwrap(),
        }))
        .unwrap();
    let original = editor.project().midi_clip(clip).unwrap().clone();
    let mut expected = Vec::new();
    for note in original.notes() {
        for occurrence in original
            .source_playback()
            .unwrap()
            .note_occurrences(note.start(), note.duration())
            .unwrap()
            .iter()
        {
            let end = original.length().raw() - occurrence.timeline_start().raw();
            let start = end - occurrence.gate_duration().raw();
            for (raw, kind) in [
                (start, crate::midi_compile::MidiEventKind::NoteOn),
                (end, crate::midi_compile::MidiEventKind::NoteOff),
            ] {
                expected.push((
                    editor
                        .project()
                        .tempo_map()
                        .beat_to_frame(BeatTime::from_raw(original.start().raw() + raw))
                        .unwrap(),
                    kind,
                    note.id(),
                    occurrence.iteration(),
                    note.pitch(),
                    note.channel(),
                    note.velocity(),
                ));
            }
        }
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let changed = editor.project().midi_clip(clip).unwrap();
    assert_eq!(changed.source_identity(), original.source_identity());
    assert_eq!(changed.notes(), original.notes());
    let events = crate::midi_compile::midi_events(editor.project()).unwrap();
    assert_eq!(events.len(), expected.len());
    for event in events {
        assert!(expected.contains(&(
            event.frame,
            event.kind,
            event.note,
            event.iteration,
            event.pitch,
            event.channel,
            event.velocity
        )));
    }
    let revision = prepare(
        &editor,
        &BTreeMap::new(),
        &AudioTransformPreparation::default(),
    );
    let length = editor.project().tempo_map().beat_to_frame(b(13)).unwrap() as usize + 257;
    let ordinary = render(&revision, 0, length, 257);
    assert!(ordinary.iter().flatten().any(|s| s.abs() > 0.01));
    let mut resident =
        crate::playback::Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    resident.apply(crate::playback::PlaybackCommand::Play);
    let mut actual = vec![[0.0; 2]; length];
    for block in actual.chunks_mut(127) {
        resident.render(block).unwrap();
    }
    assert_eq!(actual, ordinary);
}

#[test]
fn reverse_musical_compression_filters_aliases_and_preserves_passband_tone() {
    for tone in [false, true] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "filter witness".into(),
                path: "original.wav".into(),
                sample_rate: 48_000,
                frames: 36_000,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::from_ratio(1, 2).unwrap(),
                tempo: Tempo::new(60_000_000).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                },
            ))
            .unwrap();
        assert_eq!(editor.project().clip(clip).unwrap().duration(), 36_000);
        let frames = (0..36_000)
            .map(|i| {
                let x = if tone {
                    0.25 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin()
                } else if i % 2 == 0 {
                    1.0
                } else {
                    -1.0
                };
                [x, x]
            })
            .collect();
        let media = BTreeMap::from([(asset, Audio::new(48_000, frames).unwrap())]);
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        let actual = render(
            &prepare(&editor, &media, &AudioTransformPreparation::default()),
            0,
            36_000,
            257,
        );
        // The first half beat compresses 24000 source frames into 12000 output
        // frames. Unfiltered decimation turns alternating Nyquist samples into
        // DC; a 1kHz passband tone must survive as a 2kHz tone instead of silence.
        let interior = &actual[1_000..11_000];
        let rms = (interior
            .iter()
            .map(|f| f64::from(f[0]).powi(2))
            .sum::<f64>()
            / interior.len() as f64)
            .sqrt();
        if tone {
            assert!((0.15..0.20).contains(&rms), "passband rms {rms}");
            let crossings = interior
                .windows(2)
                .filter(|p| p[0][0] <= 0.0 && p[1][0] > 0.0)
                .count();
            assert!(
                (415..=419).contains(&crossings),
                "2khz passband crossing count {crossings}"
            );
        } else {
            assert!(
                rms < 0.01,
                "compressed nyquist signal aliases into rms {rms}"
            );
        }
    }
}

#[test]
fn directed_audio_retains_live_warp_bpm_loop_and_anchor_edits() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: 6_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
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
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSampleBpm {
                clip,
                tempo: Tempo::new(100_000_000).unwrap(),
            },
        ))
        .unwrap();
    let end = editor.project().clip(clip).unwrap().start()
        + editor.project().clip(clip).unwrap().duration() * 2;
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: end,
                },
            },
        ))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let c = editor.project().clip(clip).unwrap();
    assert!(
        c.audio_edit()
            .unwrap()
            .content_view
            .unwrap()
            .window
            .reversed
    );
    assert!(
        render(
            &prepare(&editor, &media, &context),
            c.start(),
            c.duration() as usize,
            127
        )
        .iter()
        .flatten()
        .any(|s| s.abs() > 0.01)
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: None,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: false,
            },
        ))
        .unwrap();
    let c = editor.project().clip(clip).unwrap();
    assert!(matches!(
        c.audio_edit().unwrap().domain.clock,
        AudioDomainClock::Frames(_)
    ));
    assert!(
        render(
            &prepare(&editor, &media, &context),
            c.start(),
            c.duration() as usize,
            257
        )
        .iter()
        .flatten()
        .any(|s| s.abs() > 0.01)
    );
    let before = editor.project().snapshot();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn directed_audio_refuses_unsupported_tempo_ratio_before_warming_pcm() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: Tempo::new(1_000_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_ratio(1, 2).unwrap(),
            tempo: Tempo::new(1_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 8);
    let result = crate::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &media,
        Arc::new(crate::SineTable::new()),
        None,
        &context,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().0.contains("1/8..8"));
    assert_eq!(context.retained_pcm_bytes(), 0);
}

#[test]
fn reverse_musical_repeat_filter_uses_neighbor_occurrences_at_internal_joins() {
    let (mut editor, clip, mut media) = fixture(true);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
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
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(2 * BeatTime::ONE.raw()),
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let c = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = c.edit.as_mut().unwrap();
    edit.view_start = 0;
    edit.view_end = BeatTime::ONE.raw();
    edit.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Beats(BeatTime::from_raw(4 * BeatTime::ONE.raw())),
        cycle_phase: 0,
    });
    c.duration = 48_000;
    c.fade = ClipFade::neutral(c.duration).unwrap();
    let asset = *media.keys().next().unwrap();
    media.insert(asset, Audio::new(16_000, vec![[0.25; 2]; 8_000]).unwrap());
    editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let context = AudioTransformPreparation::default();
    let actual = render(&prepare(&editor, &media, &context), 0, 48_000, 127);
    // Two reflected one-beat cycles occupy the faster first two beats. Their
    // join is continuous content, not a zero-padded root boundary.
    for join in [8_000] {
        for (offset, frame) in actual[join - 24..join + 24].iter().enumerate() {
            assert!(
                (frame[0] - 0.25).abs() < 0.0001,
                "join {join} offset {offset}: {}",
                frame[0]
            );
        }
    }

    // A migrated root-clock envelope starts again at each forward cycle,
    // even though Arrangement reads the base content in the other direction.
    let mut snapshot = editor.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let domain = Arc::make_mut(&mut row.edit.as_mut().unwrap().domain);
    let fade = ClipFade::new(8_000, 0, 3_000, 1_000).unwrap();
    domain.fade = fade;
    domain.fade_start = 0;
    domain.fade_clock = hex_project::AudioClipFadeClock::LegacyRoot;
    domain.fade_projection = Some(hex_project::AudioFadeProjection {
        tempo: hex_project::TempoMap::constant(16_000, Tempo::DEFAULT).unwrap(),
        origin_beat_raw: 0,
        local_start_raw: 0,
    });
    let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    let project = editor.project();
    let clip = project.clip(clip).unwrap();
    let prepared = prepare(&editor, &media, &context);
    let read = &prepared.arrangement().audio_clip_views()[0]
        .event_source_occurrences
        .as_ref()
        .unwrap()
        .reads()[0];
    let mut envelope = crate::audio_transform::DirectedMusicalDestinationFade::new(
        clip,
        project.tempo_map(),
        read.source.musical_clock().unwrap(),
    )
    .unwrap();
    let faded = render(&prepared, 0, 48_000, 79);
    for frame in [
        0_u64, 1, 2_999, 7_999, 8_000, 13_251, 15_999, 16_000, 31_999, 32_000, 47_999,
    ] {
        let cycle_age = if frame < 16_000 {
            frame % 8_000
        } else {
            ((frame - 16_000) % 16_000).div_ceil(2)
        };
        let expected_gain = fade.gain_at(cycle_age);
        assert_eq!(
            envelope.gain_at(frame).unwrap(),
            expected_gain,
            "frame {frame}"
        );
        assert_eq!(
            faded[frame as usize],
            actual[frame as usize].map(|sample| sample * expected_gain)
        );
    }
}

#[test]
fn reversed_edited_repeat_keeps_pcm_when_musical_placement_is_disabled() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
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
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: hex_project::AudioEventEdit::Split {
                at: BeatTime::ONE.raw() / 2,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_ratio(1, 2).unwrap(),
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let duration = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_ratio(2, 1).unwrap())
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let c = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    c.edit.as_mut().unwrap().placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Beats(BeatTime::from_ratio(2, 1).unwrap()),
        cycle_phase: BeatTime::ONE.raw() / 4,
    });
    c.duration = duration;
    c.fade = ClipFade::neutral(duration).unwrap();
    editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 2_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: None,
        }))
        .unwrap();
    let before = editor.project().snapshot();
    let c = editor.project().clip(clip).unwrap();
    let bounds = (c.start(), c.duration());
    let edit = c.audio_edit().unwrap();
    let origin = edit.processing_origin().unwrap();
    let content = edit.content_view;
    let context = AudioTransformPreparation::default();
    let pcm = render(
        &prepare(&editor, &media, &context),
        bounds.0,
        bounds.1 as usize,
        127,
    );
    assert!(pcm.iter().flatten().any(|sample| sample.abs() > 0.01));
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: false,
            },
        ))
        .unwrap();
    let frozen = editor.project().snapshot();
    let c = editor.project().clip(clip).unwrap();
    assert_eq!((c.start(), c.duration()), bounds);
    assert_eq!(c.audio_edit().unwrap().content_view, content);
    assert_eq!(c.audio_edit().unwrap().processing_origin().unwrap(), origin);
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            bounds.0,
            bounds.1 as usize,
            257
        ),
        pcm
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), frozen);
    // Global tempo changes retain musical starts even for unwarped audio,
    // while the frozen processing clock preserves duration and relative PCM.
    let onset = editor
        .project()
        .tempo_map()
        .frame_to_beat(bounds.0)
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(143_000_000).unwrap(),
        }))
        .unwrap();
    let c = editor.project().clip(clip).unwrap();
    assert_eq!(
        c.start(),
        editor.project().tempo_map().beat_to_frame(onset).unwrap()
    );
    assert_eq!(c.duration(), bounds.1);
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            c.start(),
            bounds.1 as usize,
            31
        ),
        pcm
    );
}

#[test]
fn plain_reverse_streamed_edit_matches_resident_and_refuses_unsupported_processing() {
    struct Pages<'a> {
        key: crate::StreamSourceKey,
        frames: &'a [crate::Frame],
    }
    impl crate::MediaPages for Pages<'_> {
        fn page(
            &mut self,
            key: crate::StreamSourceKey,
            index: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            if key != self.key {
                return None;
            }
            let first = usize::try_from(index)
                .ok()?
                .checked_mul(crate::STREAM_PAGE_FRAMES)?;
            let last = first
                .checked_add(crate::STREAM_PAGE_FRAMES)?
                .min(self.frames.len());
            Some(crate::BorrowedMediaPage {
                page_index: index,
                frames: self.frames.get(first..last)?,
            })
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            panic!("all fixture pages are available")
        }
    }
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: 7_000,
        }))
        .unwrap();
    let asset = editor.project().clip(clip).unwrap().asset();
    let key = crate::StreamSourceKey::new(1, asset);
    let metadata = Arc::new(
        crate::StreamedSourceMetadata::new(
            key,
            16_000,
            16_000,
            8_000,
            8_000,
            hex_project::IDENTITY_CONVERSION,
            [7; 32],
        )
        .unwrap(),
    );
    let sources = BTreeMap::from([(
        asset,
        crate::compile::PreparedAudioSource::Streamed(metadata),
    )]);
    editor
        .execute_prepared(
            Command::from(hex_project::ClipCommand::ReverseClips(vec![clip])),
            |candidate| crate::compile::project_with_prepared_audio_sources(candidate, &sources, 1),
        )
        .unwrap();
    assert!(!AudioTransformPreparation::clip_requires_resident_source(
        editor.project().clip(clip).unwrap()
    ));
    let streamed =
        crate::compile::project_with_prepared_audio_sources(editor.project(), &sources, 1).unwrap();
    let resident = crate::compile::project(editor.project(), &media).unwrap();
    for block in [1, 127, 512] {
        let mut pages = Pages {
            key,
            frames: media[&asset].frames(),
        };
        let mut a = crate::Renderer::new(&streamed);
        let mut b = crate::Renderer::new(&resident);
        a.seek(993);
        b.seek(993);
        a.play();
        b.play();
        let mut actual = vec![[0.0; 2]; 6_014];
        let mut expected = actual.clone();
        for (a_chunk, b_chunk) in actual.chunks_mut(block).zip(expected.chunks_mut(block)) {
            a.render_with_pages(a_chunk, &mut pages).unwrap();
            b.render(b_chunk).unwrap();
        }
        assert_eq!(actual, expected);
    }
    let before = editor.project().snapshot();
    for command in [
        Command::from(hex_project::ClipCommand::SetAudioClipPitch { clip, cents: 100 }),
        Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 10,
            fade_out: 10,
        }),
        Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }),
    ] {
        assert!(
            editor
                .execute_prepared(command, |candidate| {
                    crate::compile::project_with_prepared_audio_sources(candidate, &sources, 1)
                })
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
    }
    assert!(editor.undo());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn plain_reverse_crop_of_long_stream_reads_only_bounded_pages() {
    struct Pages {
        key: crate::StreamSourceKey,
        frames: Box<[crate::Frame; crate::STREAM_PAGE_FRAMES]>,
    }
    impl crate::MediaPages for Pages {
        fn page(
            &mut self,
            key: crate::StreamSourceKey,
            index: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            if key != self.key {
                return None;
            }
            let first = index.checked_mul(crate::STREAM_PAGE_FRAMES as u64)?;
            if first >= 20_000_000 {
                return None;
            }
            let length = (20_000_000 - first).min(crate::STREAM_PAGE_FRAMES as u64) as usize;
            for (offset, frame) in self.frames.iter_mut().take(length).enumerate() {
                let value = ((first + offset as u64) % 1_024) as f32;
                *frame = [value, -value];
            }
            Some(crate::BorrowedMediaPage {
                page_index: index,
                frames: &self.frames[..length],
            })
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            panic!("fixture supplies each page")
        }
    }
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "long source".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: 20_000_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let mut full = Editor::new(editor.project().clone(), 8).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 19_992_000,
        }))
        .unwrap();
    let key = crate::StreamSourceKey::new(3, asset);
    let source = Arc::new(
        crate::StreamedSourceMetadata::new(
            key,
            48_000,
            48_000,
            20_000_000,
            20_000_000,
            hex_project::IDENTITY_CONVERSION,
            [3; 32],
        )
        .unwrap(),
    );
    let sources = BTreeMap::from([(asset, crate::compile::PreparedAudioSource::Streamed(source))]);
    let (_, compiled) = editor
        .execute_prepared(
            Command::from(hex_project::ClipCommand::ReverseClips(vec![clip])),
            |candidate| crate::compile::project_with_prepared_audio_sources(candidate, &sources, 3),
        )
        .unwrap();
    assert!(compiled.contains_streamed_sources());
    let mut pages = Pages {
        key,
        frames: Box::new([[0.0; 2]; crate::STREAM_PAGE_FRAMES]),
    };
    let mut renderer = crate::Renderer::new(&compiled);
    renderer.seek(19_992_000);
    renderer.play();
    let mut output = vec![[0.0; 2]; 8_000];
    for chunk in output.chunks_mut(127) {
        renderer.render_with_pages(chunk, &mut pages).unwrap();
    }
    for (offset, frame) in output.iter().enumerate() {
        let value = ((19_999_999 - offset as u64) % 1_024) as f32;
        assert_eq!(*frame, [value, -value]);
    }
    let (_, compiled) = full
        .execute_prepared(
            Command::from(hex_project::ClipCommand::ReverseClips(vec![clip])),
            |candidate| crate::compile::project_with_prepared_audio_sources(candidate, &sources, 3),
        )
        .unwrap();
    assert!(compiled.contains_streamed_sources());
    for start in [0, 8_170, 19_999_000] {
        let mut renderer = crate::Renderer::new(&compiled);
        renderer.seek(start);
        renderer.play();
        let mut output = [[0.0; 2]; 512];
        for chunk in output.chunks_mut(127) {
            renderer.render_with_pages(chunk, &mut pages).unwrap();
        }
        for (offset, frame) in output.iter().enumerate() {
            let value = ((19_999_999 - start - offset as u64) % 1_024) as f32;
            assert_eq!(*frame, [value, -value]);
        }
    }
}

#[test]
fn directed_frame_crop_reflects_events_with_one_forward_outer_fade() {
    use hex_project::{AudioEventEdit, AudioEventFade, TrimEdge};

    const START: u64 = 1_000;
    const PERIOD: u64 = 2_000;
    const PHASE: u64 = 500;
    const LENGTH: u64 = 5_200;
    const CROP: u64 = 650;

    let (mut editor, id, media) = fixture(false);
    let event = AudioEventFade::new(0, ClipFade::new(8_000, 0, 2_900, 1_600).unwrap()).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: id,
            operation: AudioEventEdit::SetFade {
                event: 1,
                fade: Some(event),
            },
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    row.duration = LENGTH;
    row.fade = ClipFade::neutral(LENGTH).unwrap();
    let edit = row.edit.as_mut().unwrap();
    edit.view_start = START;
    edit.view_end = START + PERIOD;
    edit.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Frames(LENGTH),
        cycle_phase: PHASE,
    });
    let fade = ClipFade::new(LENGTH, 0, 1_600, 1_200).unwrap();
    Arc::make_mut(&mut edit.domain).fade = ClipFade::new(8_000, 0, 1_600, 1_200)
        .unwrap()
        .with_shape(0, 8_000 - LENGTH, 0, 0)
        .unwrap();

    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            id,
        ])))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip: id,
            edge: TrimEdge::Left,
            frame: CROP,
        }))
        .unwrap();
    let project = editor.project();
    let clip = project.clip(id).unwrap();
    assert_eq!((clip.start(), clip.duration()), (CROP, LENGTH - CROP));
    let audio = &media[&clip.asset()];
    let context = AudioTransformPreparation::default();
    let prepare = |authored: ClipFade| {
        // Model a retained crop of the prospective Outer shape before project
        // admission is available. The Frame slot is in the cropped clip clock.
        let slot = authored.with_offset(CROP, clip.duration()).unwrap();
        let mut edit = clip.audio_edit().unwrap().clone();
        let domain = Arc::make_mut(&mut edit.domain);
        domain.fade_clock = hex_project::AudioClipFadeClock::Outer;
        domain.fade = slot;
        context
            .compile_content_with_outer_fade(
                project.tempo_map(),
                clip,
                &edit,
                project.asset(clip.asset()).unwrap(),
                PreparedAudioSourceRef::Resident(audio),
                Some(OuterPlaybackFade::Frame(slot)),
            )
            .unwrap()
    };
    let prepared = prepare(fade);
    let changed = prepare(ClipFade::new(LENGTH, 0, 1_300, 2_000).unwrap());
    assert!(
        prepared
            .audio
            .as_ref()
            .unwrap()
            .shares_pcm_with(changed.audio.as_ref().unwrap())
    );
    assert_ne!(
        prepared.metadata.as_ref().unwrap().fade,
        changed.metadata.as_ref().unwrap().fade
    );
    let output = crate::Project::new(
        project.sample_rate(),
        vec![crate::Track::new(vec![prepared], 1.0, false).unwrap()],
    )
    .unwrap();
    for block in [1, 127, 256] {
        let mut renderer = crate::Renderer::new(&output);
        renderer.seek(CROP);
        renderer.play();
        let mut pcm = vec![[0.0; 2]; (LENGTH - CROP) as usize];
        for part in pcm.chunks_mut(block) {
            renderer.render(part).unwrap();
        }
        for (local, actual) in pcm.into_iter().enumerate() {
            let elapsed = CROP + local as u64;
            let source = START + (PHASE + LENGTH - 1 - elapsed) % PERIOD;
            let expected = audio.frames()[source as usize]
                .map(|sample| (sample * event.shape().gain_at(source)) * fade.gain_at(elapsed));
            assert_eq!(actual, expected, "frame {elapsed}, block {block}");
        }
    }
}

#[test]
fn musical_repeat_outer_fade_clears_repeat_metadata_on_miss_and_hit() {
    let (mut editor, clip, media) = fixture(false);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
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
    let mut snapshot = editor.project().snapshot();
    let c = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = c.edit.as_mut().unwrap();
    edit.view_start = 0;
    edit.view_end = BeatTime::ONE.raw();
    edit.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Beats(BeatTime::from_raw(4 * BeatTime::ONE.raw())),
        cycle_phase: 0,
    });
    // Constant 120 BPM at 16 kHz -> 1 beat = 8_000 frames, 4 beats = 32_000 frames.
    c.duration = 32_000;
    c.fade = ClipFade::new(32_000, 0, 0, 0).unwrap();
    let project = Project::from_snapshot(snapshot).unwrap();
    let project_clip = project.clip(clip).unwrap();
    let edit = project_clip.audio_edit().unwrap();
    let asset = project.asset(project_clip.asset()).unwrap();
    let tempo_map = project.tempo_map();
    let projected = project_clip
        .projected_outer_fade_preview(tempo_map, ClipFade::new(32_000, 0, 4_000, 4_000).unwrap())
        .unwrap();

    let _ = media;
    let root_audio = Audio::new(16_000, vec![[0.5; 2]; 8_000]).unwrap();
    let repeat = crate::MusicalRepeat {
        cycle_ticks: BeatTime::ONE.raw(),
        phase_ticks: 0,
        first_read_ticks: 0,
        displacement: 0,
        frame_factor: 16_000_u128 * 60 * 1_000_000,
        micro_bpm: 120_000_000,
        first_root_start: 0,
        cycle_root_start: 0,
        cycle_root_end: 8_000,
    };
    assert_eq!(repeat.dest_start(0, 1), Some(8_000));
    let raw_clip = crate::Clip::new(root_audio, 0, 32_000, true)
        .unwrap()
        .with_musical_repeat(repeat)
        .unwrap();

    let context = AudioTransformPreparation::default();
    let fade = OuterPlaybackFade::Musical {
        projected: &projected,
        cache: Some(
            crate::audio_transform::instance_fade::MusicalOuterFadeCache {
                tempo_map,
                edit,
                asset,
            },
        ),
    };
    for (pass, expect_hit) in [("cache-miss", false), ("cache-hit", true)] {
        let hits_before = context.cache_hits();
        let baked = context
            .finish_outer_fade(raw_clip.clone(), Some(fade))
            .unwrap();
        if expect_hit {
            assert!(
                context.cache_hits() > hits_before,
                "{pass}: expected musical outer fade cache hit"
            );
        }
        assert!(
            baked
                .metadata
                .as_deref()
                .is_none_or(|meta| meta.musical_repeat.is_none()),
            "{pass}: baked musical outer fade must clear metadata.musical_repeat"
        );
        let output = crate::Project::new(
            project.sample_rate(),
            vec![crate::Track::new(vec![baked], 1.0, false).unwrap()],
        )
        .unwrap();
        let mut renderer = crate::Renderer::new(&output);
        renderer.seek(0);
        renderer.play();
        let mut pcm = vec![[0.0; 2]; 32_000];
        for part in pcm.chunks_mut(256) {
            renderer.render(part).unwrap();
        }
        // Start of beat 0 fades in from ~0.
        assert!(
            pcm[0][0].abs() < 0.01,
            "{pass}: expected fade-in start near 0, got {}",
            pcm[0][0]
        );
        // Start of beat 1 (frame 8_000) must stay at full 0.5 amplitude (NOT re-loop fade-in!).
        assert!(
            (pcm[8_000][0] - 0.5).abs() < 0.02,
            "{pass}: expected beat 1 onset at full amplitude 0.5, got {}",
            pcm[8_000][0]
        );
        // End of beat 3 (frame 31_999) must fade out to ~0 (NOT stay flat at 0.5!).
        assert!(
            pcm[31_999][0].abs() < 0.01,
            "{pass}: expected fade-out end near 0, got {}",
            pcm[31_999][0]
        );
    }
}

#[test]
fn long_directed_repeat_keeps_outer_fade_and_reverse_phase() {
    use hex_project::{AudioViewResizeOperation, ClipCommand, TrackCommand};
    for warped in [false, true] {
        let (mut editor, clip, media) = fixture_at(16_000, 8_000, 220, 220, false);
        if warped {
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
        }
        let end = 80_000_000;
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::RepeatOuterEnd { project_frame: end },
            }))
            .unwrap();
        editor
            .execute(Command::from(ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let context = isolated(2 * 1024 * 1024, 1024 * 1024, 8);
        let prepared = prepare(&editor, &media, &context);
        let frames =
            crate::audio_preparation::transformed::prepared_pcm_frames(editor.project()).unwrap();
        assert!(frames < 100_000);
        assert_eq!(
            frames,
            prepared.arrangement().audio_clip_views()[0]
                .audio
                .frames()
                .len() as u64
        );
        let fade = editor
            .project()
            .clip(clip)
            .unwrap()
            .projected_outer_fade(editor.project().tempo_map())
            .unwrap()
            .unwrap();
        let source = media.values().next().unwrap().frames();
        for start in [0, 39_999_872, end - 256] {
            for (i, sample) in render(&prepared, start, 256, 31).iter().enumerate() {
                let frame = start + i as u64;
                assert_eq!(
                    *sample,
                    source[((end - frame - 1) % 8000) as usize]
                        .map(|v| v * fade.gain_at(frame).unwrap())
                );
            }
        }
        // A migrated envelope runs forwards on each cycle, independently
        // of the reflected audio. Test a late seam without expanding the clip.
        let mut snapshot = editor.project().snapshot();
        let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        let domain = Arc::make_mut(&mut row.edit.as_mut().unwrap().domain);
        let legacy = ClipFade::new(8_000, 0, 3_000, 1_000).unwrap();
        domain.fade = legacy;
        domain.fade_start = 0;
        domain.fade_clock = hex_project::AudioClipFadeClock::LegacyRoot;
        domain.fade_projection = warped.then(|| hex_project::AudioFadeProjection {
            tempo: hex_project::TempoMap::constant(16_000, Tempo::DEFAULT).unwrap(),
            origin_beat_raw: 0,
            local_start_raw: 0,
        });
        let mut migrated = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
        let reversed = prepare(&migrated, &media, &context);
        for start in [0, end / 2 - 128, end - 256] {
            for (i, sample) in render(&reversed, start, 256, 31).iter().enumerate() {
                let frame = start + i as u64;
                assert_eq!(
                    *sample,
                    source[((end - frame - 1) % 8000) as usize]
                        .map(|v| v * legacy.gain_at(frame % 8000))
                );
            }
        }
        if warped {
            migrated
                .execute(Command::from(TrackCommand::SetTempoPoint {
                    beat: BeatTime::from_quarters(4).unwrap(),
                    tempo: Tempo::new(60_000_000).unwrap(),
                }))
                .unwrap();
            let mut dry = migrated.project().snapshot();
            let row = &mut dry.tracks[0].audio_clips_mut().unwrap()[0];
            Arc::make_mut(&mut row.edit.as_mut().unwrap().domain).fade =
                ClipFade::neutral(8000).unwrap();
            let dry = Editor::new(Project::from_snapshot(dry).unwrap(), 8).unwrap();
            let context = AudioTransformPreparation::default();
            let wet = prepare(&migrated, &media, &context);
            let dry = prepare(&dry, &media, &context);
            let seam = 32_000 + 9_980 * 16_000;
            let source = render(&dry, seam - 128, 256, 31);
            let result = render(&wet, seam - 128, 256, 127);
            // Project through the authored clock. Odd samples can land on
            // either side of a half-frame after Q32 beat quantization.
            let author = hex_project::TempoMap::constant(16_000, Tempo::DEFAULT).unwrap();
            for (i, sample) in result.iter().enumerate() {
                let beat = migrated
                    .project()
                    .tempo_map()
                    .frame_to_beat(seam - 128 + i as u64)
                    .unwrap();
                let age = author
                    .beat_to_frame(BeatTime::from_raw(beat.raw() % BeatTime::ONE.raw()))
                    .unwrap();
                assert_eq!(*sample, source[i].map(|v| v * legacy.gain_at(age)));
            }

            editor
                .execute(Command::from(TrackCommand::SetTempoPoint {
                    beat: BeatTime::from_quarters(4).unwrap(),
                    tempo: Tempo::new(145_000_000).unwrap(),
                }))
                .unwrap();
            let retimed = prepare(&editor, &media, &AudioTransformPreparation::default());
            let frames =
                crate::audio_preparation::transformed::prepared_pcm_frames(editor.project())
                    .unwrap();
            assert!(frames < 100_000);
            assert_eq!(
                frames,
                retimed.arrangement().audio_clip_views()[0]
                    .audio
                    .frames()
                    .len() as u64
            );
            let end = editor.project().clip(clip).unwrap().duration();
            for start in [0, 31_900, end / 2, end - 256] {
                let samples = render(&retimed, start, 256, 127);
                assert!(samples.iter().any(|frame| frame[0] != 0.0));
                assert_eq!(samples, render(&retimed, start, 256, 1));
            }
        }
    }
}
