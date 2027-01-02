use super::*;

#[test]
fn latency_corrected_take_clips_preroll_and_finishes_at_the_audible_end() {
    use hex_engine::midi_capture::*;
    let source = capture_source();
    let mut take = MidiTake::new_with_latency(
        100,
        110,
        MidiCaptureClock {
            content_frame: 100,
            performance_frame: 1_000,
            loop_pass: 0,
        },
        3,
    )
    .unwrap();
    for (id, performance_frame, frame, event) in [
        (
            1,
            1_001,
            100,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 90,
            },
        ),
        (1, 1_002, 100, MidiCaptureEvent::Off),
        (
            2,
            1_004,
            101,
            MidiCaptureEvent::On {
                pitch: 64,
                velocity: 80,
            },
        ),
        (2, 1_012, 109, MidiCaptureEvent::Off),
    ] {
        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id: id,
                performance_frame,
                event,
            },
            frame,
        )
        .unwrap();
    }
    let end = take
        .finish(MidiCaptureClock {
            content_frame: 113,
            performance_frame: 1_013,
            loop_pass: 0,
        })
        .unwrap();
    assert_eq!(end, 110);
    assert_eq!(
        take.notes(),
        &[RecordedMidiNote {
            start_frame: 101,
            end_frame: 109,
            pitch: 64,
            channel: 0,
            velocity: 80,
        }]
    );
}

#[test]
fn delivered_short_notes_chords_and_stop_pair_by_occurrence_and_keep_take_until_ack() {
    use hex_engine::midi_capture::*;
    let source = capture_source();
    let mut take = MidiTake::new(
        8_000,
        16_000,
        MidiCaptureClock {
            content_frame: 8_500,
            performance_frame: 100,
            loop_pass: 0,
        },
    )
    .unwrap();
    let events = [
        (
            1,
            102,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 93,
            },
        ),
        (
            2,
            103,
            MidiCaptureEvent::On {
                pitch: 64,
                velocity: 37,
            },
        ),
        (1, 104, MidiCaptureEvent::Off),
        (
            3,
            105,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 70,
            },
        ),
        (3, 106, MidiCaptureEvent::Off),
    ];
    for (occurrence_id, performance_frame, event) in events {
        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id,
                performance_frame,
                event,
            },
            8_400 + performance_frame,
        )
        .unwrap();
    }
    take.finish(MidiCaptureClock {
        content_frame: 8_512,
        performance_frame: 112,
        loop_pass: 0,
    })
    .unwrap();
    assert!(take.complete());
    assert_eq!(
        take.notes(),
        &[
            RecordedMidiNote {
                start_frame: 8_502,
                end_frame: 8_504,
                pitch: 60,
                channel: 0,
                velocity: 93
            },
            RecordedMidiNote {
                start_frame: 8_503,
                end_frame: 8_512,
                pitch: 64,
                channel: 0,
                velocity: 37
            },
            RecordedMidiNote {
                start_frame: 8_505,
                end_frame: 8_506,
                pitch: 60,
                channel: 0,
                velocity: 70
            },
        ]
    );
    let (project, track, clip) = fixture();
    let binding = MidiTakeBinding::capture(&project, track, clip).unwrap();
    let replaced = Project::from_snapshot(project.snapshot()).unwrap();
    assert!(finish_take(&replaced, &binding, take.notes(), 8_512).is_err());
    assert_eq!(take.notes().len(), 3);
    assert!(
        finish_take(&project, &binding, take.notes(), 8_512)
            .unwrap()
            .is_some()
    );
    assert_eq!(take.notes().len(), 3);
}

