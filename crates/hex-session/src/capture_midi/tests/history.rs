use super::*;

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
fn stale_or_invalid_timeline_notes_do_not_produce_a_capture_plan() {
    let (editor, track) = instrument_project();
    let mut buf = CaptureMidiBuffer::new();
    push_note(&mut buf, track, 60, 100, 200, true, 100, 4900);
    let phrase = buf
        .extract_latest_phrase(0, track, 200_000_000, buf.events[1].transport)
        .unwrap();
    let target = CaptureTarget::Arrangement {
        cursor_frame: 0,
        overdub: false,
    };
    let edits: &[fn(&mut CapturedPhrase)] = &[
        |p| p.sample_rate = 44_100,
        |p| p.notes[0].end_frame = 0,
        |p| p.notes[0].end_ns = 0,
        |p| p.latest_event_ns = 0,
        |p| p.notes[0].velocity = 0,
        |p| p.notes[0].channel = 16,
        |p| p.notes[0].pitch = 128,
        |p| p.notes[0].expression.pressure = 128,
        |p| p.notes[0].expression_samples.push((0, Default::default())),
        |p| p.notes.resize(MAX_CAPTURE_EVENTS + 1, p.notes[0].clone()),
    ];
    for edit in edits {
        let mut invalid = phrase.clone();
        edit(&mut invalid);
        assert!(build_capture_midi(editor.project(), &invalid, target).is_err());
    }
    assert!(build_capture_midi(editor.project(), &phrase, target).is_ok());
    let mut stopped = phrase;
    stopped.was_playing = false;
    stopped.sample_rate = 44_100;
    assert!(build_capture_midi(editor.project(), &stopped, target).is_ok());
}
