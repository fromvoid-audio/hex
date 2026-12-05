use hex_project::{
    BeatTime, Command, Created, Editor, GainInterpolation, GainPoint, Project, SessionCellContent,
    Tempo,
};

#[test]
fn sample_rate_keeps_retained_sources_beats_loop_and_console_windows() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, asset } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "source".into(),
                path: "Original.wav".into(),
                source_sample_rate: 44_100,
                source_frames: 44_101,
                playback_frames: 48_001,
                conversion_version: 1,
            },
        ))
        .unwrap()
    else {
        panic!("audio import");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 960,
            fade_out: 480,
        }))
        .unwrap();
    let Created::Clip(second) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 60_800,
            duration: 8_000,
            source_offset: 8_000,
            source_length: 8_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("second audio clip");
    };
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            clip, second,
        ])))
        .unwrap()
    else {
        panic!("retained audio group");
    };
    let Created::Clip(midi) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(8).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: midi,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 64,
            channel: 1,
            velocity: 92,
        }))
        .unwrap();
    let gain = GainPoint {
        beat: BeatTime::ONE,
        gain: 0.5,
        incoming_gain: None,
        outgoing: GainInterpolation::Linear,
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![gain],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_quarters(4).unwrap(),
            tempo: Tempo::new(100_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 24_000,
            enabled: true,
        }))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "cell".into(),
                asset,
                source_start: 8_000,
                source_end: 48_001,
            },
        ))
        .unwrap();

    let source = editor.project();
    for (rate, end, expected_offset, fade) in
        [(44_100, 44_101, 7_350, 882), (96_000, 96_002, 16_000, 1920)]
    {
        let converted = source.at_sample_rate(rate).unwrap();
        assert_eq!(converted.sample_rate(), rate);
        assert_eq!(converted.tempo_map().points(), source.tempo_map().points());
        assert_eq!(converted.midi_clip(midi), source.midi_clip(midi));
        assert_eq!(converted.track(track).unwrap().gain_envelope(), &[gain]);
        assert_eq!(converted.loop_region().unwrap().end(), u64::from(rate) / 2);
        let media = converted.asset(asset).unwrap();
        assert_eq!(media.path(), source.asset(asset).unwrap().path());
        assert_eq!(media.source_frames(), 44_101);
        assert_eq!(media.source_sample_rate(), 44_100);
        assert_eq!(media.playback_frames(), end);
        let SessionCellContent::Audio(cell) = converted.session_cell(track, scene).unwrap() else {
            panic!("audio cell");
        };
        assert_eq!(
            (cell.source_start(), cell.source_end()),
            (expected_offset, end)
        );
        let grouped = converted.clip(group).unwrap();
        let roots: Vec<_> = grouped.retained_audio_roots().collect();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].clip.id(), clip);
        assert_eq!(roots[0].tempo.sample_rate(), rate);
        assert_eq!(roots[0].clip.fade().fade_in(), fade);
        assert_eq!(roots[1].clip.source_offset(), expected_offset);
    }
    assert_eq!(source.sample_rate(), 48_000);
}

#[test]
fn collapsed_loop_refuses_and_same_rate_is_an_exact_no_op() {
    let mut editor = Editor::new(Project::new(96_000).unwrap(), 8).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 1,
            enabled: true,
        }))
        .unwrap();
    let project = editor.project();
    assert_eq!(project.at_sample_rate(96_000).unwrap(), *project);
    assert!(project.at_sample_rate(44_100).is_err());
    assert!(project.at_sample_rate(0).is_err());
    assert_eq!(project.loop_region().unwrap().end(), 1);
}

#[test]
fn downsampling_wraps_the_last_looping_read_at_the_exclusive_end() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "loop".into(),
            path: "loop.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }))
        .unwrap();
    for pitch in [0, 100] {
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip,
                cents: pitch,
            }))
            .unwrap();
        for (phase, expected) in [(47_998, 23_999), (47_999, 0)] {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetClipSourcePhase { clip, phase },
                ))
                .unwrap();
            let converted = editor.project().at_sample_rate(24_000).unwrap();
            assert_eq!(converted.clip(clip).unwrap().source_phase(), expected);
            assert_eq!(editor.project().clip(clip).unwrap().source_phase(), phase);
            assert_eq!(
                Project::from_snapshot(converted.snapshot()).unwrap(),
                converted
            );
        }
    }
}