#[test]
fn seven_frame_corrected_note_commits_at_the_heard_arrangement_beat() {
    use hex_engine::midi_capture::*;
    let (project, track, clip) = fixture();
    let binding = MidiTakeBinding::capture(&project, track, clip).unwrap();
    let mut take = MidiTake::new_with_latency(
        8_000,
        16_000,
        MidiCaptureClock {
            content_frame: 8_507,
            performance_frame: 100,
            loop_pass: 0,
        },
        7,
    )
    .unwrap();
    let mut event = AcceptedMidiNote {
        source: capture_source(),
        occurrence_id: 1,
        performance_frame: 100,
        event: MidiCaptureEvent::On {
            pitch: 60,
            velocity: 93,
        },
    };
    take.push(event, 8_500).unwrap();
    event.performance_frame = 104;
    event.event = MidiCaptureEvent::Off;
    take.push(event, 8_504).unwrap();
    let end = take
        .finish(MidiCaptureClock {
            content_frame: 8_512,
            performance_frame: 105,
            loop_pass: 0,
        })
        .unwrap();
    let command = finish_take(&project, &binding, take.notes(), end)
        .unwrap()
        .unwrap();
    let Some(hex_project::MidiCommand::AddMidiNotes { notes, .. }) = command.as_midi() else {
        panic!("midi take command")
    };
    // At 120 bpm and 8 kHz the audible frame is 1/8 beat into the clip,
    // whose source starts at beat 1.
    assert_eq!(notes[0].start, BeatTime::from_ratio(9, 8).unwrap());
}

#[test]
fn interrupted_or_noncontiguous_delivery_cannot_become_a_complete_take() {
    use hex_engine::midi_capture::*;
    let mut take = MidiTake::new(
        8_000,
        16_000,
        MidiCaptureClock {
            content_frame: 8_500,
            performance_frame: 100,
            loop_pass: 0,
        },
    )
    .unwrap();
    let event = AcceptedMidiNote {
        source: capture_source(),
        occurrence_id: 1,
        performance_frame: 102,
        event: MidiCaptureEvent::On {
            pitch: 60,
            velocity: 93,
        },
    };
    assert!(take.push(event, 8_503).is_err());
    assert!(
        take.finish(MidiCaptureClock {
            content_frame: 8_512,
            performance_frame: 112,
            loop_pass: 0,
        })
        .is_err()
    );
    assert!(!take.complete());
    assert!(take.salvage(None).is_none());
}

#[test]
fn an_interrupted_take_keeps_its_notes_and_closes_held_ones() {
    use hex_engine::midi_capture::*;
    let clock = |performance_frame: u64| MidiCaptureClock {
        content_frame: performance_frame + 8_400,
        performance_frame,
        loop_pass: 0,
    };
    let on = MidiCaptureEvent::On {
        pitch: 60,
        velocity: 93,
    };
    let last_delivered = [Some(clock(140)), None, Some(clock(90))];
    for (last, end) in last_delivered.into_iter().zip([8_540, 8_531, 8_531]) {
        let mut take = MidiTake::new(8_000, 16_000, clock(100)).unwrap();
        for (occurrence_id, performance_frame, event) in
            [(1, 110, on), (1, 120, MidiCaptureEvent::Off), (2, 130, on)]
        {
            let note = AcceptedMidiNote {
                source: capture_source(),
                occurrence_id,
                performance_frame,
                event,
            };
            take.push(note, performance_frame + 8_400).unwrap();
        }
        take.interrupt();
        let kept = take.salvage(last).unwrap();
        let spans: Vec<_> = kept
            .notes
            .iter()
            .map(|note| (note.start_frame, note.end_frame))
            .collect();
        assert_eq!(spans, [(8_510, 8_520), (8_530, end)]);
        assert_eq!(kept.stop_frame, end);
    }
}

