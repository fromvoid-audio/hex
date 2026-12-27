//! Free event placement renders only the clip window, at its placed song time.
use hex_engine::{Audio, Frame, Renderer, compile};
use hex_project::{AudioEventEdit, ClipId, Command, Created, Editor, Project, TrimEdge};
use std::collections::BTreeMap;

const SOURCE: u64 = 100;

fn value(frame: u64) -> f32 {
    (frame + 1) as f32 / 1024.0
}

fn imported() -> (Editor, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "test".into(),
            path: "test.wav".into(),
            sample_rate: 48_000,
            frames: SOURCE,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    (editor, clip)
}

fn render(editor: &Editor, frames: usize, block: usize) -> Vec<Frame> {
    let pcm = Audio::new(48_000, (0..SOURCE).map(|f| [value(f), -value(f)]).collect()).unwrap();
    let media = BTreeMap::from([(editor.project().assets().next().unwrap().id(), pcm)]);
    let compiled = compile::project(editor.project(), &media).unwrap();
    let mut renderer = Renderer::new(&compiled);
    renderer.play();
    let mut output = vec![[0.0; 2]; frames];
    for chunk in output.chunks_mut(block) {
        renderer.render(chunk).unwrap();
    }
    output
}

#[test]
fn placed_events_stay_silent_outside_the_window_and_play_at_song_time_when_widened() {
    let (mut editor, clip) = imported();
    let original = render(&editor, 200, 200);
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 2,
                start: 130,
            },
        }))
        .unwrap();
    for block in [1, 7, 64, 200] {
        let placed = render(&editor, 200, block);
        // The grouped conversion keeps the untouched event bit-identical.
        assert_eq!(placed[..40], original[..40], "block {block}");
        assert!(
            placed[40..].iter().all(|f| *f == [0.0, 0.0]),
            "block {block}"
        );
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Right,
            frame: 190,
        }))
        .unwrap();
    for block in [1, 7, 64, 200] {
        let widened = render(&editor, 200, block);
        for (frame, sample) in widened.iter().enumerate() {
            let frame = frame as u64;
            let expected = match frame {
                0..40 => [value(frame), -value(frame)],
                130..190 => [value(frame - 90), -value(frame - 90)],
                _ => [0.0, 0.0],
            };
            assert_eq!(*sample, expected, "block {block} frame {frame}");
        }
    }
}

#[test]
fn negative_event_placement_retains_pcm_and_reveals_it_at_the_same_song_time_on_left_extension() {
    let (mut editor, clip) = imported();
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 200,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 2,
                start: -90,
            },
        }))
        .unwrap();
    for block in [1, 7, 64, 512] {
        for (frame, pcm) in render(&editor, 400, block).iter().enumerate() {
            let expected = if (200..240).contains(&frame) {
                let v = value(frame as u64 - 200);
                [v, -v]
            } else {
                [0.0; 2]
            };
            assert_eq!(
                *pcm, expected,
                "hidden negative event, block{block} frame{frame}"
            );
        }
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 110,
        }))
        .unwrap();
    assert_eq!(
        (
            editor.project().clip(clip).unwrap().start(),
            editor.project().clip(clip).unwrap().duration()
        ),
        (110, 190)
    );
    for block in [1, 7, 64, 512] {
        for (frame, pcm) in render(&editor, 400, block).iter().enumerate() {
            let source = match frame {
                110..170 => Some(frame as u64 - 110 + 40),
                200..240 => Some(frame as u64 - 200),
                _ => None,
            };
            let expected = source.map_or([0.0; 2], |frame| {
                let v = value(frame);
                [v, -v]
            });
            assert_eq!(
                *pcm, expected,
                "revealed negative event, block{block} frame{frame}"
            );
        }
    }
}

