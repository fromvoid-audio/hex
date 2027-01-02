use hex_project::{
    BeatTime, ClipId, Command, Created, Editor, MAX_CLIPS, MidiClipSnapshot, Project, Snapshot,
    TrackContentSnapshot, TrackSnapshot, midi_note_capacity,
};

fn beat(value: u64) -> BeatTime {
    BeatTime::from_quarters(value).expect("small beat")
}

fn editor_with_clip(
    looping: bool,
    source_start: u64,
    source_length: u64,
    arrangement_length: u64,
) -> (Editor, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 16).expect("editor");
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "hybrid".into(),
        }))
        .expect("track")
    else {
        panic!("track id")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: beat(10),
            length: beat(arrangement_length),
        }))
        .expect("clip")
    else {
        panic!("clip id")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(source_length),
            source_start: beat(source_start),
            loop_start: beat(2.min(source_length - 1)),
            loop_end: beat(source_length),
            looping,
            length: beat(arrangement_length),
        }))
        .expect("source");
    let notes = if source_length >= 5 {
        [(1, 2, 60), (4, 2, 67)].as_slice()
    } else {
        [(0, 1, 60)].as_slice()
    };
    for &(start, duration, pitch) in notes {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: beat(start),
                duration: beat(duration),
                pitch,
                channel: 0,
                velocity: 100,
            }))
            .expect("note");
    }
    (editor, clip)
}

#[test]
fn one_shot_split_materializes_a_carried_gate_into_a_finite_right_source() {
    let (mut editor, clip) = editor_with_clip(false, 2, 8, 8);
    let original = editor.project().midi_clip(clip).expect("original").clone();
    let original_notes = original.notes().to_vec();
    let Created::Clip(right_id) = editor
        .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
            clip,
            beat: beat(12),
        }))
        .expect("split")
    else {
        panic!("right clip id")
    };

    let left = editor.project().midi_clip(clip).expect("left");
    let right = editor.project().midi_clip(right_id).expect("right");
    assert_eq!(left.start(), beat(10));
    assert_eq!(left.length(), beat(2));
    assert_eq!(left.source_start(), beat(2));
    assert_eq!(left.notes(), original_notes);
    assert_eq!(right.start(), beat(12));
    assert_eq!(right.length(), beat(6));
    assert_eq!(right.source_start(), BeatTime::ZERO);
    assert_eq!(right.source_length(), beat(6));
    assert_eq!(right.loop_start(), BeatTime::ZERO);
    assert_eq!(right.loop_end(), beat(6));
    assert!(!right.looping());
    assert_eq!(right.notes().len(), 1);
    assert_eq!(right.notes()[0].start(), BeatTime::ZERO);
    assert_eq!(right.notes()[0].duration(), beat(2));
    assert_eq!(right.notes()[0].pitch(), 67);
    assert_ne!(right.notes()[0].id(), original_notes[1].id());
    assert_eq!(left.source_identity(), original.source_identity());
    assert_ne!(left.source_identity(), right.source_identity());

    let split_snapshot = editor.project().snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().midi_clip(clip), Some(&original));
    assert!(editor.project().midi_clip(right_id).is_none());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), split_snapshot);
    let restored = Project::from_snapshot(split_snapshot).expect("snapshot roundtrip");
    assert_eq!(restored, *editor.project());
}

#[test]
fn loop_split_chases_a_carry_once_in_the_intro_and_in_later_cycles() {
    for (source_start, length, cut) in [(1, 12, 14), (3, 16, 18)] {
        let (mut editor, clip) = editor_with_clip(true, source_start, 8, length);
        let Created::Clip(right) = editor
            .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
                clip,
                beat: beat(cut),
            }))
            .unwrap()
        else {
            panic!("right clip id")
        };
        let right = editor.project().midi_clip(right).unwrap();
        assert_eq!(right.source_start(), beat(source_start));
        assert_eq!(right.source_length(), beat(8));
        assert!(right.looping());
        assert_eq!(right.notes().len(), 2);
        let playback = right.source_playback().unwrap();
        let gates: Vec<_> = right
            .notes()
            .iter()
            .flat_map(|note| {
                playback
                    .note_occurrences(note.start(), note.duration())
                    .unwrap()
                    .iter()
                    .map(move |hit| {
                        (
                            note.pitch(),
                            hit.timeline_start(),
                            hit.gate_duration(),
                            hit.starts_inside_gate(),
                        )
                    })
            })
            .collect();
        assert_eq!(
            gates,
            [
                (67, BeatTime::ZERO, beat(1), true),
                (67, beat(5), beat(2), false)
            ]
        );
    }
}

