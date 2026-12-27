use crate::{AudioEventEdit, ClipId, Command, Created, Editor, Project, TrimEdge};

fn imported(frames: u64) -> (Editor, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "test".into(),
            path: "test.wav".into(),
            sample_rate: 48_000,
            frames,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    (editor, clip)
}

fn place(
    editor: &mut Editor,
    clip: ClipId,
    event: u64,
    start: i64,
) -> Result<Created, crate::Invalid> {
    editor.execute(Command::from(crate::ClipCommand::EditAudioEvents {
        clip,
        operation: AudioEventEdit::Place { event, start },
    }))
}

// (project start, project end, source frame at start) of every active event,
// in song time. Free placement must keep this stable outside the moved event.
fn song_events(editor: &Editor, clip: ClipId) -> Vec<(u64, u64, u64)> {
    let clip = editor.project().clip(clip).unwrap();
    let view = clip.audio_edit().map_or(0, |edit| edit.view_start);
    clip.audio_events()
        .events
        .iter()
        .map(|e| {
            (
                clip.start() + e.start - view,
                clip.start() + e.end - view,
                e.source_start,
            )
        })
        .collect()
}

#[test]
fn events_placed_past_either_edge_are_kept_and_revealed_by_widening() {
    let (mut editor, clip) = imported(100);
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    let window = |editor: &Editor| {
        let clip = editor.project().clip(clip).unwrap();
        (clip.start(), clip.duration())
    };
    let before = window(&editor);
    // Past the end: the timeline grows, the clip window stays.
    place(&mut editor, clip, 2, 130).unwrap();
    assert_eq!(window(&editor), before);
    assert_eq!(song_events(&editor, clip), [(0, 40, 0), (130, 190, 40)]);
    assert!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .has_retained_audio_roots()
    );
    // Before the origin: everything shifts by the lead, song time is unchanged.
    place(&mut editor, clip, 1, -25).unwrap();
    assert_eq!(window(&editor), before);
    let placed = editor.project().clip(clip).unwrap();
    let edit = placed.audio_edit().unwrap();
    assert_eq!(
        (edit.view_start, edit.view_end, edit.domain.clock.length()),
        (25, 125, 215)
    );
    // Song time is relative to the unchanged clip start, so the leading event
    // sits 25 frames before it (shown here relative to a clip start of 0).
    let events = placed.audio_events();
    let shown: Vec<_> = events
        .events
        .iter()
        .map(|e| (e.start, e.end, e.source_start))
        .collect();
    assert_eq!(shown, [(0, 40, 0), (155, 215, 40)]);
    // Widening the window reveals the far event at its placed song time.
    editor
        .execute(Command::from(crate::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Right,
            frame: 190,
        }))
        .unwrap();
    assert_eq!(window(&editor), (0, 190));
    assert!(editor.undo());
    assert!(editor.undo());
    assert_eq!(window(&editor), before);
    assert_eq!(song_events(&editor, clip), [(0, 40, 0), (130, 190, 40)]);
    assert!(editor.redo());
    assert!(editor.redo());
    assert_eq!(window(&editor), (0, 190));
}

#[test]
fn duplicates_use_fresh_ids_without_moving_the_source_window() {
    let (mut editor, clip) = imported(100);
    let before = editor.project().clone();
    let command = |start| {
        Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Duplicate { event: 1, start },
        })
    };
    for invalid in [i64::MIN, -1, 0, 99, i64::MAX] {
        assert!(editor.execute(command(invalid)).is_err());
        assert_eq!(editor.project(), &before);
    }
    for start in [-100, 100] {
        editor.execute(command(start)).unwrap();
        let after = editor.project().clone();
        let current = after.clip(clip).unwrap();
        let root = current.audio_event_root();
        let events = current.audio_events();
        let original = events.events.iter().find(|item| item.id == 1).unwrap();
        let copy = events.events.iter().find(|item| item.id == 2).unwrap();
        assert_eq!((current.start(), current.duration()), (0, 100));
        assert_eq!(original.start, root.view_start);
        assert_eq!(
            i128::from(copy.start) - i128::from(root.view_start),
            i128::from(start)
        );
        assert_eq!(
            (original.source, original.source_start),
            (copy.source, copy.source_start)
        );
        assert_eq!(original.length(), copy.length());
        assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetGain {
                    event: 2,
                    gain: crate::ClipGain::new(-4500).unwrap(),
                },
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .clip(clip)
                .unwrap()
                .audio_events()
                .events
                .iter()
                .find(|item| item.id == 1),
            Some(original)
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &after);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
        assert!(editor.undo());
    }
    editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![clip],
        )))
        .unwrap();
    let linked = editor.project().clone();
    assert!(editor.execute(command(-100)).is_err());
    assert_eq!(editor.project(), &linked);
}