#[test]
fn placed_events_keep_their_original_source_loop_phase_without_repeating_outside_the_gate() {
    let (mut editor, clip) = imported();
    let track = editor.project().tracks()[0].id();
    for command in [
        Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 200,
        }),
        Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }),
        Command::from(hex_project::ClipCommand::SetClipSourcePhase { clip, phase: 65 }),
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }),
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 70 },
        }),
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 3,
                start: 130,
            },
        }),
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 1,
                start: -40,
            },
        }),
    ] {
        editor.execute(command).unwrap();
    }
    let placed = editor.project().clip(clip).unwrap();
    assert_eq!(
        (
            placed.start(),
            placed.duration(),
            placed.looping(),
            placed.source_phase()
        ),
        (200, 100, true, 65)
    );
    let expected = |output_frame: u64| {
        let v = value((output_frame + 65) % SOURCE);
        [v, -v]
    };
    for block in [1, 7, 64, 512] {
        for (frame, sample) in render(&editor, 400, block).into_iter().enumerate() {
            let expected = match frame as u64 {
                frame @ 240..270 => expected(frame - 200),
                _ => [0.0; 2],
            };
            assert_eq!(sample, expected, "block {block} frame {frame}");
        }
    }
    for (edge, frame) in [(TrimEdge::Left, 160), (TrimEdge::Right, 360)] {
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge,
                frame,
            }))
            .unwrap();
    }
    for block in [1, 7, 64, 512] {
        for (frame, sample) in render(&editor, 400, block).into_iter().enumerate() {
            let expected = match frame as u64 {
                frame @ 160..200 => expected(frame - 160),
                frame @ 240..270 => expected(frame - 200),
                frame @ 330..360 => expected(frame - 260),
                _ => [0.0; 2],
            };
            assert_eq!(sample, expected, "block {block} frame {frame}");
        }
    }
}

#[test]
fn signed_range_placement_gates_moved_pcm_and_preserves_a_hole_when_revealed() {
    for destination in [-80_i64, 120] {
        let (mut editor, clip) = imported();
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 200,
            }))
            .unwrap();
        for operation in [
            AudioEventEdit::Delete { start: 20, end: 40 },
            AudioEventEdit::PlaceRange {
                start: 10,
                end: 60,
                destination,
                fade_ms: None,
            },
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        let start = (200 + destination) as usize;
        for block in [1, 7, 64, 512] {
            let hidden = render(&editor, 400, block);
            assert!(hidden[start..start + 50].iter().all(|f| *f == [0.0; 2]));
        }
        let (edge, frame) = if destination < 0 {
            (TrimEdge::Left, start as u64)
        } else {
            (TrimEdge::Right, (start + 50) as u64)
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge,
                frame,
            }))
            .unwrap();
        for block in [1, 7, 64, 512] {
            for (song, sample) in render(&editor, 400, block).into_iter().enumerate() {
                let source = if (start..start + 10).contains(&song)
                    || (start + 30..start + 50).contains(&song)
                {
                    Some((song - start + 10) as u64)
                } else if (200..210).contains(&song) || (260..300).contains(&song) {
                    Some((song - 200) as u64)
                } else {
                    None
                };
                let expected = source.map_or([0.0; 2], |frame| [value(frame), -value(frame)]);
                assert_eq!(
                    sample, expected,
                    "destination {destination}, block {block}, frame {song}"
                );
            }
        }
    }
}

