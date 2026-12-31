use super::*;
#[test]
fn range_split_matches_successive_boundary_splits_and_preserves_input_on_id_exhaustion() {
    let root = AudioEvents::identity(100)
        .edited(AudioEventEdit::Delete { start: 30, end: 50 }, 100)
        .unwrap();
    for (start, end) in [(0, 100), (30, 50), (20, 75), (38, 45), (55, 68)] {
        let expected = root
            .edited(AudioEventEdit::Split { at: start }, 100)
            .unwrap()
            .edited(AudioEventEdit::Split { at: end }, 100)
            .unwrap();
        assert_eq!(
            root.edited(AudioEventEdit::SplitRange { start, end }, 100)
                .unwrap(),
            expected
        );
    }
    let mut exhausted = root;
    exhausted.next_id = u64::MAX - 1;
    let before = exhausted.clone();
    assert!(
        exhausted
            .edited(AudioEventEdit::SplitRange { start: 10, end: 15 }, 100)
            .is_err()
    );
    assert_eq!(exhausted, before);
}

#[test]
fn chronological_events_accept_unordered_ids_but_refuse_a_distant_duplicate() {
    let mut root = AudioEvents::identity(3);
    root.next_id = 100;
    let event = root.events[0];
    root.events = [7, 91, 12]
        .into_iter()
        .enumerate()
        .map(|(i, id)| AudioEvent {
            id,
            start: i as u64,
            end: i as u64 + 1,
            source_start: i as u64,
            ..event
        })
        .collect();
    root.validate(3).unwrap();
    root.events[2].id = root.events[0].id;
    assert!(root.validate(3).is_err());
}

#[test]
fn overwrites_preserve_boundary_fragments_and_leave_exhausted_ids_intact() {
    let mut root = AudioEvents::identity(32);
    let unchanged = root.clone();
    root.next_id = u64::MAX;
    let exhausted = root.clone();
    assert!(root.carve(8, 16).is_err());
    assert_eq!(root, exhausted);
    let mut root = unchanged;
    root.carve(8, 16).unwrap();
    assert_eq!(
        root.events
            .iter()
            .map(|event| (event.id, event.start, event.end, event.source_start))
            .collect::<Vec<_>>(),
        [(1, 0, 8, 0), (2, 16, 32, 16)]
    );
    let cut = root.clone();
    root.carve(8, 16).unwrap();
    assert_eq!(root, cut);
    root.carve(0, 32).unwrap();
    assert!(root.events.is_empty());
}

