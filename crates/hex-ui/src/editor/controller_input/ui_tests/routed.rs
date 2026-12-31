use super::*;

#[gpui::test]
fn live_keyboard_plays_into_an_audio_only_take(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Playing);
}

#[gpui::test]
fn record_keeps_keyboard_ready_when_the_arm_changes_on_start(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::OnArm);
}

#[gpui::test]
fn record_from_stopped_plays_the_instrument_into_the_selected_audio_lane(
    cx: &mut gpui::TestAppContext,
) {
    play_keys_into_audio(cx, Start::Stopped);
}

#[gpui::test]
fn record_armed_keys_and_audio_together(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Both);
}

#[gpui::test]
fn paired_record_from_stopped_punches_out_on_a_later_loop_pass(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::PairedLoop);
}

#[gpui::test]
fn effect_drop_keeps_paired_midi_and_routed_audio_in_time(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Insert);
}

#[gpui::test]
fn effect_drop_at_stop_preserves_the_audio_only_take(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::InsertAtStop);
}

#[gpui::test]
fn select_instruments_after_record_keeps_the_armed_audio_tap(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Redirect);
}

#[gpui::test]
fn track_switches_keep_both_recordings_in_time(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Mix);
}

#[gpui::test]
fn stop_with_a_pending_mute_keeps_the_routed_audio(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::MixAtStop);
}

#[gpui::test]
fn track_faders_keep_both_recordings_in_time(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Faders);
}

#[gpui::test]
fn effect_buttons_keep_a_paired_take_in_time(cx: &mut gpui::TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    play_keys_into_audio(cx, Start::Effects);
}

#[gpui::test]
fn stop_with_a_pending_effect_power_change_keeps_the_routed_audio(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::EffectAtStop);
}

enum Start {
    Effects,
    EffectAtStop,
    Faders,
    Mix,
    MixAtStop,
    Redirect,
    Insert,
    InsertAtStop,
    Both,
    PairedLoop,
    Playing,
    OnArm,
    Stopped,
}

