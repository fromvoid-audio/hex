use super::*;
use hex_project::{Created, Editor, MidiNoteInsert, Project};

fn instrument_project() -> (Editor, TrackId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::AddTrack {
            name: "synth".into(),
        })
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::InsertInstrument {
            track,
            state: hex_project::default_instrument_state().unwrap(),
        })
        .unwrap();
    (editor, track)
}

#[allow(clippy::too_many_arguments)]
fn push_note(
    buf: &mut CaptureMidiBuffer,
    track: TrackId,
    pitch: u8,
    start_ms: u64,
    end_ms: u64,
    playing: bool,
    start_frame: u64,
    end_frame: u64,
) {
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: start_ms * 1_000_000,
        transport: CaptureTransportClock {
            playing,
            arrangement_frame: start_frame,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch,
            velocity: 100,
        },
    });
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: end_ms * 1_000_000,
        transport: CaptureTransportClock {
            playing,
            arrangement_frame: end_frame,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::NoteOff { channel: 0, pitch },
    });
}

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
        Command::SetLoopRegion {
            start: 48000,
            end: 240000,
            enabled: false,
        },
        Command::ReplaceTrackGainEnvelope {
            track,
            points: vec![hex_project::GainPoint {
                beat: BeatTime::ONE,
                gain: 0.5,
                incoming_gain: None,
                outgoing: hex_project::GainInterpolation::Step,
            }],
        },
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
fn phrase_segmentation_sustain_pedal_and_consumed_cutoff_work_like_ableton_live() {
    let (editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();

    // Old phrase at t = 1s.
    push_note(&mut buf, track, 48, 1_000, 1_500, false, 0, 0);

    // 5-second idle gap -> new phrase starts at t = 6.5s with sustain pedal held.
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 6_450_000_000,
        transport: CaptureTransportClock {
            playing: false,
            arrangement_frame: 0,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::Sustain {
            channel: 0,
            down: true,
        },
    });
    push_note(&mut buf, track, 60, 6_500, 6_700, false, 0, 0);
    // Release sustain pedal at t = 7.5s -> note should ring for 1 full second.
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 7_500_000_000,
        transport: CaptureTransportClock {
            playing: false,
            arrangement_frame: 0,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::Sustain {
            channel: 0,
            down: false,
        },
    });

    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            8_000_000_000,
            CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
        )
        .unwrap();
    assert_eq!(
        phrase.notes.len(),
        1,
        "old phrase before 4s gap must be excluded"
    );
    assert_eq!(phrase.notes[0].pitch, 60);
    assert_eq!(phrase.notes[0].start_ns, 6_500_000_000);
    assert_eq!(
        phrase.notes[0].end_ns, 7_500_000_000,
        "sustain pedal must hold note"
    );

    buf.mark_consumed_through(phrase.latest_event_ns);
    assert!(!buf.has_capturable_notes(0, editor.project()));
}

#[test]
fn playing_capture_aligns_to_timeline_and_respects_overdub_mode() {
    let (mut editor, track) = instrument_project();
    // Existing clip at beat 4..8 (bar 2) with pitch 60.
    editor
        .execute(Command::PlaceMidiClipWithNotes {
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
        })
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
        .execute(Command::SetMidiExpressionLane {
            clip,
            kind,
            points: vec![hex_project::MidiLanePoint {
                beat: BeatTime::ZERO,
                channel: 0,
                value: 42,
            }],
        })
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
        .execute(Command::ReplaceMidiClipVolume {
            clip,
            volume: volume.clone(),
        })
        .unwrap();
    editor
        .execute(Command::SetMidiClipGain {
            clip,
            gain: volume.clip_gain(),
        })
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
        .execute(Command::RetrospectiveCapture {
            commands,
            session_notes: None,
        })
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
fn buffer_evicts_oldest_events_at_capacity_without_panicking() {
    let (_editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    for i in 0..(MAX_CAPTURE_EVENTS as u64 + 200) {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: i * 1_000_000,
            transport: CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 60,
                velocity: 90,
            },
        });
    }
    let oldest = buf.events[0];
    buf.push(CaptureMidiEvent {
        timestamp_ns: 0,
        ..oldest
    });
    assert_eq!(buf.events[0].timestamp_ns, oldest.timestamp_ns);
    assert_eq!(buf.events.len(), MAX_CAPTURE_EVENTS);
}