#[test]
fn range_move_matches_separate_delete_and_paste_for_overlapping_and_empty_spans() {
    let source = AudioEvents::identity(100)
        .edited(AudioEventEdit::Delete { start: 30, end: 50 }, 100)
        .unwrap();
    for (start, end, destination) in [(0, 20, 10), (20, 50, 0), (30, 45, 70), (40, 65, 75)] {
        let copied = source.copy_range(start, end);
        let expected = source
            .edited(AudioEventEdit::Delete { start, end }, 100)
            .unwrap()
            .edited(
                AudioEventEdit::Paste {
                    at: destination,
                    length: end - start,
                    events: copied,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            source
                .edited(
                    AudioEventEdit::MoveRange {
                        start,
                        end,
                        destination,
                        fade_ms: None,
                    },
                    100
                )
                .unwrap(),
            expected
        );
    }
}

#[test]
fn empty_gaps_and_reversed_clipboard_ranges_have_no_events() {
    let events = AudioEvents::identity(32)
        .edited(AudioEventEdit::Delete { start: 8, end: 16 }, 32)
        .unwrap();
    for (a, b) in [(0, 0), (8, 16), (32, u64::MAX), (19, 18)] {
        assert!(events.copy_range(a, b).is_empty());
    }
    let copied = events.copy_range(7, 17);
    assert_eq!(
        copied
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect::<Vec<_>>(),
        [(0, 1, 7), (9, 10, 16)]
    );
}

#[test]
fn gain_is_local_atomic_and_survives_split_trim_copy_and_inactivation() {
    let initial = AudioEvents::identity(100);
    let gain = crate::ClipGain::new(-6_000).unwrap();
    assert!(
        initial
            .edited(AudioEventEdit::SetGain { event: 99, gain }, 100)
            .is_err()
    );
    assert_eq!(initial.events[0].gain, crate::ClipGain::UNITY);
    let gained = initial
        .edited(AudioEventEdit::SetGain { event: 1, gain }, 100)
        .unwrap();
    assert_eq!(gained.events[0].gain, gain);
    assert_eq!(
        gained
            .edited(AudioEventEdit::SetGain { event: 1, gain }, 100)
            .unwrap(),
        gained
    );
    let split = gained
        .edited(AudioEventEdit::Split { at: 40 }, 100)
        .unwrap();
    assert!(split.events.iter().all(|event| event.gain == gain));
    let other = crate::ClipGain::new(3_000).unwrap();
    let changed = split
        .edited(
            AudioEventEdit::SetGain {
                event: 2,
                gain: other,
            },
            100,
        )
        .unwrap();
    assert_eq!(changed.events[0], split.events[0]);
    let trimmed = changed
        .edited(
            AudioEventEdit::Trim {
                event: 2,
                start: 50,
                end: 90,
            },
            100,
        )
        .unwrap();
    let inactive = trimmed
        .edited(
            AudioEventEdit::SetActive {
                events: vec![2],
                active: false,
            },
            100,
        )
        .unwrap();
    assert_eq!(inactive.events[1].gain, other);
    let copied = inactive.copy_range(20, 90);
    let pasted = initial
        .edited(
            AudioEventEdit::Paste {
                at: 0,
                length: 70,
                events: copied,
            },
            100,
        )
        .unwrap();
    assert_eq!(pasted.events[0].gain, gain);
    assert!(
        pasted
            .events
            .iter()
            .any(|event| !event.active && event.gain == other)
    );
}

#[test]
fn activation_is_atomic_and_survives_split_and_copy() {
    let initial = AudioEvents::identity(100);
    assert!(
        initial
            .edited(
                AudioEventEdit::SetActive {
                    events: vec![1, 2],
                    active: false
                },
                100
            )
            .is_err()
    );
    assert!(
        initial
            .edited(
                AudioEventEdit::SetActive {
                    events: vec![1, 1],
                    active: false
                },
                100
            )
            .is_err()
    );
    let inactive = initial
        .edited(
            AudioEventEdit::SetActive {
                events: vec![1],
                active: false,
            },
            100,
        )
        .unwrap();
    let split = inactive
        .edited(AudioEventEdit::Split { at: 40 }, 100)
        .unwrap();
    assert!(split.events.iter().all(|event| !event.active));
    let copied = split.copy_range(10, 50);
    assert_eq!(copied.len(), 2);
    assert!(copied.iter().all(|event| !event.active));
    let pasted = split
        .edited(
            AudioEventEdit::Paste {
                at: 50,
                length: 40,
                events: copied,
            },
            100,
        )
        .unwrap();
    assert!(pasted.events.iter().all(|event| !event.active));
}
#[test]
fn split_move_overwrite_trim_and_range_clipboard_preserve_source_coordinates() {
    let identity = AudioEvents::identity(100);
    let split = identity
        .edited(AudioEventEdit::Split { at: 30 }, 100)
        .unwrap();
    assert_eq!(
        split
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect::<Vec<_>>(),
        vec![(0, 30, 0), (30, 100, 30)]
    );
    let moved = split
        .edited(
            AudioEventEdit::Move {
                event: 1,
                start: 50,
            },
            100,
        )
        .unwrap();
    assert_eq!(
        moved
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect::<Vec<_>>(),
        vec![(30, 50, 30), (50, 80, 0), (80, 100, 80)]
    );
    let trim = moved
        .edited(
            AudioEventEdit::Trim {
                event: 1,
                start: 55,
                end: 75,
            },
            100,
        )
        .unwrap();
    assert_eq!(
        trim.events.iter().find(|e| e.id == 1).unwrap().source_start,
        5
    );
    let copied = trim.copy_range(40, 85);
    let pasted = trim
        .edited(
            AudioEventEdit::Paste {
                at: 0,
                length: 45,
                events: copied,
            },
            100,
        )
        .unwrap();
    assert_eq!(
        pasted
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect::<Vec<_>>(),
        vec![
            (0, 10, 40),
            (15, 35, 5),
            (40, 45, 80),
            (45, 50, 45),
            (55, 75, 5),
            (80, 100, 80)
        ]
    );
    let cut = pasted
        .edited(AudioEventEdit::Delete { start: 10, end: 80 }, 100)
        .unwrap();
    assert_eq!(
        cut.events
            .iter()
            .map(|e| (e.start, e.end))
            .collect::<Vec<_>>(),
        vec![(0, 10), (80, 100)]
    );
    assert!(
        cut.edited(
            AudioEventEdit::Move {
                event: 1,
                start: u64::MAX
            },
            100
        )
        .is_err()
    );
    assert_eq!(identity.events[0].end, 100);
}
#[test]
fn console_source_windows_accept_inner_edits_and_reject_invalid_edits_atomically() {
    use crate::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "original.wav".into(),
            sample_rate: 48000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let before_copy = editor.project().clone();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let before_cell = editor.project().clone();
    let Created::SessionClip(console) = editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: clip,
                scene,
            },
        ))
        .unwrap()
    else {
        panic!("cell")
    };
    let before = editor.project().clone();
    let change = |operation| {
        Command::from(crate::ClipCommand::EditAudioEvents {
            clip: console,
            operation,
        })
    };
    editor
        .execute(change(AudioEventEdit::Delete { start: 10, end: 20 }))
        .unwrap();
    let edited = editor.project().clone();
    assert_eq!(edited.clip(clip), before.clip(clip));
    assert_eq!(
        edited
            .session_audio_clip(console)
            .unwrap()
            .placement()
            .unwrap()
            .audio_events()
            .events
            .len(),
        2
    );
    assert!(editor.undo());
    assert_eq!(*editor.project(), before);
    assert!(
        editor
            .execute(change(AudioEventEdit::Move {
                event: 999,
                start: 5
            }))
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    assert!(editor.redo());
    assert_eq!(*editor.project(), edited);
    assert!(editor.undo());
    let mut warp = editor
        .project()
        .audio_warp_settings_for_enable(console)
        .unwrap();
    assert!(warp.insert_marker(50).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip: console,
            settings: Some(warp.clone()),
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .audio_warp_settings_for_enable(console)
            .unwrap(),
        warp
    );
    assert!(editor.undo());
    assert_eq!(*editor.project(), before);
    assert!(editor.undo());
    let mut expected = before_cell.snapshot();
    // Global IDs remain monotonic across undo; musical state is restored.
    expected.next_id = editor.project().snapshot().next_id;
    assert_eq!(
        editor.project().snapshot(),
        expected,
        "refusal adds no history edge"
    );
    assert!(editor.undo());
    let mut expected = before_copy.snapshot();
    expected.next_id = editor.project().snapshot().next_id;
    assert_eq!(editor.project().snapshot(), expected);
}
#[test]
fn grouped_warp_forks_only_the_selected_retained_audio_source() {
    use crate::{BeatTime, ClipFade, Command, Created, Editor};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, asset, clip } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "warp source".into(),
            path: "warp.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("audio source");
    };
    let mut warp = editor
        .project()
        .audio_warp_settings_for_enable(clip)
        .unwrap();
    assert!(warp.insert_marker(24_000).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp.clone()),
        }))
        .unwrap();
    let Created::Clip(other) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track,
            asset,
            start: 97_000,
            duration: 1_000,
            source_offset: 0,
            source_length: 1_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("adjacent audio");
    };
    let Created::Clip(group) = editor
        .execute(Command::from(crate::ClipCommand::GroupClips(vec![
            clip, other,
        ])))
        .unwrap()
    else {
        panic!("group");
    };
    let command = |operation| {
        Command::from(crate::ClipCommand::EditAudioEvents {
            clip: group,
            operation,
        })
    };
    editor
        .execute(command(AudioEventEdit::Split { at: 48_000 }))
        .unwrap();
    editor
        .execute(command(AudioEventEdit::SetFade {
            event: 1,
            fade: Some(AudioEventFade::new(0, ClipFade::new(48_000, 0, 64, 32).unwrap()).unwrap()),
        }))
        .unwrap();
    let before = editor.project().clone();
    let events = before.clip(group).unwrap().audio_events();
    let [selected, sibling, _] = events.events.as_slice() else {
        panic!("split retained events");
    };
    assert_eq!(selected.source, sibling.source);
    assert_ne!(selected.source, 0);

    let mut shifted = warp.clone();
    let beat = shifted.markers[1].beat.raw();
    assert!(
        shifted
            .move_marker(24_000, BeatTime::from_raw(beat + BeatTime::ONE.raw() / 8))
            .unwrap()
    );
    editor
        .execute(command(AudioEventEdit::SetRetainedWarp {
            event: selected.id,
            settings: shifted.clone(),
        }))
        .unwrap();
    let after = editor.project().clone();
    let changed = after.clip(group).unwrap().audio_events();
    assert_eq!(changed.events[1..], events.events[1..]);
    assert_eq!(changed.sources.len(), events.sources.len() + 1);
    assert_eq!(changed.sources[..events.sources.len()], events.sources);
    let edited = changed.events[0];
    assert_ne!(edited.source, selected.source);
    assert_eq!(
        AudioEvent {
            source: selected.source,
            ..edited
        },
        *selected
    );
    let fork = changed
        .sources
        .iter()
        .find(|root| root.id == edited.source)
        .unwrap();
    assert_eq!(
        fork.clip.audio_edit().unwrap().domain.warp.as_ref(),
        Some(&shifted)
    );
    assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);

    let mut invalid = shifted.clone();
    invalid.markers[1].beat = invalid.markers[0].beat;
    assert!(
        editor
            .execute(command(AudioEventEdit::SetRetainedWarp {
                event: selected.id,
                settings: invalid,
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &after);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn split_marker_move_keeps_both_sources_in_the_live_beat_clock() {
    use crate::{AudioDomainClock, BeatTime, ClipFade, Command, Created, Editor, Tempo};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "split warp".into(),
            path: "split-warp.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("audio source");
    };
    let mut warp = editor
        .project()
        .audio_warp_settings_for_enable(clip)
        .unwrap();
    assert!(warp.insert_marker(24_000).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp.clone()),
        }))
        .unwrap();
    let command =
        |operation| Command::from(crate::ClipCommand::EditAudioEvents { clip, operation });
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let clock = root.domain.clock;
    assert!(matches!(clock, AudioDomainClock::Beats(_)));
    let split = clock.length() / 2;
    editor
        .execute(command(AudioEventEdit::Split { at: split }))
        .unwrap();
    let fade = AudioEventFade::new(0, ClipFade::new(split, 0, split / 4, 0).unwrap()).unwrap();
    editor
        .execute(command(AudioEventEdit::SetFade {
            event: 1,
            fade: Some(fade),
        }))
        .unwrap();
    let before = editor.project().clone();
    let events = before.clip(clip).unwrap().audio_events();
    let [selected, sibling] = events.events.as_slice() else {
        panic!("one split and one sibling");
    };
    assert_eq!((selected.source, sibling.source), (0, 0));

    let mut shifted = warp.clone();
    let beat = warp.markers[1].beat.raw() + BeatTime::ONE.raw() / 8;
    assert!(
        shifted
            .move_marker(24_000, BeatTime::from_raw(beat))
            .unwrap()
    );
    editor
        .execute(command(AudioEventEdit::SetRetainedWarp {
            event: selected.id,
            settings: shifted,
        }))
        .expect("a split event can edit a marker without reauthoring its sibling");
    let after = editor.project().clone();
    let clip_after = after.clip(clip).unwrap();
    let root = clip_after.audio_event_root();
    let changed = clip_after.audio_events();
    let edited = changed.events[0];
    assert_ne!(edited.source, selected.source);
    assert_eq!(
        AudioEvent {
            source: selected.source,
            ..edited
        },
        *selected
    );
    assert_eq!(changed.events[1..], [*sibling]);
    assert_eq!(root.domain.warp.as_ref(), Some(&warp));
    for source in [edited.source, sibling.source] {
        assert_eq!(root.event_source_clock(source).unwrap(), clock);
    }
    for rate in [24_000, 44_100] {
        let converted = after.at_sample_rate(rate).unwrap();
        let content = converted.clip(clip).unwrap().audio_events();
        let markers = &content.warp_source(edited.source).unwrap().markers;
        assert_eq!(markers[1].beat, BeatTime::from_raw(beat));
        assert_eq!(markers[1].source_frame, u64::from(rate) / 2);
        assert_eq!(markers.last().unwrap().source_frame, u64::from(rate) * 2);
        assert_eq!(content.events, changed.events);
        assert_eq!(
            Project::from_snapshot(converted.snapshot()).unwrap(),
            converted
        );
    }
    let old_end = root
        .event_source_frame_at(edited.source, clock.length(), after.tempo_map())
        .unwrap();
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
    editor
        .execute(Command::from(crate::TrackCommand::SetTempoPoint {
            beat: BeatTime::ONE,
            tempo: Tempo::new(180_000_000).unwrap(),
        }))
        .unwrap();
    let project = editor.project();
    let actual = project.clip(clip).unwrap().audio_event_root();
    let edited_end = actual
        .event_source_frame_at(edited.source, clock.length(), project.tempo_map())
        .unwrap();
    let sibling_end = actual
        .event_source_frame_at(sibling.source, clock.length(), project.tempo_map())
        .unwrap();
    assert_ne!(edited_end, old_end);
    assert_eq!(edited_end, sibling_end);
}

