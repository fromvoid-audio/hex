//! Extending a frame source adds silence while its audio stays at song time.
use hex_engine::{Audio, Frame, Renderer, compile};
use hex_project::{
    AudioEventEdit, AudioViewProjection, AudioViewResizeOperation, ClipFade, ClipId, Command,
    Created, Editor, Project, SourceGainPoint, TrimEdge,
};
use std::collections::BTreeMap;

fn fixture() -> (Editor, ClipId) {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, clip, .. } = e
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "prefix".into(),
            path: "prefix.wav".into(),
            sample_rate: 48_000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    e.execute(Command::from(hex_project::ClipCommand::MoveClip {
        clip,
        track,
        start: 4000,
    }))
    .unwrap();
    e.execute(Command::from(
        hex_project::ClipCommand::SetClipFadeEnvelope {
            clip,
            fade: ClipFade::new(128, 0, 13, 17).unwrap(),
        },
    ))
    .unwrap();
    e.execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
        clip,
        millidb: -6000,
    }))
    .unwrap();
    (e, clip)
}

#[test]
fn placed_once_and_repeat_extend_with_their_own_source_laws() {
    for looping in [false, true] {
        let (mut editor, clip) = fixture();
        for operation in [
            AudioViewResizeOperation::CycleRange {
                start: 16,
                end: 96,
                looping,
            },
            AudioViewResizeOperation::PlayStart { position: 40 },
            AudioViewResizeOperation::OuterEnd {
                project_frame: 4400,
            },
        ] {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView { clip, operation },
                ))
                .unwrap();
        }
        let old = editor.project().clip(clip).unwrap();
        let origin = AudioViewProjection::new(old, editor.project().tempo_map())
            .unwrap()
            .root_origin() as usize;
        let original_start = old.start() as usize;
        let original = render(&editor, 64);
        if !looping {
            editor
                .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                    clip,
                    edge: TrimEdge::Left,
                    frame: origin as u64,
                }))
                .unwrap();
        }
        let rewound = render(&editor, 64);
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 3501,
            }))
            .unwrap();
        for block in [7, 64] {
            let extended = render(&editor, block);
            let keep = if looping { original_start } else { origin };
            assert!(
                extended[keep..]
                    .iter()
                    .flatten()
                    .zip(rewound[keep..].iter().flatten())
                    .all(|(a, b)| (a - b).abs() <= 1e-7)
            );
            assert!(
                extended[original_start..]
                    .iter()
                    .flatten()
                    .zip(original[original_start..].iter().flatten())
                    .all(|(a, b)| (a - b).abs() <= 1e-7)
            );
            if looping {
                for frame in 3501..original_start {
                    assert_eq!(
                        extended[frame],
                        original[original_start + (frame + 80 - original_start % 80) % 80]
                    );
                }
            } else {
                assert!(
                    extended[3501..origin]
                        .iter()
                        .all(|sample| *sample == [0.0; 2])
                );
                assert!(
                    extended[origin + 96..4400]
                        .iter()
                        .all(|sample| *sample == [0.0; 2])
                );
                assert!(
                    extended[origin..original_start]
                        .iter()
                        .any(|sample| *sample != [0.0; 2])
                );
            }
        }
    }
}
fn render(e: &Editor, block: usize) -> Vec<Frame> {
    let asset = e.project().assets().next().unwrap().id();
    let audio = Audio::new(
        48_000,
        (0..128)
            .map(|i| {
                let value = (i as f32 + 1.0) / 512.0;
                [value, -value / 2.0]
            })
            .collect(),
    )
    .unwrap();
    let graph = compile::project(e.project(), &BTreeMap::from([(asset, audio)])).unwrap();
    let mut renderer = Renderer::new(&graph);
    renderer.play();
    let mut out = vec![[0.0; 2]; 4500];
    for chunk in out.chunks_mut(block) {
        renderer.render(chunk).unwrap();
    }
    out
}
#[test]
fn prefix_preserves_plain_and_edited_pcm_and_rewinds_available_media_first() {
    for case in 0..7 {
        let (mut e, clip) = fixture();
        if case == 1 {
            e.execute(Command::from(hex_project::ClipCommand::TrimClip {
                clip,
                start: 4000,
                duration: 64,
                source_offset: 32,
                source_length: 64,
            }))
            .unwrap();
            // Existing source rewind remains the reference before padding.
            e.execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 3968,
            }))
            .unwrap();
        } else if case == 2 {
            e.execute(Command::from(
                hex_project::ClipCommand::SetAudioClipSourceGain {
                    clip,
                    points: vec![
                        SourceGainPoint {
                            frame: 0,
                            gain_q16: 32768,
                        },
                        SourceGainPoint {
                            frame: 128,
                            gain_q16: 65536,
                        },
                    ],
                },
            ))
            .unwrap();
            e.execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 64 },
            }))
            .unwrap();
            e.execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetFade {
                    event: 2,
                    fade: Some(
                        hex_project::AudioEventFade::new(64, ClipFade::new(64, 0, 7, 11).unwrap())
                            .unwrap(),
                    ),
                },
            }))
            .unwrap();
            e.execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Move {
                    event: 2,
                    start: 48,
                },
            }))
            .unwrap();
            e.execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 4020,
            }))
            .unwrap();
        }
        if case == 6 {
            e.execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 64 },
            }))
            .unwrap();
            e.execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Place {
                    event: 2,
                    start: 160,
                },
            }))
            .unwrap();
            assert!(e.project().clip(clip).unwrap().has_retained_audio_roots());
        }
        if (3..6).contains(&case) {
            let cents = [137, -4800, 4800][case - 3];
            e.execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip,
                cents,
            }))
            .unwrap();
        }
        let old = e.project().clip(clip).unwrap();
        let compare_from = if case == 2 { old.start() as usize } else { 0 };
        let source_origin = old.start() - old.audio_edit().map_or(0, |edit| edit.view_start);
        // The two plain clips move their instance fade to the new edge. Read
        // the original source with that fade removed so its old start does
        // not silence the first available samples in our reference.
        let expected = if case <= 1 {
            let mut dry = Editor::new(e.project().clone(), 1).unwrap();
            dry.execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
            let mut pcm = render(&dry, 4500);
            let duration = old.start() + old.duration() - 3500;
            let fade = ClipFade::new(duration, 0, 13, 17).unwrap();
            for (age, frame) in pcm[3500..].iter_mut().take(duration as usize).enumerate() {
                let gain = fade.gain_at(age as u64);
                *frame = frame.map(|v| v * gain);
            }
            pcm
        } else {
            render(&e, 4500)
        };
        e.execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 3500,
        }))
        .unwrap();
        for block in [1, 7, 64, 512] {
            let actual = render(&e, block);
            let max = actual[compare_from..]
                .iter()
                .flatten()
                .zip(expected[compare_from..].iter().flatten())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            // The plain renderer folds clip gain/fade into its read; a prepared
            // event root applies the same f32 factors in two stages.
            assert!(max <= 1e-7, "case {case} block {block}: {max}");
            assert!(
                actual[3500..source_origin as usize]
                    .iter()
                    .all(|f| *f == [0.0; 2])
            );
        }
    }
}

