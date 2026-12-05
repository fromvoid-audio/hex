use super::*;

#[test]
fn capture_track_auto_creates_clip_when_empty_and_supports_undo_redo_and_save_reopen() {
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "auto".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let before = editor.project().snapshot();
    let binding = MidiTakeBinding::capture_track(
        editor.project(),
        track,
        8_000,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    assert!(binding.clip().is_none());
    assert!(binding.is_open_ended());
    assert_eq!(binding.first_frame(), 8_000);
    // Empty take creates no clip and no history edit.
    assert!(
        finish_take(editor.project(), &binding, &[], 12_000)
            .unwrap()
            .is_none()
    );
    let captured = [note(9_000, 10_000, 60), note(11_000, 12_000, 64)];
    let command = finish_take(editor.project(), &binding, &captured, 12_000)
        .unwrap()
        .unwrap();
    assert!(matches!(
        command.as_midi(),
        Some(hex_project::MidiCommand::PlaceMidiClipWithNotes { .. })
    ));
    let Created::Clip(new_clip) = editor.execute(command).unwrap() else {
        panic!("auto-created clip")
    };
    let clip = editor.project().midi_clip(new_clip).unwrap();
    assert_eq!(clip.start(), beat(2));
    assert_eq!(clip.length(), beat(1));
    assert_eq!(clip.notes().len(), 2);
    assert_eq!(clip.notes()[0].start(), BeatTime::from_ratio(1, 4).unwrap());
    assert_eq!(clip.notes()[1].start(), BeatTime::from_ratio(3, 4).unwrap());

    let after = editor.project().snapshot();
    let encoded = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(hex_storage::decode(&encoded).unwrap().snapshot(), after);
    assert!(editor.undo());
    let mut restored = before;
    restored.next_id = after.next_id;
    assert_eq!(editor.project().snapshot(), restored);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn extending_recording_respects_a_narrow_scope_and_refuses_hidden_notes() {
    let (project, track, clip) = fixture();
    let mut e = Editor::new(project, 8).unwrap();
    e.execute(Command::from(
        hex_project::MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: beat(6) },
        },
    ))
    .unwrap();
    e.execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
        clip,
        source_length: beat(4),
        source_start: beat(1),
        loop_start: beat(1),
        loop_end: beat(3),
        length: beat(2),
        looping: false,
    }))
    .unwrap();
    let expression = [RecordedNoteExpression {
        initial: hex_project::NoteExpression {
            pressure: 70,
            ..Default::default()
        },
        points: vec![],
    }];
    for hidden in [false, true] {
        if hidden {
            e.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: beat(3),
                duration: beat(1),
                pitch: 67,
                channel: 0,
                velocity: 90,
            }))
            .unwrap();
        }
        for expr in [&[][..], &expression[..]] {
            let original = e.project().midi_clip(clip).unwrap().clone();
            assert_eq!(original.source().effective_end(), beat(3));
            let binding = MidiTakeBinding::capture_track(
                e.project(),
                track,
                12_000,
                hex_project::ResolvedInputGrid::off(),
            )
            .unwrap();
            let cmd = finish_take_with_expression(
                e.project(),
                &binding,
                &[note(16_000, 19_000, 67)],
                expr,
                20_000,
            )
            .unwrap()
            .unwrap();
            let result = e.execute(cmd);
            if hidden {
                assert!(result.unwrap_err().0.contains("hidden source notes"));
            } else {
                result.unwrap();
                let extended = e.project().midi_clip(clip).unwrap();
                assert_eq!(extended.source_length(), beat(4));
                assert_eq!(extended.source().effective_end(), beat(4));
                let n = &extended.notes()[0];
                let plan = extended
                    .source_playback()
                    .unwrap()
                    .note_occurrences(n.start(), n.duration())
                    .unwrap();
                assert_eq!(plan.iter().next().unwrap().gate_duration(), n.duration());
                assert!(e.undo());
            }
            assert_eq!(e.project().midi_clip(clip).unwrap(), &original);
        }
    }
}