#[test]
fn delayed_input_preserves_timestamp_ties_and_consumes_both_notes() {
    let (editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, track, 60, 300, 400, false, 0, 0);
    push_note(&mut buf, track, 61, 100, 300, false, 0, 0);
    assert!(matches!(
        buf.events[1].kind,
        CaptureMidiEventKind::NoteOn { pitch: 60, .. }
    ));
    let phrase = buf
        .extract_latest_phrase(0, track, 450_000_000, buf.events[0].transport)
        .unwrap();
    assert_eq!(phrase.latest_event_ns, 400_000_000);
    assert_eq!(phrase.notes.len(), 2);
    buf.consume_track(0, track, phrase.latest_event_ns);
    assert!(!buf.has_capturable_notes(0, editor.project()));
}

#[test]
fn capture_retains_other_tracks_and_uses_the_destination_bar() {
    let (mut editor, a) = instrument_project();
    let Created::Track(b) = editor
        .execute(Command::AddTrack { name: "b".into() })
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::InsertInstrument {
            track: b,
            state: hex_project::default_instrument_state().unwrap(),
        })
        .unwrap();
    let beat = BeatTime::from_quarters(4).unwrap();
    editor
        .execute(Command::SetTempoPoint {
            beat,
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        })
        .unwrap();
    editor
        .execute(Command::SetMeterPoint {
            beat,
            meter: hex_project::Meter::new(3, 4).unwrap(),
        })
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
fn session_capture_is_one_reversible_edit_and_rejections_preserve_history() {
    let (mut editor, track) = instrument_project();
    let Created::Scene(scene) = editor
        .execute(Command::AddScene {
            name: "scene".into(),
        })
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
        Command::SetProjectTempo {
            tempo: hex_project::Tempo::new(90_000_000).unwrap(),
        },
        Command::CreateSessionMidiClip {
            track,
            scene,
            name: "captured".into(),
            source_length,
        },
    ];
    let original = editor.project().clone();
    assert!(
        editor
            .execute(Command::RetrospectiveCapture {
                commands: commands.clone(),
                session_notes: None
            })
            .is_err()
    );
    assert_eq!(editor.project(), &original);
    let Created::SessionClip(id) = editor
        .execute(Command::RetrospectiveCapture {
            commands,
            session_notes: Some(notes),
        })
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
fn a_consumed_phrase_keeps_held_pedals_for_notes_received_during_capture() {
    let (editor, track) = instrument_project();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let pedal = |timestamp_ns, down| CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns,
        transport: clock,
        kind: CaptureMidiEventKind::Sustain { channel: 0, down },
    };
    for global in [false, true] {
        let mut buf = CaptureMidiBuffer::new();
        buf.push(pedal(0, true));
        push_note(&mut buf, track, 60, 100, 200, false, 0, 0);
        push_note(&mut buf, track, 62, 300, 400, false, 0, 0);
        if global {
            buf.mark_consumed_through(200_000_000);
        } else {
            buf.consume_track(0, track, 200_000_000);
        }
        buf.push(pedal(600_000_000, false));
        let phrase = buf
            .extract_latest_phrase(0, track, 700_000_000, clock)
            .unwrap();
        assert_eq!(phrase.notes.len(), 1);
        assert_eq!(phrase.notes[0].pitch, 62);
        assert_eq!(phrase.notes[0].end_ns, 600_000_000);
        buf.consume_track(0, track, phrase.latest_event_ns);
        assert!(!buf.has_capturable_notes(0, editor.project()));
        assert!(buf.events.is_empty());
    }
}

