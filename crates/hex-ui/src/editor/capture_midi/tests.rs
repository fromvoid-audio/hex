use super::super::midi_canvas::creation_tests::pump;
use super::super::test_environment::Environment;
use super::*;
use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, MidiNoteInsert};
use hex_session::service::Service;

fn next_service_event(service: &Service) -> hex_session::service::Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(
            std::time::Instant::now() < until,
            "capture_midi test service event hang guard expired"
        );
        std::thread::yield_now();
    }
}

fn live_instrument_window(
    cx: &mut TestAppContext,
    initial_clip: Option<Vec<MidiNoteInsert>>,
) -> (
    VisualTestContext,
    gpui::Entity<EditorView>,
    Arc<Environment>,
    TrackId,
) {
    cx.update(super::super::bind_editor_keys);
    let environment = Environment::new().unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    let _ = next_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "keys".into(),
            },
        )))
        .unwrap();
    let ev = next_service_event(&service);
    let track = ev.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        )))
        .unwrap();
    let mut ev = next_service_event(&service);
    if let Some(notes) = initial_clip {
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                    notes,
                },
            )))
            .unwrap();
        ev = next_service_event(&service);
    }
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    service,
                    Arc::clone(&environment),
                )
            });
            editor.update(cx, |v, cx| {
                v.receive(ev);
                v.selected_track = Some(track);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    (visual, editor, environment, track)
}

#[test]
fn capture_context_is_coherent_during_concurrent_publication() {
    let (input, _rx) = CaptureMidiIngress::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for generation in 1..10_000 {
                input.publish(CaptureContext::new(
                    generation,
                    None,
                    CaptureTransportClock {
                        playing: true,
                        arrangement_frame: generation * 64,
                        sample_rate: 48000,
                    },
                    false,
                    None,
                ));
            }
        });
        for _ in 0..10_000 {
            if let Some(context) = input.snapshot() {
                assert_eq!(context.anchor_frame, context.generation * 64);
            }
        }
    });
    assert_eq!(input.snapshot().unwrap().generation, 9999);
}

#[test]
fn overflow_rejects_partial_notes_and_a_full_drain_keeps_the_release() {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48000).unwrap(), 2).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut state = CaptureMidiState::new();
    let input = state.ingress();
    input.publish(CaptureContext::new(
        4,
        Some(track),
        CaptureTransportClock {
            playing: false,
            arrangement_frame: 0,
            sample_rate: 48000,
        },
        false,
        None,
    ));
    let on = CaptureMidiEventKind::NoteOn {
        channel: 0,
        pitch: 60,
        velocity: 99,
    };
    let off = CaptureMidiEventKind::NoteOff {
        channel: 0,
        pitch: 60,
    };
    for _ in 0..MAX_CAPTURE_EVENTS {
        input.push_live_event(on);
    }
    input.push_live_event(off);
    assert!(state.drain_ingress(4, MAX_DRAIN_PER_TICK).is_err());
    assert!(state.rx.try_recv().is_err());
    input.push_live_event(on);
    for _ in 0..MAX_DRAIN_PER_TICK {
        input.push_live_event(CaptureMidiEventKind::Sustain {
            channel: 0,
            down: false,
        });
    }
    input.push_live_event(off);
    assert!(state.drain_ingress(4, MAX_DRAIN_PER_TICK).unwrap());
    assert!(state.needs_poll());
    assert!(state.drain_ingress(4, MAX_CAPTURE_EVENTS).unwrap());
    let now = input.now_ns() + 1_000_000_000;
    let phrase = state
        .buffer
        .extract_latest_phrase(
            4,
            track,
            now,
            CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48000,
            },
        )
        .unwrap();
    assert_eq!(phrase.notes.len(), 1);
    assert!(phrase.notes[0].end_ns < now);
}