#[test]
fn capture_track_extends_existing_clip_past_end_as_one_atomic_persisted_edit() {
    let (project, track, clip) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    let before = editor.project().snapshot();
    // Clip spans beats 2..4 (frames 8_000..16_000). Start recording inside it at frame 12_000
    // and keep playing past frame 16_000 to frame 20_000 (beat 5 -> new clip length 3 beats).
    let binding = MidiTakeBinding::capture_track(
        editor.project(),
        track,
        12_000,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    assert_eq!(binding.clip(), Some(clip));
    assert!(binding.is_open_ended());
    let captured = [note(12_000, 14_000, 60), note(16_000, 19_000, 67)];
    let command = finish_take(editor.project(), &binding, &captured, 20_000)
        .unwrap()
        .unwrap();
    assert!(matches!(
        command.as_midi(),
        Some(hex_project::MidiCommand::ExtendMidiClipWithNotes { .. })
    ));
    editor.execute(command).unwrap();
    let extended = editor.project().midi_clip(clip).unwrap();
    assert_eq!(extended.start(), beat(2));
    assert_eq!(extended.length(), beat(3));
    assert_eq!(extended.notes().len(), 2);
    assert_eq!(extended.notes()[1].pitch(), 67);
    assert_eq!(extended.notes()[1].start(), beat(3));

    let after = editor.project().snapshot();
    let encoded = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(hex_storage::decode(&encoded).unwrap().snapshot(), after);
    assert!(editor.undo());
    let mut restored = before;
    restored.next_id = after.next_id;
    assert_eq!(editor.project().snapshot(), restored);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn capture_track_overdub_on_merges_into_existing_clip_while_overdub_off_replaces_recorded_range() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    // Place an existing 4-beat clip with a note at beat 0..1 (pitch 60) and beat 3..4 (pitch 62).
    let Created::Clip(existing_clip) = editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
                notes: vec![
                    MidiNoteInsert {
                        active: true,
                        start: BeatTime::ZERO,
                        duration: BeatTime::ONE,
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    },
                    MidiNoteInsert {
                        active: true,
                        start: BeatTime::from_quarters(3).unwrap(),
                        duration: BeatTime::ONE,
                        pitch: 62,
                        channel: 0,
                        velocity: 100,
                    },
                ],
            },
        ))
        .unwrap()
    else {
        panic!("clip");
    };

    let grid = hex_project::ResolvedInputGrid::off();
    let one_beat = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::ONE)
        .unwrap();
    let two_beats = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_quarters(2).unwrap())
        .unwrap();

    // 1. Overdub ON merges a new note (pitch 67) into the existing clip.
    let overdub_binding =
        MidiTakeBinding::capture_track_with_overdub(editor.project(), track, 0, grid.clone(), true)
            .unwrap();
    assert_eq!(overdub_binding.clip(), Some(existing_clip));
    let overdub_cmd = finish_take(
        editor.project(),
        &overdub_binding,
        &[RecordedMidiNote {
            start_frame: 0,
            end_frame: one_beat,
            pitch: 67,
            channel: 0,
            velocity: 110,
        }],
        two_beats,
    )
    .unwrap()
    .unwrap();
    editor.execute(overdub_cmd).unwrap();
    assert_eq!(editor.project().track(track).unwrap().midi_clips().len(), 1);
    let mut merged_pitches: Vec<u8> = editor
        .project()
        .midi_clip(existing_clip)
        .unwrap()
        .notes()
        .iter()
        .map(|n| n.pitch())
        .collect();
    merged_pitches.sort_unstable();
    assert_eq!(merged_pitches, vec![60, 62, 67]);

    // Undo restores the original 2-note clip cleanly.
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .midi_clip(existing_clip)
            .unwrap()
            .notes()
            .len(),
        2
    );

    // 2. Overdub OFF creates a fresh clip over 0..2 beats, replacing beat 0..2
    //    (pitch 60 removed) while preserving the unaffected tail at beat 2..4 (pitch 62).
    let replace_binding =
        MidiTakeBinding::capture_track_with_overdub(editor.project(), track, 0, grid, false)
            .unwrap();
    assert_eq!(replace_binding.clip(), None);
    let replace_cmd = finish_take(
        editor.project(),
        &replace_binding,
        &[RecordedMidiNote {
            start_frame: 0,
            end_frame: one_beat,
            pitch: 72,
            channel: 0,
            velocity: 105,
        }],
        two_beats,
    )
    .unwrap()
    .unwrap();
    editor.execute(replace_cmd).unwrap();
    let mut clips: Vec<_> = editor
        .project()
        .track(track)
        .unwrap()
        .midi_clips()
        .iter()
        .collect();
    clips.sort_by_key(|c| c.start());
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].start(), BeatTime::ZERO);
    assert_eq!(clips[0].length(), BeatTime::from_quarters(2).unwrap());
    assert_eq!(
        clips[0]
            .notes()
            .iter()
            .map(|n| n.pitch())
            .collect::<Vec<_>>(),
        vec![72]
    );
    assert_eq!(clips[1].start(), BeatTime::from_quarters(2).unwrap());
    assert_eq!(clips[1].length(), BeatTime::from_quarters(2).unwrap());

    // Single Undo restores the original clip atomically.
    assert!(editor.undo());
    let restored = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id(), existing_clip);
    assert_eq!(restored[0].notes().len(), 2);
}

