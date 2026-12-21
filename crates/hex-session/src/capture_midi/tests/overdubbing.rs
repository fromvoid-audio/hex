use super::*;

#[test]
fn playing_capture_aligns_to_timeline_and_respects_overdub_mode() {
    let (mut editor, track) = instrument_project();
    // Existing clip at beat 4..8 (bar 2) with pitch 60.
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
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
        .unwrap();

    let tempo = editor.project().tempo_map().clone();
    let frame_at = |q: u64| {
        tempo
            .beat_to_frame(BeatTime::from_quarters(q).unwrap())
            .unwrap()
    };

    let mut buf = CaptureMidiBuffer::new();
    // Jammed pitch 67 at beat 5..6 while playing, then stopped before pressing Capture.
    push_note(
        &mut buf,
        track,
        67,
        2_500,
        3_000,
        true,
        frame_at(5),
        frame_at(6),
    );
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            3_500_000_000,
            CaptureTransportClock {
                playing: false,
                arrangement_frame: frame_at(6),
                sample_rate: 48_000,
            },
        )
        .unwrap();
    assert!(
        phrase.was_playing,
        "phrase played while transport was running must stay timeline-aligned even if stopped before capture"
    );

    let original = &editor.project().track(track).unwrap().midi_clips()[0];
    let clip = original.id();
    let original_note = original.notes()[0].id();
    let kind = hex_project::MidiLaneKind::ControlChange(1);
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind,
                points: vec![hex_project::MidiLanePoint {
                    beat: BeatTime::ZERO,
                    channel: 0,
                    value: 42,
                }],
            },
        ))
        .unwrap();
    let mut extended = phrase.clone();
    extended.notes[0].start_frame = 0;
    assert!(
        build_capture_midi(
            editor.project(),
            &extended,
            CaptureTarget::Arrangement {
                cursor_frame: 0,
                overdub: true
            }
        )
        .is_err()
    );
    let volume = hex_project::MidiClipVolume::new(
        vec![hex_project::MidiClipVolumePoint::linear(
            BeatTime::ONE,
            hex_project::MidiClipGain::new(0.5).unwrap(),
        )],
        BeatTime::from_quarters(4).unwrap(),
    )
    .unwrap()
    .with_clip_gain(hex_project::ClipGain::new(-3000).unwrap());
    editor
        .execute(Command::from(
            hex_project::MidiCommand::ReplaceMidiClipVolume {
                clip,
                volume: volume.clone(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipGain {
            clip,
            gain: volume.clip_gain(),
        }))
        .unwrap();
    assert_eq!(editor.project().midi_clip(clip).unwrap().volume(), &volume);
    let reason = build_capture_midi(
        editor.project(),
        &extended,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: true,
        },
    )
    .err()
    .unwrap();
    assert!(reason.contains("clip volume"));
    let mut expressive = phrase.clone();
    expressive.notes[0].expression.pitch_offset_cents = 100;
    let CaptureMidiPlan::Arrangement { commands, .. } = build_capture_midi(
        editor.project(),
        &expressive,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: true,
        },
    )
    .unwrap() else {
        panic!("arrangement")
    };
    editor
        .execute(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands,
                session_notes: None,
            },
        ))
        .unwrap();
    let retained = editor.project().midi_clip(clip).unwrap();
    assert!(retained.expression_lane(kind).is_some());
    assert_eq!(retained.volume(), &volume);
    assert!(
        retained
            .notes()
            .iter()
            .any(|n| n.expression().pitch_offset_cents == 100)
    );
    assert!(editor.undo());
    // Overdub ON merges pitch 67 into bar 2 alongside existing pitch 60.
    let plan = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: true,
        },
    )
    .unwrap();
    let CaptureMidiPlan::Arrangement {
        commands,
        detected_tempo_bpm,
        start_playback,
        ..
    } = plan
    else {
        panic!("arrangement plan");
    };
    assert!(detected_tempo_bpm.is_none());
    assert!(!start_playback);
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].start(), BeatTime::from_quarters(4).unwrap());
    let mut pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
    pitches.sort_unstable();
    assert_eq!(pitches, vec![60, 67]);
    assert_eq!(clips[0].id(), clip);
    assert!(clips[0].notes().iter().any(|n| n.id() == original_note));
    assert!(clips[0].expression_lane(kind).is_some());

    // Undo and test Overdub OFF replaces bar 2 with only pitch 67.
    assert!(editor.undo());
    let replace_plan = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: false,
        },
    )
    .unwrap();
    let CaptureMidiPlan::Arrangement { commands, .. } = replace_plan else {
        panic!("arrangement plan");
    };
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 1);
    let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
    assert_eq!(pitches, vec![67]);
}