#[gpui::test]
fn focus_loss_closes_only_the_original_computer_key(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
    editor.update(&mut visual, |view, _| {
        view.selected_track = Some(track);
        view.capture_key_down(60, 100);
        view.recording
            .capture_midi
            .ingress
            .push_live_event(CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 60,
                velocity: 100,
            });
        view.selected_track = None;
        view.release_computer_keyboard_on_deactivate();
        view.capture_key_up(60);
        view.tick_capture_midi();
        let future = view.recording.capture_midi.ingress.now_ns() + 1_000_000_000;
        let phrase = view
            .recording
            .capture_midi
            .buffer
            .extract_latest_phrase(
                view.project_generation,
                track,
                future,
                view.current_capture_transport(),
            )
            .unwrap();
        assert_eq!(phrase.notes.len(), 2);
        assert!(phrase.notes[0].end_ns < future);
        assert_eq!(phrase.notes[1].end_ns, future);
        view.selected_track = Some(track);
        view.capture_key_down(62, 100);
        view.recording.capture_midi.reset();
        view.release_capture_keys();
        assert!(!view.recording.capture_midi.needs_poll());
    });
}

#[gpui::test]
fn stop_overrides_deferred_play_without_discarding_the_capture(cx: &mut TestAppContext) {
    for count in [1, 513] {
        let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            for i in 0..count {
                view.recording.capture_midi.buffer.push(CaptureMidiEvent {
                    generation: view.project_generation,
                    track,
                    timestamp_ns: i * 125_000_000,
                    transport: CaptureTransportClock {
                        playing: false,
                        arrangement_frame: 0,
                        sample_rate: 48_000,
                    },
                    kind: CaptureMidiEventKind::NoteOn {
                        channel: 0,
                        pitch: 60,
                        velocity: 100,
                    },
                });
            }
            view.capture_midi(cx);
            assert!(
                view.recording.capture_midi.planning
                    || view.recording.capture_midi.pending_auto_play
            );
            view.stop();
        });
        visual.run_until_parked();
        for _ in 0..4 {
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |view, _| {
            assert!(!view.recording.capture_midi.pending_auto_play);
            assert!(!view.has_capturable_midi());
            assert_ne!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::PlayFrom(0))
            );
            let clips = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips();
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].notes().len(), count as usize);
        });
    }
}

#[gpui::test]
fn dense_capture_retries_after_concurrent_edit(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        for i in 0..600 {
            view.recording.capture_midi.buffer.push(CaptureMidiEvent {
                generation: view.project_generation,
                track,
                timestamp_ns: i * 125_000_000,
                transport: CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 100,
                },
            });
        }
        view.capture_midi(cx);
        assert!(view.recording.capture_midi.planning);
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track)
        ))));
    });
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        assert!(!view.recording.capture_midi.planning);
        assert!(view.has_capturable_midi());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips()
                .is_empty()
        );
        view.capture_midi(cx);
    });
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.has_capturable_midi());
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].notes().len(), 600);
    });
    // A one-note overdub still has a dense destination.
    editor.update(&mut visual, |view, cx| {
        if !view.midi_overdub_enabled() {
            view.toggle_midi_overdub();
        }
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation: view.project_generation,
            track,
            timestamp_ns: 80_000_000_000,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 67,
                velocity: 80,
            },
        });
        view.capture_midi(cx);
        assert!(view.recording.capture_midi.planning);
    });
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.has_capturable_midi());
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].notes().len(), 601);
    });
}

#[gpui::test]
fn stopped_empty_project_capture_detects_tempo_creates_loop_and_starts_playback(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, track) = live_instrument_window(cx, None);

    assert!(visual.debug_bounds("capture-midi-toggle").is_some());

    editor.update(&mut visual, |view, _| {
        view.selected_track = Some(track);
        assert!(!view.has_capturable_midi());
        let generation = view.project_generation;
        // Play 8 quarter notes at 100 BPM (600 ms apart) while stopped.
        for beat in 0..8_u64 {
            let start_ns = (beat * 600 + 100) * 1_000_000;
            let end_ns = start_ns + 350 * 1_000_000;
            view.recording.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: start_ns,
                transport: CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 60 + (beat % 4) as u8,
                    velocity: 100,
                },
            });
            view.recording.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: end_ns,
                transport: CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOff {
                    channel: 0,
                    pitch: 60 + (beat % 4) as u8,
                },
            });
        }
        assert!(view.has_capturable_midi());
    });

    let capture_btn = visual.debug_bounds("capture-midi-toggle").unwrap().center();
    visual.simulate_click(capture_btn, Modifiers::default());
    for _ in 0..6 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }

    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let bpm = state
            .project
            .tempo_map()
            .tempo_at(BeatTime::ZERO)
            .micro_bpm() as f64
            / 1_000_000.0;
        assert!(
            (bpm - 100.0).abs() <= 1.5,
            "expected ~100 BPM detected tempo, got {bpm}"
        );
        let clips = state.project.track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].notes().len(), 8);
        let loop_region = state
            .project
            .loop_region()
            .expect("empty capture should enable loop region");
        assert!(loop_region.enabled());
        assert_eq!(loop_region.start(), 0);
        assert!(
            !view.has_capturable_midi(),
            "captured phrase should be marked consumed"
        );
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(hex_engine::PlaybackCommand::PlayFrom(0)),
            "empty stopped capture should start playback from bar 1"
        );
    });
}