#[test]
fn moving_an_audio_event_to_its_current_start_preserves_the_clip() {
    use crate::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "take".into(),
            path: "take.wav".into(),
            sample_rate: 48000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 48 },
        }))
        .unwrap();
    let before = editor.project().clone();
    let original = before.clip(clip).unwrap();
    let stored = original.audio_events();
    for event in &stored.events {
        let operation = AudioEventEdit::Move {
            event: event.id,
            start: event.start,
        };
        let preview = original
            .preview_audio_event_edit(operation.clone(), before.tempo_map())
            .unwrap();
        assert_eq!(preview, stored, "stationary move removed an event");
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation,
            }))
            .unwrap();
        assert_eq!(editor.project(), &before);
    }
}

#[test]
fn canonical_events_undo_and_outer_splits_keep_the_full_retained_sequence() {
    use crate::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "test".into(),
            path: "test.wav".into(),
            sample_rate: 48000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 30 },
        }))
        .unwrap();
    let events = editor.project().clip(clip).unwrap().audio_events();
    assert_eq!(events.events.len(), 2);
    assert!(editor.undo());
    assert!(editor.project().clip(clip).unwrap().audio_edit().is_none());
    assert!(editor.redo());
    let Created::Clip(right) = editor
        .execute(Command::from(crate::ClipCommand::SplitClip {
            clip,
            frame: 50,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    assert_eq!(editor.project().clip(clip).unwrap().audio_events(), events);
    assert_eq!(editor.project().clip(right).unwrap().audio_events(), events);
}

#[cfg(test)]
mod range_tests {
    use super::*;
    #[test]
    fn range_move_and_insert_preserve_holes_and_source_coordinates_with_finite_capacity() {
        let initial = AudioEvents::identity(100);
        let split = initial
            .edited(AudioEventEdit::SplitRange { start: 20, end: 40 }, 100)
            .unwrap();
        assert_eq!(
            split
                .events
                .iter()
                .map(|e| (e.start, e.end))
                .collect::<Vec<_>>(),
            vec![(0, 20), (20, 40), (40, 100)]
        );
        let cut = split
            .edited(AudioEventEdit::Delete { start: 40, end: 60 }, 100)
            .unwrap();
        let moved = cut
            .edited(
                AudioEventEdit::MoveRange {
                    start: 20,
                    end: 60,
                    destination: 60,
                    fade_ms: None,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            moved
                .events
                .iter()
                .map(|e| (e.start, e.end, e.source_start))
                .collect::<Vec<_>>(),
            vec![(0, 20, 0), (60, 80, 20)]
        );
        let clipboard = moved.copy_range(0, 20);
        let inserted = moved
            .edited(
                AudioEventEdit::Insert {
                    at: 0,
                    length: 20,
                    events: clipboard,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            inserted
                .events
                .iter()
                .map(|e| (e.start, e.end, e.source_start))
                .collect::<Vec<_>>(),
            vec![(0, 20, 0), (20, 40, 0), (80, 100, 20)]
        );
        assert!(
            inserted
                .edited(
                    AudioEventEdit::Insert {
                        at: 0,
                        length: 1,
                        events: vec![]
                    },
                    100
                )
                .is_err()
        );
        let moved_id = moved.events.iter().find(|e| e.start == 60).unwrap().id;
        let extended = moved
            .edited(
                AudioEventEdit::Trim {
                    event: moved_id,
                    start: 55,
                    end: 85,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            extended
                .events
                .iter()
                .find(|e| e.id == moved_id)
                .unwrap()
                .source_start,
            15
        );
    }
    #[test]
    fn splitting_at_capacity_refuses_without_mutating_the_sequence() {
        let sequence = AudioEvents {
            warp_sources: Vec::new(),
            sources: Vec::new(),
            next_id: MAX_AUDIO_EVENTS as u64 + 1,
            events: (0..MAX_AUDIO_EVENTS as u64)
                .map(|i| AudioEvent {
                    active: true,
                    gain: crate::ClipGain::UNITY,
                    source: 0,
                    id: i + 1,
                    start: i * 4,
                    end: i * 4 + 2,
                    source_start: i * 4,
                    fade: None,
                })
                .collect(),
        };
        sequence.validate(MAX_AUDIO_EVENTS as u64 * 4).unwrap();
        assert!(
            sequence
                .edited(AudioEventEdit::Split { at: 1 }, MAX_AUDIO_EVENTS as u64 * 4)
                .is_err()
        );
        assert_eq!(sequence.events.len(), MAX_AUDIO_EVENTS);
    }
}

#[cfg(test)]
mod cropped_capacity_regression {
    use super::*;
    use crate::{Command, Created, Editor};
    #[test]
    fn delete_from_cropped_full_sequence_checks_final_capacity_and_undo() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "capacity".into(),
                path: "capacity.wav".into(),
                sample_rate: 48000,
                frames: 4096,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        let mut project = editor.project().clone();
        let mut root = project.clip(clip).unwrap().audio_event_root();
        Arc::make_mut(&mut root.domain).events = Some(Arc::new(AudioEvents {
            warp_sources: Vec::new(),
            sources: Vec::new(),
            next_id: 1025,
            events: (0..1024)
                .map(|i| AudioEvent {
                    active: true,
                    gain: crate::ClipGain::UNITY,
                    source: 0,
                    id: i + 1,
                    start: i * 4,
                    end: i * 4 + 4,
                    source_start: i * 4,
                    fade: None,
                })
                .collect(),
        }));
        project.clip_mut(clip).unwrap().edit = Some(Arc::new(root));
        let full = project
            .clip(clip)
            .unwrap()
            .editable_audio_events_view()
            .unwrap();
        assert!(matches!(full, std::borrow::Cow::Borrowed(_)));
        assert_eq!(
            full.as_ref(),
            &project.clip(clip).unwrap().editable_audio_events().unwrap()
        );
        let mut editor = Editor::new(project, 8).unwrap();
        let Created::Clip(right) = editor
            .execute(Command::from(crate::ClipCommand::SplitClip {
                clip,
                frame: 2,
            }))
            .unwrap()
        else {
            panic!("split")
        };
        let before = editor.project().clone();
        assert!(
            editor
                .project()
                .clip(right)
                .unwrap()
                .editable_audio_events()
                .is_ok(),
            "virtual crop boundaries must remain editable at capacity"
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                    clip: right,
                    operation: AudioEventEdit::Split { at: 3 },
                }))
                .is_err(),
            "an increasing edit must still enforce the final limit"
        );
        assert_eq!(*editor.project(), before);
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip: right,
                operation: AudioEventEdit::Delete {
                    start: 2,
                    end: 4096,
                },
            }))
            .unwrap();
        let sequence = editor.project().clip(right).unwrap().audio_events();
        assert_eq!(sequence.events.len(), 1);
        assert_eq!((sequence.events[0].start, sequence.events[0].end), (0, 2));
        sequence.validate(4096).unwrap();
        assert!(editor.undo());
        assert_eq!(*editor.project(), before);
    }

    #[test]
    fn set_range_active_splits_only_changed_boundaries_handles_mixed_and_empty_ranges_and_undoes_atomically()
     {
        let root = AudioEvents::identity(100);
        assert_eq!(root.range_has_active_events(20, 60), Some(true));
        assert_eq!(root.range_has_active_events(60, 60), None);
        assert!(
            root.edited(
                AudioEventEdit::SetRangeActive {
                    start: 60,
                    end: 60,
                    active: false,
                },
                100,
            )
            .is_err()
        );
        assert!(
            root.edited(
                AudioEventEdit::SetRangeActive {
                    start: 20,
                    end: 101,
                    active: false,
                },
                100,
            )
            .is_err()
        );

        // Mute middle [20, 60) -> splits into [0,20) active, [20,60) inactive, [60,100) active.
        let muted = root
            .edited(
                AudioEventEdit::SetRangeActive {
                    start: 20,
                    end: 60,
                    active: false,
                },
                100,
            )
            .unwrap();
        let spans = |e: &AudioEvents| {
            e.events
                .iter()
                .map(|ev| (ev.start, ev.end, ev.active))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            spans(&muted),
            vec![(0, 20, true), (20, 60, false), (60, 100, true)]
        );
        assert_eq!(muted.range_has_active_events(20, 60), Some(false));
        assert_eq!(muted.range_has_active_events(10, 40), Some(true));

        // Muting an already-muted subrange must not split it further.
        assert_eq!(
            muted
                .edited(
                    AudioEventEdit::SetRangeActive {
                        start: 30,
                        end: 50,
                        active: false,
                    },
                    100,
                )
                .unwrap(),
            muted
        );

        // Mixed range [10, 40) muted -> splits only the active left event at 10, leaving [20, 60) intact.
        let mixed = muted
            .edited(
                AudioEventEdit::SetRangeActive {
                    start: 10,
                    end: 40,
                    active: false,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            spans(&mixed),
            vec![
                (0, 10, true),
                (10, 20, false),
                (20, 60, false),
                (60, 100, true),
            ]
        );

        // Unmuting [10, 40) -> splits [20, 60) at 40 and activates [10, 20) and [20, 40).
        let unmuted = mixed
            .edited(
                AudioEventEdit::SetRangeActive {
                    start: 10,
                    end: 40,
                    active: true,
                },
                100,
            )
            .unwrap();
        assert_eq!(
            spans(&unmuted),
            vec![
                (0, 10, true),
                (10, 20, true),
                (20, 40, true),
                (40, 60, false),
                (60, 100, true),
            ]
        );

        // Deleted empty gap returns None from range_has_active_events and SetRangeActive is a no-op.
        let gapped = root
            .edited(AudioEventEdit::Delete { start: 30, end: 50 }, 100)
            .unwrap();
        assert_eq!(gapped.range_has_active_events(30, 50), None);
        assert_eq!(
            gapped
                .edited(
                    AudioEventEdit::SetRangeActive {
                        start: 30,
                        end: 50,
                        active: false,
                    },
                    100,
                )
                .unwrap(),
            gapped
        );

        // Atomic Undo/Redo through Editor.
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "range-mute".into(),
                path: "range-mute.wav".into(),
                sample_rate: 48_000,
                frames: 100,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let before = editor.project().clone();
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetRangeActive {
                    start: 25,
                    end: 75,
                    active: false,
                },
            }))
            .unwrap();
        assert_eq!(
            spans(&editor.project().clip(clip).unwrap().audio_events()),
            vec![(0, 25, true), (25, 75, false), (75, 100, true)]
        );
        assert!(editor.undo());
        assert_eq!(*editor.project(), before);
        assert!(editor.redo());
        assert_eq!(
            spans(&editor.project().clip(clip).unwrap().audio_events()),
            vec![(0, 25, true), (25, 75, false), (75, 100, true)]
        );
    }

    #[test]
    fn changing_play_start_or_loop_scope_does_not_split_audio_events() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "loop-scope".into(),
                path: "loop-scope.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let original = editor.project().clip(clip).unwrap().audio_events();
        for position in [24_000, 12_000] {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: crate::AudioViewResizeOperation::PlayStart { position },
                }))
                .unwrap();
            let current = editor.project().clip(clip).unwrap();
            assert_eq!(current.duration(), 96_000 - position);
            assert_eq!(current.editable_audio_events().unwrap(), original);
        }
        assert!(editor.undo());
        assert!(editor.undo());
        for operation in [
            crate::AudioViewResizeOperation::ScopeRange {
                start: 24_000,
                end: 72_000,
                looping: true,
            },
            crate::AudioViewResizeOperation::CycleRange {
                start: 12_000,
                end: 60_000,
                looping: true,
            },
        ] {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation,
                }))
                .unwrap();
            let current = editor.project().clip(clip).unwrap();
            let editable = current.editable_audio_events().unwrap();
            assert_eq!(editable.events.len(), 1);
            assert_eq!(
                (editable.events[0].start, editable.events[0].end),
                (0, 96_000)
            );
        }
        // Subsequent inner edit must keep the single event unsplit at loop bounds.
        editor
            .execute(Command::from(crate::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetGain {
                    event: 1,
                    gain: crate::ClipGain::new(-3_000).unwrap(),
                },
            }))
            .unwrap();
        let events = editor.project().clip(clip).unwrap().audio_events();
        assert_eq!(events.events.len(), 1);
        assert_eq!((events.events[0].start, events.events[0].end), (0, 96_000));
    }
}