#[test]
fn loop_enabled_midi_recording_wraps_across_passes_with_undo_redo_and_save_reopen() {
    use hex_engine::midi_capture::*;
    let (project, track, clip) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    // Clip spans beats 2..4 = frames 8_000..16_000 at 120 bpm, 8 kHz.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 8_000,
            end: 16_000,
            enabled: true,
        }))
        .unwrap();
    let before = editor.project().snapshot();
    let binding = MidiTakeBinding::capture(editor.project(), track, clip).unwrap();
    assert_eq!(binding.loop_region(), Some((8_000, 16_000)));
    let origin = MidiCaptureClock {
        content_frame: 8_000,
        performance_frame: 1_000,
        loop_pass: 0,
    };
    let mut take = MidiTake::new_with_latency_and_loop(
        binding.first_frame(),
        binding.end_frame(),
        origin,
        0,
        binding.loop_region(),
    )
    .unwrap();
    let source = capture_source();
    // Pass 0: note A at 14_000..15_000, note B starts at 15_000 and is held across loop wrap.
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 7_000,
            event: MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            },
        },
        14_000,
    )
    .unwrap();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 8_000,
            event: MidiCaptureEvent::Off,
        },
        15_000,
    )
    .unwrap();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 2,
            performance_frame: 8_000,
            event: MidiCaptureEvent::On {
                pitch: 64,
                velocity: 90,
            },
        },
        15_000,
    )
    .unwrap();
    for (perf, cursor, expected) in [
        (8_100, 15_100, 15_100),
        (9_100, 8_100, 16_000),
        (16_500, 15_500, 16_000),
    ] {
        let held = take.held_notes_at(cursor, Some(perf)).next().unwrap();
        assert_eq!((held.start_frame, held.end_frame), (15_000, expected));
    }
    // Pass 1 (after wrapping at 16_000 -> 8_000 at perf 9_000): release note B at 8_500 (perf 9_500),
    // and overdub note C at 9_000..10_000 (perf 10_000..11_000).
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 2,
            performance_frame: 9_500,
            event: MidiCaptureEvent::Off,
        },
        8_500,
    )
    .unwrap();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 3,
            performance_frame: 10_000,
            event: MidiCaptureEvent::On {
                pitch: 67,
                velocity: 88,
            },
        },
        9_000,
    )
    .unwrap();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 3,
            performance_frame: 11_000,
            event: MidiCaptureEvent::Off,
        },
        10_000,
    )
    .unwrap();
    // Finish at pass 1, content_frame 11_000 (elapsed 11_000 -> 8000+11000=19000 -> wrap 16000 -> 11000, pass 1).
    let stop_frame = take
        .finish(MidiCaptureClock {
            content_frame: 11_000,
            performance_frame: 12_000,
            loop_pass: 1,
        })
        .unwrap();
    assert_eq!(stop_frame, 16_000);
    assert_eq!(
        take.notes(),
        &[
            RecordedMidiNote {
                start_frame: 9_000,
                end_frame: 10_000,
                pitch: 67,
                channel: 0,
                velocity: 88,
            },
            RecordedMidiNote {
                start_frame: 14_000,
                end_frame: 15_000,
                pitch: 60,
                channel: 0,
                velocity: 100,
            },
            RecordedMidiNote {
                start_frame: 15_000,
                end_frame: 16_000,
                pitch: 64,
                channel: 0,
                velocity: 90,
            },
        ]
    );
    // Changing the Arrangement loop region mid-take refuses without mutating the project.
    let mut mutated = Editor::new(editor.project().clone(), 8).unwrap();
    mutated
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 8_000,
            end: 16_000,
            enabled: false,
        }))
        .unwrap();
    assert!(finish_take(mutated.project(), &binding, take.notes(), stop_frame).is_err());

    let command = finish_take(editor.project(), &binding, take.notes(), stop_frame)
        .unwrap()
        .unwrap();
    editor.execute(command).unwrap();
    let notes = editor.project().midi_clip(clip).unwrap().notes();
    assert_eq!(notes.len(), 3);
    assert_eq!(
        notes.iter().map(|n| n.pitch()).collect::<Vec<_>>(),
        vec![67, 60, 64]
    );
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
fn automatic_overdub_keeps_onsets_after_a_wrap_before_the_selected_clip() {
    automatic_overdub_before_placement(true);
}

#[test]
fn enabling_loop_mid_take_can_overdub_before_the_selected_clip() {
    automatic_overdub_before_placement(false);
}

