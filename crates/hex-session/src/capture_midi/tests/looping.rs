use super::*;

fn q(beats: u64) -> BeatTime {
    BeatTime::from_quarters(beats).unwrap()
}

fn audible_pitches(clip: &hex_project::MidiClip) -> Vec<(BeatTime, u8)> {
    let playback = clip.source_playback().unwrap();
    let mut out = Vec::new();
    for note in clip.notes() {
        for occ in playback
            .note_occurrences(note.start(), note.duration())
            .unwrap()
            .iter()
        {
            if !occ.starts_inside_gate() {
                let timeline_beat =
                    BeatTime::from_raw(clip.start().raw() + occ.timeline_start().raw());
                out.push((timeline_beat, note.pitch()));
            }
        }
    }
    out.sort_unstable_by_key(|&(beat, pitch)| (beat.raw(), pitch));
    out
}

fn capture_into(
    editor: &mut Editor,
    phrase: &CapturedPhrase,
    overdub: bool,
) -> hex_project::ClipId {
    let plan = build_capture_midi(
        editor.project(),
        phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub,
        },
    )
    .unwrap();
    apply_capture(editor, plan)
}

fn apply_capture(editor: &mut Editor, plan: CaptureMidiPlan) -> hex_project::ClipId {
    let CaptureMidiPlan::Arrangement { commands, .. } = plan else {
        panic!("expected arrangement capture plan");
    };
    let Created::Clip(clip_id) = editor
        .execute(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands,
                session_notes: None,
            },
        ))
        .unwrap()
    else {
        panic!("expected created midi clip");
    };
    clip_id
}

#[test]
fn looping_capture_unwraps_passes_without_overdub_or_future_notes_and_extends_left_until_buffer_ends()
 {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();
    // 4-bar loop from Bar 5 (beat 16) to Bar 9 (beat 32) at 120 BPM (8 s per pass).
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(16),
            end: frame_at(32),
            enabled: true,
        }))
        .unwrap();

    let mut buf = CaptureMidiBuffer::new();
    // 120 BPM => 500 ms per quarter note.
    // Pass 1 (0..8 s): Bars 5, 6, 7, 8 -> pitches 60, 62, 64, 65.
    // Pass 2 (8..16 s): Bars 5, 6, 7, 8 -> pitches 67, 69, 71, 72.
    // Pass 3 (16..20 s): Bars 5, 6 -> pitches 74, 76.
    let notes = [
        (0_u64, 16_u64, 60_u8),
        (2_000, 20, 62),
        (4_000, 24, 64),
        (6_000, 28, 65),
        (8_000, 16, 67),
        (10_000, 20, 69),
        (12_000, 24, 71),
        (14_000, 28, 72),
        (16_000, 16, 74),
        (18_000, 20, 76),
    ];
    for (start_ms, beat, pitch) in notes {
        push_note(
            &mut buf,
            track,
            pitch,
            start_ms,
            start_ms + 250,
            true,
            frame_at(beat),
            frame_at(beat) + 12_000,
        );
    }

    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            20_100_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(24) + 4_800,
                sample_rate: 48_000,
            },
        )
        .unwrap();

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
        note_count,
        bar_count,
        ..
    } = &plan
    else {
        panic!("arrangement plan");
    };
    assert_eq!(*bar_count, 1);
    assert_eq!(*note_count, 1);

    let clip_id = apply_capture(&mut editor, plan);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    // Visible clip is quantized to the latest bar behind playhead: Bar 6 [20..24).
    // Nothing in future Bars 7..9, and zero overdub from Pass 1 or Pass 2!
    assert_eq!(clip.start(), q(20));
    assert_eq!(clip.length(), q(4));
    assert_eq!(clip.source_length(), q(40));
    assert_eq!(clip.source_start(), q(36));
    assert_eq!(clip.notes().len(), 10);
    assert_eq!(audible_pitches(clip), vec![(q(20), 76)]);

    // Extend left to Bar 5 (beat 16): reveals Pass 3 Bar 5 (pitch 74).
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: q(16),
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(audible_pitches(clip), vec![(q(16), 74), (q(20), 76)]);

    // Extend left to Bar 4 (beat 12): reveals Pass 2 Bar 8 (pitch 72).
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: q(12),
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(
        audible_pitches(clip),
        vec![(q(12), 72), (q(16), 74), (q(20), 76)]
    );

    // Move clip right so timeline has room for all 10 bars, then extend left to exhaust buffer.
    editor
        .execute(Command::from(hex_project::MidiCommand::MoveMidiClip {
            clip: clip_id,
            track,
            start: q(28),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: q(0),
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(clip.source_start(), BeatTime::ZERO);
    assert_eq!(clip.length(), q(40));
    let expected: Vec<_> = [60_u8, 62, 64, 65, 67, 69, 71, 72, 74, 76]
        .into_iter()
        .enumerate()
        .map(|(i, p)| (q(i as u64 * 4), p))
        .collect();
    assert_eq!(audible_pitches(clip), expected);
}

#[test]
fn looping_from_bar_one_rebases_negative_unwrapped_passes_cleanly() {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(0),
            end: frame_at(16),
            enabled: true,
        }))
        .unwrap();

    let mut buf = CaptureMidiBuffer::new();
    for (start_ms, beat, pitch) in [
        (0_u64, 0_u64, 60_u8),
        (2_000, 4, 62),
        (4_000, 8, 64),
        (6_000, 12, 65),
        (8_000, 0, 67),
        (10_000, 4, 69),
    ] {
        push_note(
            &mut buf,
            track,
            pitch,
            start_ms,
            start_ms + 250,
            true,
            frame_at(beat),
            frame_at(beat) + 12_000,
        );
    }
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            10_500_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(5),
                sample_rate: 48_000,
            },
        )
        .unwrap();

    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(4), q(4)));
    assert_eq!((clip.source_start(), clip.source_length()), (q(20), q(24)));
    assert_eq!(audible_pitches(clip), vec![(q(4), 69)]);

    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: BeatTime::ZERO,
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(audible_pitches(clip), vec![(q(0), 67), (q(4), 69)]);
}