#[test]
fn cropped_musical_once_reveals_retained_pcm_before_adding_silence() {
    use hex_project::{AudioViewMode, Tempo, WarpMode};

    for warped in [false, true] {
        let (mut editor, clip) = fixture();
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                },
            ))
            .unwrap();
        let seam = editor.project().tempo_map().frame_to_beat(4048).unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: seam,
                tempo: Tempo::new(160_000_000).unwrap(),
            }))
            .unwrap();
        if warped {
            let warp = hex_project::default_audio_warp(
                editor.project().clip(clip).unwrap(),
                editor.project().tempo_map(),
                WarpMode::RePitch,
            )
            .unwrap();
            editor
                .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(warp),
                }))
                .unwrap();
        }
        let initial = editor.project().clip(clip).unwrap();
        let end = initial.start() + initial.duration();
        let initial_pcm = render(&editor, 64);
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 4024,
            }))
            .unwrap();
        let cropped = editor.project().clone();
        let before = cropped.clip(clip).unwrap();
        let preview = before
            .preview_edge_trim_with_tempo(TrimEdge::Left, 3750, 128, cropped.tempo_map())
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 3750,
            }))
            .unwrap();
        let changed = editor.project();
        assert_eq!(changed.clip(clip), Some(&preview));
        let view = AudioViewProjection::new(&preview, changed.tempo_map()).unwrap();
        assert_eq!(view.outer_frame_bounds(), (3750, end));
        assert_eq!(view.occurrence(0).unwrap().destination_start, 4000);
        assert!(matches!(
            preview.audio_edit().unwrap().placement.unwrap().mode,
            AudioViewMode::OnceWithLead(_)
        ));
        for block in [7, 64] {
            assert_eq!(render(&editor, block), initial_pcm);
        }
        let extended = editor.project().clone();
        assert!(editor.undo());
        assert_eq!(editor.project(), &cropped);
        assert!(editor.redo());
        assert_eq!(editor.project(), &extended);
        if !warped {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetAudioClipMusical {
                        clip,
                        enabled: false,
                    },
                ))
                .unwrap();
            assert_eq!(render(&editor, 7), initial_pcm);
        }
        for (frame, expected_start) in [(3800, 4000), (3700, 4000), (4000, 4000), (4024, 4024)] {
            editor
                .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                    clip,
                    edge: TrimEdge::Left,
                    frame,
                }))
                .unwrap();
            let project = editor.project();
            let view =
                AudioViewProjection::new(project.clip(clip).unwrap(), project.tempo_map()).unwrap();
            assert_eq!(view.outer_frame_bounds(), (frame, end));
            assert_eq!(
                view.occurrence(0).unwrap().destination_start,
                expected_start
            );
        }
    }
}
