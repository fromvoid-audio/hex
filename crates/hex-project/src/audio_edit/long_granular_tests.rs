use crate::{ClipEdit, Command, Created, Editor, Project, TrimEdge, WarpMode};

#[test]
fn applying_a_reviewed_grid_preserves_the_intro_and_follows_tempo_in_one_edit() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "full recording".into(),
            path: "full.wav".into(),
            sample_rate: 48_000,
            frames: 19_200_000,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    let set_tempo = |bpm: u32| {
        Command::from(crate::TrackCommand::SetProjectTempo {
            tempo: crate::Tempo::new(bpm * 1_000_000).unwrap(),
        })
    };
    editor.execute(set_tempo(120)).unwrap();
    let before = editor.project().snapshot();
    let tempo = crate::Tempo::new(150_000_000).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::ApplyAudioBeatGrid {
            clip,
            tempo,
            first_beat_frame: Some(4_800),
        }))
        .unwrap();
    let item = editor.project().clip(clip).unwrap();
    assert_eq!(
        (item.asset(), item.source_offset(), item.source_length()),
        (asset, 0, 19_200_000)
    );
    assert_eq!((item.start(), item.duration()), (18_000, 24_000_000));
    let edit = item.audio_edit().unwrap();
    assert!(edit.is_streamed_granular_root());
    assert_eq!(edit.domain.sample_bpm, Some(tempo));
    let after = editor.project().snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
    editor.execute(set_tempo(100)).unwrap();
    let item = editor.project().clip(clip).unwrap();
    assert_eq!((item.start(), item.duration()), (21_600, 28_800_000));
}

#[test]
fn reviewed_grid_refuses_invalid_phase_or_displacing_audio_and_midi() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, track, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "short".into(),
            path: "short.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    editor
        .execute(Command::from(crate::TrackCommand::SetProjectTempo {
            tempo: crate::Tempo::new(120_000_000).unwrap(),
        }))
        .unwrap();
    let tempo = crate::Tempo::new(160_000_000).unwrap();
    assert!(
        editor
            .project()
            .preview_audio_beat_grid(clip, tempo, Some(48_000))
            .is_err()
    );
    for neighbour in [
        Command::from(crate::ClipCommand::DuplicateClip(clip)),
        Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: crate::BeatTime::from_quarters(2).unwrap(),
            length: crate::BeatTime::ONE,
        }),
    ] {
        editor.execute(neighbour).unwrap();
        let before = editor.project().snapshot();
        assert!(
            editor
                .project()
                .preview_audio_beat_grid(clip, tempo, None)
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::ApplyAudioBeatGrid {
                    clip,
                    tempo,
                    first_beat_frame: None,
                }))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.undo());
    }
}

#[test]
fn long_neutral_warp_can_be_disabled_without_losing_settings_or_history() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: 20_000_000,
        }))
        .unwrap()
    else {
        panic!("fixture import");
    };
    let mut settings = editor
        .project()
        .audio_warp_settings_for_enable(clip)
        .unwrap();
    settings.mode = WarpMode::Texture {
        grain_ms: 32,
        fluctuation: 35,
        seed: 42,
    };
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings.clone()),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetProjectTempo {
            tempo: crate::Tempo::new(90_000_000).unwrap(),
        }))
        .unwrap();
    let warped = editor.project().snapshot();
    let original_extent = editor.project().clip(clip).unwrap().duration();
    let off = Command::from(crate::ClipCommand::SetAudioClipWarp {
        clip,
        settings: None,
    });
    editor.execute(off.clone()).unwrap();
    let inactive = editor.project().clip(clip).unwrap();
    assert_eq!(inactive.asset(), asset);
    assert_eq!(inactive.duration(), original_extent);
    assert!(!inactive.audio_edit().unwrap().domain.warp_enabled);
    assert_eq!(
        editor
            .project()
            .audio_warp_settings_for_enable(clip)
            .unwrap(),
        settings
    );
    let disabled = editor.project().snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), warped);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), disabled);
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    assert_eq!(editor.project().snapshot(), warped);
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 300,
        }))
        .unwrap();
    let pitched = editor.project().snapshot();
    assert!(editor.execute(off).is_err());
    assert_eq!(editor.project().snapshot(), pitched);
}