#[test]
fn single_bar_loop_unwraps_identical_frame_passes_and_silent_skipped_passes() {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();
    // 1-bar loop [Bar 5 .. Bar 6) (2 seconds per pass at 120 BPM).
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(16),
            end: frame_at(20),
            enabled: true,
        }))
        .unwrap();

    let mut buf = CaptureMidiBuffer::new();
    // Pass 1 at beat 17 (t=500ms); Pass 2 silent; Pass 3 at beat 17 (t=4500ms).
    push_note(
        &mut buf,
        track,
        60,
        500,
        750,
        true,
        frame_at(17),
        frame_at(17) + 12_000,
    );
    push_note(
        &mut buf,
        track,
        64,
        4_500,
        4_750,
        true,
        frame_at(17),
        frame_at(17) + 12_000,
    );
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            4_800_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(17) + 14_400,
                sample_rate: 48_000,
            },
        )
        .unwrap();

    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(16), q(4)));
    assert_eq!((clip.source_start(), clip.source_length()), (q(8), q(12)));
    assert_eq!(audible_pitches(clip), vec![(q(17), 64)]);

    // Extend left by 2 bars (to Bar 3 = beat 8) to cross the silent Pass 2 and reveal Pass 1.
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: q(8),
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(audible_pitches(clip), vec![(q(9), 60), (q(17), 64)]);
}