#[test]
fn invalid_boundary_splits_preserve_project_and_redo() {
    let (mut editor, clip) = editor_with_clip(false, 2, 8, 12);
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: editor.project().tracks()[0].id(),
            gain: 0.5,
        }))
        .expect("history edit");
    assert!(editor.undo());
    let before = editor.project().clone();
    for at in [beat(9), beat(10), beat(22), beat(23)] {
        assert!(
            editor
                .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
                    clip,
                    beat: at
                }))
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
    }
    let Created::Clip(right) = editor
        .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
            clip,
            beat: beat(19),
        }))
        .expect("split silent extension")
    else {
        panic!("right clip id")
    };
    assert!(
        editor
            .project()
            .midi_clip(right)
            .expect("right")
            .notes()
            .is_empty()
    );
}

#[test]
fn split_refuses_project_clip_limit_and_note_duplication_limit() {
    let clips: Vec<_> = (0..MAX_CLIPS)
        .map(|index| MidiClipSnapshot {
            content_view: None,
            active: true,
            playback_offset_raw: 0,
            one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
            pattern_mode: false,
            generator: None,
            pattern_lengths: Vec::new(),
            volume: hex_project::MidiClipVolume::default(),
            name: "clip".into(),
            flavor: hex_project::ClipFlavor::default(),
            id: 2 + index as u64,
            start_raw: beat(2 * index as u64).raw(),
            length_raw: beat(2).raw(),
            source_length_raw: beat(2).raw(),
            source_start_raw: 0,
            loop_start_raw: 0,
            loop_end_raw: beat(2).raw(),
            looping: false,
            notes: Vec::new(),
            expression_lanes: Vec::new(),
        })
        .collect();
    let full_project = Project::from_legacy_snapshot(Snapshot {
        automatic_track_names: Vec::new(),
        mixer_automation: Vec::new(),
        group_device_automation: Vec::new(),
        frozen_tracks: Vec::new(),
        track_io: Vec::new(),
        scene_follow_actions: Vec::new(),
        clip_follow_actions: Vec::new(),
        scene_lead_ins: Vec::new(),
        scene_recalls: Vec::new(),
        console_pads: Vec::new(),
        track_midi_processors: Vec::new(),
        device_chain_out_sections: Vec::new(),
        group_track_limits: Vec::new(),
        solo_locked_tracks: Vec::new(),
        processing_bypassed_tracks: Vec::new(),
        main_processing_bypassed: false,
        main_mono: false,
        automation_modes: Vec::new(),
        reference_track: None,
        tag_colors: Default::default(),
        mark_types: Vec::new(),
        track_focal_ranges: Vec::new(),
        retained_source_paths: Vec::new(),
        aliases: Default::default(),
        native_sources: Vec::new(),
        arrangement_sections: Vec::new(),
        auto_first_section: Default::default(),
        target_gain_db: None,
        automation_write_style: Default::default(),
        groove_pool: Default::default(),
        metronome_settings: Default::default(),
        scene_metronome: None,
        track_sounds: Vec::new(),
        review_markers: Default::default(),
        arrangement_locators: Vec::new(),
        main_devices: Vec::new(),
        tuning: Default::default(),
        return_feeds: Vec::new(),
        audio_feeds: Vec::new(),
        midi_routes: Vec::new(),
        sidechains: Vec::new(),
        device_output_routes: Vec::new(),
        import_provenance: None,
        sample_rate: 48_000,
        sample_rate_mode: Default::default(),
        next_id: 2 + MAX_CLIPS as u64,
        assets: Vec::new(),
        tracks: vec![TrackSnapshot {
            group_output_mutes: Vec::new(),
            tags: Vec::new(),
            kind: hex_project::TrackKind::Ordinary,
            parent_group: None,
            color: hex_project::ElementColor::default(),
            gain_envelope: Vec::new(),
            gain_touch_spans: Vec::new(),
            gain_touch_epoch: 0,
            id: 1,
            name: "full".into(),
            gain: 1.0,
            balance: 0.0,
            muted: false,
            soloed: false,
            devices: Vec::new(),
            instrument: None,
            instrument_position: None,
            content: TrackContentSnapshot::Hybrid {
                audio_clips: Vec::new(),
                midi_clips: clips,
            },
            sends: Vec::new(),
        }],
        session: Default::default(),
        loop_region: None,
        master_gain: 1.0,
        tempo_points: vec![hex_project::TempoPoint::new(
            BeatTime::ZERO,
            hex_project::Tempo::DEFAULT,
        )],
        meter_points: vec![hex_project::MeterPoint::new(
            BeatTime::ZERO,
            hex_project::Meter::COMMON_TIME,
        )],
        return_tracks: Vec::new(),
    })
    .expect("full clip project");
    let full_clip = full_project.tracks()[0].midi_clips()[0].id();
    let mut editor = Editor::new(full_project, 8).expect("editor");
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
                clip: full_clip,
                beat: beat(1),
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);

    let (mut editor, clip) = editor_with_clip(false, 0, 2, 2);
    let notes = (0..(midi_note_capacity() / 2 + 1))
        .map(|_| hex_project::MidiNoteInsert {
            active: true,
            start: BeatTime::ZERO,
            duration: beat(2),
            pitch: 60,
            channel: 0,
            velocity: 100,
        })
        .collect();
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNotes {
            clip,
            notes,
        }))
        .expect("fill note limit");
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
                clip,
                beat: beat(1),
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
}