fn play_keys_into_audio(cx: &mut gpui::TestAppContext, start: Start) {
    let redirect = matches!(start, Start::Redirect);
    let looping = matches!(start, Start::PairedLoop);
    let inserting = matches!(start, Start::Insert | Start::InsertAtStop);
    let effects = matches!(start, Start::Effects | Start::EffectAtStop);
    let mix_edit = effects || matches!(start, Start::Mix | Start::MixAtStop | Start::Faders);
    let both = looping
        || matches!(
            start,
            Start::Both | Start::Effects | Start::Insert | Start::Mix | Start::Faders
        );
    let immediate = !inserting && !mix_edit && !matches!(start, Start::Playing | Start::Both);
    use hex_project::{RoutingCommand, RoutingOwner, TrackCommand};
    let root = crate::test_temp::TestTempDir::new("live-keyboard-print");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_setup(cx, false, true, None, false, |edit| {
            if looping {
                edit(
                    TrackCommand::SetLoopRegion {
                        start: 128,
                        end: 4224,
                        enabled: true,
                    }
                    .into(),
                );
            }
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
            )
            .unwrap();
            edit(
                TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: state.clone(),
                }
                .into(),
            );
            let project = edit(
                TrackCommand::AddTrack {
                    name: "print".into(),
                }
                .into(),
            );
            let source = project.tracks()[0].id();
            let destination = project.tracks()[1].id();
            edit(
                RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: Some(RoutingOwner::Track(source)),
                }
                .into(),
            );
            if effects {
                edit(
                    hex_project::DeviceCommand::InsertDevice {
                        track: source,
                        before: None,
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Effect,
                            hex_engine::DeviceTypeId::from_static("hex.utility"),
                        )
                        .unwrap(),
                    }
                    .into(),
                );
            }
            if redirect || matches!(start, Start::Both) {
                edit(
                    TrackCommand::InsertTrackWithDevice {
                        name: "other keys".into(),
                        before_track: None,
                        slot: hex_project::TrackDeviceSlot::Instrument,
                        state,
                    }
                    .into(),
                );
            }
            if redirect {
                return;
            }
            let soloed = [source, destination];
            edit(
                TrackCommand::IsolateSoloTracks {
                    tracks: hex_project::TrackSelectionIds::new(if immediate {
                        &soloed[..1]
                    } else {
                        &soloed
                    })
                    .unwrap(),
                }
                .into(),
            );
        });
    let editor = fixture.editor.clone();
    let mut offset = 0;
    let deadline = crate::test_wait::hang_deadline();
    let mut tick = |cx: &mut gpui::TestAppContext| {
        let mut output = [[0.; 2]; 128];
        fixture
            .backend
            .render_recording_fixture(&mut output, offset)
            .unwrap();
        offset += 128;
        editor.update(cx, |view, cx| {
            if view.tick(cx) && matches!(start, Start::Faders) {
                // The normal window poll redraws the controls on visible changes.
                cx.notify();
            }
            assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
            assert!(std::time::Instant::now() < deadline, "{}", view.status);
        });
        std::thread::yield_now();
        output
            .into_iter()
            .flatten()
            .map(f32::abs)
            .fold(0.0, f32::max)
    };
    let (source, destination) = editor.update(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let source = project.tracks()[0].id();
        let destination = project.tracks()[1].id();
        view.selected_track = Some(source);
        assert!(view.enqueue(hex_session::service::Request::SaveNew(root.join("set.hex"))));
        (source, destination)
    });
    while editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().document_path.is_none()
    }) {
        tick(cx);
    }
    if !matches!(start, Start::Stopped | Start::PairedLoop) {
        editor.update(cx, |view, _| view.toggle_play());
        while !editor.read_with(cx, |view, _| {
            view.audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        }) {
            tick(cx);
        }
    }
    editor.update(cx, |view, _| {
        // Compare raw delivered times without the user's optional MIDI snapping.
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.settings.playback.preferences.start_playback_on_record = true;
        view.recording.controller_input.handle = None;
        view.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 1,
            name: "test keyboard".into(),
        });
        if looping {
            view.toggle_track_arm(source, view.project_generation, false);
        }
        view.toggle_track_arm(destination, view.project_generation, looping);
        if both && !looping {
            view.toggle_track_arm(source, view.project_generation, true);
        }
        if immediate {
            view.selected_track = Some(destination);
            view.toggle_normal_record();
        }
    });
    let connect = |view: &mut EditorView, switching: bool| {
        let keyboard = &view.recording.computer_keyboard;
        let controller = &mut view.recording.controller_input;
        if !keyboard.prepared || !controller.expression_prepared {
            assert!(
                switching || !view.recording.audio.capture_active_on_audio(),
                "recording started before the keyboard was ready"
            );
            return None;
        }
        let input = keyboard.input.as_ref().unwrap();
        let activation = input.begin_live_notes_activation_on_control().unwrap();
        controller.note_input = Some((Arc::clone(input), activation));
        controller.connected = true;
        Some(monitoring::sink(
            controller.input.clone(),
            controller.held_notes.clone().unwrap(),
            Arc::clone(input),
            activation,
        ))
    };
    let mut sink = loop {
        tick(cx);
        if let Some(sink) = editor.update(cx, |view, _| connect(view, false)) {
            break sink;
        }
    };
    editor.update(cx, |view, _| {
        if !immediate {
            view.selected_track = Some(destination);
            view.toggle_normal_record();
        }
    });
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            view.audio
                .as_ref()
                .unwrap()
                .control
                .sample_recording_phase()
                == Some(hex_audio::sample_recording::Phase::Capturing)
        }) {
            break;
        }
    }
    if redirect || matches!(start, Start::Both) {
        let other = editor.read_with(cx, |view, _| {
            view.state.as_ref().unwrap().project.tracks()[2].id()
        });
        for track in [other, source] {
            cx.update_window(fixture.handle, |_, window, cx| {
                editor.update(cx, |view, _| view.select_track(track, window));
            })
            .unwrap();
            let target = editor.read_with(cx, |view, _| {
                assert_eq!(view.selected_track, Some(track));
                view.live_midi_target_track(&view.state.as_ref().unwrap().project)
            });
            assert_eq!(
                target,
                Some(if both { source } else { track }),
                "keyboard target after Record"
            );
            if both {
                break;
            }
            tick(cx);
            sink = loop {
                if let Some(ready) = editor.update(cx, |view, _| {
                    assert!(view.recording.audio.capture_active_on_audio());
                    assert!(view.is_track_armed(destination));
                    assert_eq!(
                        view.recording.computer_keyboard.target.map(|t| t.2),
                        Some(track)
                    );
                    connect(view, true)
                }) {
                    break ready;
                }
                tick(cx);
            };
            if track == other {
                // Hold a typing key across the switch. Only the controller
                // note played later on the routed source should enter the WAV.
                let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
                visual.simulate_keystrokes("m");
                visual.simulate_event(gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("a").unwrap(),
                    is_held: false,
                });
                assert_eq!(
                    editor.read_with(cx, |view, _| view
                        .recording
                        .computer_keyboard
                        .physical_notes()
                        .count()),
                    1
                );
                assert!((0..8).map(|_| tick(cx)).fold(0., f32::max) > 0.001);
                send_controller_note(&sink, 1, 67, true);
                tick(cx);
            } else {
                assert_eq!(
                    editor.read_with(cx, |view, _| view
                        .recording
                        .computer_keyboard
                        .physical_notes()
                        .count()),
                    0
                );
            }
        }
    }
    let position = |cx: &gpui::TestAppContext| {
        editor.read_with(cx, |view, _| {
            view.audio_status()
                .unwrap()
                .position
                .load(std::sync::atomic::Ordering::Acquire)
        })
    };
    if looping {
        let settings =
            hex_project::MetronomeSettings::new(hex_project::MetronomeSound::KickHat, 65);
        let revision = editor.update(cx, |view, _| {
            assert!(
                view.enqueue(hex_session::service::Request::SetMetronomeSettings {
                    project_generation: view.project_generation,
                    settings,
                }),
                "{:?}",
                view.error
            );
            view.state.as_ref().unwrap().revision
        });
        while editor.read_with(cx, |view, _| {
            view.worker_requests_pending != 0 || !view.pending_requests.is_empty()
        }) {
            tick(cx);
        }
        editor.read_with(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(state.project.metronome_settings(), settings);
            assert_eq!(state.revision, revision);
            assert!(view.recording.audio.capture_active_on_audio());
        });
        // Cross a real wrap before playing, then leave room for the entire gate.
        for _ in 0..64 {
            tick(cx);
        }
        while position(cx) != 512 {
            tick(cx);
        }
    }
    let insert = |view: &mut EditorView, cx: &gpui::App| {
        let request = view
            .browser_device_append_request(
                source,
                hex_engine::NativeDeviceClass::Effect,
                hex_engine::DeviceTypeId::from_static("hex.utility"),
                cx,
            )
            .expect("drop a browser effect on the sounding track");
        assert!(view.enqueue_catalog_device(request), "{:?}", view.error);
    };
    let onset = position(cx);
    send_controller_note(&sink, 1, 62, true);
    let peak = (0..8).map(|_| tick(cx)).fold(0.0, f32::max);
    let mut held_frames = 1024;
    if inserting || mix_edit {
        fixture
            .observe_recording_source
            .store(true, std::sync::atomic::Ordering::Release);
    }
    if mix_edit {
        editor.update(cx, |view, _| {
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                TrackCommand::RemoveTracks(vec![destination]).into(),
            )));
            assert!(view.error.take().is_some());
        });
    }
    if matches!(start, Start::Faders) {
        use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = crate::editor::EditorMode::Arrangement;
            cx.notify();
        });
        visual.run_until_parked();
        for (control, field, cancel) in [
            ("volume", "slider", false),
            ("pan", "value", true),
            ("pan", "value", false),
        ] {
            let previous = editor.read_with(cx, |view, _| {
                assert!(view.is_track_armed(destination));
                view.audio_status().unwrap().recording_source().unwrap()
            });
            let id =
                Box::leak(format!("track-{control}-{}-{field}", source.value()).into_boxed_str());
            let start = visual
                .debug_bounds(id)
                .expect("visible mixer control")
                .center();
            let end = point(start.x, start.y - px(20.0));
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            editor.read_with(cx, |view, _| {
                assert!(
                    view.device_panel.gesture.snapshot().is_some(),
                    "{control} drag refused (cancel={cancel}, blocked={}): {:?} {}",
                    view.recording_blocks_track_mix(),
                    view.error,
                    view.status
                );
            });
            loop {
                assert!(tick(cx) > 0.001, "silent block during {control} preview");
                held_frames += 128;
                if editor.read_with(cx, |view, _| {
                    let status = view.audio_status().unwrap();
                    assert_eq!(status.recording_source(), Some(previous));
                    assert_eq!(
                        view.state.as_ref().unwrap().revision,
                        previous.context.editor_revision
                    );
                    !view.device_panel.gesture.has_pending_requests()
                        && !status.publication_in_flight()
                }) {
                    break;
                }
            }
            if cancel {
                visual.simulate_keystrokes("escape");
            }
            visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            loop {
                assert!(tick(cx) > 0.001, "silent block releasing {control}");
                held_frames += 128;
                if editor.read_with(cx, |view, _| {
                    assert!(view.recording.audio.capture_active_on_audio());
                    let state = view.state.as_ref().unwrap();
                    if view.device_panel.gesture.snapshot().is_some()
                        || !view.recording.audio.can_follow_source_change()
                    {
                        return false;
                    }
                    assert_eq!(
                        state.revision,
                        previous.context.editor_revision + u64::from(!cancel)
                    );
                    let track = state.project.track(source).unwrap();
                    assert!(track.gain() > 1.0);
                    assert_eq!(track.balance() > 0.0, control == "pan" && !cancel);
                    true
                }) {
                    break;
                }
            }
            visual.run_until_parked();
        }
    }
    if matches!(start, Start::Effects) {
        use gpui::{Modifiers, VisualTestContext};
        editor.update(cx, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let instrument = project.track(source).unwrap().instrument().unwrap().id();
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                hex_project::DeviceCommand::RemoveDevice(instrument).into(),
            )));
            assert!(view.error.take().is_some());
        });
        let device = cx
            .update_window(fixture.handle, |_, window, cx| {
                editor.update(cx, |view, cx| {
                    view.select_track(source, window);
                    view.device_panel.active = true;
                    view.audio_detail.clip_view_open = true;
                    cx.notify();
                    let project = &view.state.as_ref().unwrap().project;
                    project.track(source).unwrap().devices()[0].id()
                })
            })
            .unwrap();
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        for (action, bypass) in [
            ("power", Some(true)),
            ("/", Some(false)),
            ("backspace", None),
        ] {
            visual.run_until_parked();
            let previous = editor.read_with(cx, |view, _| {
                view.audio_status().unwrap().recording_source().unwrap()
            });
            let selector = if action == "power" {
                "device-bypass"
            } else {
                "device-drag-title"
            };
            let id = Box::leak(format!("{selector}-{}", device.value()).into_boxed_str());
            let point = visual
                .debug_bounds(id)
                .expect("visible effect control")
                .center();
            visual.simulate_click(point, Modifiers::default());
            if action != "power" {
                visual.simulate_keystrokes(action);
            }
            loop {
                let ready = editor.update(cx, |view, cx| {
                    if view.tick(cx) {
                        cx.notify();
                    }
                    assert!(
                        view.error.is_none(),
                        "{action}: {:?} {}",
                        view.error,
                        view.status
                    );
                    assert!(view.recording.audio.capture_active_on_audio());
                    assert!(
                        std::time::Instant::now() < deadline,
                        "{action}: {}",
                        view.status
                    );
                    let state = view.state.as_ref().unwrap();
                    let status = view.audio_status().unwrap();
                    if state.revision == previous.context.editor_revision + 1
                        && view.recording.audio.can_follow_source_change()
                    {
                        let applied = status.recording_source().unwrap();
                        assert_eq!(applied.context.editor_revision, state.revision);
                        assert_eq!(applied.output_identity, previous.output_identity);
                        assert_eq!(state.project.device(device).map(|d| d.bypassed()), bypass);
                        return None;
                    }
                    Some(status.publication_in_flight())
                });
                match ready {
                    Some(true) => {
                        assert!(tick(cx) > 0.001, "silent held note on {action}");
                        held_frames += 128;
                    }
                    Some(false) => std::thread::yield_now(),
                    None => break,
                }
            }
        }
    }
    if matches!(start, Start::Mix) {
        use gpui::{Modifiers, VisualTestContext};
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = crate::editor::EditorMode::Arrangement;
            cx.notify();
        });
        visual.run_until_parked();
        for (control, muted, soloed) in [
            ("mute", true, true),
            ("mute", false, true),
            ("solo", false, false),
        ] {
            let previous = editor.read_with(cx, |view, _| {
                assert!(view.is_track_armed(destination));
                view.audio_status().unwrap().recording_source().unwrap()
            });
            let id = Box::leak(format!("track-{control}-{}", destination.value()).into_boxed_str());
            let button = visual
                .debug_bounds(id)
                .expect("visible mix control")
                .center();
            visual.simulate_click(button, Modifiers::default());
            editor.read_with(cx, |view, _| {
                assert!(view.error.is_none(), "{control} refused: {:?}", view.error);
            });
            // Deliver the editor receipt first on mute. On unmute let the
            // callback apply the new source before the editor sees the edit.
            loop {
                let ready = editor.update(cx, |view, cx| {
                    let status = view.audio_status().unwrap();
                    let playing_old = status.recording_source() == Some(previous);
                    let pending = status.publication_in_flight();
                    if muted || !playing_old {
                        view.tick(cx);
                    } else {
                        view.tick_audio_recording();
                    }
                    assert!(
                        view.error.is_none(),
                        "{control}: {:?} {}",
                        view.error,
                        view.status
                    );
                    assert!(view.recording.audio.capture_active_on_audio());
                    assert!(
                        std::time::Instant::now() < deadline,
                        "{control}: {}",
                        view.status
                    );
                    let state = view.state.as_ref().unwrap();
                    let changed = state.revision == previous.context.editor_revision + 1;
                    if changed && !playing_old && view.recording.audio.can_follow_source_change() {
                        let track = state.project.track(destination).unwrap();
                        assert_eq!((track.muted(), track.soloed()), (muted, soloed));
                        return None;
                    }
                    Some(pending && (!muted || changed))
                });
                match ready {
                    Some(true) => {
                        assert!(tick(cx) > 0.001, "held note became silent on {control}");
                        held_frames += 128;
                    }
                    Some(false) => std::thread::yield_now(),
                    None => break,
                }
            }
            visual.run_until_parked();
        }
    }
    if matches!(start, Start::Insert) {
        // Keep the worker behind a gate while the writer advances. Then
        // advance the simulated clock only for actual publications, so the
        // length of the take does not depend on worker scheduling.
        let gate = fixture.publication_gate.lock().unwrap();
        let original = editor.update(cx, |view, cx| {
            let original = view.audio_status().unwrap().recording_source().unwrap();
            insert(view, cx);
            original
        });
        for _ in 0..4 {
            assert!(
                tick(cx) > 0.001,
                "held note became silent during preparation"
            );
            held_frames += 128;
        }
        while !editor.update(cx, |view, _| {
            assert!(view.device_panel.pending_plugin_effect.is_some());
            view.tick_audio_recording();
            view.recording
                .audio
                .live_waveform(view.project_generation, destination)
                .is_some_and(|wave| {
                    wave.timeline_start().unwrap() + wave.frames() >= onset + held_frames
                })
        }) {
            assert!(
                std::time::Instant::now() < deadline,
                "waveform paused during insert"
            );
            std::thread::yield_now();
        }
        drop(gate);
        loop {
            let publishing = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
                assert!(std::time::Instant::now() < deadline, "{}", view.status);
                assert!(view.recording.audio.capture_active_on_audio());
                let status = view.audio_status().unwrap();
                if view.device_panel.pending_plugin_effect.is_none() {
                    let applied = status.recording_source().unwrap();
                    assert_eq!(applied.output_identity, original.output_identity);
                    assert!(applied.audio_revision > original.audio_revision);
                    assert_eq!(
                        applied.context.editor_revision,
                        view.state.as_ref().unwrap().revision
                    );
                    return None;
                }
                Some(status.publication_in_flight())
            });
            match publishing {
                Some(true) => {
                    assert!(tick(cx) > 0.001, "silent block during install");
                    held_frames += 128;
                }
                Some(false) => std::thread::yield_now(),
                None => break,
            }
        }
        assert!(tick(cx) > 0.001, "held note went silent after insert");
        held_frames += 128;
    }
    send_controller_note(&sink, 2, 62, false);
    tick(cx);
    assert!(
        peak > 0.001,
        "keyboard must remain audible during audio capture, peak {peak}"
    );
    if both {
        loop {
            let ready = editor.update(cx, |view, _| {
                view.tick_audio_recording();
                assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
                let note = view.live_midi_recording_preview_for_track(source).unwrap();
                let notes = note.notes().collect::<Vec<_>>();
                assert_eq!(notes.len(), 1);
                let (on, off, pitch, held) = notes[0];
                assert_eq!((on, off - on, pitch, held), (onset, held_frames, 62, false));
                let Some(audio) = view
                    .recording
                    .audio
                    .live_waveform(view.project_generation, destination)
                else {
                    return false;
                };
                let start = audio.timeline_start().unwrap();
                if start > on {
                    return false;
                }
                audio.frames() >= off - start
                    && audio
                        .extrema(on - start..off - start)
                        .is_some_and(|[lo, hi]| lo < -0.001 || hi > 0.001)
            });
            if ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing paired audio preview"
            );
            std::thread::yield_now();
        }
    }
    editor.update(cx, |view, cx| {
        if matches!(start, Start::EffectAtStop) {
            let project = &view.state.as_ref().unwrap().project;
            let device = project.track(source).unwrap().devices()[0].id();
            view.toggle_device_bypass(device);
            assert!(view.error.is_none(), "power before stop: {:?}", view.error);
        }
        if matches!(start, Start::MixAtStop) {
            view.toggle_mute(destination);
            assert!(view.error.is_none(), "mute before stop: {:?}", view.error);
        }
        if matches!(start, Start::InsertAtStop) {
            insert(view, cx);
        }
        if looping {
            view.toggle_normal_record();
        } else {
            view.stop();
        }
    });
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            !view.recording.audio.blocks_edits()
                && view.persistence.audio_batch.is_none()
                && !view.edit_pending()
        }) {
            break;
        }
    }
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        // A punch-out leaves playback and its arms intact. An actual Stop
        // finishes both takes before clearing the recording targets.
        assert_eq!(view.is_track_armed(destination), looping);
        assert_eq!(view.is_track_armed(source), both && looping);
        if inserting {
            assert_eq!(project.track(source).unwrap().devices().len(), 1);
        }
        if matches!(start, Start::EffectAtStop) {
            assert!(project.track(source).unwrap().devices()[0].bypassed());
        }
        if matches!(start, Start::MixAtStop) {
            assert!(project.track(destination).unwrap().muted());
        }
        let midi = project.track(source).unwrap().midi_clips();
        assert_eq!(midi.len(), usize::from(both), "{}", view.status);
        if both {
            let notes = midi[0].notes();
            assert_eq!(notes.len(), 1);
            assert_eq!((notes[0].pitch(), notes[0].velocity()), (62, 100));
            let beat = hex_project::BeatTime::from_raw(
                midi[0].start().raw() + notes[0].start().raw() - midi[0].source_start().raw(),
            );
            assert_eq!(project.tempo_map().beat_to_frame(beat).unwrap(), onset);
            assert_eq!(
                view.audio_status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire),
                looping
            );
        }
        let clips = project.track(destination).unwrap().clips();
        assert_eq!(clips.len(), 1, "{}", view.status);
        if looping {
            assert_eq!(clips[0].start(), 128);
            assert!(clips[0].source_offset() >= 4096);
        }
        let path = project.asset(clips[0].asset()).unwrap().path();
        assert!(
            path.canonicalize()
                .unwrap()
                .starts_with(root.path().canonicalize().unwrap())
        );
        let wav =
            hex_media::decode_wav_file(path, hex_media::Limits::new(1_048_576, 65536)).unwrap();
        if both || redirect || effects {
            let at = (clips[0].source_offset() + onset - clips[0].start()) as usize;
            let pcm = wav.audio().frames();
            if both && (inserting || mix_edit) {
                assert_eq!(
                    project
                        .tempo_map()
                        .beat_to_frame(midi[0].notes()[0].duration())
                        .unwrap(),
                    held_frames
                );
            }
            if inserting || mix_edit {
                for block in pcm[at..at + held_frames as usize].chunks_exact(128) {
                    assert!(
                        block.iter().flatten().any(|s| s.abs() > 0.001),
                        "gap in saved audio"
                    );
                }
            }
            assert!(
                pcm[..at]
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
            assert!(
                pcm[at..at + 128]
                    .iter()
                    .flatten()
                    .any(|sample| sample.abs() > 0.001)
            );
        }
        assert!(
            wav.audio()
                .frames()
                .iter()
                .flatten()
                .any(|s| s.abs() > 0.001)
        );
    });
    if matches!(
        start,
        Start::Both | Start::Mix | Start::Faders | Start::Effects
    ) {
        use hex_session::service::Request;
        for (request, counts) in [
            (Request::Undo, (1, 0)),
            (Request::Undo, (0, 0)),
            (Request::Redo, (1, 0)),
            (Request::Redo, (1, 1)),
            (Request::SaveCurrent, (1, 1)),
        ] {
            editor.update(cx, |view, _| {
                assert!(view.enqueue(request), "{:?}", view.error)
            });
            while editor.read_with(cx, |view, _| {
                view.edit_pending() || view.audio_publication_pending()
            }) {
                tick(cx);
            }
            editor.read_with(cx, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                assert_eq!(
                    (
                        project.track(source).unwrap().midi_clips().len(),
                        project.track(destination).unwrap().clips().len()
                    ),
                    counts
                );
            });
        }
        editor.read_with(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            let saved = hex_storage::load(state.document_path.as_ref().unwrap()).unwrap();
            assert_eq!(
                saved.track(source).unwrap().midi_clips(),
                state.project.track(source).unwrap().midi_clips()
            );
            assert_eq!(
                saved.track(destination).unwrap().clips(),
                state.project.track(destination).unwrap().clips()
            );
        });
    }
    fixture.finish(cx);
}
