use crate::{BeatTime, ClipId, Command, Created, Editor, Project, TrackId};
use std::sync::Arc;
fn beat(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).unwrap()
}
fn midi() -> (Editor, TrackId, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: beat(0),
            length: beat(4),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: beat(1),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    (editor, track, clip)
}
fn duplicate(editor: &mut Editor, clip: ClipId) -> ClipId {
    let Created::Clips { first, last } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![clip],
        )))
        .unwrap()
    else {
        panic!("alias")
    };
    assert_eq!(first, last);
    first
}
#[test]
fn grouping_linked_midi_clips_preserves_the_unselected_alias() {
    let (mut editor, _, first) = midi();
    let second = duplicate(&mut editor, first);
    let surviving = duplicate(&mut editor, second);
    let before = editor.project().clone();
    let source = before.clip_alias(surviving).unwrap();

    let Created::Clip(group) = editor
        .execute(Command::from(crate::ClipCommand::GroupClips(vec![
            first, second,
        ])))
        .unwrap()
    else {
        panic!("grouped midi clip");
    };

    let grouped = editor.project();
    assert_eq!(grouped.clip_alias(group), None);
    assert_eq!(grouped.clip_alias(first), None);
    assert_eq!(grouped.clip_alias(second), None);
    assert_eq!(grouped.clip_alias(surviving), Some(source));
    assert_eq!(grouped.midi_clip(surviving), before.midi_clip(surviving));
    let clip = grouped.midi_clip(group).unwrap();
    assert_eq!(clip.notes().len(), 1);
    let note = &clip.notes()[0];
    assert_ne!(
        note.id(),
        grouped.midi_clip(surviving).unwrap().notes()[0].id()
    );
    let starts: Vec<_> = clip
        .source_playback()
        .unwrap()
        .note_occurrences(note.start(), note.duration())
        .unwrap()
        .iter()
        .map(|hit| hit.timeline_start())
        .collect();
    assert_eq!(starts, [beat(1), beat(5)]);
    assert_eq!(
        Project::from_snapshot(grouped.snapshot()).unwrap(),
        *grouped
    );
}