#[test]
fn overdub_starting_outside_or_extending_across_existing_clips_merges_into_one_clip() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();

    // Place Clip 1 at beat 1..3 (pitch 60), Clip 2 at beat 4..6 (pitch 64),
    // and unrelated Clip 3 at beat 8..10 (pitch 72).
    let Created::Clip(clip1) = editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(1).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }],
            },
        ))
        .unwrap()
    else {
        panic!("clip1");
    };
    let Created::Clip(clip2) = editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 64,
                    channel: 0,
                    velocity: 100,
                }],
            },
        ))
        .unwrap()
    else {
        panic!("clip2");
    };
    let Created::Clip(clip3) = editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(8).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 72,
                    channel: 0,
                    velocity: 100,
                }],
            },
        ))
        .unwrap()
    else {
        panic!("clip3");
    };

    let grid = hex_project::ResolvedInputGrid::off();
    let tempo = editor.project().tempo_map().clone();
    let beat_frame = |q: u64| {
        tempo
            .beat_to_frame(BeatTime::from_quarters(q).unwrap())
            .unwrap()
    };

    let take = [RecordedMidiNote {
        start_frame: 0,
        end_frame: beat_frame(1),
        pitch: 67,
        channel: 0,
        velocity: 110,
    }];
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip: clip1,
            active: false,
        }))
        .unwrap();
    let binding =
        MidiTakeBinding::capture_track_with_overdub(editor.project(), track, 0, grid.clone(), true)
            .unwrap();
    assert!(
        finish_take(editor.project(), &binding, &take, beat_frame(2))
            .unwrap_err()
            .contains("inactive clip")
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip: clip1,
            active: true,
        }))
        .unwrap();
    let binding =
        MidiTakeBinding::capture_track_with_overdub(editor.project(), track, 0, grid.clone(), true)
            .unwrap();
    let expr = RecordedNoteExpression {
        initial: hex_project::NoteExpression {
            pressure: 41,
            ..Default::default()
        },
        points: vec![],
    };
    let command =
        finish_take_with_expression(editor.project(), &binding, &take, &[expr], beat_frame(2))
            .unwrap();
    let Some(hex_project::MidiCommand::PlaceMidiClipWithExpressiveNotes { notes, .. }) =
        command.as_ref().and_then(Command::as_midi)
    else {
        panic!("expressive merge")
    };
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[1].expression.pressure, 41);

    // Case 1: Overdub ON starting BEFORE Clip 1 (at beat 0) and stopping inside Clip 1 (beat 2)
    // must merge Clip 1 (beat 1..3, pitch 60) + new note (beat 0..1, pitch 67) into ONE clip
    // spanning beat 0..3, leaving Clip 2 and Clip 3 untouched.
    let binding =
        MidiTakeBinding::capture_track_with_overdub(editor.project(), track, 0, grid.clone(), true)
            .unwrap();
    let cmd = finish_take(
        editor.project(),
        &binding,
        &[RecordedMidiNote {
            start_frame: 0,
            end_frame: beat_frame(1),
            pitch: 67,
            channel: 0,
            velocity: 110,
        }],
        beat_frame(2),
    )
    .unwrap()
    .unwrap();
    editor.execute(cmd).unwrap();
    let mut clips: Vec<_> = editor
        .project()
        .track(track)
        .unwrap()
        .midi_clips()
        .iter()
        .collect();
    clips.sort_by_key(|c| c.start());
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].start(), BeatTime::ZERO);
    assert_eq!(clips[0].length(), BeatTime::from_quarters(3).unwrap());
    let mut pitches_and_starts: Vec<(u8, BeatTime)> = clips[0]
        .notes()
        .iter()
        .map(|n| (n.pitch(), n.start()))
        .collect();
    pitches_and_starts.sort();
    assert_eq!(
        pitches_and_starts,
        vec![
            (60, BeatTime::from_quarters(1).unwrap()),
            (67, BeatTime::ZERO),
        ]
    );
    assert_eq!(clips[1].id(), clip2);
    assert_eq!(clips[2].id(), clip3);

    // Single Undo restores original Clip 1, Clip 2, Clip 3 cleanly.
    assert!(editor.undo());
    assert_eq!(editor.project().track(track).unwrap().midi_clips().len(), 3);
    assert!(editor.project().midi_clip(clip1).is_some());

    // Case 2: Overdub ON starting INSIDE Clip 1 (beat 1) and extending across Clip 2 (stop at beat 5)
    // must merge Clip 1 (pitch 60), Clip 2 (pitch 64), and new note (beat 3..4, pitch 69) into ONE
    // clip spanning beat 1..6 while keeping unrelated Clip 3 untouched.
    let extend_binding = MidiTakeBinding::capture_track_with_overdub(
        editor.project(),
        track,
        beat_frame(1),
        grid,
        true,
    )
    .unwrap();
    assert_eq!(extend_binding.clip(), Some(clip1));
    let extend_cmd = finish_take(
        editor.project(),
        &extend_binding,
        &[RecordedMidiNote {
            start_frame: beat_frame(3),
            end_frame: beat_frame(4),
            pitch: 69,
            channel: 0,
            velocity: 105,
        }],
        beat_frame(5),
    )
    .unwrap()
    .unwrap();
    editor.execute(extend_cmd).unwrap();
    let mut clips: Vec<_> = editor
        .project()
        .track(track)
        .unwrap()
        .midi_clips()
        .iter()
        .collect();
    clips.sort_by_key(|c| c.start());
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].start(), BeatTime::from_quarters(1).unwrap());
    assert_eq!(clips[0].length(), BeatTime::from_quarters(5).unwrap());
    let mut merged_pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
    merged_pitches.sort_unstable();
    assert_eq!(merged_pitches, vec![60, 64, 69]);
    assert_eq!(clips[1].id(), clip3);

    assert!(editor.undo());
    assert_eq!(editor.project().track(track).unwrap().midi_clips().len(), 3);
    assert!(editor.project().midi_clip(clip1).is_some());
    assert!(editor.project().midi_clip(clip2).is_some());
}

