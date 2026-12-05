use super::*;

#[test]
fn dense_expression_keeps_onset_late_bend_and_final_value() {
    let (mut editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let mut push = |ms: u64, kind| {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: ms * 1_000_000,
            transport: clock,
            kind,
        })
    };
    for pitch in [60, 62] {
        push(
            0,
            CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch,
                velocity: 100,
            },
        );
    }
    push(
        0,
        CaptureMidiEventKind::NotePitchBend {
            channel: 0,
            pitch: 62,
            cents: 50,
        },
    );
    for i in 1..=240 {
        push(
            i,
            CaptureMidiEventKind::NotePitchBend {
                channel: 0,
                pitch: 60,
                cents: if i == 180 { 1200 } else { i as i16 },
            },
        );
    }
    push(250, CaptureMidiEventKind::AllNotesOff);
    let phrase = buf
        .extract_latest_phrase(0, track, 250_000_000, clock)
        .unwrap();
    assert_eq!(phrase.notes[0].expression.pitch_offset_cents, 0);
    assert_eq!(phrase.notes[1].expression.pitch_offset_cents, 50);
    let samples = &phrase.notes[0].expression_samples;
    assert_eq!(samples.len(), hex_project::MAX_NOTE_EXPRESSION_POINTS);
    assert!(
        samples
            .iter()
            .any(|(_, expr)| expr.pitch_offset_cents == 1200)
    );
    assert_eq!(samples.last().unwrap().1.pitch_offset_cents, 240);
    let CaptureMidiPlan::Arrangement { commands, .. } = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: false,
        },
    )
    .unwrap() else {
        panic!("arrangement")
    };
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
}

#[test]
fn expression_and_bar_count_follow_tempo_and_meter_changes() {
    let (mut editor, track) = instrument_project();
    let q = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: q(4),
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetMeterPoint {
            beat: q(4),
            meter: hex_project::Meter::new(3, 4).unwrap(),
        }))
        .unwrap();
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, track, 60, 0, 5_000, true, 0, 240_000);
    let clock = CaptureTransportClock {
        playing: true,
        arrangement_frame: 240_000,
        sample_rate: 48_000,
    };
    let mut phrase = buf
        .extract_latest_phrase(0, track, 5_000_000_000, clock)
        .unwrap();
    let note = &mut phrase.notes[0];
    for (second, pressure) in [(1, 10), (2, 20), (3, 30)] {
        note.expression_samples.push((
            second * 1_000_000_000,
            hex_project::NoteExpression {
                pressure,
                ..note.expression
            },
        ));
    }
    let target = CaptureTarget::Arrangement {
        cursor_frame: 0,
        overdub: false,
    };
    for playing in [true, false] {
        phrase.was_playing = playing;
        let CaptureMidiPlan::Arrangement {
            bar_count,
            commands,
            ..
        } = build_capture_midi(editor.project(), &phrase, target).unwrap()
        else {
            panic!("arrangement")
        };
        assert_eq!(bar_count, 2);
        let Some(hex_project::MidiCommand::PlaceMidiClipWithExpressiveNotes { notes, .. }) =
            commands[0].as_midi()
        else {
            panic!("expressive notes")
        };
        assert_eq!(notes[0].duration, q(7));
        let offsets: Vec<_> = notes[0]
            .expression_points
            .iter()
            .map(|p| p.offset)
            .collect();
        assert_eq!(offsets, [q(2), q(4), q(5)]);
        let mut applied = Editor::new(editor.project().clone(), 16).unwrap();
        for cmd in commands {
            applied.execute(cmd).unwrap();
        }
    }
    phrase.notes[0].expression_samples.clear();
    let mut late = phrase.notes[0].clone();
    late.pitch = 62;
    late.start_ns = 3_000_000_000;
    phrase.notes.push(late);
    let CaptureMidiPlan::Arrangement { commands, .. } =
        build_capture_midi(editor.project(), &phrase, target).unwrap()
    else {
        panic!("arrangement")
    };
    let Some(hex_project::MidiCommand::PlaceMidiClipWithNotes { notes, .. }) =
        commands[0].as_midi()
    else {
        panic!("plain notes")
    };
    assert_eq!((notes[1].start, notes[1].duration), (q(5), q(2)));
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
}