#[test]
fn placement_refuses_unsupported_roots_and_unbounded_timelines() {
    let (mut editor, clip) = imported(100);
    let before = editor.project().clone();
    for start in [
        i64::MIN,
        i64::MAX,
        crate::MAX_SPARSE_AUDIO_TIMELINE_FRAMES as i64,
    ] {
        assert!(place(&mut editor, clip, 1, start).is_err());
    }
    assert!(place(&mut editor, clip, 9, 10).is_err());
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }))
        .unwrap();
    let musical = editor.project().clone();
    assert!(place(&mut editor, clip, 1, i64::MAX).is_err());
    assert_eq!(editor.project(), &musical);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}

#[test]
fn looping_audio_scope_preserves_the_arrangement_gate_in_each_clock() {
    use crate::{AudioClipTiming, AudioViewMode, AudioViewResizeOperation, BeatTime, Tempo};

    for (musical, frozen) in [(false, false), (true, false), (true, true)] {
        let (mut editor, clip) = imported(96_000);
        if musical {
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                }))
                .unwrap();
            editor
                .execute(Command::from(crate::TrackCommand::SetTempoPoint {
                    beat: BeatTime::ONE,
                    tempo: Tempo::new(160_000_000).unwrap(),
                }))
                .unwrap();
        }
        let length = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_root()
            .domain
            .clock
            .length();
        let cursor = length / 2;
        for operation in [
            AudioViewResizeOperation::ScopeRange {
                start: length / 4,
                end: length * 3 / 4,
                looping: true,
            },
            AudioViewResizeOperation::PlayStart { position: cursor },
        ] {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        if frozen {
            editor
                .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                    vec![clip],
                )))
                .unwrap();
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: false,
                }))
                .unwrap();
            assert!(matches!(
                editor
                    .project()
                    .clip(clip)
                    .unwrap()
                    .audio_event_root()
                    .timing,
                AudioClipTiming::Frozen { .. }
            ));
        }
        let before = editor.project().clone();
        let original = before.clip(clip).unwrap();
        let gate = (original.start(), original.duration());
        for (start, end, expected_cursor) in [
            (length * 3 / 8, length * 3 / 4, cursor),
            (length * 5 / 8, length, length * 5 / 8),
        ] {
            let operation = AudioViewResizeOperation::ScopeRange {
                start,
                end,
                looping: true,
            };
            let preview =
                crate::preview_audio_view_resize(original, before.tempo_map(), 96_000, operation)
                    .unwrap();
            assert_eq!((preview.start(), preview.duration()), gate);
            let root = preview.audio_event_root();
            assert_eq!((root.view_start, root.view_end), (start, end));
            let placement = root.placement.unwrap();
            assert_eq!(placement.mode, AudioViewMode::Repeat);
            assert_eq!(start + placement.cycle_phase, expected_cursor);
            assert_eq!(root.domain, original.audio_event_root().domain);
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation,
                }))
                .unwrap();
            assert_eq!(editor.project().clip(clip), Some(&preview));
            let after = editor.project().clone();
            assert!(editor.undo());
            assert_eq!(editor.project(), &before);
            assert!(editor.redo());
            assert_eq!(editor.project(), &after);
            assert!(editor.undo());
        }
    }
}

#[test]
fn legacy_looping_audio_scope_preserves_the_play_start_and_gate() {
    let (mut editor, clip) = imported(96_000);
    editor
        .execute(Command::from(crate::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }))
        .unwrap();
    let original = editor.project().clip(clip).unwrap();
    assert!(original.audio_edit().is_none());
    let gate = (original.start(), original.duration());
    editor
        .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
            clip,
            operation: crate::AudioViewResizeOperation::ScopeRange {
                start: 24_000,
                end: 48_000,
                looping: true,
            },
        }))
        .unwrap();
    let changed = editor.project().clip(clip).unwrap();
    assert_eq!((changed.start(), changed.duration()), gate);
    let projection =
        crate::AudioViewProjection::new(changed, editor.project().tempo_map()).unwrap();
    assert_eq!(changed.audio_edit().unwrap().repeat_lead_in, Some(24_000));
    assert_eq!(projection.occurrence_count(), 3);
    let first = projection.occurrence(0).unwrap();
    let repeat = projection.occurrence(1).unwrap();
    assert_eq!((first.root_start, first.root_end), (0, 48_000));
    assert_eq!((repeat.root_start, repeat.root_end), (24_000, 48_000));
}