#[test]
fn midi_alias_content_local_settings_unique_and_original_deletion_round_trip() {
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    assert_eq!(
        editor.project().clip_alias(original),
        editor.project().clip_alias(alias)
    );
    assert!(Arc::ptr_eq(
        &editor.project().midi_source(original).unwrap().content,
        &editor.project().midi_source(alias).unwrap().content
    ));
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: alias,
            start: beat(2),
            duration: beat(1),
            pitch: 64,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();
    assert_eq!(
        editor.project().midi_clip(original).unwrap().notes(),
        editor.project().midi_clip(alias).unwrap().notes()
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().midi_clip(original).unwrap().notes().len(),
        1
    );
    assert!(editor.redo());
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip: alias,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: beat(1),
            loop_end: beat(3),
            looping: true,
            length: beat(3),
        }))
        .unwrap();
    assert!(!editor.project().midi_clip(original).unwrap().looping());
    let start = editor.project().midi_clip(original).unwrap().start();
    editor
        .execute(Command::from(
            crate::ClipCommand::ApplyClipSettingsToAliases(alias),
        ))
        .unwrap();
    assert_eq!(editor.project().midi_clip(original).unwrap().start(), start);
    assert!(editor.project().midi_clip(original).unwrap().looping());
    let snapshot = editor.project().snapshot();
    assert_eq!(snapshot.aliases.sources.len(), 1);
    assert_eq!(Project::from_snapshot(snapshot).unwrap(), *editor.project());
    editor
        .execute(Command::from(crate::MidiCommand::RemoveMidiClip(original)))
        .unwrap();
    assert_eq!(editor.project().midi_clip(alias).unwrap().notes().len(), 2);
    editor
        .execute(Command::from(crate::ClipCommand::MakeClipsUnique(vec![
            alias,
        ])))
        .unwrap();
    assert_eq!(editor.project().clip_alias(alias), None);
    assert!(editor.project().snapshot().aliases.sources.is_empty());
    assert!(editor.undo());
    assert!(editor.project().clip_alias(alias).is_some());
}
#[test]
fn console_alias_uses_empty_cell_and_shared_notes_with_atomic_history() {
    let (mut editor, track, _) = midi();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(original) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "cell".into(),
            source_length: beat(4),
        }))
        .unwrap()
    else {
        panic!("cell")
    };
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: original,
            start: beat(1),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let before = editor.project().clone();
    let Created::SessionClip(alias) = editor
        .execute(Command::from(crate::ClipCommand::DuplicateSessionCell {
            track,
            scene,
            alias: true,
        }))
        .unwrap()
    else {
        panic!("alias cell")
    };
    let projected = editor.project().snapshot_for_track_bounce(track).unwrap();
    assert_eq!(projected.aliases, editor.project().clip_aliases_snapshot());
    assert_eq!(editor.project().scenes().len(), before.scenes().len() + 1);
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: alias,
            start: beat(2),
            duration: beat(1),
            pitch: 64,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .midi_source(original)
            .unwrap()
            .notes()
            .len(),
        2
    );
    assert!(editor.undo());
    assert!(editor.undo());
    let mut restored = editor.project().snapshot();
    restored.next_id = before.snapshot().next_id;
    assert_eq!(Project::from_snapshot(restored).unwrap(), before);
    assert!(editor.redo());
    assert!(editor.redo());
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}
#[test]
fn ordered_batch_edits_through_siblings_share_one_result() {
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    let (_, ()) = editor
        .execute_many_prepared::<_, crate::Invalid>(
            vec![
                Command::from(crate::MidiCommand::AddMidiNote {
                    clip: original,
                    start: beat(2),
                    duration: beat(1),
                    pitch: 62,
                    channel: 0,
                    velocity: 100,
                }),
                Command::from(crate::MidiCommand::AddMidiNote {
                    clip: alias,
                    start: beat(3),
                    duration: beat(1),
                    pitch: 64,
                    channel: 0,
                    velocity: 100,
                }),
            ],
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(
        editor
            .project()
            .midi_source(original)
            .unwrap()
            .notes()
            .len(),
        3
    );
    assert_eq!(
        editor.project().midi_source(original).unwrap(),
        editor.project().midi_source(alias).unwrap()
    );
}

#[test]
fn closed_midi_alias_provenance_retains_every_peer_and_refuses_tampering() {
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    let before = editor.project().clone();
    editor
        .execute_midi_prepared_transition::<_, crate::Invalid>(
            Command::from(crate::MidiCommand::AddMidiNote {
                clip: alias,
                start: beat(2),
                duration: beat(1),
                pitch: 64,
                channel: 0,
                velocity: 100,
            }),
            |_, _| Ok(()),
        )
        .unwrap();
    let effect = editor
        .next_midi_history_effect(false)
        .expect("closed alias provenance");
    assert!(effect.validates_forward(&before, editor.project()));
    let mut reordered = editor.project().clone();
    reordered.midi_clips_mut(alias).unwrap().reverse();
    assert!(effect.validates_forward(&before, &reordered));
    reordered
        .midi_clips_mut(alias)
        .unwrap()
        .retain(|clip| clip.id != original);
    assert!(!effect.validates_forward(&before, &reordered));
    let mut damaged = editor.project().clone();
    damaged
        .midi_clips_mut(original)
        .unwrap()
        .iter_mut()
        .find(|clip| clip.id == original)
        .unwrap()
        .start = beat(1);
    assert!(!effect.validates_forward(&before, &damaged));
    assert!(editor.undo());
    assert!(editor.redo());
    let before_delete = editor.project().clone();
    editor
        .execute_midi_prepared_transition::<_, crate::Invalid>(
            Command::from(crate::MidiCommand::RemoveMidiClip(original)),
            |_, _| Ok(()),
        )
        .unwrap();
    assert!(
        editor
            .next_midi_history_effect(false)
            .unwrap()
            .validates_forward(&before_delete, editor.project())
    );
}

#[test]
fn audio_alias_relative_pitch_local_fades_and_clock_changes_keep_positions() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "missing.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    let alias = duplicate(&mut editor, clip);
    let converted = editor.project().at_sample_rate(44_100).unwrap();
    let root = |id| {
        &converted
            .clip(id)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .content
    };
    assert!(Arc::ptr_eq(root(clip), root(alias)));
    assert_eq!(converted.clip(clip).unwrap().duration(), 88_200);
    assert_eq!(editor.project().clip(clip).unwrap().duration(), 96_000);
    editor
        .execute(Command::from(crate::ClipCommand::SetClipFades {
            clip: alias,
            fade_in: 100,
            fade_out: 200,
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .retained_fade()
            .is_neutral()
    );
    editor
        .execute(Command::from(crate::ClipCommand::EditClips {
            clips: vec![clip, alias],
            edit: crate::ClipEdit::PitchBy { cents: 100 },
        }))
        .unwrap();
    for id in [clip, alias] {
        assert_eq!(
            editor
                .project()
                .clip(id)
                .unwrap()
                .audio_edit()
                .unwrap()
                .domain
                .pitch_cents,
            100
        );
    }
    let positions: Vec<_> = [clip, alias]
        .iter()
        .map(|id| editor.project().clip(*id).unwrap().start())
        .collect();
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
            clip: alias,
            enabled: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: false,
        }))
        .unwrap();
    for (id, position) in [clip, alias].into_iter().zip(positions) {
        let result = editor.project().clip(id).unwrap();
        assert_eq!(result.start(), position);
        assert!(matches!(
            result.audio_edit().unwrap().timing,
            crate::AudioClipTiming::Frozen { .. }
        ));
    }
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn midi_left_extension_preserves_repeating_reversed_peer_occurrences_and_volume() {
    let (mut editor, track, original) = midi();
    editor
        .execute(Command::from(crate::MidiCommand::MoveMidiClip {
            clip: original,
            track,
            start: beat(4),
        }))
        .unwrap();
    let alias = duplicate(&mut editor, original);
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip: alias,
            source_length: beat(4),
            source_start: beat(0),
            loop_start: beat(1),
            loop_end: beat(3),
            looping: true,
            length: beat(4),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::ReverseClips(vec![alias])))
        .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::ReplaceMidiClipVolume {
            clip: alias,
            volume: crate::MidiClipVolume::new(
                vec![
                    crate::MidiClipVolumePoint::linear(
                        beat(0),
                        crate::MidiClipGain::new(0.25).unwrap(),
                    ),
                    crate::MidiClipVolumePoint::linear(
                        beat(4),
                        crate::MidiClipGain::new(1.0).unwrap(),
                    ),
                ],
                beat(4),
            )
            .unwrap(),
        }))
        .unwrap();
    let read = |project: &Project| {
        let clip = project.midi_clip(alias).unwrap();
        let playback = clip.source_playback().unwrap();
        let notes: Vec<_> = clip
            .notes()
            .iter()
            .flat_map(|note| {
                playback
                    .note_occurrences(note.start(), note.duration())
                    .unwrap()
                    .iter()
                    .map(|occurrence| {
                        (
                            note.id(),
                            note.pitch(),
                            occurrence.timeline_start(),
                            occurrence.gate_duration(),
                        )
                    })
            })
            .collect();
        let gains: Vec<_> = (0..16)
            .map(|index| {
                let elapsed = BeatTime::from_raw(BeatTime::ONE.raw() * index / 4);
                playback
                    .source_phase_at_elapsed(elapsed)
                    .map(|phase| clip.volume().gain_at(phase))
            })
            .collect();
        (
            clip.start(),
            clip.length(),
            clip.playback_offset(),
            clip.content_view(),
            notes,
            gains,
        )
    };
    let before = read(editor.project());
    editor
        .execute(Command::from(crate::MidiCommand::TrimMidiClipEdge {
            clip: original,
            edge: crate::TrimEdge::Left,
            beat: beat(3),
        }))
        .unwrap();
    assert_eq!(read(editor.project()), before);
    assert_eq!(
        editor.project().midi_clip(original).unwrap().start(),
        beat(3)
    );
    assert_eq!(
        editor
            .project()
            .midi_source(original)
            .unwrap()
            .source_length(),
        beat(5)
    );
    assert!(editor.undo());
    assert_eq!(read(editor.project()), before);
    assert!(editor.redo());
    assert_eq!(read(editor.project()), before);
}