#[test]
fn finite_frame_placement_keeps_once_repeat_direction_and_processed_source_reads() {
    use hex_project::{AudioViewResizeOperation, SourceGainPoint};
    for (looping, reversed, processed) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, true, true),
        (true, false, true),
    ] {
        let (mut editor, clip) = imported();
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 200,
            }))
            .unwrap();
        if processed {
            editor
                .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                    clip,
                    cents: 600,
                }))
                .unwrap();
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetAudioClipSourceGain {
                        clip,
                        points: vec![
                            SourceGainPoint {
                                frame: 0,
                                gain_q16: 32_768,
                            },
                            SourceGainPoint {
                                frame: SOURCE,
                                gain_q16: 65_536,
                            },
                        ],
                    },
                ))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 10 },
            }))
            .unwrap();
        let source = render(&editor, 400, 64);
        editor
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: AudioViewResizeOperation::CycleRange {
                        start: 20,
                        end: 80,
                        looping,
                    },
                },
            ))
            .unwrap();
        if looping {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: AudioViewResizeOperation::PlayStart { position: 27 },
                    },
                ))
                .unwrap();
        }
        if reversed {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let before = editor.project().clip(clip).unwrap().clone();
        let original = render(&editor, 400, 64);
        for destination in [-40_i64, 160] {
            let operation = AudioEventEdit::Place {
                event: 1,
                start: destination,
            };
            let preview = editor
                .project()
                .preview_audio_event_edit(clip, &operation)
                .unwrap();
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
            let placed = editor.project().clip(clip).unwrap();
            assert_eq!(placed, preview.clip());
            assert_eq!(
                (placed.start(), placed.duration()),
                (before.start(), before.duration())
            );
            let old_root = before.audio_event_root();
            let root = placed.audio_event_root();
            assert_eq!(root.placement, old_root.placement);
            assert_eq!(
                root.content_view.map(|v| v.window),
                old_root.content_view.map(|v| v.window)
            );
            assert_eq!(root.domain.pitch_cents, old_root.domain.pitch_cents);
            assert_eq!(root.domain.source_gain, old_root.domain.source_gain);
            assert_eq!(
                placed.audio_event_coordinate_shift_from(&before),
                (destination < 0).then_some(-destination)
            );
            let event = placed
                .audio_events()
                .events
                .into_iter()
                .find(|e| e.id == 1)
                .unwrap();
            assert_eq!((event.source_start, event.length()), (0, 10));
            for block in [1, 7, 64, 512] {
                assert_eq!(
                    render(&editor, 400, block),
                    original,
                    "gate changed: {looping} {reversed} {processed} {destination} {block}"
                );
            }
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: AudioViewResizeOperation::CycleRange {
                            start: event.start,
                            end: event.end,
                            looping: true,
                        },
                    },
                ))
                .unwrap();
            let revealed = render(&editor, 400, 7);
            let expected: Vec<_> = if reversed {
                source[200..210].iter().copied().rev().collect()
            } else {
                source[200..210].to_vec()
            };
            assert_eq!(
                &revealed[200..210],
                expected,
                "source changed: {looping} {reversed} {processed} {destination}"
            );
            assert!(editor.undo());
            assert!(editor.undo());
            assert_eq!(editor.project().clip(clip), Some(&before));
        }
    }
}

#[test]
fn reverse_objects_and_time_keep_trimmed_reads_and_gaps_distinct() {
    let (mut editor, clip) = imported();
    let command =
        |operation| Command::from(hex_project::ClipCommand::EditAudioEvents { clip, operation });
    for (start, end) in [(0, 9), (24, 30), (55, 68), (92, 100)] {
        editor
            .execute(command(AudioEventEdit::Delete { start, end }))
            .unwrap();
    }
    let before = render(&editor, 100, 17);
    let events = editor.project().clip(clip).unwrap().audio_events();
    assert_eq!(events.events.len(), 3);
    let reverse = AudioEventEdit::Reverse {
        events: vec![events.events[2].id, events.events[0].id],
    };
    let mut expected = before.clone();
    expected[9..24].reverse();
    expected[68..92].reverse();
    editor.execute(command(reverse.clone())).unwrap();
    for block in [1, 7, 64, 100] {
        assert_eq!(render(&editor, 100, block), expected);
    }
    editor.execute(command(reverse)).unwrap();
    assert_eq!(render(&editor, 100, 13), before);
    let mut range = before;
    range[13..81].reverse();
    editor
        .execute(command(AudioEventEdit::ReverseRange { start: 13, end: 81 }))
        .unwrap();
    assert_eq!(render(&editor, 100, 5), range);
}