#[test]
fn rolling_history_carries_sustain_until_release_or_generation_reset() {
    let (_, track) = instrument_project();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let pedal = CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 0,
        transport: clock,
        kind: CaptureMidiEventKind::Sustain {
            channel: 0,
            down: true,
        },
    };
    for reset in [true, false] {
        let mut buf = CaptureMidiBuffer::new();
        buf.push(pedal);
        for i in 1..=MAX_CAPTURE_EVENTS {
            buf.push(CaptureMidiEvent {
                timestamp_ns: i as u64,
                kind: CaptureMidiEventKind::NoteOff {
                    channel: 1,
                    pitch: 61,
                },
                ..pedal
            });
        }
        if reset {
            buf.clear_for_generation(0);
        }
        push_note(&mut buf, track, 60, 100, 200, false, 0, 0);
        buf.push(CaptureMidiEvent {
            timestamp_ns: 400_000_000,
            kind: CaptureMidiEventKind::Sustain {
                channel: 0,
                down: false,
            },
            ..pedal
        });
        buf.push(CaptureMidiEvent {
            generation: 1,
            timestamp_ns: 420_000_000,
            transport: CaptureTransportClock {
                sample_rate: 96_000,
                ..clock
            },
            kind: CaptureMidiEventKind::AllNotesOff,
            ..pedal
        });
        let phrase = buf
            .extract_latest_phrase(0, track, 500_000_000, clock)
            .unwrap();
        assert_eq!(phrase.latest_event_ns, 400_000_000);
        assert_eq!(phrase.sample_rate, 48_000);
        assert_eq!(
            phrase.notes[0].end_ns,
            if reset { 200_000_000 } else { 400_000_000 }
        );
        buf.consume_track(0, track, phrase.latest_event_ns);
        push_note(&mut buf, track, 60, 600, 700, false, 0, 0);
        assert_eq!(
            buf.extract_latest_phrase(0, track, 800_000_000, clock)
                .unwrap()
                .notes[0]
                .end_ns,
            700_000_000
        );
    }
}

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
fn rounded_bars_trim_only_tails_and_never_collapse_new_onsets() {
    let (mut editor, track) = instrument_project();
    let Created::Scene(scene) = editor
        .execute(Command::AddScene {
            name: "scene".into(),
        })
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
fn all_channel_pitch_pairs_survive_until_all_notes_off() {
    let (_, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let mut push = |timestamp_ns, kind| {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns,
            transport: clock,
            kind,
        })
    };
    for channel in 0..16 {
        for pitch in 0..128 {
            push(
                0,
                CaptureMidiEventKind::NoteOn {
                    channel,
                    pitch,
                    velocity: 100,
                },
            );
        }
    }
    push(300_000_000, CaptureMidiEventKind::AllNotesOff);
    let phrase = buf
        .extract_latest_phrase(0, track, 500_000_000, clock)
        .unwrap();
    assert_eq!(phrase.notes.len(), 16 * 128);
    for (index, note) in phrase.notes.iter().enumerate() {
        assert_eq!(
            usize::from(note.pitch) * 16 + usize::from(note.channel),
            index
        );
        assert_eq!(note.end_ns, 300_000_000);
    }
}

#[test]
fn all_notes_off_resets_sustain_within_and_between_captures() {
    let (_, track) = instrument_project();
    let transport = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let event = |kind, timestamp_ns| CaptureMidiEvent {
        generation: 0,
        track,
        transport,
        kind,
        timestamp_ns,
    };
    for (start, retire_track, retire_all) in [
        (300, false, false),
        (6_000, false, false),
        (300, true, false),
        (300, false, true),
    ] {
        let mut buf = CaptureMidiBuffer::new();
        buf.push(event(
            CaptureMidiEventKind::Sustain {
                channel: 0,
                down: true,
            },
            0,
        ));
        push_note(&mut buf, track, 60, 100, 200, false, 0, 0);
        buf.push(event(CaptureMidiEventKind::AllNotesOff, 250_000_000));
        if retire_track {
            buf.consume_track(0, track, 250_000_000);
        }
        if retire_all {
            buf.mark_consumed_through(250_000_000);
        }
        push_note(&mut buf, track, 62, start, start + 100, false, 0, 0);
        let phrase = buf
            .extract_latest_phrase(0, track, 7_000_000_000, transport)
            .unwrap();
        assert_eq!(
            phrase.notes.last().unwrap().end_ns,
            (start + 100) * 1_000_000
        );
        if start == 300 && !retire_track && !retire_all {
            assert_eq!(phrase.notes[0].end_ns, 250_000_000);
        }
    }
}

#[test]
fn expression_and_bar_count_follow_tempo_and_meter_changes() {
    let (mut editor, track) = instrument_project();
    let q = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::SetTempoPoint {
            beat: q(4),
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        })
        .unwrap();
    editor
        .execute(Command::SetMeterPoint {
            beat: q(4),
            meter: hex_project::Meter::new(3, 4).unwrap(),
        })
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
        let Command::PlaceMidiClipWithExpressiveNotes { notes, .. } = &commands[0] else {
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
    let Command::PlaceMidiClipWithNotes { notes, .. } = &commands[0] else {
        panic!("plain notes")
    };
    assert_eq!((notes[1].start, notes[1].duration), (q(5), q(2)));
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
}