#[gpui::test]
fn playing_capture_merges_with_overdub_on_and_computer_keyboard_feeds_ingress(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, track) = live_instrument_window(
        cx,
        Some(vec![MidiNoteInsert {
            active: true,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(1).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 90,
        }]),
    );

    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.toggle_midi_overdub();
        assert!(view.midi_overdub_enabled());

        // Computer keyboard note press/release feeds the retrospective buffer.
        view.recording.computer_keyboard.enabled = true;
        view.capture_key_down(64, 100);
        view.capture_key_up(64);
        assert!(view.tick_capture_midi());
        assert!(view.has_capturable_midi());

        // Clear and test playing timeline-aligned capture over existing clip.
        view.recording.capture_midi.reset();
        let generation = view.project_generation;
        let beat1_frame = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(1).unwrap())
            .unwrap();
        let beat2_frame = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(2).unwrap())
            .unwrap();
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation,
            track,
            timestamp_ns: 1_000_000_000,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: beat1_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 67,
                velocity: 105,
            },
        });
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation,
            track,
            timestamp_ns: 1_500_000_000,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: beat2_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOff {
                channel: 0,
                pitch: 67,
            },
        });
        view.capture_midi(cx);
        cx.notify();
    });

    for _ in 0..4 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }

    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
        assert!(
            pitches.contains(&60) && pitches.contains(&67),
            "overdub playing capture must merge existing (60) and captured (67) notes, got {pitches:?}"
        );
    });

    // With overdub OFF, playing capture replaces the covered clip range.
    editor.update(&mut visual, |view, cx| {
        view.toggle_midi_overdub();
        assert!(!view.midi_overdub_enabled());
        let generation = view.project_generation;
        let beat1_frame = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(1).unwrap())
            .unwrap();
        let beat2_frame = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(2).unwrap())
            .unwrap();
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation,
            track,
            timestamp_ns: 2_000_000_000,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: beat1_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 72,
                velocity: 110,
            },
        });
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation,
            track,
            timestamp_ns: 2_500_000_000,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: beat2_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOff {
                channel: 0,
                pitch: 72,
            },
        });
        view.capture_midi(cx);
        cx.notify();
    });
    for _ in 0..4 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
        assert_eq!(pitches, vec![72], "overdub off must replace existing clip");

        // Project replacement resets the retrospective buffer and pending state.
        view.recording.capture_midi.buffer.push(CaptureMidiEvent {
            generation: view.project_generation,
            track,
            timestamp_ns: 3_000_000_000,
            transport: CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 62,
                velocity: 100,
            },
        });
        assert!(view.has_capturable_midi());
        view.recording.capture_midi.reset();
        assert!(!view.has_capturable_midi());
    });
}