#[test]
fn transformed_event_reads_loop_and_slip_with_exact_playback_across_blocks() {
    use hex_project::AudioEventTransform as Transform;
    let (mut editor, clip) = imported();
    let original = render(&editor, 100, 100);
    let command =
        |operation| Command::from(hex_project::ClipCommand::EditAudioEvents { clip, operation });
    for at in [20, 30, 60, 70] {
        editor
            .execute(command(AudioEventEdit::Split { at }))
            .unwrap();
    }
    let before = editor.project().clone();
    for (transform, range, source, period) in [
        (
            Transform::Loop {
                event: 2,
                start: 20,
                end: 46,
            },
            20..46,
            20,
            10,
        ),
        (
            Transform::Loop {
                event: 2,
                start: 5,
                end: 30,
            },
            5..30,
            25,
            10,
        ),
        (
            Transform::Slide {
                events: vec![2],
                ticks: -5,
            },
            20..30,
            15,
            10,
        ),
        (
            Transform::Slide {
                events: vec![2],
                ticks: 7,
            },
            20..30,
            27,
            10,
        ),
    ] {
        let sliding = matches!(transform, Transform::Slide { .. });
        let operation = AudioEventEdit::Transform(transform);
        let held = editor
            .project()
            .preview_audio_event_edit(clip, &operation)
            .unwrap();
        editor.execute(command(operation)).unwrap();
        assert_eq!(editor.project().clip(clip), Some(held.clip()));
        let mut expected = original.clone();
        for n in range.clone() {
            expected[n] = if sliding {
                original[source as usize + n - range.start]
            } else {
                original
                    [20 + (source - 20i32 + (n - range.start) as i32).rem_euclid(period) as usize]
            };
        }
        for block in [1, 7, 64, 100] {
            assert_eq!(render(&editor, 100, block), expected, "block {block}");
        }
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }
    let repeat = || {
        command(AudioEventEdit::Transform(Transform::LoopSelection {
            events: vec![2, 4],
        }))
    };
    for _ in 0..2 {
        editor.execute(repeat()).unwrap();
    }
    let mut expected = original.clone();
    for start in [20, 60] {
        for n in start..start + 30 {
            expected[n] = original[start + (n - start) % 10];
        }
    }
    for block in [1, 7, 64, 100] {
        assert_eq!(render(&editor, 100, block), expected);
    }
}

#[test]
fn loop_event_time_repeats_silence_and_a_whole_event_can_extend_past_the_parent() {
    use hex_project::AudioEventTransform as Transform;
    let (mut editor, clip) = imported();
    let original = render(&editor, 100, 100);
    let command =
        |operation| Command::from(hex_project::ClipCommand::EditAudioEvents { clip, operation });
    editor
        .execute(command(AudioEventEdit::Transform(
            Transform::LoopSelection { events: vec![1] },
        )))
        .unwrap();
    let parent = editor.project().clip(clip).unwrap();
    assert_eq!((parent.start(), parent.duration()), (0, 100));
    assert_eq!(parent.audio_events().events[0].end, 200);
    let extended = render(&editor, 200, 7);
    assert_eq!(extended[..100], original);
    assert!(extended[100..].iter().all(|sample| *sample == [0.; 2]));
    assert!(editor.undo());
    editor
        .execute(command(AudioEventEdit::Delete { start: 15, end: 20 }))
        .unwrap();
    let mut expected = render(&editor, 100, 7);
    editor
        .execute(command(AudioEventEdit::Transform(Transform::LoopRange {
            start: 10,
            end: 25,
        })))
        .unwrap();
    expected.copy_within(10..25, 25);
    for block in [1, 7, 64, 100] {
        assert_eq!(render(&editor, 100, block), expected);
    }
}