#[test]
fn exhausted_id_space_refuses_split_without_mutating_history() {
    let (editor, clip) = editor_with_clip(false, 0, 8, 8);
    let mut snapshot = editor.project().snapshot();
    snapshot.next_id = u64::MAX;
    let mut editor =
        Editor::new(Project::from_snapshot(snapshot).expect("project"), 8).expect("editor");
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
                clip,
                beat: beat(12),
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(!editor.can_undo());
}

#[test]
fn long_loop_split_preserves_one_pattern_notes_and_controllers() {
    let length = midi_note_capacity() as u64 + 2;
    let (mut editor, clip) = editor_with_clip(true, 0, 1, length);
    let kind = hex_project::MidiLaneKind::PitchBend;
    let point = hex_project::MidiLanePoint {
        beat: BeatTime::ZERO,
        channel: 0,
        value: 120,
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind,
                points: vec![point],
            },
        ))
        .unwrap();
    let Created::Clip(right) = editor
        .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
            clip,
            beat: beat(10 + length - 1),
        }))
        .unwrap()
    else {
        panic!("right clip")
    };
    let right = editor.project().midi_clip(right).unwrap();
    assert_eq!(right.notes().len(), 1);
    assert_eq!(right.notes()[0].start(), BeatTime::ZERO);
    assert_eq!(right.notes()[0].duration(), beat(1));
    assert_eq!(right.expression_lane(kind).unwrap().points, [point]);
    assert!(editor.undo());
    assert_eq!(
        editor.project().midi_clip(clip).unwrap().length(),
        beat(length)
    );
    let Created::Clip(right) = editor
        .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
            clip,
            beat: beat(11),
        }))
        .expect("split near the start of a long loop")
    else {
        panic!("right clip")
    };
    let split = editor.project().snapshot();
    let tail = editor.project().midi_clip(right).unwrap();
    assert!(tail.looping());
    assert_eq!(tail.notes().len(), 1);
    assert_eq!(tail.expression_lane(kind).unwrap().points, [point]);
    assert_eq!(
        tail.source_playback()
            .unwrap()
            .note_occurrences(BeatTime::ZERO, beat(1))
            .unwrap()
            .count(),
        length - 1
    );
    assert_eq!(
        Project::from_snapshot(split.clone()).unwrap(),
        *editor.project()
    );
    let note = tail.notes()[0].id();
    editor
        .execute(Command::from(hex_project::MidiCommand::RemoveMidiNotes {
            clip: right,
            notes: vec![note],
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .midi_clip(right)
            .unwrap()
            .notes()
            .is_empty()
    );
    assert_eq!(editor.project().midi_clip(clip).unwrap().notes().len(), 1);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), split);
    assert!(editor.undo());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), split);
}

#[test]
fn splitting_an_already_chased_gate_rebases_expression_from_the_authored_onset() {
    let (mut editor, clip) = editor_with_clip(false, 0, 8, 4);
    let note = editor.project().midi_clip(clip).unwrap().notes()[0].id();
    let half = BeatTime::from_ratio(1, 2).unwrap();
    let offset = BeatTime::from_ratio(3, 2).unwrap();
    let point = hex_project::NoteExpressionPoint {
        offset,
        pitch_offset_cents: 25,
        pressure: 54,
        timbre: 70,
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiNoteExpression {
                clip,
                note,
                expression: Default::default(),
                points: vec![point],
            },
        ))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let clips = match &mut snapshot.tracks[0].content {
        TrackContentSnapshot::Instrument(clips)
        | TrackContentSnapshot::Hybrid {
            midi_clips: clips, ..
        } => clips,
        _ => panic!("midi clips"),
    };
    clips[0].playback_offset_raw = offset.raw();
    let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
    let Created::Clip(right) = editor
        .execute(Command::from(hex_project::MidiCommand::SplitMidiClip {
            clip,
            beat: BeatTime::from_ratio(21, 2).unwrap(),
        }))
        .unwrap()
    else {
        panic!("right clip")
    };
    let carry = &editor.project().midi_clip(right).unwrap().notes()[0];
    assert_eq!(carry.duration(), beat(1));
    assert_eq!(
        carry.expression_points(),
        &[hex_project::NoteExpressionPoint {
            offset: half,
            ..point
        }]
    );
}