#[test]
fn gain_batch_matches_ids_and_rejects_missing_or_duplicate_targets_atomically() {
    let events = AudioEvents::identity(100)
        .edited(AudioEventEdit::Split { at: 40 }, 100)
        .unwrap();
    let a = events.events[0].id;
    let b = events.events[1].id;
    let low = crate::ClipGain::new(-2000).unwrap();
    let high = crate::ClipGain::new(3000).unwrap();
    let apply = |gains| events.edited(AudioEventEdit::SetGains { gains }, 100);
    for invalid in [
        vec![],
        vec![(a, low), (a, high)],
        vec![(a, low), (99, high)],
    ] {
        assert!(apply(invalid).is_err());
    }
    assert!(
        events
            .events
            .iter()
            .all(|e| e.gain == crate::ClipGain::UNITY)
    );
    let mut expected = events.clone();
    expected.events[0].gain = low;
    expected.events[1].gain = high;
    assert_eq!(apply(vec![(b, high), (a, low)]).unwrap(), expected);
}

#[test]
fn split_reads_must_cover_the_original_source_without_processing() {
    let split = AudioEvents::identity(100)
        .edited(AudioEventEdit::Split { at: 50 }, 100)
        .unwrap();
    assert_eq!(split.original_frame_gain(100), Some(crate::ClipGain::UNITY));
    assert_eq!(split.original_frame_gain(101), None);

    let mut changed = split.clone();
    changed.events[1].gain = crate::ClipGain::new(-6_000).unwrap();
    assert_eq!(changed.original_frame_gain(100), None);

    changed.events[0].gain = changed.events[1].gain;
    assert_eq!(
        changed.original_frame_gain(100),
        Some(changed.events[0].gain)
    );

    let mut shifted = split.clone();
    shifted.events[1].source_start = 25;
    assert_eq!(shifted.original_frame_gain(100), None);

    let mut faded = split.clone();
    faded.events[0].fade =
        Some(AudioEventFade::new(0, crate::ClipFade::new(50, 0, 8, 0).unwrap()).unwrap());
    assert_eq!(faded.original_frame_gain(100), None);

    let gap = split
        .edited(AudioEventEdit::Delete { start: 30, end: 50 }, 100)
        .unwrap();
    assert_eq!(gap.original_frame_gain(100), None);
}