fn automatic_overdub_before_placement(enabled: bool) {
    use hex_engine::midi_capture::*;
    let (project, track, clip) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 4_000,
            end: 16_000,
            enabled,
        }))
        .unwrap();
    let binding = MidiTakeBinding::capture_track(
        editor.project(),
        track,
        10_000,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    assert_eq!(binding.clip(), Some(clip));
    // No onset before the placement: a take still edits the same source.
    let mut normal = Editor::new(editor.project().clone(), 4).unwrap();
    normal
        .execute(
            finish_take(
                normal.project(),
                &binding,
                &[note(10_000, 11_000, 60)],
                12_000,
            )
            .unwrap()
            .unwrap(),
        )
        .unwrap();
    assert_eq!(normal.project().midi_clip(clip).unwrap().notes().len(), 1);
    let origin = MidiCaptureClock {
        content_frame: 10_000,
        performance_frame: 0,
        loop_pass: 0,
    };
    let mut take = MidiTake::new_with_latency_and_loop(
        binding.first_frame(),
        binding.end_frame(),
        origin,
        0,
        binding.loop_region(),
    )
    .unwrap();
    let source = capture_source();
    for (perf, frame, id, event) in [
        (
            0,
            10_000,
            1,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 90,
            },
        ),
        (1_000, 11_000, 1, MidiCaptureEvent::Off),
        (
            6_000,
            4_000,
            2,
            MidiCaptureEvent::On {
                pitch: 67,
                velocity: 90,
            },
        ),
        (7_000, 5_000, 2, MidiCaptureEvent::Off),
    ] {
        if !enabled && perf == 6_000 {
            take.switch_loop(delivered_clock(12_000, 2_000, 0), Some((4_000, 16_000)))
                .unwrap();
        }
        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id: id,
                performance_frame: perf,
                event,
            },
            frame,
        )
        .unwrap();
    }
    let stop = take
        .finish(MidiCaptureClock {
            content_frame: 6_000,
            performance_frame: 8_000,
            loop_pass: 1,
        })
        .unwrap();
    assert_eq!(take.notes().len(), 2);
    let cmd = finish_take(editor.project(), &binding, take.notes(), stop)
        .unwrap()
        .unwrap();
    editor.execute(cmd).unwrap();
    let merged = &editor.project().track(track).unwrap().midi_clips()[0];
    assert_eq!(merged.start(), beat(1));
    assert_eq!(merged.notes().len(), 2);
    assert!(
        merged
            .notes()
            .iter()
            .any(|n| n.pitch() == 67 && n.start() == BeatTime::ZERO)
    );
    assert!(
        merged
            .notes()
            .iter()
            .any(|n| n.pitch() == 60 && n.start() == BeatTime::from_ratio(3, 2).unwrap())
    );
    assert!(editor.undo());
    assert!(editor.project().midi_clip(clip).unwrap().notes().is_empty());
}

#[test]
fn later_loop_pass_wins_even_when_its_gate_starts_earlier() {
    use hex_engine::midi_capture::*;
    let (project, track, clip) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 8000,
            end: 16000,
            enabled: true,
        }))
        .unwrap();
    let binding = MidiTakeBinding::capture(editor.project(), track, clip).unwrap();
    let origin = MidiCaptureClock {
        content_frame: 8000,
        performance_frame: 0,
        loop_pass: 0,
    };
    let mut take =
        MidiTake::new_with_latency_and_loop(8000, 16000, origin, 0, binding.loop_region()).unwrap();
    let source = capture_source();
    for (performance_frame, occurrence_id, event) in [
        (
            2000,
            1,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 75,
            },
        ),
        (5000, 1, MidiCaptureEvent::Off),
        (
            9000,
            2,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 104,
            },
        ),
        (12000, 2, MidiCaptureEvent::Off),
    ] {
        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id,
                performance_frame,
                event,
            },
            8000 + performance_frame % 8000,
        )
        .unwrap();
    }
    let payload = take
        .finish_for_commit(MidiCaptureClock {
            content_frame: 13000,
            performance_frame: 13000,
            loop_pass: 1,
        })
        .ok()
        .unwrap();
    assert_eq!(payload.notes[0].velocity, 104);
    let order = payload.author_order.as_ref().unwrap();
    let mut expression = RecordedNoteExpression::default();
    expression.initial.pressure = 56;
    let expressions = [expression, RecordedNoteExpression::default()];
    for curves in [&[][..], &expressions[..]] {
        let command = finish_ordered_take(
            editor.project(),
            &binding,
            &payload.notes,
            curves,
            Some(order),
            payload.stop_frame,
        )
        .unwrap()
        .unwrap();
        editor.execute(command).unwrap();
        let notes = editor.project().midi_clip(clip).unwrap().notes();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].velocity(), 104);
        assert_eq!(notes[0].duration(), BeatTime::from_ratio(3, 4).unwrap());
        assert_eq!(
            notes[0].expression().pressure,
            if curves.is_empty() { 0 } else { 56 }
        );
        assert!(editor.undo());
    }
    assert!(
        finish_ordered_take(
            editor.project(),
            &binding,
            &payload.notes[..1],
            &[],
            Some(order),
            payload.stop_frame,
        )
        .is_err()
    );
}