#[test]
fn downsampling_reprojects_slipped_repeat_phase_from_the_scope_origin() {
    use hex_project::AudioViewResizeOperation;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "scope".into(),
            path: "scope.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::CycleRange {
                    start: 1,
                    end: 48_000,
                    looping: true,
                },
            },
        ))
        .unwrap();
    for (position, expected) in [(47_999, 0), (6, 2)] {
        editor
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: AudioViewResizeOperation::PlayStart { position },
                },
            ))
            .unwrap();
        let converted = editor.project().at_sample_rate(24_000).unwrap();
        let edit = converted.clip(clip).unwrap().audio_edit().unwrap();
        assert_eq!(edit.placement.unwrap().cycle_phase, expected);
        assert_eq!(
            Project::from_snapshot(converted.snapshot()).unwrap(),
            converted
        );
    }
}

#[test]
fn reversed_split_reprojects_a_shared_seam_in_playback_order() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "reverse".into(),
            path: "src.wav".into(),
            frames: 48_000,
            sample_rate: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    for (origin, flip_left) in [(0, false), (1, false), (0, true)] {
        let mut editor = Editor::new(editor.project().clone(), 8).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: origin,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: origin + 24_001,
            }))
            .unwrap();
        if flip_left {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let original = editor.project().snapshot();
        for rate in [24_000, 44_100, 88_200, 96_000] {
            let project = editor.project().at_sample_rate(rate).unwrap();
            let [left, right] = project.track(track).unwrap().clips() else {
                panic!("split")
            };
            let a = left.audio_edit().unwrap().content_view.unwrap().window;
            let b = right.audio_edit().unwrap().content_view.unwrap().window;
            assert_eq!(a.reversed, !flip_left);
            assert!(b.reversed);
            assert_eq!((a.end, a.start, b.start), (u64::from(rate), b.end, 0));
            assert_eq!(left.start() + left.duration(), right.start());
            assert_eq!(left.duration() + right.duration(), u64::from(rate));
            assert_eq!(Project::from_snapshot(project.snapshot()).unwrap(), project);
        }
        assert_eq!(editor.project().snapshot(), original);
    }
}

#[test]
fn off_grid_pitch_split_keeps_the_source_and_timeline_seams_together() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "pitch".into(),
            path: "src.wav".into(),
            frames: 47_999,
            sample_rate: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 13,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 100,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 24_000,
        }))
        .unwrap();
    for rate in [24_000, 44_100, 88_200, 96_000] {
        let converted = editor.project().at_sample_rate(rate).unwrap();
        let [left, right] = converted.track(track).unwrap().clips() else {
            panic!("split")
        };
        assert_eq!(
            left.audio_edit().unwrap().view_end,
            right.audio_edit().unwrap().view_start
        );
        assert_eq!(left.start() + left.duration(), right.start());
        assert_eq!(
            right.start() + right.duration(),
            (48_012 * u64::from(rate) + 24_000) / 48_000
        );
        assert_eq!(
            Project::from_snapshot(converted.snapshot()).unwrap(),
            converted
        );
    }
}

#[test]
fn off_grid_group_events_preserve_their_retained_source_spans() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, asset } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "group".into(),
            path: "src.wav".into(),
            frames: 47_999,
            sample_rate: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            track,
            clip,
            start: 1,
        }))
        .unwrap();
    let Created::Clip(second) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 50_001,
            duration: 8_801,
            source_offset: 234,
            source_length: 8_801,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("second clip")
    };
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            clip, second,
        ])))
        .unwrap()
    else {
        panic!("audio group")
    };
    for rate in [24_000, 44_100, 88_200, 96_000] {
        let converted = editor.project().at_sample_rate(rate).unwrap();
        let group = converted.clip(group).unwrap();
        let events = &group
            .audio_edit()
            .unwrap()
            .domain
            .events
            .as_ref()
            .unwrap()
            .events;
        for (event, root) in events.iter().zip(group.retained_audio_roots()) {
            assert_eq!(group.start() + event.start, root.clip.start());
            assert_eq!(event.end - event.start, root.clip.duration());
        }
        assert_eq!(
            Project::from_snapshot(converted.snapshot()).unwrap(),
            converted
        );
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::Move {
                event: 2,
                start: 49_997,
            },
        }))
        .unwrap();
    let converted = editor.project().at_sample_rate(24_000).unwrap();
    let group = converted.clip(group).unwrap();
    let events = &group
        .audio_edit()
        .unwrap()
        .domain
        .events
        .as_ref()
        .unwrap()
        .events;
    assert_eq!(events[1].start, 24_999);
    for (event, root) in events.iter().zip(group.retained_audio_roots()) {
        assert_eq!(event.source_start, 0);
        assert!(event.end - event.start <= root.clip.duration());
    }
    assert_eq!(
        Project::from_snapshot(converted.snapshot()).unwrap(),
        converted
    );
}
