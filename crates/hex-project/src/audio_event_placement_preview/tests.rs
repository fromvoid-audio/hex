use super::*;
use crate::{AudioEventEdit, ClipGain, Command, Created, Editor};
fn fixture() -> (Editor, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    (editor, clip)
}
#[test]
fn signed_preview_matches_canonical_transaction_without_changing_history_or_source() {
    for start in [-25, 25, 130] {
        let (mut editor, clip) = fixture();
        let before = editor.project().clone();
        let preview = before
            .preview_audio_event_placement(clip, 1, start)
            .unwrap();
        assert_eq!(editor.project(), &before);
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Place { event: 1, start },
            }))
            .unwrap();
        assert_eq!(editor.project().clip(clip), Some(preview.clip()));
        assert_eq!(
            (preview.clip().start(), preview.clip().duration()),
            (0, 100)
        );
        let events = preview.clip().audio_events();
        let moved = events.events.iter().find(|e| e.id == 1).unwrap();
        assert_eq!(preview.original_waveform_position(1, moved.start), Some(0));
        assert_eq!(preview.original_waveform_position(1, moved.end), Some(40));
        for e in &events.events {
            assert_eq!(
                preview.original_waveform_position(e.id, e.start),
                Some(e.source_start)
            );
            assert_eq!(
                preview.original_waveform_position(e.id, e.end),
                Some(e.source_start + e.length())
            );
        }
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }
}
#[test]
fn gain_fade_identity_and_unsupported_roots_do_not_borrow_unproved_peaks() {
    let (mut editor, clip) = fixture();
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain {
                event: 1,
                gain: ClipGain::new(-6000).unwrap(),
            },
        }))
        .unwrap();
    let preview = editor
        .project()
        .preview_audio_event_placement(clip, 1, 130)
        .unwrap();
    assert_eq!(preview.original_waveform_position(1, 130), Some(0));
    assert_eq!(preview.original_waveform_position(1, 129), None);
    assert_eq!(preview.original_waveform_position(99, 130), None);
    editor
        .execute(Command::from(crate::ClipCommand::SetClipFades {
            clip,
            fade_in: 10,
            fade_out: 0,
        }))
        .unwrap();
    let unproved = editor
        .project()
        .preview_audio_event_placement(clip, 1, 130)
        .unwrap();
    assert!(
        unproved.waveform.is_empty(),
        "a moved event cannot borrow its old position-dependent container fade"
    );
    for start in [i64::MIN, i64::MAX] {
        assert!(
            editor
                .project()
                .preview_audio_event_placement(clip, 1, start)
                .is_err()
        );
    }
}

#[test]
fn musical_and_warped_roots_admit_signed_editor_previews() {
    for warped in [false, true] {
        let (mut editor, clip) = fixture();
        let command = if warped {
            let project = editor.project();
            Command::from(crate::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(
                    crate::default_audio_warp(
                        project.clip(clip).unwrap(),
                        project.tempo_map(),
                        crate::WarpMode::RePitch,
                    )
                    .unwrap(),
                ),
            })
        } else {
            Command::from(crate::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            })
        };
        editor.execute(command).unwrap();
        let before = editor.project().clone();
        assert_eq!(
            before.clip(clip).unwrap().audio_event_placement_limit(),
            None
        );
        let preview = before.preview_audio_event_placement(clip, 1, -130).unwrap();
        assert_eq!(preview.waveform_destination(1).unwrap().0, 0);
        assert!(before.audio_event_drag_bounds(clip, 0, 1).unwrap().0 < 0);
        assert_eq!(editor.project(), &before);
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Place {
                    event: 1,
                    start: -130,
                },
            }))
            .unwrap();
        let next = editor
            .project()
            .preview_audio_event_placement(clip, 1, 130)
            .unwrap();
        assert_eq!(next.waveform_destination(1), None);
    }
}

#[test]
#[ignore = "manual release-profile metadata cost; excludes GPUI, decoding, callback and physical deadlines"]
fn profile_free_placement_metadata_at_bounded_event_densities() {
    use std::{hint::black_box, time::Instant};
    for count in [2, 128, crate::MAX_AUDIO_EVENTS] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
        let length = 131_072_u64;
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "original.wav".into(),
                sample_rate: 48_000,
                frames: length,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        for index in 1..count {
            editor
                .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::Split {
                        at: index as u64 * length / count as u64,
                    },
                }))
                .unwrap();
        }
        let events = editor
            .project()
            .clip(clip)
            .unwrap()
            .editable_audio_events()
            .unwrap();
        let id = events.events[0].id;
        let target = length / 3;
        for whole_clip in [false, true] {
            let mut samples = Vec::with_capacity(128);
            for index in 0..(16 + 128) {
                let start = Instant::now();
                if whole_clip {
                    black_box(
                        editor
                            .project()
                            .preview_audio_event_placement(
                                black_box(clip),
                                black_box(id),
                                black_box(target as i64),
                            )
                            .unwrap(),
                    );
                } else {
                    black_box(
                        events
                            .edited(
                                AudioEventEdit::Move {
                                    event: black_box(id),
                                    start: black_box(target),
                                },
                                length,
                            )
                            .unwrap(),
                    );
                }
                if index >= 16 {
                    samples.push(start.elapsed().as_nanos());
                }
            }
            samples.sort_unstable();
            println!(
                "free_placement_profile events={count} frames={length} whole_clip={whole_clip} warmup=16 samples=128 ns mean={} p50={} p99={} max={}",
                samples.iter().sum::<u128>() / samples.len() as u128,
                samples[samples.len() / 2],
                samples[samples.len() * 99 / 100],
                samples.last().unwrap()
            );
        }
    }
}