fn typed_note(start: u64, end: u64, pitch: u8) -> RecordedMidiNote {
    RecordedMidiNote {
        channel: 0,
        velocity: 100,
        ..note(start, end, pitch)
    }
}

fn delivered_clock(
    content_frame: u64,
    performance_frame: u64,
    loop_pass: u64,
) -> hex_engine::midi_capture::MidiCaptureClock {
    hex_engine::midi_capture::MidiCaptureClock {
        content_frame,
        performance_frame,
        loop_pass,
    }
}

#[test]
fn switching_loop_off_keeps_the_held_gate_past_the_old_end() {
    use hex_engine::midi_capture::*;
    let mut take = MidiTake::new_with_latency_and_loop(
        0,
        1000,
        delivered_clock(140, 500, 0),
        3,
        Some((100, 160)),
    )
    .unwrap();
    let source = capture_source();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 507,
            event: MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            },
        },
        144,
    )
    .unwrap();
    take.switch_loop(delivered_clock(150, 510, 0), None)
        .unwrap();
    assert_eq!(
        take.held_notes_at(174, Some(534)).next().unwrap().end_frame,
        171
    );
    // Re-enabling a loop behind the cursor must not seek back into it.
    take.switch_loop(delivered_clock(175, 535, 0), Some((100, 160)))
        .unwrap();
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 542,
            event: MidiCaptureEvent::Off,
        },
        179,
    )
    .unwrap();
    assert_eq!(take.finish(delivered_clock(190, 550, 0)).unwrap(), 187);
    assert_eq!(take.notes(), &[typed_note(144, 179, 60)]);
}

#[test]
fn switching_loop_after_a_wrap_keeps_latency_and_previous_pass_end() {
    use hex_engine::midi_capture::*;
    let mut take = MidiTake::new_with_latency(0, 1000, delivered_clock(140, 500, 0), 6).unwrap();
    let source = capture_source();
    let on = |occurrence_id, performance_frame, pitch| AcceptedMidiNote {
        source,
        occurrence_id,
        performance_frame,
        event: MidiCaptureEvent::On {
            pitch,
            velocity: 100,
        },
    };
    take.push(on(1, 510, 60), 144).unwrap();
    take.switch_loop(delivered_clock(155, 515, 0), Some((100, 160)))
        .unwrap();
    // The latency-compensated playhead is still on the first pass.
    take.switch_loop(delivered_clock(102, 522, 1), None)
        .unwrap();
    assert_eq!(
        take.held_notes_at(103, Some(523)).next().unwrap().end_frame,
        157
    );
    assert_eq!(
        take.held_notes_at(110, Some(530)).next().unwrap().end_frame,
        160
    );
    take.push(
        AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 531,
            event: MidiCaptureEvent::Off,
        },
        105,
    )
    .unwrap();
    take.push(on(2, 535, 64), 109).unwrap();
    assert_eq!(take.finish(delivered_clock(128, 548, 1)).unwrap(), 160);
    assert_eq!(
        take.notes(),
        &[typed_note(109, 122, 64), typed_note(144, 160, 60)]
    );
}

#[test]
fn switching_loop_rejects_rewinds_scope_edits_and_skipped_clocks_without_losing_notes() {
    use hex_engine::midi_capture::*;
    let mut take = MidiTake::new_with_latency_and_loop(
        0,
        1000,
        delivered_clock(140, 500, 0),
        0,
        Some((100, 160)),
    )
    .unwrap();
    take.push(
        AcceptedMidiNote {
            source: capture_source(),
            occurrence_id: 1,
            performance_frame: 505,
            event: MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            },
        },
        145,
    )
    .unwrap();
    for invalid in [
        delivered_clock(142, 502, 0),
        delivered_clock(151, 510, 0),
        delivered_clock(150, 510, 1),
    ] {
        assert!(take.switch_loop(invalid, None).is_err());
    }
    take.switch_loop(delivered_clock(150, 510, 0), None)
        .unwrap();
    assert!(
        take.switch_loop(delivered_clock(149, 509, 0), Some((100, 160)))
            .is_err()
    );
    assert!(
        take.switch_loop(delivered_clock(151, 511, 0), Some((101, 160)))
            .is_err()
    );
    take.switch_loop(delivered_clock(155, 515, 0), Some((100, 160)))
        .unwrap();
    assert_eq!(take.finish(delivered_clock(102, 522, 1)).unwrap(), 160);
    assert_eq!(take.notes(), &[typed_note(145, 160, 60)]);
    assert!(
        take.switch_loop(delivered_clock(102, 522, 1), None)
            .is_err()
    );
}