#[test]
fn audio_aliases_share_one_clock_transform_across_distinct_tempo_segments() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "missing.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: crate::AudioEventEdit::Split { at: 24_000 },
        }))
        .unwrap();
    let alias = duplicate(&mut editor, clip);
    editor
        .execute(Command::from(crate::ClipCommand::TrimClipEdge {
            clip: alias,
            edge: crate::TrimEdge::Right,
            frame: 168_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetClipFades {
            clip: alias,
            fade_in: 128,
            fade_out: 256,
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    snapshot.tempo_points = vec![
        crate::TempoPoint::new(beat(0), crate::Tempo::new(120_000_000).unwrap()),
        crate::TempoPoint::new(beat(4), crate::Tempo::new(180_000_000).unwrap()),
    ];
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
    let settings = crate::default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        crate::WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let a = editor.project().clip(clip).unwrap();
    let b = editor.project().clip(alias).unwrap();
    assert_eq!((a.start(), b.start(), b.duration()), (0, 96_000, 48_000));
    assert!(Arc::ptr_eq(
        &a.audio_edit().unwrap().domain.content,
        &b.audio_edit().unwrap().domain.content
    ));
    assert_eq!(b.audio_edit().unwrap().view_end, beat(3).raw());
    assert!(!b.retained_fade().is_neutral());
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn alias_refusal_and_malformed_snapshots_preserve_ids_and_history() {
    let (mut editor, _, original) = midi();
    let before = editor.project().clone();
    let refused = editor.execute_prepared::<(), crate::Invalid>(
        Command::from(crate::ClipCommand::DuplicateAliasClips(vec![original])),
        |_| Err(crate::Invalid("fixture admission refusal")),
    );
    assert!(refused.is_err());
    assert_eq!(editor.project(), &before);
    let alias = duplicate(&mut editor, original);
    let snapshot = editor.project().snapshot();
    let mut contradictory = snapshot.clone();
    let notes = match &snapshot.aliases.sources[0].content {
        crate::AliasContentSnapshot::Midi { notes, .. } => notes.clone(),
        _ => panic!("midi"),
    };
    let midi = match &mut contradictory.tracks[0].content {
        crate::TrackContentSnapshot::Hybrid {
            midi_clips: clips, ..
        } => clips,
        _ => panic!("midi content"),
    };
    midi.iter_mut()
        .find(|clip| clip.id == alias.value())
        .unwrap()
        .notes = notes;
    assert!(Project::from_snapshot(contradictory).is_err());
    let mut missing = snapshot.clone();
    missing.aliases.sources.clear();
    assert!(Project::from_snapshot(missing).is_err());
    let mut missing_member = snapshot.clone();
    missing_member.aliases.members[0].clip = missing_member.next_id;
    assert!(Project::from_snapshot(missing_member).is_err());
    let mut duplicate_member = snapshot.clone();
    duplicate_member
        .aliases
        .members
        .push(duplicate_member.aliases.members[0]);
    assert!(Project::from_snapshot(duplicate_member).is_err());
    let mut orphan = snapshot;
    orphan.aliases.members.clear();
    assert!(Project::from_snapshot(orphan).is_err());
}

#[test]
fn shared_note_content_is_rechecked_when_a_candidate_replaces_it() {
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    let before = editor.project();
    let mut candidate = before.clone();
    candidate.midi_source_mut(alias).unwrap().looping = true;
    assert!(candidate.validate_changed_midi_occupancy(before).is_ok());
    let source = candidate.midi_source_mut(original).unwrap();
    let duplicate = source.notes[0].clone();
    source.notes.push(duplicate);
    let content = Arc::clone(&source.content);
    candidate.midi_source_mut(alias).unwrap().content = content;
    assert!(candidate.validate_changed_midi_occupancy(before).is_err());
    assert_eq!(before.midi_source(alias).unwrap().notes().len(), 1);
}

#[test]
fn unrelated_edits_retain_effective_source_identity_for_every_alias() {
    let (mut editor, track, original) = midi();
    let alias = duplicate(&mut editor, original);
    let first = Arc::clone(&editor.project().midi_clip(original).unwrap().source);
    let second = Arc::clone(&editor.project().midi_clip(alias).unwrap().source);
    editor
        .execute(Command::from(crate::TrackCommand::RenameTrack {
            track,
            name: "renamed".into(),
        }))
        .unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &editor.project().midi_clip(original).unwrap().source
    ));
    assert!(Arc::ptr_eq(
        &second,
        &editor.project().midi_clip(alias).unwrap().source
    ));
}

#[test]
fn explicit_snapshot_projection_keeps_surviving_alias_content_and_drops_unused_sources() {
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    let Created::Track(other) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "unlinked".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    assert_eq!(
        editor
            .project()
            .snapshot_for_track_bounce(other)
            .unwrap()
            .aliases,
        crate::ClipAliasesSnapshot::default()
    );
    let before = editor.project().snapshot();
    let mut projected = before.clone();
    let crate::TrackContentSnapshot::Hybrid { midi_clips, .. } = &mut projected.tracks[0].content
    else {
        panic!("hybrid")
    };
    midi_clips.retain(|clip| clip.id == alias.value());
    projected.retain_clip_aliases_after_projection();
    assert_eq!(projected.aliases.members.len(), 1);
    assert_eq!(projected.aliases.sources, before.aliases.sources);
    let loaded = Project::from_snapshot(projected).unwrap();
    assert_eq!(
        loaded.midi_clip(alias).unwrap().notes(),
        editor.project().midi_clip(original).unwrap().notes()
    );
    assert_eq!(loaded.clip_alias(alias), editor.project().clip_alias(alias));
    let mut empty = loaded.snapshot();
    empty.tracks.clear();
    empty.retain_clip_aliases_after_projection();
    assert!(empty.aliases.members.is_empty() && empty.aliases.sources.is_empty());
    assert!(Project::from_snapshot(empty).is_ok());
    assert_eq!(editor.project().snapshot(), before);
}

/// Control-side metadata/history workload; no audio rendering or native deadlines.
#[test]
#[ignore = "release-only control metadata measurement"]
fn profile_alias_gain_history() {
    let (mut editor, track, mut last) = midi();
    for _ in 1..1_000 {
        last = duplicate(&mut editor, last);
    }
    let mut timings = Vec::with_capacity(400);
    for index in 0..430 {
        let start = std::time::Instant::now();
        editor
            .execute(Command::from(crate::TrackCommand::Gain {
                track,
                gain: if index % 2 == 0 { 0.5 } else { 1.0 },
            }))
            .unwrap();
        std::hint::black_box(editor.project());
        if index >= 30 {
            timings.push(start.elapsed().as_nanos());
        }
    }
    timings.sort_unstable();
    println!(
        "alias_control_gain clips=1000 groups=1 history=32 sample_rate=48000 warmup=30 measured=400 p50_ns={} p95_ns={} p99_ns={} max_ns={}",
        timings[200], timings[380], timings[396], timings[399]
    );
}

/// Pulse #3966: commands that replace, delete or re-kind a member outside the
/// shared-edit scope must still detach it, so the project reopens and the
/// surviving sibling stays editable.
#[test]
fn conversion_section_delete_and_overwrite_detach_members_and_keep_the_project_reopenable() {
    for case in ["convert", "delete section", "overwrite"] {
        let (mut editor, track, original) = midi();
        let alias = duplicate(&mut editor, original);
        match case {
            "convert" => {
                let frames = editor.project().midi_bounce_range(original).unwrap().1;
                editor
                    .execute(Command::from(crate::ClipCommand::ConvertMidiClipToAudio {
                        clip: original,
                        path: std::env::temp_dir().join("hex-alias-bounce.wav"),
                        frames,
                    }))
                    .unwrap();
            }
            "delete section" => {
                let Created::ArrangementSection(section) = editor
                    .execute(Command::from(
                        crate::SectionCommand::AddArrangementSection {
                            name: "intro".into(),
                            color: crate::ElementColor::Rose,
                            start: beat(0),
                            end: beat(4),
                        },
                    ))
                    .unwrap()
                else {
                    panic!("section")
                };
                editor
                    .execute(Command::from(
                        crate::SectionCommand::DeleteArrangementSection(section),
                    ))
                    .unwrap();
            }
            _ => {
                editor
                    .execute(Command::from(
                        crate::MidiCommand::PlaceMidiClipWithOverwrite {
                            track,
                            start: beat(0),
                            length: beat(4),
                        },
                    ))
                    .unwrap();
            }
        }
        Project::from_snapshot(editor.project().snapshot())
            .unwrap_or_else(|error| panic!("{case}: reopen refused: {error:?}"));
        editor
            .execute(Command::from(crate::MidiCommand::AddMidiNote {
                clip: alias,
                start: beat(2),
                duration: beat(1),
                pitch: 64,
                channel: 0,
                velocity: 100,
            }))
            .unwrap_or_else(|error| panic!("{case}: sibling edit refused: {error:?}"));
        Project::from_snapshot(editor.project().snapshot())
            .unwrap_or_else(|error| panic!("{case}: reopen after edit refused: {error:?}"));
    }
}

#[test]
fn alias_at_destination_preserves_originals_and_has_one_history_step() {
    use crate::ClipGroupPosition;
    let (mut editor, source_track, midi) = midi();
    let Created::Track(target) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "target".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(replaced) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: target,
            start: beat(8),
            length: beat(1),
        }))
        .unwrap()
    else {
        panic!("destination clip")
    };
    let mut before = editor.project().snapshot();
    let Created::Clips { first: alias, last } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
            clips: vec![midi],
            anchor: midi,
            track: target,
            position: ClipGroupPosition::Midi(beat(8)),
        }))
        .unwrap()
    else {
        panic!("alias")
    };
    assert_eq!(alias, last);
    assert_eq!(
        editor.project().track(source_track).unwrap().midi_clips()[0].id(),
        midi
    );
    assert_eq!(
        editor.project().track(target).unwrap().midi_clips()[0].id(),
        alias
    );
    assert_eq!(editor.project().midi_clip(alias).unwrap().start(), beat(8));
    assert!(
        editor.project().midi_clip(replaced).is_none(),
        "unrelated destination overlap is replaced"
    );
    assert_eq!(
        editor.project().clip_alias(midi),
        editor.project().clip_alias(alias)
    );
    let after = editor.project().snapshot();
    before.next_id = after.next_id;
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: alias,
            start: beat(2),
            duration: beat(1),
            pitch: 64,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    assert_eq!(
        editor.project().midi_clip(midi).unwrap().notes(),
        editor.project().midi_clip(alias).unwrap().notes()
    );
}