#[test]
fn session_capture_is_one_reversible_edit_and_rejections_preserve_history() {
    let (mut editor, track) = instrument_project();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, track, 60, 100, 500, false, 0, 0);
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48000,
    };
    let phrase = buf
        .extract_latest_phrase(0, track, 900_000_000, clock)
        .unwrap();
    let CaptureMidiPlan::Session {
        source_length,
        notes,
        ..
    } = build_capture_midi(editor.project(), &phrase, CaptureTarget::Session { scene }).unwrap()
    else {
        panic!("scene")
    };
    let commands = vec![
        Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: hex_project::Tempo::new(90_000_000).unwrap(),
        }),
        Command::from(hex_project::ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "captured".into(),
            source_length,
        }),
    ];
    let original = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(
                hex_project::TrackCommand::RetrospectiveCapture {
                    commands: commands.clone(),
                    session_notes: None
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project(), &original);
    let Created::SessionClip(id) = editor
        .execute(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands,
                session_notes: Some(notes),
            },
        ))
        .unwrap()
    else {
        panic!("clip")
    };
    let cell = &editor.project().session_cells()[0];
    assert!(
        matches!(cell.content(), hex_project::SessionCellContent::Midi(clip) if clip.id()==id && clip.source().notes().len()==1)
    );
    assert!(editor.undo());
    // History never reuses identifiers allocated by a successful edit.
    let mut restored = editor.project().snapshot();
    let original = original.snapshot();
    assert!(restored.next_id >= original.next_id);
    restored.next_id = original.next_id;
    assert_eq!(restored, original);
    assert!(editor.redo());
    assert_eq!(editor.project().session_cells().len(), 1);
}

#[test]
fn looped_overdub_bounds_expansion_and_preserves_plain_and_expressive_repeats() {
    let q = |n| BeatTime::from_quarters(n).unwrap();
    let fresh = MidiNoteInsert {
        active: true,
        start: q(0),
        duration: q(1),
        pitch: 67,
        channel: 0,
        velocity: 99,
    };
    for cents in [0, 50, 100] {
        let partial = cents == 100;
        let points: Vec<_> = if partial {
            (1..=4)
                .map(|i| hex_project::NoteExpressionPoint {
                    offset: BeatTime::from_ratio(i, 4).unwrap(),
                    pitch_offset_cents: 0,
                    timbre: 0,
                    pressure: i as u8 * 25,
                })
                .collect()
        } else {
            vec![]
        };
        let (mut editor, track) = instrument_project();
        let note = hex_project::MidiExpressiveNoteInsert {
            active: true,
            start: q(0),
            duration: q(1),
            pitch: 60,
            channel: 1,
            velocity: 85,
            expression: NoteExpression {
                pitch_offset_cents: cents,
                ..Default::default()
            },
            expression_points: points.clone(),
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithExpressiveNotes {
                    track,
                    start: q(0),
                    length: q(1),
                    notes: vec![note],
                },
            ))
            .unwrap();
        let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
        let resize = |length| {
            Command::from(hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: q(1),
                source_start: q(0),
                loop_start: q(0),
                loop_end: q(1),
                looping: true,
                length,
            })
        };
        let plan = |p: &Project| {
            overdub::build_overdub_or_place_command(
                p,
                track,
                q(0),
                q(4).raw(),
                CapturedNoteBatch::Plain(vec![fresh]),
            )
        };
        editor
            .execute(resize(q(hex_project::midi_note_capacity() as u64)))
            .unwrap();
        assert!(
            plan(editor.project())
                .unwrap_err()
                .contains("maximum note count")
        );
        editor
            .execute(resize(if partial {
                BeatTime::from_ratio(7, 2).unwrap()
            } else {
                q(4)
            }))
            .unwrap();
        let command = plan(editor.project()).unwrap();
        assert_eq!(
            matches!(
                (command).as_midi(),
                Some(hex_project::MidiCommand::PlaceMidiClipWithNotes { .. })
            ),
            cents == 0
        );
        editor.execute(command).unwrap();
        let notes = editor.project().track(track).unwrap().midi_clips()[0].notes();
        assert_eq!(notes.len(), 5);
        for i in 0..4 {
            let repeat = notes
                .iter()
                .find(|n| n.pitch() == 60 && n.start() == q(i))
                .unwrap();
            assert_eq!(repeat.expression().pitch_offset_cents, cents);
            let kept = if partial && i == 3 { 2 } else { points.len() };
            assert_eq!(repeat.expression_points(), &points[..kept]);
        }
    }
}

