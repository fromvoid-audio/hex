use super::*;

#[test]
fn stopped_free_time_capture_detects_tempo_creates_bar_aligned_loop_and_starts_playback() {
    let (mut editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();

    // Play an 8-beat (2-bar) quarter-note groove at 100 BPM (600 ms per beat)
    // with realistic chord onset spread (10 ms) and subtle human timing.
    let beat_ms = 600_u64;
    for step in 0..8_u64 {
        let start = 1_000 + step * beat_ms;
        let pitch = if step % 2 == 0 { 60 } else { 64 };
        push_note(&mut buf, track, pitch, start, start + 350, false, 0, 0);
        if step % 4 == 0 {
            // Downbeat chord note 12 ms later.
            push_note(&mut buf, track, 67, start + 12, start + 400, false, 0, 0);
        }
    }

    assert!(buf.has_capturable_notes(0, editor.project()));
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            10_000_000_000,
            CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
        )
        .unwrap();
    assert!(!phrase.was_playing);
    assert_eq!(phrase.notes.len(), 10);

    for authored in [
        Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: hex_project::Tempo::new(100_000_000).unwrap(),
        }),
        Command::from(hex_project::TrackCommand::SetMeterPoint {
            beat: BeatTime::ZERO,
            meter: hex_project::Meter::new(2, 4).unwrap(),
        }),
        Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 48000,
            end: 240000,
            enabled: false,
        }),
        Command::from(hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
            track,
            points: vec![hex_project::GainPoint {
                beat: BeatTime::ONE,
                gain: 0.5,
                incoming_gain: None,
                outgoing: hex_project::GainInterpolation::Step,
            }],
        }),
    ] {
        let mut existing = hex_project::Editor::new(editor.project().clone(), 4).unwrap();
        existing.execute(authored).unwrap();
        let CaptureMidiPlan::Arrangement {
            commands,
            detected_tempo_bpm,
            start_playback,
            ..
        } = build_capture_midi(
            existing.project(),
            &phrase,
            CaptureTarget::Arrangement {
                cursor_frame: 120000,
                overdub: false,
            },
        )
        .unwrap()
        else {
            panic!("arrangement")
        };
        assert!(!start_playback);
        assert!(detected_tempo_bpm.is_none());
        assert_eq!(commands.len(), 1);
        existing
            .execute(commands.into_iter().next().unwrap())
            .unwrap();
        assert_eq!(
            existing.project().track(track).unwrap().midi_clips()[0].start(),
            BeatTime::from_quarters(4).unwrap()
        );
    }

    let plan = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: false,
        },
    )
    .unwrap();
    let CaptureMidiPlan::Arrangement {
        commands,
        detected_tempo_bpm,
        start_playback,
        note_count,
        bar_count,
        ..
    } = plan
    else {
        panic!("arrangement plan");
    };

    let bpm = detected_tempo_bpm.expect("empty stopped project must detect tempo");
    assert!((bpm - 100.0).abs() <= 1.0, "expected ~100 BPM, got {bpm}");
    assert!(start_playback);
    assert_eq!(note_count, 10);
    assert_eq!(bar_count, 2);

    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
    let detected_micro = editor
        .project()
        .tempo_map()
        .tempo_at(BeatTime::ZERO)
        .micro_bpm();
    assert!((f64::from(detected_micro) / 1e6 - 100.0).abs() <= 1.0);
    let loop_region = editor
        .project()
        .loop_region()
        .expect("loop must be enabled");
    assert!(loop_region.enabled());
    assert_eq!(loop_region.start(), 0);
    assert!(loop_region.end() > 0);
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].start(), BeatTime::ZERO);
    assert_eq!(clips[0].length(), BeatTime::from_quarters(8).unwrap());
    assert_eq!(clips[0].notes().len(), 10);
}