#[test]
fn alias_at_refuses_overlapping_originals_and_invalid_destinations_atomically() {
    use crate::ClipGroupPosition;
    let (mut editor, track, clip) = midi();
    let before = editor.project().snapshot();
    for (target, position) in [
        (track, beat(1)),
        (track, beat(0)),
        (TrackId(u64::MAX), beat(8)),
    ] {
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
                    clips: vec![clip],
                    anchor: clip,
                    track: target,
                    position: ClipGroupPosition::Midi(position),
                }))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn audio_alias_at_other_track_shares_content_without_moving_original() {
    use crate::ClipGroupPosition;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Imported { clip, track, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    let Created::Track(target) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "target".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut before = editor.project().snapshot();
    let Created::Clips { first: alias, .. } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
            clips: vec![clip],
            anchor: clip,
            track: target,
            position: ClipGroupPosition::Audio(96_000),
        }))
        .unwrap()
    else {
        panic!("alias")
    };
    assert_eq!(editor.project().track(track).unwrap().clips()[0].start(), 0);
    assert_eq!(
        editor.project().track(target).unwrap().clips()[0].start(),
        96_000
    );
    assert_eq!(
        editor.project().clip_alias(clip),
        editor.project().clip_alias(alias)
    );
    let after = editor.project().snapshot();
    before.next_id = after.next_id;
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn alias_to_new_track_is_atomic_for_audio_and_midi() {
    use crate::ClipGroupPosition;
    for midi_source in [false, true] {
        let (mut editor, original) = if midi_source {
            let (editor, _, clip) = midi();
            (editor, clip)
        } else {
            let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
            let Created::Imported { clip, .. } = editor
                .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                    name: "audio".into(),
                    path: "source.wav".into(),
                    sample_rate: 48_000,
                    frames: 48_000,
                }))
                .unwrap()
            else {
                panic!("audio")
            };
            (editor, clip)
        };
        let first_track = editor.project().tracks()[0].id();
        let position = if midi_source {
            ClipGroupPosition::Midi(beat(8))
        } else {
            ClipGroupPosition::Audio(96_000)
        };
        let mut before = editor.project().snapshot();
        let command = |gain| {
            Command::from(crate::ClipCommand::DuplicateAliasClipToNewTrack {
                initial_gain: Some(gain),
                clip: original,
                name: "new track".into(),
                before_track: Some(first_track),
                position,
            })
        };
        for invalid in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
            assert!(editor.execute(command(invalid)).is_err());
            assert_eq!(editor.project().snapshot(), before);
        }
        assert!(
            editor
                .execute_prepared(command(0.25), |_| Err::<(), _>(crate::Invalid("refused")))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
        let Created::Clips { first: alias, last } = editor.execute(command(0.25)).unwrap() else {
            panic!("alias")
        };
        assert_eq!(alias, last);
        assert_eq!(editor.project().tracks().len(), 2);
        assert_ne!(editor.project().tracks()[0].id(), first_track);
        assert_eq!(editor.project().tracks()[0].gain(), 0.25);
        assert_eq!(
            editor.project().clip_alias(original),
            editor.project().clip_alias(alias)
        );
        if midi_source {
            assert_eq!(editor.project().tracks()[0].midi_clips()[0].id(), alias);
            assert_eq!(editor.project().midi_clip(alias).unwrap().start(), beat(8));
        } else {
            assert_eq!(editor.project().tracks()[0].clips()[0].id(), alias);
            assert_eq!(editor.project().clip(alias).unwrap().start(), 96_000);
        }
        let after = editor.project().snapshot();
        before.next_id = after.next_id;
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }
}

