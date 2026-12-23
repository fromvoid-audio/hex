use super::*;
use crate::{Command, Created, Editor, Project};

#[test]
fn frame_occurrences_keep_source_separate_from_a_silent_repeat_gap() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48_000,
            frames: 10,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    let clip = editor.project().clip(clip).unwrap();
    for (phase, expected) in [
        (
            0,
            vec![(100, 106, 0, 6), (110, 116, 0, 6), (120, 123, 0, 3)],
        ),
        (
            3,
            vec![(100, 103, 3, 6), (107, 113, 0, 6), (117, 123, 0, 6)],
        ),
        (
            8,
            vec![(102, 108, 0, 6), (112, 118, 0, 6), (122, 123, 0, 1)],
        ),
    ] {
        let placement = AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Frames(23),
            cycle_phase: phase,
        };
        let projection = AudioViewProjection::from_parts_with_period(
            clip,
            editor.project().tempo_map(),
            projection::ProjectionParts {
                clock: AudioDomainClock::Frames(10),
                view: 0..6,
                start: 100,
                placement: Some(placement),
                displacement: 0,
                repeat_period: Some(10),
                lead_in: 0,
            },
        )
        .unwrap();
        let actual: Vec<_> = (0..projection.occurrence_count())
            .map(|index| {
                let occurrence = projection.occurrence(index).unwrap();
                (
                    occurrence.destination_start,
                    occurrence.destination_end,
                    occurrence.root_start,
                    occurrence.root_end,
                )
            })
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(projection.outer_frame_bounds(), (100, 123));
        assert_eq!(
            projection.play_start_position().unwrap(),
            (phase < 6).then_some(phase)
        );
        for frame in 100..123 {
            let p = (phase + frame - 100) % 10;
            assert_eq!(
                projection.root_position_for_frame(frame).unwrap(),
                (p < 6).then_some(p)
            );
        }
        for start in 100..=123 {
            for end in start..=123 {
                let mut expected = [false; 6];
                for frame in start..end {
                    let p = (phase + frame - 100) % 10;
                    if p < 6 {
                        expected[p as usize] = true;
                    }
                }
                let mut actual = [false; 6];
                for range in projection
                    .root_ranges_for_frames(start..end)
                    .unwrap()
                    .into_iter()
                    .flatten()
                {
                    for pos in range {
                        actual[pos as usize] = true;
                    }
                }
                assert_eq!(actual, expected, "phase={phase} range={start}..{end}");
            }
        }
        let seams = projection.repeat_boundaries().unwrap().unwrap();
        let expected_seams: Vec<u64> = (1..23)
            .filter(|elapsed| (phase + elapsed) % 10 == 0)
            .collect();
        assert_eq!(seams.count(), expected_seams.len() as u64);
        for (index, elapsed) in expected_seams.into_iter().enumerate() {
            assert_eq!(seams.boundary(index as u64), Some(elapsed));
            assert_eq!(projection.frame_at_elapsed(elapsed).unwrap(), 100 + elapsed);
        }
        let cycles = projection.retained_repeat_cycles().unwrap().unwrap();
        for index in 0..cycles.count() {
            let start = i128::from(index * 10) - i128::from(phase);
            assert_eq!(cycles.full_bounds(index), Some((start, start + 10)));
        }
    }
    let silent = AudioViewProjection::from_parts_with_period(
        clip,
        editor.project().tempo_map(),
        projection::ProjectionParts {
            clock: AudioDomainClock::Frames(10),
            view: 0..6,
            start: 100,
            placement: Some(AudioViewPlacement {
                mode: AudioViewMode::Repeat,
                outer_length: AudioDomainClock::Frames(1),
                cycle_phase: 8,
            }),
            displacement: 0,
            repeat_period: Some(10),
            lead_in: 0,
        },
    )
    .unwrap();
    assert_eq!(silent.occurrence_count(), 0);
    assert_eq!(silent.repeat_boundaries().unwrap(), None);
    let endpoint = AudioViewProjection::from_parts_with_period(
        clip,
        editor.project().tempo_map(),
        projection::ProjectionParts {
            clock: AudioDomainClock::Frames(10),
            view: 0..6,
            start: 100,
            placement: Some(AudioViewPlacement {
                mode: AudioViewMode::Repeat,
                outer_length: AudioDomainClock::Frames(2),
                cycle_phase: 8,
            }),
            displacement: 0,
            repeat_period: Some(10),
            lead_in: 0,
        },
    )
    .unwrap();
    assert_eq!(endpoint.repeat_boundaries().unwrap(), None);
    let offset = AudioViewProjection::from_parts_with_period(
        clip,
        editor.project().tempo_map(),
        projection::ProjectionParts {
            clock: AudioDomainClock::Frames(10),
            view: 2..8,
            start: 100,
            placement: Some(AudioViewPlacement {
                mode: AudioViewMode::Repeat,
                outer_length: AudioDomainClock::Frames(23),
                cycle_phase: 8,
            }),
            displacement: 0,
            repeat_period: Some(10),
            lead_in: 0,
        },
    )
    .unwrap();
    assert_eq!(offset.play_start_position().unwrap(), None);
    assert_eq!(offset.root_position_for_frame(102).unwrap(), Some(2));
    assert_eq!(offset.root_position_for_frame(108).unwrap(), None);
    assert_eq!(
        offset.root_ranges_for_frames(0..u64::MAX).unwrap(),
        [Some(2..8), None]
    );
    assert_eq!(
        offset.root_ranges_for_frames(108..112).unwrap(),
        [None, None]
    );
    assert!(
        offset
            .root_ranges_for_frames(std::ops::Range {
                start: 112,
                end: 108
            })
            .is_err()
    );
    let large = AudioViewProjection::from_parts_with_period(
        clip,
        editor.project().tempo_map(),
        projection::ProjectionParts {
            clock: AudioDomainClock::Frames(10),
            view: 2..8,
            start: 100,
            placement: Some(AudioViewPlacement {
                mode: AudioViewMode::Repeat,
                outer_length: AudioDomainClock::Frames(1_000_000_000_000),
                cycle_phase: 8,
            }),
            displacement: 0,
            repeat_period: Some(10),
            lead_in: 0,
        },
    )
    .unwrap();
    assert_eq!(
        large.root_ranges_for_frames(0..u64::MAX).unwrap(),
        [Some(2..8), None]
    );
    let seams = large.repeat_boundaries().unwrap().unwrap();
    assert_eq!(seams.count(), 100_000_000_000);
    assert_eq!(seams.boundary(0), Some(2));
    assert_eq!(seams.boundary(seams.count() - 1), Some(999_999_999_992));
    assert_eq!(seams.boundary(seams.count()), None);
    for period in [0, 5] {
        assert!(
            AudioViewProjection::from_parts_with_period(
                clip,
                editor.project().tempo_map(),
                projection::ProjectionParts {
                    clock: AudioDomainClock::Frames(10),
                    view: 0..6,
                    start: 100,
                    placement: Some(AudioViewPlacement {
                        mode: AudioViewMode::Repeat,
                        outer_length: AudioDomainClock::Frames(23),
                        cycle_phase: 0,
                    }),
                    displacement: 0,
                    repeat_period: Some(period),
                    lead_in: 0,
                },
            )
            .is_err()
        );
    }
}