#[test]
fn repeat_windows_keep_internal_silence_clip_the_tail_and_reject_invalid_geometry() {
    let source = AudioEvents::identity(100);
    let mut pattern = source.copy_range(41, 49);
    pattern[0].start = 2;
    let operation = AudioEventEdit::fill_windows(vec![(0, 17), (25, 31)], 10, &pattern).unwrap();
    let filled = source.edited(operation, 100).unwrap();
    assert_eq!(
        filled
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect::<Vec<_>>(),
        [
            (2, 8, 41),
            (12, 17, 41),
            (17, 25, 17),
            (27, 31, 41),
            (31, 100, 31)
        ]
    );
    assert!(AudioEventEdit::fill_windows(vec![(0, u64::MAX)], 10, &pattern).is_err());
    assert!(AudioEventEdit::fill_windows(vec![(0, 30)], 0, &pattern).is_err());
    for (windows, events) in [
        (vec![(0, 10), (9, 20)], vec![]),
        (vec![(12, 111)], vec![]),
        (vec![(0, 4), (7, 10)], pattern.clone()),
        (
            vec![(0, 10)],
            vec![AudioEvent {
                source_start: u64::MAX,
                ..pattern[0]
            }],
        ),
    ] {
        assert!(
            source
                .edited(AudioEventEdit::ReplaceWindows { windows, events }, 100)
                .is_err()
        );
    }
    assert_eq!(source, AudioEvents::identity(100));
}