#[test]
fn loop_unwrap_preserves_tempo_changes_expression_and_notes_held_across_wrap() {
    let (mut editor, track) = instrument_project();
    // Bar 5 (beats 16..20) at 120 BPM (2 s); Bar 6 (beats 20..24) at 60 BPM (4 s).
    // 2-bar loop [Bar 5 .. Bar 7) = 6 s = 288_000 frames, 8 beats.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: q(20),
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(16),
            end: frame_at(24),
            enabled: true,
        }))
        .unwrap();

    let mut buf = CaptureMidiBuffer::new();
    // Pass 1: press pitch 60 at beat 22 (t = 4.0 s, 2 s before loop end), apply pressure,
    // hold across wrap into Pass 2 beat 17 (t = 6.5 s, 0.5 s after wrap).
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 4_000_000_000,
        transport: CaptureTransportClock {
            playing: true,
            arrangement_frame: frame_at(22),
            sample_rate: 48_000,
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
        timestamp_ns: 5_000_000_000,
        transport: CaptureTransportClock {
            playing: true,
            arrangement_frame: frame_at(23),
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::PolyPressure {
            channel: 0,
            pitch: 60,
            value: 90,
        },
    });
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: 6_500_000_000,
        transport: CaptureTransportClock {
            playing: true,
            arrangement_frame: frame_at(17),
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::NoteOff {
            channel: 0,
            pitch: 60,
        },
    });
    // Pass 2: strike pitch 67 at beat 18 (t = 7.0 s .. 7.25 s).
    push_note(
        &mut buf,
        track,
        67,
        7_000,
        7_250,
        true,
        frame_at(18),
        frame_at(18) + 12_000,
    );

    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            7_300_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(18) + 14_400,
                sample_rate: 48_000,
            },
        )
        .unwrap();

    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(16), q(4)));
    assert_eq!((clip.source_start(), clip.source_length()), (q(4), q(8)));
    assert_eq!(audible_pitches(clip), vec![(q(18), 67)]);

    let held = clip.notes().iter().find(|n| n.pitch() == 60).unwrap();
    // Unwrapped beat 22 - 8 = 14; relative to source_origin Bar 4 (beat 12) => source beat 2.
    assert_eq!(held.start(), q(2));
    assert!(held.expression_points().iter().any(|p| p.pressure == 90));
}

#[test]
fn linear_multi_bar_capture_quantizes_to_last_bar_and_reveals_history_on_left_extend() {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();

    let mut buf = CaptureMidiBuffer::new();
    // Linear playback across Bars 5, 6, 7, 8 (beats 16, 20, 24, 28).
    for (i, (beat, pitch)) in [(16_u64, 60_u8), (20, 62), (24, 64), (28, 65)]
        .into_iter()
        .enumerate()
    {
        let start_ms = i as u64 * 2_000;
        push_note(
            &mut buf,
            track,
            pitch,
            start_ms,
            start_ms + 250,
            true,
            frame_at(beat),
            frame_at(beat) + 12_000,
        );
    }
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            6_500_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(29),
                sample_rate: 48_000,
            },
        )
        .unwrap();

    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(28), q(4)));
    assert_eq!((clip.source_start(), clip.source_length()), (q(12), q(16)));
    assert_eq!(audible_pitches(clip), vec![(q(28), 65)]);

    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip: clip_id,
            edge: hex_project::TrimEdge::Left,
            beat: q(16),
        }))
        .unwrap();
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!(
        audible_pitches(clip),
        vec![(q(16), 60), (q(20), 62), (q(24), 64), (q(28), 65)]
    );
}