#[test]
fn signed_musical_moves_preserve_the_scope_and_its_read_phase() {
    use crate::{AudioViewResizeOperation, BeatTime, WarpMode};

    let beat = BeatTime::ONE.raw();
    for (warped, looping) in [(false, false), (true, false), (true, true)] {
        let (mut editor, clip) = imported(96_000);
        if warped {
            let project = editor.project();
            let settings = crate::default_audio_warp(
                project.clip(clip).unwrap(),
                project.tempo_map(),
                WarpMode::RePitch,
            )
            .unwrap();
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }))
                .unwrap();
        } else {
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                }))
                .unwrap();
        }
        for operation in [
            AudioViewResizeOperation::ScopeRange {
                start: beat,
                end: 3 * beat,
                looping,
            },
            AudioViewResizeOperation::PlayStart {
                position: beat + beat / 2,
            },
        ] {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        let before = editor.project().clone();
        let original = before.clip(clip).unwrap();
        let root = original.audio_event_root();
        let events = original.editable_audio_events().unwrap();
        // A scope and its play marker change the read window. Neither
        // creates a source event at the visible start, even in Once mode.
        let [source] = events.events.as_slice() else {
            panic!("scope edits must keep the original event intact");
        };
        assert_eq!(source.start, 0);
        assert!(source.start < root.view_start && root.view_start < source.end);
        let (first, last) = before
            .audio_event_drag_bounds(clip, source.start, source.end)
            .unwrap();
        for destination in [-(beat as i64), (5 * beat) as i64] {
            assert!((first..=last).contains(&destination));
            let candidate = before
                .preview_audio_event_placement(clip, source.id, destination)
                .unwrap();
            place(&mut editor, clip, source.id, destination).unwrap();
            let placed = editor.project().clip(clip).unwrap();
            assert_eq!(placed, candidate.clip());
            assert_eq!(
                (placed.start(), placed.duration()),
                (original.start(), original.duration())
            );
            let next = placed.audio_event_root();
            assert_eq!(next.placement, root.placement);
            let translation = destination.min(0).unsigned_abs();
            assert_eq!(
                (next.view_start, next.view_end),
                (root.view_start + translation, root.view_end + translation)
            );
            assert_eq!(
                next.processing_origin().unwrap() + i128::from(translation),
                root.processing_origin().unwrap()
            );
            let moved = placed
                .audio_events()
                .events
                .into_iter()
                .find(|event| event.id == source.id)
                .unwrap();
            assert_eq!(
                i128::from(moved.start) - i128::from(translation),
                i128::from(destination)
            );
            assert_eq!(
                (moved.source_start, moved.length()),
                (source.source_start, source.length())
            );
            assert_eq!(next.domain.warp, root.domain.warp);
            let after = editor.project().clone();
            assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
            assert!(editor.undo());
            assert_eq!(editor.project(), &before);
            assert!(editor.redo());
            assert_eq!(editor.project(), &after);
            assert!(editor.undo());
        }
    }
}