#[test]
fn capture_retains_other_tracks_and_uses_the_destination_bar() {
    let (mut editor, a) = instrument_project();
    let Created::Track(b) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: b,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let beat = BeatTime::from_quarters(4).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat,
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetMeterPoint {
            beat,
            meter: hex_project::Meter::new(3, 4).unwrap(),
        }))
        .unwrap();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48000,
    };
    let cursor_frame = editor.project().tempo_map().beat_to_frame(beat).unwrap();
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, a, 60, 100, 500, false, 0, 0);
    push_note(&mut buf, b, 61, 550, 1550, false, 0, 0);
    let phrase = buf
        .extract_latest_phrase(0, b, 2_000_000_000, clock)
        .unwrap();
    let CaptureMidiPlan::Arrangement { commands, .. } = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame,
            overdub: false,
        },
    )
    .unwrap() else {
        panic!("arrangement")
    };
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
    let clip = &editor.project().track(b).unwrap().midi_clips()[0];
    assert_eq!(clip.start(), beat);
    assert_eq!(clip.length(), BeatTime::from_quarters(3).unwrap());
    assert_eq!(clip.notes()[0].duration(), BeatTime::ONE);
    buf.consume_track(0, b, phrase.latest_event_ns);
    assert_eq!(buf.target_track(0, Some(b), editor.project()), Some(a));
}

#[test]
fn rounded_bars_trim_only_tails_and_never_collapse_new_onsets() {
    let (mut editor, track) = instrument_project();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let target = CaptureTarget::Session { scene };
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, track, 60, 0, 2100, true, 0, 100800);
    let clock = CaptureTransportClock {
        playing: true,
        arrangement_frame: 100800,
        sample_rate: 48000,
    };
    let mut phrase = buf
        .extract_latest_phrase(0, track, 2_100_000_000, clock)
        .unwrap();
    assert!(matches!(
        build_capture_midi(editor.project(), &phrase, target).unwrap(),
        CaptureMidiPlan::Session { bar_count: 1, .. }
    ));
    let mut late = phrase.notes[0].clone();
    late.start_ns = 2_000_000_000;
    phrase.notes.push(late);
    for cents in [0, 100] {
        phrase.notes[1].expression.pitch_offset_cents = cents;
        let CaptureMidiPlan::Session {
            bar_count, notes, ..
        } = build_capture_midi(editor.project(), &phrase, target).unwrap()
        else {
            panic!("scene")
        };
        assert_eq!(bar_count, 2);
        let start = match notes {
            CapturedNoteBatch::Plain(v) => v[1].start,
            CapturedNoteBatch::Expressive(v) => v[1].start,
        };
        assert_eq!(start, BeatTime::from_quarters(4).unwrap());
    }
    phrase.notes[1].start_ns = 1_999_999_000;
    let CaptureMidiPlan::Session {
        bar_count,
        notes: CapturedNoteBatch::Expressive(notes),
        ..
    } = build_capture_midi(editor.project(), &phrase, target).unwrap()
    else {
        panic!("expressive scene")
    };
    assert_eq!(bar_count, 2);
    let map = editor.project().tempo_map();
    let start = notes[1].start;
    let end = BeatTime::from_raw(start.raw() + notes[1].duration.raw());
    assert!(map.beat_to_frame(end).unwrap() - map.beat_to_frame(start).unwrap() >= 1440);
    phrase.notes[1].end_ns = 129_000_000_000;
    assert!(build_capture_midi(editor.project(), &phrase, target).is_err());
    phrase.notes[1].end_ns = 128_100_000_000;
    assert!(matches!(
        build_capture_midi(editor.project(), &phrase, target).unwrap(),
        CaptureMidiPlan::Session { bar_count: 64, .. }
    ));
    phrase.notes[1].start_ns = 128_000_000_000;
    phrase.notes[1].end_ns = 128_100_000_000;
    assert!(build_capture_midi(editor.project(), &phrase, target).is_err());
}

#[test]
fn stopped_capture_rounds_to_destination_bars_including_partial_bars() {
    let (mut editor, _) = instrument_project();
    let q = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetMeterPoint {
            beat: q(3),
            meter: hex_project::Meter::new(2, 4).unwrap(),
        }))
        .unwrap();
    let length = |arr, start, end| {
        tempo::capture_length(
            editor.project(),
            BeatTime::ZERO,
            arr,
            q(start).raw(),
            q(end).raw(),
        )
        .unwrap()
    };
    assert_eq!(length(true, 4, 5), (2, q(5).raw()));
    assert_eq!(length(true, 5, 6), (3, q(7).raw()));
    assert_eq!(length(false, 4, 5), (2, q(8).raw()));
    assert_eq!(
        tempo::capture_length(
            editor.project(),
            BeatTime::ZERO,
            true,
            q(4).raw(),
            q(5).raw() + BeatTime::ONE.raw() / 4
        )
        .unwrap(),
        (2, q(5).raw())
    );
}