#[test]
fn discontinuous_seek_breaks_history_and_disabled_loop_still_unwraps() {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();

    // Without a loop, seeking backwards from Bar 10 to Bar 5 breaks the phrase so
    // Bar 10 is neither overdubbed nor placed into the future.
    let mut seek_buf = CaptureMidiBuffer::new();
    push_note(
        &mut seek_buf,
        track,
        60,
        0,
        250,
        true,
        frame_at(36),
        frame_at(36) + 12_000,
    );
    push_note(
        &mut seek_buf,
        track,
        67,
        1_000,
        1_250,
        true,
        frame_at(16),
        frame_at(16) + 12_000,
    );
    let phrase = seek_buf
        .extract_latest_phrase(
            0,
            track,
            1_500_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(17),
                sample_rate: 48_000,
            },
        )
        .unwrap();
    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(16), q(4)));
    assert_eq!(clip.source_start(), BeatTime::ZERO);
    assert_eq!(clip.notes().len(), 1);
    assert_eq!(audible_pitches(clip), vec![(q(16), 67)]);

    // If a loop region was turned off right before pressing Capture MIDI, the
    // retained region bounds still unwrap prior passes cleanly.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(16),
            end: frame_at(32),
            enabled: false,
        }))
        .unwrap();
    let mut loop_buf = CaptureMidiBuffer::new();
    push_note(
        &mut loop_buf,
        track,
        60,
        0,
        250,
        true,
        frame_at(20),
        frame_at(20) + 12_000,
    );
    push_note(
        &mut loop_buf,
        track,
        69,
        8_000,
        8_250,
        true,
        frame_at(20),
        frame_at(20) + 12_000,
    );
    let phrase = loop_buf
        .extract_latest_phrase(
            0,
            track,
            8_500_000_000,
            CaptureTransportClock {
                playing: false,
                arrangement_frame: frame_at(21),
                sample_rate: 48_000,
            },
        )
        .unwrap();
    let clip_id = capture_into(&mut editor, &phrase, false);
    let clip = editor.project().midi_clip(clip_id).unwrap();
    assert_eq!((clip.start(), clip.length()), (q(20), q(4)));
    assert_eq!(audible_pitches(clip), vec![(q(20), 69)]);
    assert_eq!(clip.notes().len(), 2);
}

#[test]
fn overdub_on_with_existing_clip_during_loop_merges_only_latest_bar() {
    let (mut editor, track) = instrument_project();
    let tempo = editor.project().tempo_map().clone();
    let frame_at = |beat: u64| tempo.beat_to_frame(q(beat)).unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: q(16),
                length: q(16),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: q(5),
                    duration: BeatTime::ONE,
                    pitch: 55,
                    channel: 0,
                    velocity: 90,
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: frame_at(16),
            end: frame_at(32),
            enabled: true,
        }))
        .unwrap();

    let mut buf = CaptureMidiBuffer::new();
    // Pass 1: Bar 6 (pitch 60) and Bar 7 (pitch 62).
    // Pass 2: Bar 6 (pitch 67).
    push_note(
        &mut buf,
        track,
        60,
        2_000,
        2_250,
        true,
        frame_at(20),
        frame_at(20) + 12_000,
    );
    push_note(
        &mut buf,
        track,
        62,
        4_000,
        4_250,
        true,
        frame_at(24),
        frame_at(24) + 12_000,
    );
    push_note(
        &mut buf,
        track,
        67,
        10_000,
        10_250,
        true,
        frame_at(20),
        frame_at(20) + 12_000,
    );
    let phrase = buf
        .extract_latest_phrase(
            0,
            track,
            10_500_000_000,
            CaptureTransportClock {
                playing: true,
                arrangement_frame: frame_at(21),
                sample_rate: 48_000,
            },
        )
        .unwrap();

    let CaptureMidiPlan::Arrangement {
        commands,
        note_count,
        bar_count,
        ..
    } = build_capture_midi(
        editor.project(),
        &phrase,
        CaptureTarget::Arrangement {
            cursor_frame: 0,
            overdub: true,
        },
    )
    .unwrap()
    else {
        panic!("arrangement plan");
    };
    assert_eq!((bar_count, note_count), (1, 1));
    for cmd in commands {
        editor.execute(cmd).unwrap();
    }
    let clips = editor.project().track(track).unwrap().midi_clips();
    assert_eq!(clips.len(), 1);
    assert_eq!(audible_pitches(&clips[0]), vec![(q(20), 67), (q(21), 55)]);
}