#[test]
fn linked_overdub_requires_explicit_detachment_and_preserves_sibling_notes() {
    let (mut editor, track) = instrument_project();
    let note = MidiNoteInsert {
        active: true,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 60,
        channel: 0,
        velocity: 90,
    };
    let length = BeatTime::from_quarters(4).unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length,
                notes: vec![note],
            },
        ))
        .unwrap();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::DuplicateAliasClips(vec![clip]),
        ))
        .unwrap();
    let plan = |project: &Project| {
        overdub::build_overdub_or_place_command(
            project,
            track,
            BeatTime::ZERO,
            length.raw(),
            CapturedNoteBatch::Plain(vec![MidiNoteInsert { pitch: 64, ..note }]),
        )
    };
    assert!(plan(editor.project()).unwrap_err().contains("unique"));
    assert!(editor.project().clip_alias(clip).is_some());
    editor
        .execute(Command::from(hex_project::ClipCommand::MakeClipsUnique(
            vec![clip],
        )))
        .unwrap();
    editor.execute(plan(editor.project()).unwrap()).unwrap();
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 2);
    for c in clips {
        assert_eq!(c.notes().len(), if c.id() == clip { 2 } else { 1 });
    }
}

#[test]
fn overdub_does_not_flatten_muted_clips_or_drop_cropped_source_notes() {
    let q = |n| BeatTime::from_quarters(n).unwrap();
    let (mut editor, track) = instrument_project();
    let old = MidiNoteInsert {
        active: true,
        start: q(2),
        duration: q(2),
        pitch: 60,
        channel: 0,
        velocity: 80,
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: q(0),
                length: q(4),
                notes: vec![old],
            },
        ))
        .unwrap();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    let plan = |p: &Project| {
        overdub::build_overdub_or_place_command(
            p,
            track,
            q(0),
            q(4).raw(),
            CapturedNoteBatch::Plain(vec![MidiNoteInsert {
                start: q(0),
                pitch: 67,
                ..old
            }]),
        )
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    assert!(
        plan(editor.project())
            .unwrap_err()
            .contains("inactive clip")
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip,
            active: true,
        }))
        .unwrap();
    for length in [2, 3] {
        editor
            .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: q(4),
                source_start: q(0),
                loop_start: q(0),
                loop_end: q(4),
                looping: false,
                length: q(length),
            }))
            .unwrap();
        assert!(
            plan(editor.project())
                .unwrap_err()
                .contains("hidden source notes")
        );
        let notes = editor.project().track(track).unwrap().midi_clips()[0].notes();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].active());
        assert_eq!(notes[0].duration(), q(2));
    }
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: q(4),
            source_start: q(0),
            loop_start: q(0),
            loop_end: q(4),
            looping: true,
            length: q(8),
        }))
        .unwrap();
    assert!(plan(editor.project()).is_ok());
    // A full repeat remains, but the leading tail must retain Note Chase.
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            beat: q(3),
        }))
        .unwrap();
    assert!(plan(editor.project()).unwrap_err().contains("retrigger"));
}

#[test]
fn tied_capture_uses_the_last_onset_across_channels() {
    use CaptureMidiEventKind::{NoteOff, NoteOn, PolyPressure};
    let (mut editor, track) = instrument_project();
    let mut buffer = CaptureMidiBuffer::new();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48000,
    };
    let pitch = 60;
    for (ms, kind) in [
        (
            0,
            NoteOn {
                channel: 8,
                pitch,
                velocity: 75,
            },
        ),
        (
            0,
            NoteOn {
                channel: 1,
                pitch,
                velocity: 104,
            },
        ),
        (
            0,
            PolyPressure {
                channel: 1,
                pitch,
                value: 56,
            },
        ),
        (100, NoteOff { channel: 1, pitch }),
        (200, NoteOff { channel: 8, pitch }),
    ] {
        buffer.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: ms * 1_000_000,
            transport: clock,
            kind,
        });
    }
    let phrase = buffer
        .extract_latest_phrase(0, track, 200_000_000, clock)
        .unwrap();
    let CaptureMidiPlan::Arrangement { commands, .. } = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: true,
        },
    )
    .unwrap() else {
        panic!("arrangement")
    };
    editor
        .execute(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands,
                session_notes: None,
            },
        ))
        .unwrap();
    let notes = editor.project().track(track).unwrap().midi_clips()[0].notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].channel(), 1);
    assert_eq!(notes[0].velocity(), 104);
    assert_eq!(notes[0].expression().pressure, 56);
}