#[test]
fn ninety_minutes_of_linear_midi_reopens_with_both_edges() {
    use hex_engine::midi_capture::*;
    let (project, track, _) = fixture();
    let start = 32_000;
    let binding = MidiTakeBinding::capture_track(
        &project,
        track,
        start,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    assert!(binding.is_open_ended());
    let clock = |performance_frame| MidiCaptureClock {
        performance_frame,
        content_frame: start + performance_frame,
        loop_pass: 0,
    };
    let mut take = MidiTake::new(start, binding.end_frame(), clock(0)).unwrap();
    let source = capture_source();
    // Eight note-ons per second at the fixture's 8 kHz, with no count-in.
    let count = 90 * 60 * 8_u64;
    for i in 0..count {
        for (offset, event) in [
            (
                0,
                MidiCaptureEvent::On {
                    pitch: 64,
                    velocity: 90,
                },
            ),
            (500, MidiCaptureEvent::Off),
        ] {
            let frame = i * 1000 + offset;
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id: i + 1,
                    performance_frame: frame,
                    event,
                },
                start + frame,
            )
            .unwrap_or_else(|e| panic!("onset {} · {e}", i + 1));
        }
    }
    let end = take.finish(clock(count * 1000)).unwrap();
    assert_eq!(take.notes().len(), count as usize);
    let command = finish_take(&project, &binding, take.notes(), end)
        .unwrap()
        .unwrap();
    let mut editor = Editor::new(project, 4).unwrap();
    let Created::Clip(id) = editor.execute(command).unwrap() else {
        panic!("new clip")
    };
    let bytes = hex_storage::encode(editor.project()).unwrap();
    let reopened = hex_storage::decode(&bytes).unwrap();
    let clip = reopened.midi_clip(id).unwrap();
    assert_eq!(clip.notes().len(), count as usize);
    for i in [0, count - 1] {
        let n = &clip.notes()[i as usize];
        let frame = |at| {
            reopened
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(at))
                .unwrap()
        };
        let onset = clip.start().raw() + n.start().raw();
        assert_eq!(frame(onset), start + i * 1000);
        assert_eq!(frame(onset + n.duration().raw()), start + i * 1000 + 500);
    }
}

#[test]
fn the_first_excess_linear_note_preserves_the_exact_admitted_prefix() {
    use hex_engine::midi_capture::*;
    let origin = MidiCaptureClock {
        performance_frame: 0,
        content_frame: 0,
        loop_pass: 0,
    };
    let mut take = MidiTake::new(0, 200_000, origin).unwrap();
    let source = capture_source();
    for i in 0..=u64::from(u16::MAX) {
        let event = |frame, event| AcceptedMidiNote {
            source,
            occurrence_id: i + 1,
            performance_frame: frame,
            event,
        };
        let at = i * 2;
        let result = take.push(
            event(
                at,
                MidiCaptureEvent::On {
                    pitch: 64,
                    velocity: 90,
                },
            ),
            at,
        );
        if i == u64::from(u16::MAX) {
            assert_eq!(result, Err("midi take capacity reached"));
            let saved = take
                .salvage(Some(MidiCaptureClock {
                    performance_frame: at,
                    content_frame: at,
                    loop_pass: 0,
                }))
                .unwrap();
            assert_eq!(saved.notes.len(), i as usize);
            assert_eq!(saved.notes[0].start_frame, 0);
            assert_eq!(saved.notes.last().unwrap().end_frame, at - 1);
            return;
        }
        result.unwrap();
        take.push(event(at + 1, MidiCaptureEvent::Off), at + 1)
            .unwrap();
    }
    unreachable!();
}