#[test]
fn default_event_fade_batch_checks_all_ids_and_uses_the_same_preview() {
    use crate::{ClipCommand, Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "take".into(),
            path: "take.wav".into(),
            sample_rate: 48000,
            frames: 96000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let edit = |operation| Command::from(ClipCommand::EditAudioEvents { clip, operation });
    editor
        .execute(edit(AudioEventEdit::Split { at: 24000 }))
        .unwrap();
    let before = editor.project().clone();
    let source = before.clip(clip).unwrap();
    let operation = |events| AudioEventEdit::DefaultFades {
        events,
        milliseconds: 12,
    };
    for ids in [vec![], vec![1, 1], vec![1, 99]] {
        assert!(
            source
                .preview_audio_event_edit(operation(ids.clone()), before.tempo_map())
                .is_err()
        );
        assert!(editor.execute(edit(operation(ids))).is_err());
        assert_eq!(editor.project(), &before);
    }
    let valid = operation(vec![2, 1]);
    let preview = source
        .preview_audio_event_edit(valid.clone(), before.tempo_map())
        .unwrap();
    for event in &preview.events {
        assert_eq!(
            event.fade,
            source
                .default_event_fade(event.id, 12, before.tempo_map())
                .unwrap()
        );
        assert!(event.fade.is_some());
    }
    editor.execute(edit(valid)).unwrap();
    assert_eq!(editor.project().clip(clip).unwrap().audio_events(), preview);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}