#[test]
fn alias_to_new_track_refuses_bad_anchor_or_position_without_mutation() {
    use crate::ClipGroupPosition;
    let (mut editor, _, clip) = midi();
    let before = editor.project().snapshot();
    for (anchor, position) in [
        (Some(TrackId(u64::MAX)), ClipGroupPosition::Midi(beat(8))),
        (None, ClipGroupPosition::Audio(100)),
    ] {
        assert!(
            editor
                .execute(Command::from(
                    crate::ClipCommand::DuplicateAliasClipToNewTrack {
                        initial_gain: None,
                        clip,
                        name: "new".into(),
                        before_track: anchor,
                        position,
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn alias_to_new_track_respects_track_capacity_without_mutation() {
    let (mut editor, _, clip) = midi();
    while editor.project().tracks().len() < crate::MAX_TRACKS {
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap();
    }
    let before = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(
                crate::ClipCommand::DuplicateAliasClipToNewTrack {
                    initial_gain: None,
                    clip,
                    name: "new".into(),
                    before_track: None,
                    position: crate::ClipGroupPosition::Midi(beat(8)),
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn midi_note_extent_edits_keep_linked_content_and_independent_playback_windows() {
    use crate::{MidiClipGain, MidiClipVolume, MidiClipVolumePoint, MidiNoteUpdate};
    let (mut editor, _, original) = midi();
    let alias = duplicate(&mut editor, original);
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip: alias,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: beat(2),
            loop_end: beat(3),
            looping: true,
            length: beat(3),
        }))
        .unwrap();
    let volume = MidiClipVolume::new(
        vec![
            MidiClipVolumePoint::linear(beat(1), MidiClipGain::new(0.25).unwrap()),
            MidiClipVolumePoint::linear(beat(3), MidiClipGain::new(0.75).unwrap()),
        ],
        beat(4),
    )
    .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::ReplaceMidiClipVolume {
            clip: alias,
            volume: volume.clone(),
        }))
        .unwrap();
    let before = editor.project().clone();
    let note = before.midi_source(original).unwrap().notes()[0].id();
    let update = |start| MidiNoteUpdate {
        note,
        start,
        duration: beat(1),
        pitch: 60,
        channel: 0,
        velocity: 100,
    };
    editor
        .execute(Command::from(
            crate::MidiCommand::UpdateMidiNotesWithSourcePrefix {
                clip: original,
                prefix: beat(1),
                notes: vec![update(BeatTime::ZERO)],
            },
        ))
        .unwrap();
    let after = editor.project().clone();
    let original_source = after.midi_source(original).unwrap();
    let linked_clip = after.midi_clip(alias).unwrap();
    assert_eq!(after.clip_alias(original), before.clip_alias(original));
    assert_eq!(after.clip_alias(alias), before.clip_alias(alias));
    assert!(Arc::ptr_eq(
        &original_source.content,
        &linked_clip.source().content
    ));
    assert_eq!(linked_clip.notes()[0].id(), note);
    assert_eq!(linked_clip.notes()[0].start(), BeatTime::ZERO);
    let old_linked = before.midi_clip(alias).unwrap();
    assert_eq!(
        (linked_clip.start(), linked_clip.length()),
        (old_linked.start(), old_linked.length())
    );
    assert_eq!(
        (
            linked_clip.source_start(),
            linked_clip.loop_start(),
            linked_clip.loop_end()
        ),
        (beat(2), beat(3), beat(4))
    );
    assert_eq!(
        linked_clip.volume(),
        &volume.shifted(beat(1), beat(5)).unwrap()
    );
    assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);

    editor
        .execute(Command::from(
            crate::MidiCommand::UpdateMidiNotesWithSourceExtent {
                clip: alias,
                notes: vec![update(beat(8))],
            },
        ))
        .unwrap();
    let updated = editor.project().midi_source(original).unwrap();
    let linked = editor.project().midi_source(alias).unwrap();
    assert!(Arc::ptr_eq(&updated.content, &linked.content));
    assert_eq!(linked.notes()[0].start(), beat(8));
    assert_eq!(linked.source_length(), beat(9));
    assert_eq!(linked.loop_end(), beat(4));
}

#[test]
fn unique_reserves_all_note_identities_before_detaching_in_selection_order() {
    let (mut editor, _, first) = midi();
    let second = duplicate(&mut editor, first);
    let mut limited = editor.project().clone();
    let stale = ClipId(limited.next_id);
    assert!(crate::clip_alias_commands::unique(&mut limited, vec![first, stale]).is_err());
    assert_eq!(limited, *editor.project());
    limited.next_id = u64::MAX - 1;
    let before = limited.clone();
    assert!(crate::clip_alias_commands::unique(&mut limited, vec![second, first]).is_err());
    assert_eq!(limited, before);
    let next = editor.project().next_id;
    editor
        .execute(Command::from(crate::ClipCommand::MakeClipsUnique(vec![
            second, first,
        ])))
        .unwrap();
    let project = editor.project();
    assert_eq!(
        project.midi_clip(second).unwrap().notes()[0].id(),
        crate::NoteId(next)
    );
    assert_eq!(
        project.midi_clip(first).unwrap().notes()[0].id(),
        crate::NoteId(next + 1)
    );
    assert!(!project.has_clip_aliases());
    assert_eq!(
        Project::from_snapshot(project.snapshot()).unwrap(),
        *project
    );
    assert!(editor.undo());
    assert!(editor.project().clip_alias(second).is_some());
}

#[test]
fn reconciliation_rebinds_equal_but_independently_owned_content() {
    let (mut editor, track, first) = midi();
    let second = duplicate(&mut editor, first);
    let mut command = Command::from(crate::TrackCommand::RenameTrack {
        track,
        name: "new".into(),
    });
    let plan = crate::clip_alias_edit::Plan::capture(editor.project(), &mut command).unwrap();
    let mut candidate = editor.project().clone();
    let source = candidate.midi_source_mut(second).unwrap();
    source.content = Arc::new((*source.content).clone());
    let shared = |p: &Project| {
        Arc::ptr_eq(
            &p.midi_source(first).unwrap().content,
            &p.midi_source(second).unwrap().content,
        )
    };
    assert!(!shared(&candidate));
    plan.finish(&mut candidate).unwrap();
    assert!(shared(&candidate));
    assert_eq!(candidate, *editor.project());
}

#[test]
fn metadata_edits_share_the_link_inventory_until_membership_changes() {
    let (mut editor, track, first) = midi();
    let second = duplicate(&mut editor, first);
    let before = editor.project().clone();
    editor
        .execute(Command::from(crate::TrackCommand::RenameTrack {
            track,
            name: "new".into(),
        }))
        .unwrap();
    assert!(Arc::ptr_eq(&before.aliases, &editor.project().aliases));
    editor
        .execute(Command::from(crate::ClipCommand::MakeClipsUnique(vec![
            second,
        ])))
        .unwrap();
    assert!(!Arc::ptr_eq(&before.aliases, &editor.project().aliases));
    assert!(before.clip_alias(second).is_some());
    assert!(editor.project().clip_alias(second).is_none());
    assert!(editor.undo());
    assert!(Arc::ptr_eq(&before.aliases, &editor.project().aliases));
}

#[test]
fn repeated_console_audio_links_keep_one_source_after_restore() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "test.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(first) = editor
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
    for _ in 0..2 {
        let Created::SessionClip(copy) = editor
            .execute(Command::from(crate::ClipCommand::DuplicateSessionCell {
                track,
                scene,
                alias: true,
            }))
            .unwrap()
        else {
            panic!("copy")
        };
        let source = editor.project().clip_alias(first).unwrap();
        assert_eq!(editor.project().clip_alias(copy), Some(source));
    }
    editor
        .execute(Command::from(crate::ClipCommand::RenameClip {
            clip: first,
            name: "linked".into(),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            crate::ClipCommand::ApplyClipSettingsToAliases(first),
        ))
        .unwrap();
    for cell in &editor.project().session.cells {
        let crate::SessionCellContent::Audio(clip) = &cell.content else {
            panic!("audio")
        };
        assert_eq!(clip.name(), "linked");
    }
    assert_eq!(editor.project().aliases.sources.len(), 1);
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn mixed_linked_pitch_edit_skips_midi_and_charges_audio_once() {
    let (mut editor, _, note_clip) = midi();
    let midi_peer = duplicate(&mut editor, note_clip);
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "test.wav".into(),
            sample_rate: 48_000,
            frames: 24_000,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    let audio_peer = duplicate(&mut editor, clip);
    let before = editor.project().clone();
    let pitch = |clips| {
        Command::from(crate::ClipCommand::EditClips {
            clips,
            edit: crate::ClipEdit::PitchBy { cents: 100 },
        })
    };
    editor
        .execute(pitch(vec![note_clip, clip, midi_peer, audio_peer]))
        .unwrap();
    for id in [note_clip, midi_peer] {
        assert_eq!(editor.project().midi_clip(id), before.midi_clip(id));
    }
    for id in [clip, audio_peer] {
        assert_eq!(
            editor
                .project()
                .clip(id)
                .unwrap()
                .audio_edit()
                .unwrap()
                .domain
                .pitch_cents,
            100
        );
    }
    assert!(editor.undo());
    assert!(
        editor
            .execute(pitch(vec![clip, audio_peer, audio_peer]))
            .is_err()
    );
    assert!(editor.can_redo());
}

#[test]
fn audio_import_batch_overwriting_aliased_clip_prunes_dangling_aliases_and_reopens_cleanly() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported {
        track,
        clip: original,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("imported")
    };
    let alias = duplicate(&mut editor, original);
    assert!(editor.project().clip_alias(original).is_some());
    assert_eq!(
        editor.project().clip_alias(original),
        editor.project().clip_alias(alias)
    );

    // 1. Overwrite `original` via `execute_audio_imports_prepared` (arrangement_import fast path).
    //    `original` is replaced while `alias` survives; dangling member must be pruned so
    //    save/reopen succeeds.
    let overwrite_cmd = Command::from(crate::ClipCommand::ImportPreparedAudioClipWithOverwrite {
        track,
        start: 0,
        path: "drop.wav".into(),
        source_sample_rate: 48_000,
        source_frames: 48_000,
        playback_frames: 48_000,
        conversion_version: crate::IDENTITY_CONVERSION,
    });
    editor
        .execute_audio_imports_prepared::<(), crate::Invalid>(vec![overwrite_cmd], |_, _| Ok(()))
        .unwrap();
    assert!(editor.project().clip(original).is_none());
    assert!(editor.project().clip_alias(original).is_none());
    assert!(editor.project().clip_alias(alias).is_some());
    Project::from_snapshot(editor.project().snapshot())
        .expect("project with pruned alias member must reopen cleanly");

    // 2. Overwrite the last remaining alias member -> orphaned alias source must also be pruned.
    let alias_start = editor.project().clip(alias).unwrap().start();
    let overwrite_last = Command::from(crate::ClipCommand::ImportPreparedAudioClipWithOverwrite {
        track,
        start: alias_start,
        path: "drop2.wav".into(),
        source_sample_rate: 48_000,
        source_frames: 48_000,
        playback_frames: 48_000,
        conversion_version: crate::IDENTITY_CONVERSION,
    });
    editor
        .execute_audio_imports_prepared::<(), crate::Invalid>(vec![overwrite_last], |_, _| Ok(()))
        .unwrap();
    assert!(!editor.project().has_clip_aliases());
    Project::from_snapshot(editor.project().snapshot())
        .expect("project with pruned last alias source must reopen cleanly");
    assert!(editor.undo());
    Project::from_snapshot(editor.project().snapshot())
        .expect("undone project must also reopen cleanly");
}

#[test]
fn stretch_midi_clip_edge_on_alias_scales_peer_source_loop_and_volume_on_compress_and_expand() {
    let (mut editor, _, original) = midi();
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip: original,
            source_length: beat(4),
            source_start: beat(0),
            loop_start: beat(0),
            loop_end: beat(4),
            looping: true,
            length: beat(4),
        }))
        .unwrap();
    let vol = crate::MidiClipVolume::new(
        vec![crate::MidiClipVolumePoint {
            beat: beat(2),
            incoming: crate::MidiClipGain::new(1.0).unwrap(),
            value: crate::MidiClipGain::new(0.5).unwrap(),
        }],
        beat(4),
    )
    .unwrap();
    editor
        .execute(Command::from(crate::MidiCommand::ReplaceMidiClipVolume {
            clip: original,
            volume: vol,
        }))
        .unwrap();
    let Created::Track(other_track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "peer".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clips { first: alias, .. } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
            clips: vec![original],
            anchor: original,
            track: other_track,
            position: crate::ClipGroupPosition::Midi(beat(0)),
        }))
        .unwrap()
    else {
        panic!("alias")
    };
    editor
        .execute(Command::from(crate::ClipCommand::ReverseClips(vec![alias])))
        .unwrap();

    // 1. Compress original from 4 beats -> 2 beats: previously failed validation on peer loop_end=4 > 2.
    editor
        .execute(Command::from(crate::MidiCommand::StretchMidiClipEdge {
            clip: original,
            edge: crate::TrimEdge::Right,
            beat: beat(2),
        }))
        .unwrap();
    let peer = editor.project().midi_clip(alias).unwrap();
    assert_eq!(peer.source_length(), beat(2));
    assert_eq!(peer.loop_end(), beat(2));
    assert_eq!(peer.volume().points()[0].beat, beat(1));
    Project::from_snapshot(editor.project().snapshot())
        .expect("compressed aliased MIDI clip must reopen cleanly");

    // 2. Expand original from 2 beats -> 8 beats: peer loop_end and volume must scale to 8 and 4.
    editor
        .execute(Command::from(crate::MidiCommand::StretchMidiClipEdge {
            clip: original,
            edge: crate::TrimEdge::Right,
            beat: beat(8),
        }))
        .unwrap();
    let peer = editor.project().midi_clip(alias).unwrap();
    assert_eq!(peer.source_length(), beat(8));
    assert_eq!(peer.loop_end(), beat(8));
    assert_eq!(peer.volume().points()[0].beat, beat(4));
    Project::from_snapshot(editor.project().snapshot())
        .expect("expanded aliased MIDI clip must reopen cleanly");
}