#[test]
fn signed_range_moves_keep_whole_ids_split_sources_and_replace_through_gaps() {
    let (mut editor, clip) = imported(100);
    for operation in [
        AudioEventEdit::Split { at: 20 },
        AudioEventEdit::Split { at: 40 },
        AudioEventEdit::Split { at: 60 },
        AudioEventEdit::Split { at: 80 },
        AudioEventEdit::Delete { start: 40, end: 60 },
    ] {
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation,
            }))
            .unwrap();
    }
    let before = editor.project().clone();
    for (start, end, destination) in [
        (70, 10, 0),
        (10, 101, 0),
        (10, 70, i64::MIN),
        (10, 70, i64::MAX),
    ] {
        let operation = AudioEventEdit::PlaceRange {
            start,
            end,
            destination,
            fade_ms: None,
        };
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                    clip,
                    operation
                }))
                .is_err()
        );
        assert_eq!(editor.project(), &before);
    }
    for destination in [-65_i64, 25, 130] {
        let operation = AudioEventEdit::PlaceRange {
            start: 10,
            end: 70,
            destination,
            fade_ms: None,
        };
        let preview = editor
            .project()
            .preview_audio_event_edit(clip, &operation)
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation,
            }))
            .unwrap();
        let placed = editor.project().clip(clip).unwrap();
        assert_eq!(placed, preview.clip());
        assert_eq!((placed.start(), placed.duration()), (0, 100));
        let events = placed.audio_events();
        let view = placed.audio_event_root().view_start as i64;
        let shape = |id| {
            let e = events.events.iter().find(|e| e.id == id).unwrap();
            assert_eq!(
                preview.original_waveform_position(id, e.start),
                Some(e.source_start)
            );
            (e.start as i64 - view, e.end as i64 - view, e.source_start)
        };
        assert_eq!(shape(1), (0, 10, 0));
        assert_eq!(shape(6), (destination, destination + 10, 10));
        assert_eq!(shape(2), (destination + 10, destination + 30, 20));
        assert_eq!(shape(4), (destination + 50, destination + 60, 60));
        if destination == 25 {
            assert_eq!(shape(8), (85, 100, 85));
            assert!(!events.events.iter().any(|e| e.id == 5 || e.id == 7));
        } else {
            assert_eq!(shape(7), (70, 80, 70));
            assert_eq!(shape(5), (80, 100, 80));
        }
        let after = editor.project().clone();
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
        assert!(editor.undo());
    }
}

#[test]
fn long_frame_event_roots_refuse_links_and_linked_roots_keep_the_dense_limit() {
    let (mut editor, clip) = imported(100);
    let destination = crate::MAX_AUDIO_DOMAIN_FRAMES as i64 + 10;
    place(&mut editor, clip, 1, destination).unwrap();
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                vec![clip]
            )))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![clip],
        )))
        .unwrap();
    let before = editor.project().clone();
    assert!(place(&mut editor, clip, 1, destination).is_err());
    assert_eq!(editor.project(), &before);
}

#[test]
fn duplicate_range_refuses_to_overwrite_its_own_source() {
    let (mut editor, clip) = imported(100);
    let before = editor.project().clone();
    for destination in [59, 20, -19] {
        let operation = AudioEventEdit::DuplicateRange {
            start: 20,
            end: 60,
            destination,
        };
        let preview = editor.project().preview_audio_event_edit(clip, &operation);
        let committed = editor.execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation,
        }));
        assert!(committed.is_err(), "committed overlap at {destination}");
        assert!(preview.is_err(), "previewed overlap at {destination}");
        assert_eq!(editor.project(), &before);
    }
}

#[test]
fn duplicate_range_preserves_source_grows_container_and_undoes_atomically() {
    let (mut editor, clip) = imported(100);
    for op in [
        AudioEventEdit::Split { at: 40 },
        AudioEventEdit::Delete { start: 40, end: 60 },
    ] {
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: op,
            }))
            .unwrap();
    }
    let before = editor.project().clone();
    // Empty gap refuses without mutating.
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::DuplicateRange {
                    start: 40,
                    end: 60,
                    destination: 60,
                },
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);

    // Duplicating a range spanning events and a gap past the container end grows the clock.
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::DuplicateRange {
                start: 0,
                end: 100,
                destination: 100,
            },
        }))
        .unwrap();
    let after = editor.project().clone();
    let current = after.clip(clip).unwrap();
    assert_eq!((current.start(), current.duration()), (0, 100));
    let spans: Vec<_> = current
        .audio_events()
        .events
        .iter()
        .map(|e| (e.start, e.end, e.source_start))
        .collect();
    assert_eq!(
        spans,
        [(0, 40, 0), (60, 100, 60), (100, 140, 0), (160, 200, 60)]
    );
    assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn content_slide_retains_both_edges_and_recovers_from_silence() {
    for musical in [false, true] {
        let (mut editor, clip) = imported(96000);
        let fade = crate::ClipFade::new(96000, 0, 12000, 22000).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade,
            }))
            .unwrap();
        if musical {
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                }))
                .unwrap();
        }
        let length = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_event_root()
            .domain
            .clock
            .length() as i64;
        for (step, ticks) in [2 * length, -4 * length, 2 * length]
            .into_iter()
            .enumerate()
        {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: crate::AudioViewResizeOperation::Slide { ticks },
                }))
                .unwrap();
            let placed = editor.project().clip(clip).unwrap();
            assert_eq!((placed.start(), placed.duration()), (0, 96000));
            let projection =
                crate::AudioViewProjection::new(placed, editor.project().tempo_map()).unwrap();
            assert_eq!(
                placed
                    .visible_corner_fade(editor.project().tempo_map())
                    .unwrap(),
                fade
            );
            assert!(
                placed
                    .projected_outer_fade(editor.project().tempo_map())
                    .unwrap()
                    .is_some()
            );
            match step {
                0 => assert_eq!(projection.occurrence_count(), 0),
                1 => assert_eq!(placed.audio_events().events[0].start, 2 * length as u64),
                _ => assert_eq!(
                    projection.play_start_position().unwrap(),
                    Some(placed.audio_events().events[0].start)
                ),
            }
        }
    }
}