#[test]
fn automatic_overdub_requires_a_unique_source_at_admission_and_commit() {
    let (project, track, clip) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    let bind = |p: &Project| {
        MidiTakeBinding::capture_track(p, track, 8_000, hex_project::ResolvedInputGrid::off())
    };
    let binding = bind(editor.project()).unwrap();
    assert_eq!(binding.clip(), Some(clip));
    editor
        .execute(Command::from(
            hex_project::ClipCommand::DuplicateAliasClips(vec![clip]),
        ))
        .unwrap();
    assert!(
        bind(editor.project())
            .err()
            .unwrap()
            .contains("linked clip")
    );
    MidiTakeBinding::capture(editor.project(), track, clip).unwrap();
    let notes = [note(8_000, 10_000, 67)];
    assert!(
        finish_take(editor.project(), &binding, &notes, 10_000)
            .unwrap_err()
            .contains("linked clip")
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::MakeClipsUnique(
            vec![clip],
        )))
        .unwrap();
    let unique = bind(editor.project()).unwrap();
    let command = finish_take(editor.project(), &unique, &notes, 10_000)
        .unwrap()
        .unwrap();
    editor.execute(command).unwrap();
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 2);
    for placement in clips {
        assert_eq!(placement.notes().len(), usize::from(placement.id() == clip));
    }
}