#[test]
fn arranger_scene_alias_shares_notes_and_undo_restores_the_independent_copy() {
    let (mut editor, track, original) = midi();
    let Created::ArrangementSection(section) = editor
        .execute(
            crate::SectionCommand::AddArrangementSection {
                start: beat(0),
                end: beat(4),
                name: "intro".into(),
                color: crate::ElementColor::Amber,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("section")
    };
    let command = |alias| {
        Command::from(crate::ClipCommand::CopyArrangementSceneToConsole {
            section,
            before: None,
            alias,
        })
    };
    let capture = |editor: &mut Editor, alias| {
        let Created::Scene(scene) = editor.execute(command(alias)).unwrap() else {
            panic!("scene")
        };
        let Some(crate::SessionCellContent::Midi(cell)) =
            editor.project().session_cell(track, scene)
        else {
            panic!("midi cell")
        };
        (scene, cell.id())
    };
    let (_, copy) = capture(&mut editor, false);
    let mut before = editor.project().snapshot();
    let (scene, alias) = capture(&mut editor, true);
    assert_eq!(
        editor
            .project()
            .arrangement_section(section)
            .unwrap()
            .linked_scene(),
        Some(scene)
    );
    let linked = editor.project().snapshot();
    assert!(editor.execute(command(true)).is_err());
    assert_eq!(editor.project().snapshot(), linked);
    assert!(editor.undo());
    // Undo preserves the high-water mark for allocated identities.
    before.next_id = editor.project().snapshot().next_id;
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    editor
        .execute(
            crate::MidiCommand::AddMidiNote {
                clip: alias,
                start: beat(2),
                duration: beat(1),
                pitch: 65,
                channel: 0,
                velocity: 100,
            }
            .into(),
        )
        .unwrap();
    let project = editor.project();
    assert_eq!(project.midi_source(original).unwrap().notes().len(), 2);
    assert_eq!(project.midi_source(copy).unwrap().notes().len(), 1);
    assert_eq!(
        Project::from_snapshot(project.snapshot()).unwrap(),
        *project
    );
}

#[test]
fn generator_is_local_and_baking_requires_a_unique_clip() {
    use crate::{
        ClipCommand, MidiCommand,
        generator::{Generator, Kind},
    };
    let (mut editor, _, original) = midi();
    let clip = duplicate(&mut editor, original);
    editor
        .execute(
            MidiCommand::SetMidiGenerator {
                clip,
                generator: Some(Generator::new(Kind::Rail)),
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().clone();
    assert!(before.midi_source(original).unwrap().generator().is_none());
    assert!(
        editor
            .execute(MidiCommand::BakeMidiGenerator { clip }.into())
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    editor
        .execute(ClipCommand::MakeClipsUnique(vec![clip]).into())
        .unwrap();
    editor
        .execute(MidiCommand::BakeMidiGenerator { clip }.into())
        .unwrap();
    assert!(editor.project().midi_source(clip).unwrap().notes().len() > 1);
    assert_eq!(
        editor
            .project()
            .midi_source(original)
            .unwrap()
            .notes()
            .len(),
        1
    );
}