#[test]
fn enabling_warp_chooses_modes_per_source_and_keeps_one_history_step() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let [short, long] = [48_000, 20_000_000].map(|frames| {
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: format!("{frames}.wav").into(),
                sample_rate: 48_000,
                frames,
            }))
            .unwrap()
        else {
            panic!("fixture import");
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        clip
    });
    let before = editor.project().snapshot();
    let enable = Command::from(crate::ClipCommand::EditClips {
        clips: vec![short, long],
        edit: ClipEdit::WarpEnabled { enabled: true },
    });
    editor.execute(enable.clone()).unwrap();
    let mode = |clip| {
        let item = editor.project().clip(clip).unwrap();
        let domain = &item.audio_edit().unwrap().domain;
        assert!(domain.warp_enabled);
        domain.warp.as_ref().unwrap().mode
    };
    assert!(matches!(mode(short), WarpMode::Beats { .. }));
    assert!(matches!(mode(long), WarpMode::Tones { .. }));
    let long_clip = editor.project().clip(long).unwrap();
    assert_eq!(long_clip.source_length(), 20_000_000);
    assert_eq!(long_clip.duration(), 20_000_000);
    let after = editor.project().snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);

    let authored = WarpMode::Texture {
        grain_ms: 32,
        fluctuation: 35,
        seed: 42,
    };
    editor
        .execute(Command::from(crate::ClipCommand::EditClips {
            clips: vec![long],
            edit: ClipEdit::WarpMode { mode: authored },
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .audio_warp_settings_for_enable(long)
            .unwrap()
            .mode,
        authored
    );

    assert!(editor.undo());
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::ClipCommand::SetClipFades {
            clip: long,
            fade_in: 64,
            fade_out: 0,
        }))
        .unwrap();
    let faded = editor.project().snapshot();
    assert!(editor.execute(enable).is_err());
    assert_eq!(editor.project().snapshot(), faded);
}

#[test]
fn long_streamable_warp_stretch_keeps_preview_command_and_history_aligned() {
    const SOURCE: u64 = 20_000_000;
    const END: u64 = 24_000_000;
    for authored_mode in [
        None,
        Some(WarpMode::RePitch),
        Some(WarpMode::Tones { grain_ms: 32 }),
        Some(WarpMode::Texture {
            grain_ms: 32,
            fluctuation: 35,
            seed: 42,
        }),
    ] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "long".into(),
                path: "long.wav".into(),
                sample_rate: 48_000,
                frames: SOURCE,
            }))
            .unwrap()
        else {
            panic!("fixture import");
        };
        if let Some(mode) = authored_mode {
            let project = editor.project();
            let settings =
                crate::default_audio_warp(project.clip(clip).unwrap(), project.tempo_map(), mode)
                    .unwrap();
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }))
                .unwrap();
        }
        let project = editor.project();
        let before = project.snapshot();
        let original = project.clip(clip).unwrap();
        let preview = crate::preview_audio_clip_stretch(
            original,
            TrimEdge::Right,
            END,
            project.tempo_map(),
            SOURCE,
        )
        .unwrap();
        assert_eq!(preview.duration(), END);
        assert_eq!(preview.asset(), original.asset());
        assert_eq!(preview.source_length(), SOURCE);
        assert_eq!(
            preview
                .audio_edit()
                .unwrap()
                .domain
                .warp
                .as_ref()
                .unwrap()
                .mode,
            authored_mode.unwrap_or(WarpMode::Tones { grain_ms: 40 })
        );
        editor
            .execute(Command::from(crate::ClipCommand::StretchAudioClipEdge {
                clip,
                edge: TrimEdge::Right,
                frame: END,
            }))
            .unwrap();
        assert_eq!(editor.project().clip(clip), Some(&preview));
        let after = editor.project().snapshot();
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }
}
#[test]
fn full_long_granular_roots_preserve_history_and_refuse_resident_shapes() {
    for mode in [
        WarpMode::Tones { grain_ms: 32 },
        WarpMode::Texture {
            grain_ms: 32,
            fluctuation: 35,
            seed: 42,
        },
    ] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "long".into(),
                path: "long.wav".into(),
                sample_rate: 48_000,
                frames: 20_000_000,
            }))
            .unwrap()
        else {
            panic!("fixture import")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let before = editor.project().snapshot();
        let warp = crate::default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            mode,
        )
        .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(warp),
            }))
            .unwrap();
        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::SetClipFades {
                    clip,
                    fade_in: 8,
                    fade_out: 8
                }))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), after);
        let mut unsupported = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .clone()
            .unwrap();
        unsupported.mode = WarpMode::Complex;
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(unsupported)
                }))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), after);
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
                clip,
                cents: 300,
            }))
            .unwrap();
        let cropped = editor.execute(Command::from(crate::ClipCommand::TrimClipEdge {
            clip,
            edge: crate::TrimEdge::Left,
            frame: 1000,
        }));
        assert!(cropped.is_ok());
        let project = editor.project();
        assert!(
            project
                .restore_retained_audio_root(
                    1,
                    project.clip(clip).unwrap().retained_snapshot(),
                    std::sync::Arc::new(project.tempo_map().clone())
                )
                .is_err(),
            "resident processing custody remains bounded"
        );
    }
}