fn silent_repeat() -> (Editor, crate::ClipId) {
    use crate::ClipCommand;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48_000,
            frames: 8,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    for operation in [
        AudioViewResizeOperation::RepeatOuterEnd { project_frame: 32 },
        AudioViewResizeOperation::CycleEnd { project_frame: 10 },
    ] {
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation,
            }))
            .unwrap();
    }
    (editor, clip)
}

#[test]
fn silent_repeat_can_extend_move_and_paste_a_range_starting_in_the_gap() {
    use crate::{ClipCommand, TimeRange, TrimEdge};
    let (mut editor, clip) = silent_repeat();
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Right,
            frame: 1_552,
        }))
        .unwrap();
    editor
        .execute(Command::from(ClipCommand::MoveClip {
            clip,
            track,
            start: 10,
        }))
        .unwrap();
    let range = TimeRange::new(vec![track], 49, 1_562).unwrap();
    let clipboard = editor.project().capture_time_range(&range).unwrap();
    editor
        .execute(Command::from(ClipCommand::PasteTimeRange {
            clipboard: clipboard.into(),
            track,
            frame: 1_580,
        }))
        .unwrap();
    let project = editor.project();
    let pasted = project.tracks()[0]
        .clips()
        .iter()
        .find(|c| c.start() == 1_580)
        .unwrap();
    let view = AudioViewProjection::new(pasted, project.tempo_map()).unwrap();
    assert_eq!(view.outer_frame_bounds(), (1_580, 3_093));
    assert_eq!(view.root_position_for_frame(1_580).unwrap(), None);
    assert_eq!(view.root_position_for_frame(1_581).unwrap(), Some(0));
    assert_eq!(view.root_position_for_frame(1_591).unwrap(), Some(0));
}

#[test]
fn silent_repeat_fragments_keep_phase_inside_audio_and_silence() {
    use crate::preview_clip_fragment_with_tempo;
    let (editor, clip) = silent_repeat();
    let project = editor.project();
    let tempo = project.tempo_map();
    let original = project.clip(clip).unwrap();
    for (start, end) in [(0, 9), (8, 10), (9, 29), (12, 31), (20, 32), (30, 32)] {
        let part = preview_clip_fragment_with_tempo(original, start, end, 100, tempo).unwrap();
        part.audio_edit()
            .unwrap()
            .validate(&part, tempo, 8)
            .unwrap();
        let projection = AudioViewProjection::new(&part, tempo).unwrap();
        for frame in start..end {
            let phase = frame % 10;
            assert_eq!(
                projection
                    .root_position_for_frame(100 + frame - start)
                    .unwrap(),
                (phase < 8).then_some(phase)
            );
        }
    }
}

#[test]
fn left_repeat_keeps_phase_across_whole_cycles_and_partial_silent_gaps() {
    use crate::ClipCommand;
    let (mut editor, clip) = silent_repeat();
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(ClipCommand::MoveClip {
            clip,
            track,
            start: 30,
        }))
        .unwrap();
    for (start, phase) in [(9, 9), (0, 0), (33, 3)] {
        let operation = AudioViewResizeOperation::RepeatOuterStart {
            project_frame: start,
        };
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation,
            }))
            .unwrap();
        let result = editor.project().clip(clip).unwrap();
        assert_eq!((result.start(), result.duration()), (start, 62 - start));
        let edit = result.audio_edit().unwrap();
        assert_eq!(edit.repeat_period, Some(10));
        assert_eq!(edit.placement.unwrap().cycle_phase, phase);
    }
    assert!(
        preview_view_resize(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            AudioViewResizeOperation::RepeatOuterStart { project_frame: 62 }
        )
        .is_err()
    );
}