#[test]
fn admitted_hardware_releases_follow_the_old_target_during_recording() {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "keys".into(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let (capture, events) = CaptureMidiIngress::for_test_track(track);
    let input = HardwareCapture::new(Arc::clone(&capture), 1, track);
    let on = hex_midi::NoteEvent::On {
        channel: 1,
        pitch: 60,
        velocity: 99,
    };
    input.push_hardware_note_event(on);
    capture.publish(CaptureContext::new(
        1,
        None,
        CaptureTransportClock {
            playing: false,
            arrangement_frame: 412,
            sample_rate: 48_000,
        },
        true,
        None,
    ));
    input.push_hardware_note_event(on);
    input.push_hardware_note_event(hex_midi::NoteEvent::Off {
        channel: 1,
        pitch: 60,
        velocity: 0,
    });
    input.close();
    capture.publish(CaptureContext::new(
        1,
        Some(track),
        CaptureTransportClock {
            playing: false,
            arrangement_frame: 999,
            sample_rate: 48_000,
        },
        false,
        None,
    ));
    input.push_hardware_note_event(on);
    input.hardware_input_lost();
    assert!(!capture.missed_input());
    let got: Vec<_> = events.try_iter().collect();
    assert_eq!(got.len(), 3);
    assert_eq!(
        got[1].kind,
        CaptureMidiEventKind::NoteOff {
            channel: 1,
            pitch: 60
        }
    );
    assert_eq!(got[1].track, track);
    assert_eq!(got[2].transport.arrangement_frame, 412);
}

#[test]
fn interpolated_hardware_frames_follow_the_exclusive_loop_boundary() {
    let region = |enabled| Some(hex_project::LoopRegion::new(100, 200, enabled).unwrap());
    let mut clock = CaptureContext {
        playing: true,
        anchor_frame: 152,
        sample_rate: 48_000,
        loop_region: region(true),
        ..Default::default()
    };
    assert_eq!(clock.frame_at(999_999), 199);
    assert_eq!(clock.frame_at(1_000_000), 100);
    assert_eq!(clock.frame_at(10_000_000), 132);
    assert_eq!(
        clock.frame_at(u64::MAX),
        clock.frame_at(MAX_INTERPOLATION_NS)
    );
    clock.anchor_frame = 0;
    assert_eq!(clock.frame_at(5_000_000), 140);
    clock.anchor_frame = 200;
    assert_eq!(clock.frame_at(1_000_000), 248);
    clock.anchor_frame = 152;
    clock.loop_region = region(false);
    assert_eq!(clock.frame_at(2_000_000), 248);
    clock.playing = false;
    assert_eq!(clock.frame_at(2_000_000), 152);
}

#[test]
fn unchanged_stopped_ticks_keep_the_same_slot_but_playback_refreshes() {
    let mut state = CaptureMidiState::new();
    let mut context = CaptureContext {
        sample_rate: 48_000,
        ..Default::default()
    };
    state.publish_context(context, None);
    let slot = state.ingress.current.load(Acquire);
    for _ in 0..1000 {
        state.publish_context(context, None);
        assert_eq!(state.ingress.current.load(Acquire), slot);
    }
    context.anchor_frame = 800;
    state.publish_context(context, None);
    assert_eq!(state.ingress.snapshot().unwrap().anchor_frame, 800);
    context.playing = true;
    state.publish_context(context, None);
    let slot = state.ingress.current.load(Acquire);
    state.publish_context(context, None);
    assert_ne!(state.ingress.current.load(Acquire), slot);
    context.playing = false;
    state.publish_context(context, None);
    assert!(!state.ingress.snapshot().unwrap().playing);
}

#[test]
fn identical_callback_keeps_its_anchor_but_same_position_on_a_new_pass_refreshes() {
    let mut state = CaptureMidiState::new();
    let context = CaptureContext {
        playing: true,
        sample_rate: 48000,
        anchor_frame: 200,
        ..Default::default()
    };
    let mut clock = hex_audio::prepared::TransportObservation {
        playing: true,
        arrangement_frame: 200,
        performance_frame: 200,
        audio_revision: 1,
        control_generation: 2,
        consumed_command_ticket: 7,
        loop_state: None,
    };
    let first = state.publish_context(context, Some(clock));
    let slot = state.ingress.current.load(Acquire);
    for _ in 0..1000 {
        let same = state.publish_context(context, Some(clock));
        assert_eq!(same.frame_at(first.anchor_ns + 1_000_000), 248);
        assert_eq!(state.ingress.current.load(Acquire), slot);
    }
    clock.performance_frame += 96000;
    state.publish_context(context, Some(clock));
    assert_ne!(state.ingress.current.load(Acquire), slot);
    clock.consumed_command_ticket += 1;
    state.publish_context(context, Some(clock));
    assert_eq!(state.ingress.current.load(Acquire), slot);
    state.publish_context(
        CaptureContext {
            recording_midi: true,
            ..context
        },
        Some(clock),
    );
    assert_ne!(state.ingress.current.load(Acquire), slot);
}
