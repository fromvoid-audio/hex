use super::*;
use crate::{Command, Editor, MidiSourcePlayback, TrackContentSnapshot};
fn b(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).unwrap()
}
fn fixture() -> (Editor, crate::TrackId, ClipId) {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = e
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = e
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: b(0),
            length: b(12),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    e.execute(Command::from(crate::MidiCommand::SetMidiClipSource {
        clip,
        source_length: b(4),
        source_start: b(0),
        loop_start: b(1),
        loop_end: b(4),
        looping: true,
        length: b(12),
    }))
    .unwrap();
    e.execute(Command::from(crate::MidiCommand::AddMidiNote {
        clip,
        start: b(2),
        duration: b(2),
        pitch: 60,
        channel: 0,
        velocity: 100,
    }))
    .unwrap();
    (e, track, clip)
}
#[test]
fn span_activation_preserves_source_law_fresh_ids_and_history() {
    let (mut e, track, clip) = fixture();
    let mut before = e.project().snapshot();
    let original = e.project().midi_clip(clip).unwrap().clone();
    let frame = |n| e.project().tempo_map().beat_to_frame(b(n)).unwrap();
    let range = TimeRange::new(vec![track], frame(3), frame(8)).unwrap();
    assert_eq!(
        e.project().time_range_has_active_clips(&range),
        Ok(Some(true))
    );
    e.execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
        range: range.clone(),
        active: false,
    }))
    .unwrap();
    let clips = e.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 3);
    assert_eq!(
        clips
            .iter()
            .map(|c| (c.start(), c.length(), c.playback_offset(), c.active()))
            .collect::<Vec<_>>(),
        vec![
            (b(0), b(3), b(0), true),
            (b(3), b(5), b(3), false),
            (b(8), b(4), b(8), true)
        ]
    );
    assert_eq!(clips[0].id(), clip);
    assert_eq!(clips[0].notes()[0].id(), original.notes()[0].id());
    assert_ne!(clips[1].notes()[0].id(), clips[2].notes()[0].id());
    for part in clips {
        assert_eq!(part.source_start(), original.source_start());
        assert_eq!(part.loop_start(), original.loop_start());
        assert_eq!(part.loop_end(), original.loop_end());
        assert!(part.looping());
        assert_eq!(part.notes()[0].start(), b(2));
    }
    let tail = clips[2]
        .source_playback()
        .unwrap()
        .note_occurrences(b(2), b(2))
        .unwrap()
        .iter()
        .next()
        .unwrap();
    assert_eq!(
        (
            tail.timeline_start(),
            tail.gate_duration(),
            tail.iteration()
        ),
        (b(0), b(2), 2)
    );
    assert_eq!(
        e.project().time_range_has_active_clips(&range),
        Ok(Some(false))
    );
    let after = e.project().snapshot();
    // History preserves the monotonic ID high-water mark while restoring content.
    before.next_id = after.next_id;
    assert!(e.undo());
    assert_eq!(e.project().snapshot(), before);
    assert!(e.redo());
    assert_eq!(e.project().snapshot(), after);
}
#[test]
fn window_chases_crossing_gates_and_counts_tiny_huge_offset_without_expansion() {
    let source = MidiSourcePlayback::new(b(4), b(0), Some((b(1), b(4))), b(1))
        .unwrap()
        .with_playback_offset(b(3))
        .unwrap();
    let plan = source.note_occurrences(b(2), b(2)).unwrap();
    assert_eq!(plan.count(), 1);
    let hit = plan.iter().next().unwrap();
    assert_eq!(
        (hit.timeline_start(), hit.gate_duration(), hit.iteration()),
        (b(0), b(1), 0)
    );
    let huge = MidiSourcePlayback::new(
        BeatTime::from_raw(4),
        BeatTime::ZERO,
        Some((BeatTime::from_raw(1), BeatTime::from_raw(4))),
        BeatTime::from_raw(1),
    )
    .unwrap()
    .with_playback_offset(BeatTime::from_raw(u64::MAX - 2))
    .unwrap();
    let plan = huge
        .note_occurrences(BeatTime::from_raw(1), BeatTime::from_raw(3))
        .unwrap();
    assert_eq!(plan.count(), plan.iter().count() as u64);
    assert_eq!(plan.count(), 1);
    assert!(plan.iter().next().unwrap().iteration() > 1_000_000_000);
    let silent = MidiSourcePlayback::one_shot(b(4))
        .unwrap()
        .with_playback_offset(b(8))
        .unwrap();
    assert_eq!(silent.note_occurrences(b(0), b(4)).unwrap().count(), 0);
}
#[test]
fn activation_refusal_preserves_ids_state_and_redo() {
    let (mut e, _, clip) = fixture();
    e.execute(Command::from(crate::ClipCommand::SetClipActive {
        clip,
        active: false,
    }))
    .unwrap();
    assert!(e.undo());
    let before = e.project().snapshot();
    let range = TimeRange::new(vec![crate::TrackId(u64::MAX)], 1, 2).unwrap();
    assert!(
        e.execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range,
            active: false
        }))
        .is_err()
    );
    assert_eq!(e.project().snapshot(), before);
    assert!(e.can_redo());
    let invalid = e
        .project()
        .midi_clip(clip)
        .unwrap()
        .source_playback()
        .unwrap()
        .with_playback_offset(BeatTime::from_raw(u64::MAX));
    assert!(invalid.is_err());
}
#[test]
fn offset_left_trim_rewinds_to_origin_then_existing_prefix_law() {
    let (e, _, clip) = fixture();
    let mut snapshot = e.project().snapshot();
    let TrackContentSnapshot::Hybrid { midi_clips, .. } = &mut snapshot.tracks[0].content else {
        panic!("hybrid")
    };
    midi_clips[0].start_raw = b(8).raw();
    midi_clips[0].playback_offset_raw = b(3).raw();
    let p = Project::from_snapshot(snapshot).unwrap();
    let clip = p.midi_clip(clip).unwrap();
    let inward = clip.preview_edge_trim(crate::TrimEdge::Left, b(9)).unwrap();
    assert_eq!(inward.playback_offset(), b(4));
    let rewind = clip.preview_edge_trim(crate::TrimEdge::Left, b(6)).unwrap();
    assert_eq!(rewind.playback_offset(), b(1));
    let before_origin = clip.preview_edge_trim(crate::TrimEdge::Left, b(4)).unwrap();
    assert_eq!(before_origin.playback_offset(), b(0));
}