#[test]
fn stopped_releases_and_held_notes_ignore_a_moved_cursor() {
    use CaptureMidiEventKind::*;
    let (_, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let start = CaptureTransportClock {
        playing: true,
        arrangement_frame: 1000,
        sample_rate: 48_000,
    };
    let stopped = CaptureTransportClock {
        playing: false,
        arrangement_frame: 4_800_000,
        ..start
    };
    let mut push = |kind, ms: u64, transport| {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: ms * 1_000_000,
            transport,
            kind,
        })
    };
    push(
        Sustain {
            channel: 0,
            down: true,
        },
        0,
        start,
    );
    push(
        NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        },
        0,
        start,
    );
    push(
        ComputerKey {
            pitch: 62,
            velocity: 100,
        },
        0,
        start,
    );
    push(
        ComputerKey {
            pitch: 64,
            velocity: 100,
        },
        0,
        start,
    );
    push(
        NoteOff {
            channel: 0,
            pitch: 60,
        },
        100,
        start,
    );
    push(
        ComputerKey {
            pitch: 62,
            velocity: 0,
        },
        250,
        stopped,
    );
    push(
        Sustain {
            channel: 0,
            down: false,
        },
        500,
        stopped,
    );
    let phrase = buf
        .extract_latest_phrase(0, track, 750_000_000, stopped)
        .unwrap();
    assert!(phrase.was_playing);
    assert_eq!(
        phrase
            .notes
            .iter()
            .map(|n| (n.pitch, n.end_frame))
            .collect::<Vec<_>>(),
        [(60, 25_000), (62, 13_000), (64, 37_000)]
    );
}

#[test]
fn played_lengths_survive_forward_seeks_and_multiple_wraps() {
    let (_, track) = instrument_project();
    for (elapsed_ms, released, expected) in [
        (500, 480_000, 25_000),
        (4500, 25_000, 217_000),
        (500, 25_017, 25_017),
    ] {
        let mut buf = CaptureMidiBuffer::new();
        push_note(&mut buf, track, 60, 0, elapsed_ms, true, 1000, released);
        let clock = CaptureTransportClock {
            playing: true,
            arrangement_frame: released,
            sample_rate: 48000,
        };
        let phrase = buf
            .extract_latest_phrase(0, track, elapsed_ms * 1_000_000, clock)
            .unwrap();
        assert_eq!(phrase.notes[0].end_frame, expected);
    }
}

#[test]
fn missing_history_rate_uses_even_a_low_transport_rate() {
    let (_, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let mut clock = CaptureTransportClock {
        playing: true,
        arrangement_frame: 100,
        sample_rate: 0,
    };
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 0,
        transport: clock,
        kind: CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 90,
        },
    });
    clock.arrangement_frame = 0;
    for (rate, expected) in [(22_050, 22_050), (0, 44_100)] {
        clock.sample_rate = rate;
        let phrase = buf
            .extract_latest_phrase(0, track, 1_000_000_000, clock)
            .unwrap();
        assert_eq!(phrase.sample_rate, expected);
        assert_eq!(phrase.notes[0].end_frame, 100 + u64::from(expected));
    }
}

#[test]
fn a_new_clock_cannot_relabel_earlier_playing_anchors() {
    let (editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let release = CaptureTransportClock {
        playing: true,
        arrangement_frame: 4800,
        sample_rate: 48000,
    };
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 0,
        transport: CaptureTransportClock {
            playing: true,
            arrangement_frame: 0,
            sample_rate: 44100,
        },
        kind: CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 100,
        },
    });
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 100_000_000,
        transport: release,
        kind: CaptureMidiEventKind::NoteOff {
            channel: 0,
            pitch: 60,
        },
    });
    let old = buf
        .extract_latest_phrase(0, track, 100_000_000, release)
        .unwrap();
    assert_eq!(old.sample_rate, 44_100);
    assert_eq!(old.notes[0].end_frame, 4410);
    let target = CaptureTarget::Arrangement {
        cursor_frame: 0,
        overdub: false,
    };
    assert_eq!(
        build_capture_midi(editor.project(), &old, target).err(),
        Some("captured midi timeline sample rate changed")
    );
    push_note(&mut buf, track, 64, 200, 300, true, 9600, 14400);
    let current = buf
        .extract_latest_phrase(0, track, 300_000_000, release)
        .unwrap();
    assert_eq!(current.sample_rate, 48_000);
    assert_eq!(current.notes.len(), 1);
    assert_eq!(current.notes[0].start_frame, 9600);
    assert_eq!(current.notes[0].pitch, 64);
}