#[test]
fn overwrite_keeps_only_surviving_controller_repeats_in_both_directions() {
    for reversed in [false, true] {
        let (mut editor, clip) = editor_with_clip(true, 0, 4, 8);
        let kind = hex_project::MidiLaneKind::PitchBend;
        let point = hex_project::MidiLanePoint {
            beat: beat(3),
            channel: 4,
            value: 120,
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::SetMidiExpressionLane {
                    clip,
                    kind,
                    points: vec![point],
                },
            ))
            .unwrap();
        if reversed {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let track = editor.project().tracks()[0].id();
        let mut before = editor.project().snapshot();
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithOverwrite {
                    track,
                    start: beat(10),
                    length: beat(2),
                },
            ))
            .unwrap();
        let remaining = editor.project().midi_clip(clip).unwrap();
        let expected = if reversed {
            vec![beat(1).raw() - 1, beat(3).raw() - 1]
        } else {
            vec![beat(1).raw(), beat(3).raw(), beat(5).raw()]
        };
        let points = expected
            .into_iter()
            .map(|at| hex_project::MidiLanePoint {
                beat: BeatTime::from_raw(at),
                ..point
            })
            .collect::<Vec<_>>();
        assert_eq!(remaining.expression_lane(kind).unwrap().points, points);
        let after = editor.project().snapshot();
        before.next_id = after.next_id;
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn overwrite_rebases_the_surviving_note_curve_in_playback_direction() {
    for reversed in [false, true] {
        let (mut editor, clip) = editor_with_clip(false, 0, 8, 4);
        let note = editor.project().midi_clip(clip).unwrap().notes()[0].id();
        let point = |quarters, pressure| hex_project::NoteExpressionPoint {
            offset: BeatTime::from_ratio(quarters, 4).unwrap(),
            pressure,
            pitch_offset_cents: 25,
            timbre: 70,
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::SetMidiNoteExpression {
                    clip,
                    note,
                    expression: Default::default(),
                    points: vec![point(1, 10), point(4, 20), point(6, 30)],
                },
            ))
            .unwrap();
        if reversed {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithOverwrite {
                    track,
                    start: beat(10),
                    length: beat(2),
                },
            ))
            .unwrap();
        let remaining = &editor.project().midi_clip(clip).unwrap().notes()[0];
        let last = if reversed { point(3, 10) } else { point(2, 30) };
        assert_eq!(remaining.duration(), beat(1));
        assert_eq!(remaining.expression_points(), &[point(0, 20), last]);
        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(
            editor.project().midi_clip(clip).unwrap().notes()[0]
                .expression_points()
                .len(),
            3
        );
    }
}

#[test]
fn time_copy_and_ripple_charge_only_passes_overlapping_the_selected_frames() {
    let length = midi_note_capacity() as u64 + 2;
    let (mut editor, clip) = editor_with_clip(true, 0, 1, length);
    let track = editor.project().tracks()[0].id();
    let end = (10 + length) * 24_000;
    for reversed in [false, true] {
        if reversed {
            editor
                .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    clip,
                ])))
                .unwrap();
        }
        let range = hex_project::TimeRange::new(vec![track], end - 12_000, end).unwrap();
        let clipboard = std::sync::Arc::new(editor.project().capture_time_range(&range).unwrap());
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
                clipboard,
                track,
                frame: 0,
            }))
            .unwrap();
        let pasted = editor
            .project()
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.start() == BeatTime::ZERO)
            .unwrap();
        assert_eq!(pasted.notes().len(), 1);
        assert_eq!(
            pasted.notes()[0].duration(),
            BeatTime::from_ratio(1, 2).unwrap()
        );
        assert!(editor.undo());
        let clipboard = std::sync::Arc::new(editor.project().capture_time_range(&range).unwrap());
        editor
            .execute(Command::from(hex_project::ClipCommand::InsertTimeRange {
                clipboard,
                track,
                frame: end - 12_000,
            }))
            .unwrap();
        let tail = editor
            .project()
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.start() == beat(10 + length))
            .unwrap();
        assert_eq!(tail.notes().len(), 1);
        assert_eq!(
            tail.notes()[0].duration(),
            BeatTime::from_ratio(1, 2).unwrap()
        );
        assert!(editor.undo());
        let all = hex_project::TimeRange::new(vec![track], 240_000, end).unwrap();
        assert!(editor.project().capture_time_range(&all).is_err());
    }
}