#[test]
fn fragmented_id_exhaustion_is_atomic_and_same_activation_does_not_split() {
    let (e, track, clip) = fixture();
    let mut snapshot = e.project().snapshot();
    snapshot.next_id = u64::MAX - 1;
    let mut e = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
    let range = TimeRange::new(
        vec![track],
        e.project().tempo_map().beat_to_frame(b(3)).unwrap(),
        e.project().tempo_map().beat_to_frame(b(8)).unwrap(),
    )
    .unwrap();
    let before = e.project().snapshot();
    e.execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
        range: range.clone(),
        active: true,
    }))
    .unwrap();
    assert_eq!(e.project().snapshot(), before);
    assert!(!e.can_undo());
    assert!(
        e.execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range,
            active: false
        }))
        .is_err()
    );
    assert_eq!(e.project().snapshot(), before);
    assert!(!e.can_undo());
    e.execute(Command::from(crate::ClipCommand::SetClipActive {
        clip,
        active: false,
    }))
    .unwrap();
    assert_eq!(e.project().clip_active(clip), Some(false));
}

#[test]
fn partial_activation_preserves_the_reversed_loop_phase() {
    let (mut editor, track, clip) = fixture();
    editor
        .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
        .unwrap();
    let original = editor
        .project()
        .midi_clip(clip)
        .unwrap()
        .source_playback()
        .unwrap();
    let frame = |n| editor.project().tempo_map().beat_to_frame(b(n)).unwrap();
    let range = TimeRange::new(vec![track], frame(3), frame(8)).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range,
            active: false,
        }))
        .unwrap();
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(
        clips.iter().map(MidiClip::active).collect::<Vec<_>>(),
        [true, false, true]
    );
    for fragment in clips {
        let played = fragment.source_playback().unwrap();
        for offset in [0, b(1).raw(), fragment.length().raw() - 1] {
            assert_eq!(
                played.source_phase_at_elapsed(BeatTime::from_raw(offset)),
                original
                    .source_phase_at_elapsed(BeatTime::from_raw(fragment.start().raw() + offset)),
            );
        }
    }
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .midi_clip(clip)
            .unwrap()
            .source_playback()
            .unwrap(),
        original
    );
}