#[test]
fn grouped_source_refuses_pitch_before_any_editor_source_read_changes() {
    let (mut editor, clip) = fixture();
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 1,
                start: 130,
            },
        }))
        .unwrap();
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
                clip,
                cents: 100
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_placement_limit()
            .is_some()
    );
    let preview = editor
        .project()
        .preview_audio_event_placement(clip, 1, 150)
        .unwrap();
    assert_eq!(preview.original_waveform_position(1, 150), Some(130));
}

#[test]
fn legacy_source_larger_than_the_derived_domain_keeps_its_existing_editor_extent() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let frames = crate::MAX_AUDIO_DOMAIN_FRAMES + 1;
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "large original".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let original = editor.project().clip(clip).unwrap();
    assert_eq!(original.duration(), frames);
    assert!(original.audio_edit().is_none());
    assert_eq!(
        original.audio_event_placement_limit(),
        None,
        "free placement cannot reduce the camera envelope of a larger legacy source"
    );
    assert!(
        editor
            .project()
            .preview_audio_event_placement(clip, 1, 1)
            .is_err()
    );
    assert_eq!(editor.project().clip(clip).unwrap(), original);
}

#[test]
fn signed_numeric_bounds_and_origin_translation_preserve_the_unchanged_clip_window() {
    let (mut editor, clip) = fixture();
    let before = editor.project().clip(clip).unwrap().clone();
    let (first, last) = before.audio_event_placement_bounds(1).unwrap();
    assert_eq!(
        first,
        -(crate::MAX_SPARSE_AUDIO_TIMELINE_FRAMES as i64 - 100)
    );
    assert_eq!(last, crate::MAX_SPARSE_AUDIO_TIMELINE_FRAMES as i64 - 40);
    assert!(before.audio_event_placement_bounds(99).is_err());
    for value in [first, last] {
        let preview = editor
            .project()
            .preview_audio_event_placement(clip, 1, value)
            .unwrap();
        assert_eq!(
            preview.clip().audio_event_root().domain.clock.length(),
            crate::MAX_SPARSE_AUDIO_TIMELINE_FRAMES
        );
    }
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 1,
                start: -25,
            },
        }))
        .unwrap();
    let after = editor.project().clip(clip).unwrap().clone();
    assert_eq!(after.audio_event_coordinate_shift_from(&before), Some(25));
    assert_eq!(before.audio_event_coordinate_shift_from(&after), Some(-25));
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_coordinate_shift_from(&after),
        Some(-25)
    );
    editor
        .execute(Command::from(crate::ClipCommand::TrimClipEdge {
            clip,
            edge: crate::TrimEdge::Right,
            frame: 90,
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_coordinate_shift_from(&before),
        None
    );
}

#[test]
fn console_drag_bounds_and_preview_match_the_committed_body() {
    use crate::ClipCommand as C;
    for looping in [false, true] {
        let (mut editor, source) = fixture();
        let Created::Scene(scene) = editor
            .execute(C::AddScene { name: "row".into() }.into())
            .unwrap()
        else {
            panic!("scene")
        };
        let Created::SessionClip(cell) = editor
            .execute(C::CopyArrangementAudioClipToSession { source, scene }.into())
            .unwrap()
        else {
            panic!("cell")
        };
        if looping {
            editor
                .execute(
                    C::SetClipLooping {
                        clip: cell,
                        looping: true,
                    }
                    .into(),
                )
                .unwrap();
        }
        let before = editor.project().clone();
        let (min, max) = before.audio_event_drag_bounds(cell, 0, 40).unwrap();
        assert!(min <= 10 && max >= 10);
        let preview = before.preview_audio_event_placement(cell, 1, 10).unwrap();
        assert_eq!(editor.project(), &before);
        editor
            .execute(
                C::EditAudioEvents {
                    clip: cell,
                    operation: AudioEventEdit::Place {
                        event: 1,
                        start: 10,
                    },
                }
                .into(),
            )
            .unwrap();
        assert_eq!(
            editor.project().editable_audio_clip(cell),
            Some(preview.clip())
        );
        assert_eq!(editor.project().clip(source), before.clip(source));
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }
}

#[test]
fn previewing_the_first_event_move_of_a_source_cycle_keeps_its_intro() {
    use crate::ClipCommand as C;
    let (mut editor, source) = fixture();
    assert!(editor.undo()); // original single source, no split
    let Created::Scene(scene) = editor
        .execute(C::AddScene { name: "row".into() }.into())
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(cell) = editor
        .execute(C::CopyArrangementAudioClipToSession { source, scene }.into())
        .unwrap()
    else {
        panic!("cell")
    };
    editor
        .execute(
            C::SetSessionAudioClipLoop {
                clip: cell,
                loop_range: Some(crate::SessionAudioLoop::new(15, 80).unwrap()),
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().clone();
    assert!(
        before
            .session_audio_clip(cell)
            .unwrap()
            .placement()
            .is_none()
    );
    let preview = before.preview_audio_event_placement(cell, 1, 5).unwrap();
    assert_eq!(editor.project(), &before);
    editor
        .execute(
            C::EditAudioEvents {
                clip: cell,
                operation: AudioEventEdit::Place { event: 1, start: 5 },
            }
            .into(),
        )
        .unwrap();
    let after = editor.project().session_audio_clip(cell).unwrap();
    assert!(after.launch_repeats());
    assert_eq!(after.placement(), Some(preview.clip()));
}