#[test]
fn repeated_expression_preserves_plateau_end_before_simultaneous_axis_updates() {
    let (_, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let mut push = |ms: u64, kind| {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: ms * 1_000_000,
            transport: clock,
            kind,
        })
    };
    push(
        0,
        CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        },
    );
    for ms in 1..=3000 {
        let cents = if ms <= 10 { ms as i16 } else { 100 };
        push(
            ms,
            CaptureMidiEventKind::NotePitchBend {
                channel: 0,
                pitch: 60,
                cents,
            },
        );
    }
    push(
        3000,
        CaptureMidiEventKind::PolyPressure {
            channel: 0,
            pitch: 60,
            value: 70,
        },
    );
    push(
        3000,
        CaptureMidiEventKind::NoteTimbre {
            channel: 0,
            pitch: 60,
            value: 80,
        },
    );
    push(3001, CaptureMidiEventKind::AllNotesOff);
    let phrase = buf
        .extract_latest_phrase(0, track, 3_001_000_000, clock)
        .unwrap();
    let points = &phrase.notes[0].expression_samples;
    assert_eq!(points.len(), 13);
    for (i, p) in points[..10].iter().enumerate() {
        assert_eq!(p.1.pitch_offset_cents, i as i16 + 1);
    }
    assert_eq!((points[10].0, points[11].0), (11_000_000, 2_999_000_000));
    assert_eq!(points[10].1, points[11].1);
    assert_eq!(points[12].0, 3_000_000_000);
    assert_eq!((points[12].1.pressure, points[12].1.timbre), (70, 80));
}

#[test]
fn planner_refuses_expression_loss_but_coalesces_equal_times_at_capacity() {
    let (editor, track) = instrument_project();
    let target = CaptureTarget::Arrangement {
        cursor_frame: 0,
        overdub: false,
    };
    for playing in [false, true] {
        let mut buf = CaptureMidiBuffer::new();
        push_note(&mut buf, track, 60, 100, 1100, playing, 0, 48_000);
        let clock = CaptureTransportClock {
            playing,
            arrangement_frame: 48_000,
            sample_rate: 48_000,
        };
        let mut phrase = buf
            .extract_latest_phrase(0, track, 1_100_000_000, clock)
            .unwrap();
        let samples = &mut phrase.notes[0].expression_samples;
        let max = hex_project::MAX_NOTE_EXPRESSION_POINTS;
        for i in 0..=max {
            samples.push((
                100_000_000 + i as u64 * 10_000_000,
                NoteExpression {
                    pressure: (i % 128) as u8,
                    ..NoteExpression::default()
                },
            ));
        }
        let plan = |p: &CapturedPhrase| build_capture_midi(editor.project(), p, target);
        assert_eq!(
            plan(&phrase).unwrap_err(),
            "too many captured expression points"
        );
        let samples = &mut phrase.notes[0].expression_samples;
        samples[max].0 = samples[max - 1].0;
        plan(&phrase).unwrap();
        for invalid in [99_999_999, 150_000_000, 1_100_000_001] {
            phrase.notes[0].expression_samples[max].0 = invalid;
            assert_eq!(
                plan(&phrase).unwrap_err(),
                "invalid captured expression time"
            );
        }
    }
}

#[test]
fn release_tail_trimming_never_moves_a_late_expression_change() {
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
    push_note(&mut buf, track, 60, 0, 2100, false, 0, 0);
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let mut phrase = buf
        .extract_latest_phrase(0, track, 2_100_000_000, clock)
        .unwrap();
    let late = 2_062_500_000;
    let base = NoteExpression::default();
    phrase.notes[0].expression_samples = vec![(0, base), (late, base)];
    for target in [
        CaptureTarget::Session { scene },
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: false,
        },
    ] {
        let mut seam = phrase.clone();
        seam.notes[0].expression_samples[1] = (
            2_000_000_000,
            NoteExpression {
                pressure: 100,
                ..base
            },
        );
        for (release, expected) in [(2_100_000_000, 2), (2_000_000_000, 1)] {
            seam.notes[0].end_ns = release;
            match build_capture_midi(editor.project(), &seam, target).unwrap() {
                CaptureMidiPlan::Session { bar_count, .. }
                | CaptureMidiPlan::Arrangement { bar_count, .. } => assert_eq!(bar_count, expected),
            }
        }
        for (cents, bars) in [(0, 1), (100, 2)] {
            phrase.notes[0].expression_samples[1].1.pitch_offset_cents = cents;
            match build_capture_midi(editor.project(), &phrase, target).unwrap() {
                CaptureMidiPlan::Session {
                    bar_count,
                    notes: CapturedNoteBatch::Expressive(notes),
                    ..
                } => {
                    assert_eq!(bar_count, bars);
                    let last = notes[0].expression_points.last().unwrap();
                    let expected = if cents == 0 {
                        BeatTime::from_quarters(4).unwrap()
                    } else {
                        BeatTime::from_ratio(33, 8).unwrap()
                    };
                    assert_eq!(last.offset, expected);
                    assert_eq!(last.pitch_offset_cents, cents);
                }
                CaptureMidiPlan::Arrangement { bar_count, .. } => assert_eq!(bar_count, bars),
                _ => panic!("missing expression"),
            }
        }
    }
}