#[test]
fn non_contiguous_range_activation_leaves_intermediate_tracks_untouched_and_rejects_wrong_order() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    for name in ["first", "hidden", "third"] {
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(crate::ClipCommand::ImportPreparedAudioClip {
                track,
                start: 0,
                path: format!("{name}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: 48_000,
                playback_frames: 48_000,
                conversion_version: crate::IDENTITY_CONVERSION,
            }))
            .unwrap();
        tracks.push(track);
    }
    let subset = TimeRange::new(vec![tracks[0], tracks[2]], 12_000, 36_000).unwrap();
    assert_eq!(
        editor.project().time_range_has_active_clips(&subset),
        Ok(Some(true))
    );
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: subset.clone(),
            active: false,
        }))
        .unwrap();
    assert_eq!(
        editor.project().time_range_has_active_clips(&subset),
        Ok(Some(false))
    );
    for id in [tracks[0], tracks[2]] {
        let clips = editor.project().track(id).unwrap().clips();
        assert_eq!(
            clips
                .iter()
                .map(|c| (c.start(), c.duration(), c.active()))
                .collect::<Vec<_>>(),
            [
                (0, 12_000, true),
                (12_000, 24_000, false),
                (36_000, 12_000, true)
            ]
        );
    }
    let hidden = editor.project().track(tracks[1]).unwrap().clips();
    assert_eq!(hidden.len(), 1);
    assert_eq!(
        (hidden[0].start(), hidden[0].duration(), hidden[0].active()),
        (0, 48_000, true)
    );

    let before = editor.project().snapshot();
    let reversed = TimeRange::new(vec![tracks[2], tracks[0]], 12_000, 36_000).unwrap();
    assert_eq!(
        editor.execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: reversed,
            active: true,
        })),
        Err(Invalid("time selection track order changed"))
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn clear_muted_clips_arrangement_removes_only_deactivated_audio_and_midi_with_history() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(t1) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "t1".into(),
        }))
        .unwrap()
    else {
        panic!("t1");
    };
    let Created::Track(t2) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "t2".into(),
        }))
        .unwrap()
    else {
        panic!("t2");
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::ClipCommand::AddAsset {
            path: std::path::PathBuf::from("clear-muted.wav"),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Clip(active_audio) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: t1,
            asset,
            start: 0,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("active_audio");
    };
    let Created::Clip(muted_audio) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: t1,
            asset,
            start: 12_000,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("muted_audio");
    };
    let Created::Clip(active_midi) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: t1,
            start: b(4),
            length: b(2),
        }))
        .unwrap()
    else {
        panic!("active_midi");
    };
    let Created::Clip(muted_midi) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: t1,
            start: b(6),
            length: b(2),
        }))
        .unwrap()
    else {
        panic!("muted_midi");
    };
    let Created::Clip(other_muted) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: t2,
            asset,
            start: 0,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("other_muted");
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "s1".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    let Created::SessionClip(session_muted) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionAudioClip {
            track: t1,
            scene,
            name: "cell".into(),
            asset,
            source_start: 0,
            source_end: 12_000,
        }))
        .unwrap()
    else {
        panic!("session_muted");
    };
    for clip in [muted_audio, muted_midi, other_muted, session_muted] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }

    let sel_t1 = TrackSelectionIds::new(&[t1]).unwrap();
    let sel_both = TrackSelectionIds::new(&[t1, t2]).unwrap();
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&sel_t1, ClearMutedClipsScope::Arrangement),
        Ok(2)
    );
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&sel_both, ClearMutedClipsScope::Arrangement),
        Ok(3)
    );
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&sel_t1, ClearMutedClipsScope::Session),
        Ok(1)
    );

    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: sel_t1.clone(),
            scope: ClearMutedClipsScope::Arrangement,
        }))
        .unwrap();
    let after = editor.project().snapshot();

    let project = editor.project();
    assert!(project.clip(active_audio).is_some());
    assert!(project.clip(muted_audio).is_none());
    assert!(project.midi_clip(active_midi).is_some());
    assert!(project.midi_clip(muted_midi).is_none());
    assert!(project.clip(other_muted).is_some());
    assert!(project.session_cell(t1, scene).is_some());
    assert_eq!(project.assets().count(), 1);
    assert_eq!(
        project.muted_clip_count(&sel_t1, ClearMutedClipsScope::Arrangement),
        Ok(0)
    );

    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn clear_muted_clips_session_preserves_active_cells_stop_markers_and_arrangement() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(t1) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "t1".into(),
        }))
        .unwrap()
    else {
        panic!("t1");
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::ClipCommand::AddAsset {
            path: std::path::PathBuf::from("session-muted.wav"),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let mut scenes = Vec::new();
    for i in 0..4 {
        let Created::Scene(scene) = editor
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: format!("s{i}"),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        scenes.push(scene);
    }
    let Created::SessionClip(muted_audio_cell) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionAudioClip {
            track: t1,
            scene: scenes[0],
            name: "a".into(),
            asset,
            source_start: 0,
            source_end: 12_000,
        }))
        .unwrap()
    else {
        panic!("muted_audio_cell");
    };
    let Created::SessionClip(muted_midi_cell) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track: t1,
            scene: scenes[1],
            name: "m".into(),
            source_length: b(4),
        }))
        .unwrap()
    else {
        panic!("muted_midi_cell");
    };
    let Created::SessionClip(active_midi_cell) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track: t1,
            scene: scenes[2],
            name: "live".into(),
            source_length: b(4),
        }))
        .unwrap()
    else {
        panic!("active_midi_cell");
    };
    editor
        .execute(Command::from(crate::ClipCommand::SetSessionStopCell {
            track: t1,
            scene: scenes[3],
        }))
        .unwrap();
    let Created::Clip(arr_muted) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: t1,
            asset,
            start: 0,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("arr_muted");
    };
    for clip in [muted_audio_cell, muted_midi_cell, arr_muted] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }

    let sel = TrackSelectionIds::new(&[t1]).unwrap();
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&sel, ClearMutedClipsScope::Session),
        Ok(2)
    );
    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: sel.clone(),
            scope: ClearMutedClipsScope::Session,
        }))
        .unwrap();
    let after = editor.project().snapshot();

    let project = editor.project();
    assert!(project.session_cell(t1, scenes[0]).is_none());
    assert!(project.session_cell(t1, scenes[1]).is_none());
    assert!(matches!(
        project.session_cell(t1, scenes[2]),
        Some(SessionCellContent::Midi(clip)) if clip.id() == active_midi_cell
    ));
    assert!(matches!(
        project.session_cell(t1, scenes[3]),
        Some(SessionCellContent::Stop)
    ));
    assert!(project.clip(arr_muted).is_some());
    assert_eq!(
        project.muted_clip_count(&sel, ClearMutedClipsScope::Session),
        Ok(0)
    );

    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn clear_muted_clips_expands_group_subtrees_reconciles_aliases_and_auto_section() {
    let mut editor = Editor::new(
        Project::new(48_000)
            .unwrap()
            .with_auto_first_section()
            .unwrap(),
        32,
    )
    .unwrap();
    let mut tracks = Vec::new();
    for name in ["child1", "child2", "outside"] {
        let Created::Track(id) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        tracks.push(id);
    }
    let Created::Track(inner) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[tracks[0], tracks[1]]).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("inner");
    };
    let Created::Track(outer) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[inner]).unwrap(),
            name: "outer".into(),
        }))
        .unwrap()
    else {
        panic!("outer");
    };

    let Created::Clip(outside_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: tracks[2],
            start: b(0),
            length: b(4),
        }))
        .unwrap()
    else {
        panic!("outside_clip");
    };
    // Create a linked alias on child2 at beat 8..12 (extends auto-first section to bar 3).
    let Created::Clips {
        first: alias_clip, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
            clips: vec![outside_clip],
            anchor: outside_clip,
            track: tracks[1],
            position: crate::ClipGroupPosition::Midi(b(8)),
        }))
        .unwrap()
    else {
        panic!("alias_clip");
    };
    let Created::Clip(child1_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: tracks[0],
            start: b(4),
            length: b(4),
        }))
        .unwrap()
    else {
        panic!("child1_clip");
    };
    assert!(editor.project().clip_alias(outside_clip).is_some());
    assert_eq!(editor.project().arrangement_sections()[0].end(), b(12));

    for clip in [alias_clip, child1_clip] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }

    let sel_outer = TrackSelectionIds::new(&[outer]).unwrap();
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&sel_outer, ClearMutedClipsScope::Arrangement),
        Ok(2)
    );
    editor
        .execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: sel_outer,
            scope: ClearMutedClipsScope::Arrangement,
        }))
        .unwrap();

    let project = editor.project();
    assert!(project.midi_clip(child1_clip).is_none());
    assert!(project.midi_clip(alias_clip).is_none());
    assert!(project.midi_clip(outside_clip).is_some());
    // Deleting the muted alias peer prunes its stale membership while retaining valid invariants.
    assert!(project.clip_alias(alias_clip).is_none());
    Project::from_snapshot(project.snapshot()).unwrap();
    // Auto-first section shrinks back to match the remaining active clip on `outside`.
    assert_eq!(project.arrangement_sections()[0].end(), b(4));

    // Muting and clearing the last remaining clip returns auto-first section to Armed
    // and prunes the now-unreferenced alias source completely.
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip: outside_clip,
            active: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: TrackSelectionIds::new(&[tracks[2]]).unwrap(),
            scope: ClearMutedClipsScope::Arrangement,
        }))
        .unwrap();
    assert!(!editor.project().has_clip_aliases());
    assert_eq!(
        editor.project().auto_first_section(),
        crate::AutoFirstSection::Armed
    );
    assert!(editor.project().arrangement_sections().is_empty());
}