#[test]
fn grouped_gain_tracks_inserted_lead_and_rate_beyond_the_anchor_media() {
    let (mut editor, clip) = imported(100);
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    place(&mut editor, clip, 2, 130).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipSourceGain {
            clip,
            points: vec![crate::SourceGainPoint {
                frame: 190,
                gain_q16: 32768,
            }],
        }))
        .unwrap();
    let endpoint = |project: &Project| {
        project
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .source_gain[0]
            .frame
    };
    assert_eq!(
        endpoint(&editor.project().at_sample_rate(96_000).unwrap()),
        380
    );
    place(&mut editor, clip, 1, -25).unwrap();
    assert_eq!(endpoint(editor.project()), 215);
    assert!(editor.undo());
    assert_eq!(endpoint(editor.project()), 190);
}

#[test]
fn grouped_loop_toggle_repeats_the_view_without_looping_the_anchor_file() {
    let (mut editor, clip) = imported(100);
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    place(&mut editor, clip, 2, 130).unwrap();
    let before = editor.project().clip(clip).unwrap().audio_events();
    for looping in [true, false] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipLooping {
                clip,
                looping,
            }))
            .unwrap();
        let current = editor.project().clip(clip).unwrap();
        assert_eq!(current.audio_events(), before);
        assert!(!current.looping());
        assert_eq!(
            current.audio_edit().unwrap().is_view_looping(false),
            looping
        );
    }
}

#[test]
fn long_recording_scope_repeats_selected_frames() {
    let frames = 19_958_400;
    let (mut editor, clip) = imported(frames);
    editor
        .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
            clip,
            operation: crate::AudioViewResizeOperation::ScopeRange {
                start: 812_700,
                end: 831_600,
                looping: true,
            },
        }))
        .unwrap();
    let changed = editor.project().clip(clip).unwrap();
    assert_eq!(changed.duration(), frames);
    let view = crate::AudioViewProjection::new(changed, editor.project().tempo_map()).unwrap();
    let repeat = view.occurrence(1).unwrap();
    assert_eq!((repeat.root_start, repeat.root_end), (812_700, 831_600));
}

#[test]
fn long_recording_split_range_preserves_source_and_history() {
    let frames = 19_958_400;
    let (mut editor, _) = imported(frames);
    let before = editor.project().clone();
    let track = before.tracks()[0].id();
    let range = crate::TimeRange::new(vec![track], 812_700, 831_600).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SplitWithAutoFade {
            target: crate::SplitTarget::Range(range),
            milliseconds: 5,
        }))
        .unwrap();
    let clips = editor.project().track(track).unwrap().clips();
    assert_eq!(clips.len(), 3);
    assert_eq!(
        (clips[1].source_offset(), clips[1].duration()),
        (812_700, 18_900)
    );
    assert_eq!(clips[2].source_offset(), 831_600);
    assert_eq!(clips[2].duration(), frames - 831_600);
    assert_eq!(
        (clips[1].fade().fade_in(), clips[1].fade().fade_out()),
        (240, 240)
    );
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
}