#[test]
fn stopped_capture_rounds_to_destination_bars_including_partial_bars() {
    let (mut editor, _) = instrument_project();
    let q = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::SetMeterPoint {
            beat: q(3),
            meter: hex_project::Meter::new(2, 4).unwrap(),
        })
        .unwrap();
    let length = |arr, start, end| {
        super::tempo::capture_length(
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
        super::tempo::capture_length(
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
fn hardware_reset_sustain_and_expression_cannot_close_or_change_computer_keys() {
    use CaptureMidiEventKind::*;
    let (_, track) = instrument_project();
    let transport = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    let mut buf = CaptureMidiBuffer::new();
    for (i, kind) in [
        ComputerKey {
            pitch: 60,
            velocity: 100,
        },
        NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 90,
        },
        PolyPressure {
            channel: 0,
            pitch: 60,
            value: 70,
        },
        AllNotesOff,
        Sustain {
            channel: 0,
            down: true,
        },
        ComputerKey {
            pitch: 60,
            velocity: 0,
        },
    ]
    .into_iter()
    .enumerate()
    {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: i as u64 * 100_000_000,
            transport,
            kind,
        });
    }
    let notes = buf
        .extract_latest_phrase(0, track, 900_000_000, transport)
        .unwrap()
        .notes;
    assert_eq!(notes.len(), 2);
    assert_eq!((notes[0].channel, notes[0].end_ns), (0, 500_000_000));
    assert!(notes[0].expression_samples.is_empty());
    assert_eq!((notes[1].channel, notes[1].end_ns), (0, 300_000_000));
    assert_eq!(notes[1].expression_samples[0].1.pressure, 70);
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
    for cents in [0, 50] {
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
            expression_points: vec![],
        };
        editor
            .execute(Command::PlaceMidiClipWithExpressiveNotes {
                track,
                start: q(0),
                length: q(1),
                notes: vec![note],
            })
            .unwrap();
        let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
        let resize = |n| Command::SetMidiClipSource {
            clip,
            source_length: q(1),
            source_start: q(0),
            loop_start: q(0),
            loop_end: q(1),
            looping: true,
            length: q(n),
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
            .execute(resize(hex_project::MAX_NOTES as u64))
            .unwrap();
        assert!(
            plan(editor.project())
                .unwrap_err()
                .contains("maximum note count")
        );
        editor.execute(resize(4)).unwrap();
        let command = plan(editor.project()).unwrap();
        assert_eq!(
            matches!(command, Command::PlaceMidiClipWithNotes { .. }),
            cents == 0
        );
        editor.execute(command).unwrap();
        let notes = editor.project().track(track).unwrap().midi_clips()[0].notes();
        assert_eq!(notes.len(), 5);
        for i in 0..4 {
            assert!(notes.iter().any(|n| n.pitch() == 60
                && n.start() == q(i)
                && n.expression().pitch_offset_cents == cents));
        }
    }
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
        .execute(Command::PlaceMidiClipWithNotes {
            track,
            start: BeatTime::ZERO,
            length,
            notes: vec![note],
        })
        .unwrap();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    editor
        .execute(Command::DuplicateAliasClips(vec![clip]))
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
        .execute(Command::MakeClipsUnique(vec![clip]))
        .unwrap();
    editor.execute(plan(editor.project()).unwrap()).unwrap();
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 2);
    for c in clips {
        assert_eq!(c.notes().len(), if c.id() == clip { 2 } else { 1 });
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
        .execute(Command::PlaceMidiClipWithNotes {
            track,
            start: q(0),
            length: q(4),
            notes: vec![old],
        })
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
        .execute(Command::SetClipActive {
            clip,
            active: false,
        })
        .unwrap();
    assert!(
        plan(editor.project())
            .unwrap_err()
            .contains("inactive clip")
    );
    editor
        .execute(Command::SetClipActive { clip, active: true })
        .unwrap();
    for length in [2, 3] {
        editor
            .execute(Command::SetMidiClipSource {
                clip,
                source_length: q(4),
                source_start: q(0),
                loop_start: q(0),
                loop_end: q(4),
                looping: false,
                length: q(length),
            })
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
}

#[test]
fn stopped_phrase_splits_only_after_silence_from_the_last_sounding_key() {
    let (_, track) = instrument_project();
    let clock = CaptureTransportClock {
        playing: false,
        arrangement_frame: 0,
        sample_rate: 48_000,
    };
    for pedal in [false, true] {
        let mut buf = CaptureMidiBuffer::new();
        let sustain = |ms: u64, down| CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: ms * 1_000_000,
            transport: clock,
            kind: CaptureMidiEventKind::Sustain { channel: 0, down },
        };
        if pedal {
            buf.push(sustain(0, true));
        }
        push_note(
            &mut buf,
            track,
            60,
            1,
            if pedal { 100 } else { 6000 },
            false,
            0,
            0,
        );
        if pedal {
            buf.push(sustain(6000, false));
        }
        push_note(&mut buf, track, 61, 5000, 5100, false, 0, 0);
        push_note(&mut buf, track, 62, 9999, 10000, false, 0, 0);
        let phrase = buf
            .extract_latest_phrase(0, track, 10_000_000_000, clock)
            .unwrap();
        assert_eq!(phrase.notes.len(), 3);
        assert_eq!(phrase.notes[0].end_ns, 6_000_000_000);
        push_note(&mut buf, track, 63, 14000, 14100, false, 0, 0);
        let phrase = buf
            .extract_latest_phrase(0, track, 14_100_000_000, clock)
            .unwrap();
        assert_eq!(phrase.notes.len(), 1);
        assert_eq!(phrase.notes[0].pitch, 63);
    }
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