#[test]
fn clear_muted_clips_noop_preserves_redo_and_rejects_stale_tracks() {
    let (mut editor, track, clip) = fixture();
    // Create a redo branch to verify a no-op does not clobber redo.
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    assert!(editor.undo());
    assert!(editor.can_redo());
    assert!(editor.project().midi_clip(clip).unwrap().active());

    let sel = TrackSelectionIds::new(&[track]).unwrap();
    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: sel,
            scope: ClearMutedClipsScope::Arrangement,
        }))
        .unwrap();
    assert_eq!(editor.project().snapshot(), before);
    assert!(
        editor.can_redo(),
        "no-op clear muted clips must preserve redo branch"
    );

    let missing = TrackSelectionIds::new(&[crate::TrackId(999)]).unwrap();
    assert_eq!(
        editor
            .project()
            .muted_clip_count(&missing, ClearMutedClipsScope::Arrangement),
        Err(Invalid("selected track no longer exists"))
    );
    assert_eq!(
        editor.execute(Command::from(crate::ClipCommand::ClearMutedClips {
            tracks: missing,
            scope: ClearMutedClipsScope::Arrangement,
        })),
        Err(Invalid("selected track no longer exists"))
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn set_time_range_active_toggles_and_splits_group_output_mutes_with_undo() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(child) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "child".into(),
        }))
        .unwrap()
    else {
        panic!("child");
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[child]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    let full = TimeRange::new(vec![group], 10_000, 40_000).unwrap();
    let middle = TimeRange::new(vec![group], 20_000, 30_000).unwrap();
    let disjoint = TimeRange::new(vec![group], 50_000, 60_000).unwrap();
    let mut editor = Editor::new(editor.project().clone(), 16).unwrap();

    // An unmuted group-only selection reports active (Some(true)) so `/` can mute it.
    assert_eq!(
        editor.project().time_range_has_active_clips(&full),
        Ok(Some(true))
    );
    let initial_snapshot = editor.project().snapshot();
    // Activating an already unmuted group-only range is a no-op.
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: full.clone(),
            active: true,
        }))
        .unwrap();
    assert_eq!(editor.project().snapshot(), initial_snapshot);
    assert!(!editor.can_undo());

    // Deactivating (`active: false`) on a group-only selection adds the mute range.
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: full.clone(),
            active: false,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[crate::GroupOutputMuteRange::new(10_000, 40_000).unwrap()]
    );
    let muted_snapshot = editor.project().snapshot();

    // Querying any overlapping span on the muted group reports inactive (Some(false)),
    // while a disjoint span reports active (Some(true)).
    assert_eq!(
        editor.project().time_range_has_active_clips(&middle),
        Ok(Some(false))
    );
    assert_eq!(
        editor.project().time_range_has_active_clips(&disjoint),
        Ok(Some(true))
    );

    // Activating (`active: true`) over the interior splits [10k, 40k) -> [10k, 20k) and [30k, 40k).
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: middle.clone(),
            active: true,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[
            crate::GroupOutputMuteRange::new(10_000, 20_000).unwrap(),
            crate::GroupOutputMuteRange::new(30_000, 40_000).unwrap(),
        ]
    );
    assert_eq!(
        editor.project().time_range_has_active_clips(&middle),
        Ok(Some(true))
    );

    // Activating over the full span clears both remainders.
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: full.clone(),
            active: true,
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(group)
            .unwrap()
            .group_output_mutes()
            .is_empty()
    );
    let unmuted_snapshot = editor.project().snapshot();

    // Mixed [group, child] selection with no clips does not secretly mute the group bus.
    let mixed = TimeRange::new(vec![group, child], 10_000, 40_000).unwrap();
    assert_eq!(
        editor.project().time_range_has_active_clips(&mixed),
        Ok(None)
    );
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: mixed,
            active: false,
        }))
        .unwrap();
    assert_eq!(editor.project().snapshot(), unmuted_snapshot);

    // Undo restores split -> muted -> unmuted; Redo replays cleanly.
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .track(group)
            .unwrap()
            .group_output_mutes()
            .len(),
        2
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), muted_snapshot);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), initial_snapshot);
    assert!(editor.redo());
    assert!(editor.redo());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), unmuted_snapshot);
}

#[test]
fn set_time_range_active_mutes_unmuted_tail_on_partially_muted_group_range() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(child) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "child".into(),
        }))
        .unwrap()
    else {
        panic!("child track");
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            name: "bus".into(),
            tracks: crate::TrackSelectionIds::new(&[child]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("group track");
    };

    let first_half = TimeRange::new(vec![group], 0, 48_000).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: first_half,
            active: false,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[crate::GroupOutputMuteRange::new(0, 48_000).unwrap()]
    );

    // Selecting [0, 96_000) partially overlaps the existing [0, 48_000) mute.
    let wider = TimeRange::new(vec![group], 0, 96_000).unwrap();
    assert_eq!(
        editor.project().time_range_has_active_clips(&wider),
        Ok(Some(true))
    );
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: wider.clone(),
            active: false,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[crate::GroupOutputMuteRange::new(0, 96_000).unwrap()]
    );
    assert_eq!(
        editor.project().time_range_has_active_clips(&wider),
        Ok(Some(false))
    );

    // Undo restores the original [0, 48_000) mute cleanly.
    assert!(editor.undo());
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[crate::GroupOutputMuteRange::new(0, 48_000).unwrap()]
    );
}