#[test]
fn long_recording_event_splits_keep_the_direct_source_and_history() {
    let frames = 19_958_400;
    let (mut editor, clip) = imported(frames);
    let before = editor.project().clone();
    let edit = |operation| Command::from(crate::ClipCommand::EditAudioEvents { clip, operation });
    editor
        .execute(edit(AudioEventEdit::Split { at: 48000 }))
        .unwrap();
    editor
        .execute(edit(AudioEventEdit::SplitRange {
            start: 96000,
            end: 144000,
        }))
        .unwrap();
    assert_eq!(
        song_events(&editor, clip),
        vec![
            (0, 48000, 0),
            (48000, 96000, 48000),
            (96000, 144000, 96000),
            (144000, frames, 144000)
        ]
    );
    let after = editor.project().clone();
    let root = after.clip(clip).unwrap();
    assert_eq!(
        root.audio_edit().unwrap().direct_frame_event_gain(root),
        Some(crate::ClipGain::UNITY)
    );
    assert!(
        editor
            .execute(edit(AudioEventEdit::SetActive {
                events: vec![1],
                active: false
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &after);
    assert!(editor.undo() && editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo() && editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn linked_moves_cannot_shift_the_shared_origin_under_peer_windows() {
    let (mut editor, clip) = imported(100);
    editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![clip],
        )))
        .unwrap();
    let before = editor.project().clone();
    for operation in [
        AudioEventEdit::Place {
            event: 1,
            start: -20,
        },
        AudioEventEdit::PlaceRange {
            start: 0,
            end: 40,
            destination: -20,
            fade_ms: None,
        },
    ] {
        let preview = before.preview_audio_event_edit(clip, &operation);
        let result = editor.execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation,
        }));
        assert!(result.is_err(), "{result:?}");
        assert!(preview.is_err());
        assert_eq!(editor.project(), &before);
    }
    place(&mut editor, clip, 1, 20).unwrap();
    let moved = editor.project().clone();
    let (left, _) = moved.audio_event_drag_bounds(clip, 20, 60).unwrap();
    assert_eq!(left, 0);
    let operation = AudioEventEdit::PlaceRange {
        start: 20,
        end: 60,
        destination: left,
        fade_ms: None,
    };
    let preview = moved.preview_audio_event_edit(clip, &operation).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation,
        }))
        .unwrap();
    assert_eq!(editor.project().clip(clip).unwrap(), preview.clip());
    assert!(editor.undo());
    assert_eq!(editor.project(), &moved);

    let (first, last) = moved.audio_event_drag_bounds(clip, 20, 120).unwrap();
    assert_eq!(first, 0);
    assert_eq!(last as u64, crate::MAX_AUDIO_DOMAIN_FRAMES - 100);
    let destination = (-20_i64).clamp(first, last);
    let preview = moved
        .preview_audio_event_placement(clip, 1, destination)
        .unwrap();
    place(&mut editor, clip, 1, destination).unwrap();
    assert_eq!(editor.project().clip(clip).unwrap(), preview.clip());
    assert!(editor.undo());
    assert_eq!(editor.project(), &moved);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}

#[test]
fn separated_events_share_one_signed_translation_and_leave_gap_occupants_alone() {
    let (mut editor, clip) = imported(100);
    let command =
        |operation| Command::from(crate::ClipCommand::EditAudioEvents { clip, operation });
    for (start, end) in [(10, 30), (40, 60), (70, 100)] {
        editor
            .execute(command(AudioEventEdit::Delete { start, end }))
            .unwrap();
    }
    let before = editor.project().clone();
    let place = |events, delta, duplicate| AudioEventEdit::PlaceSelection {
        events,
        delta,
        duplicate,
    };
    for bad in [vec![], vec![1, 1], vec![1, 999]] {
        assert!(editor.execute(command(place(bad, 4, false))).is_err());
        assert_eq!(editor.project(), &before);
    }
    // Move the first event into the old position of the last. No selected
    // source may be carved before every selected event has been lifted.
    let op = place(vec![3, 1], 60, false);
    let preview = before.preview_audio_event_edit(clip, &op).unwrap();
    editor.execute(command(op)).unwrap();
    assert_eq!(editor.project().clip(clip).unwrap(), preview.clip());
    assert_eq!(
        song_events(&editor, clip),
        [(30, 40, 30), (60, 70, 0), (120, 130, 60)]
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    editor
        .execute(command(place(vec![1, 3], -5, false)))
        .unwrap();
    let moved = editor.project().clip(clip).unwrap();
    assert_eq!(moved.audio_edit().unwrap().view_start, 5);
    assert_eq!(
        moved
            .audio_events()
            .events
            .iter()
            .map(|e| (e.id, e.start, e.source_start))
            .collect::<Vec<_>>(),
        [(1, 0, 0), (2, 35, 30), (3, 60, 60)]
    );
    assert!(editor.undo());
    assert!(
        editor
            .execute(command(place(vec![1, 3], 60, true)))
            .is_err()
    );
    editor
        .execute(command(place(vec![1, 3], 15, true)))
        .unwrap();
    assert_eq!(
        song_events(&editor, clip),
        [
            (0, 10, 0),
            (15, 25, 0),
            (30, 40, 30),
            (60, 70, 60),
            (75, 85, 60)
        ]
    );
}
